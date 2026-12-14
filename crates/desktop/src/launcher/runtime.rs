// @author kongweiguang

//! GPUI 主线程会话：把 P05 平台运行时、P09 窗口驱动与真实启动器后端接到同一
//! 事件循环。所有 UI 操作只在 GPUI 主线程执行；后台任务使用 `DesktopHost` 的
//! 共享 Tokio 运行时，通过后端消息队列回到主线程，避免跨线程触碰窗口/实体。

use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use gpui_kit::{
    App, AppContext as _, AsyncApp, Bounds, Entity, Subscription, WindowHandle, point, px, size,
};
use nsh_platform_gpui::Appearance;
use runba_app_index::{AppIndex, IndexConfig, IndexError, OpenReport};
use runba_infrastructure::{SqliteConfig, StoragePaths};
use runba_launcher_view::adapter::{GpuiLauncherDriver, LauncherUiBridge};
use runba_launcher_view::{
    LanguageKind, LauncherData, LauncherEvent, LauncherItem, LauncherOptions, LauncherView,
    SearchOutcome, ThemeKind,
};
use runba_nsh_runtime::NshLaunch;
#[cfg(windows)]
use runba_platform::windows::PlatformRuntime;
use runba_platform::{CleanupReport, SessionConfig, SessionStatus};
use runba_plugin_center::{
    CenterTheme, InitialData, PluginCenterEvent, PluginCenterView, PluginCenterViewOptions,
    open_plugin_center_window,
};
use runba_settings_view::{
    HostReadback, PortError, SettingsInitial, SettingsSection, SettingsState, SettingsView,
    SettingsViewEvent, SettingsViewOptions, ShortcutReadback, open_settings_window,
};

use crate::{BootOptions, DesktopHost};

use super::backend::{HostShell, LauncherBackend, UiMessage, ViewUpdate};
use super::integration::{HostAction, PluginCallCallback, PluginCallResult, PluginIntegration};
use super::panel::{PanelHost, PanelOpenOptions};
use super::settings_host::{DesktopSettingsHost, SettingsHostRequest};
use super::state::LauncherPersistedState;
use super::system::{DesktopSystemPort, TestSystemPort};

/// 启动真实 GPUI 会话所需选项；由 CLI 或验收示例显式给出隔离路径/索引范围。
#[derive(Clone)]
pub struct LauncherStartOptions {
    /// 平台配置；内部会把 `show_on_start` 改为 false 等初始化完成/失败后显式显示。
    pub session: SessionConfig,
    /// 初始化成功或失败恢复时是否自动显示窗口（`--hidden` 为 false）。
    pub show_when_ready: bool,
    /// P06 解析出的目录；测试/验收使用 `StoragePaths::under_root` 的临时目录。
    pub storage_paths: StoragePaths,
    /// P07 索引来源；生产为默认系统来源，隔离验收为临时自定义目录。
    pub index_config: IndexConfig,
    /// 后台索引周期；生产 15 秒，隔离验收使用更短周期便于测试。
    pub refresh_interval: Duration,
    /// 初始亮暗主题；视图可随后由宿主/验收切换。
    pub theme: ThemeKind,
    /// P12/P13/P16 插件接线点；默认 `NoPlugins` 不提供任何命令。
    pub integration: Arc<dyn PluginIntegration>,
}

/// 单次主循环 tick 结果；退出请求由平台 IPC/热键或视图菜单产生。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LauncherTick {
    pub quit_requested: bool,
}

/// 会话退出摘要，保留真实平台清理与核心宿主关闭结果供 CLI/验收核对。
#[derive(Clone, Debug)]
pub struct LauncherShutdown {
    pub status: SessionStatus,
    pub cleanup: CleanupReport,
    pub host_error: Option<String>,
}

/// 真实 `runba` 会话最终结果；CLI 用它输出退出摘要并决定退出码。
#[derive(Clone, Debug)]
pub struct LauncherRunOutcome {
    pub status: SessionStatus,
    pub cleanup: CleanupReport,
    pub host_error: Option<String>,
}

/// 平台会话对主循环暴露的最小生命周期接口；Windows/Unix 各自实现真实清理与轮询。
pub(super) trait RuntimeHost: HostShell {
    /// 消费本 tick 平台/IPC 事件；返回是否请求退出。
    fn poll_events(&mut self) -> Result<bool, String>;
    /// 释放平台资源并返回清理摘要与可选清理错误。
    fn shutdown_platform(&mut self) -> (CleanupReport, Option<String>);
    /// 暴露为后端 `HostShell` 使用，避免重复维护状态。
    fn as_shell(&mut self) -> &mut dyn HostShell;

    /// 平台隐藏宿主窗口原始句柄；Windows 集成验收可向它投递 WM_HOTKEY/WM_COMMAND。
    fn host_window_raw(&self) -> Option<isize> {
        None
    }
}

#[cfg(windows)]
impl RuntimeHost for PlatformRuntime {
    /// Windows 平台轮询只消费本会话 Win32 队列/IPC，不分发 GPUI 消息。
    fn poll_events(&mut self) -> Result<bool, String> {
        PlatformRuntime::poll(self).map(|outcome| outcome.quit_requested)
    }

    /// Windows 平台清理回收宿主窗口、托盘、热键、IPC 与单实例互斥量。
    fn shutdown_platform(&mut self) -> (CleanupReport, Option<String>) {
        (PlatformRuntime::shutdown(self), None)
    }

    /// 后端通过同一对象调用 HostShell 方法。
    fn as_shell(&mut self) -> &mut dyn HostShell {
        self
    }

    /// 暴露真实隐藏宿主窗口句柄供私有桌面验收投递 WM_HOTKEY，验证独立快捷键链路。
    fn host_window_raw(&self) -> Option<isize> {
        Some(PlatformRuntime::host_window_raw(self))
    }
}

/// 插件中心独立窗口状态；持有视图实体、窗口句柄与事件订阅。
struct CenterWindowState {
    window: WindowHandle<PluginCenterView>,
    view: Entity<PluginCenterView>,
    _subscription: Subscription,
}

/// 设置独立窗口状态；持有视图实体、窗口句柄与事件订阅。
struct SettingsWindowState {
    window: WindowHandle<SettingsView>,
    view: Entity<SettingsView>,
    _subscription: Subscription,
}

/// 已嵌入启动器窗口的 NSH 面板状态；返回时统一停止实例并恢复焦点。
struct ActivePanel {
    entity: Entity<PanelHost>,
    plugin_id: String,
}

/// 等待启动器窗口就绪后再创建的 NSH 面板请求（例如插件中心“立即使用”）。
struct PendingPanelRequest {
    plugin_id: String,
    command_id: String,
    context: runba_contracts::Context,
    done: PluginCallCallback,
}

/// 后台准备窗口初始数据后回传主线程的事件。
enum HostEvent {
    CenterReady {
        initial: Box<InitialData>,
        query: Option<String>,
        import: Option<std::path::PathBuf>,
    },
    SettingsReady {
        initial: Box<SettingsInitial>,
    },
}

/// 运行中的桌面启动器会话；拥有共享运行时、平台会话、GPUI 驱动和后端状态。
pub struct LauncherRuntime {
    host: DesktopHost,
    platform: Box<dyn RuntimeHost>,
    driver: GpuiLauncherDriver,
    backend: LauncherBackend,
    integration: Arc<dyn PluginIntegration>,
    settings_host: Option<Arc<DesktopSettingsHost>>,
    events: Arc<Mutex<VecDeque<LauncherEvent>>>,
    center_events: Arc<Mutex<VecDeque<PluginCenterEvent>>>,
    settings_events: Arc<Mutex<VecDeque<SettingsViewEvent>>>,
    host_events: Arc<Mutex<VecDeque<HostEvent>>>,
    center_window: Option<CenterWindowState>,
    settings_window: Option<SettingsWindowState>,
    pending_center: bool,
    pending_settings: bool,
    active_panel: Option<ActivePanel>,
    pending_panel: Option<PendingPanelRequest>,
    applied_settings: SettingsState,
    startup_settings_applied: bool,
    initial_shortcut: String,
    theme: ThemeKind,
    system: Arc<dyn DesktopSystemPort>,
    system_dark: bool,
    system_locale: String,
    system_reduced_motion: bool,
    settings_targets_version: u64,
    pending_restore: Option<std::path::PathBuf>,
    restore_in_progress: bool,
    restore_reopen_settings: bool,
    restore_error: Option<String>,
    _subscription: Subscription,
    quit_requested: bool,
    last_shutdown: Option<LauncherShutdown>,
}

impl LauncherRuntime {
    /// 在 GPUI 主线程启动真实会话：先建视图/桥接，再接平台会话与异步初始化。
    ///
    /// 平台窗口与非隐藏启动在 `show_when_ready` / `--hidden` 对应的时机显示；
    /// 初始化失败会显示可重试错误卡，不会静默把空窗口当成功。任何平台启动失败
    /// 都会同步关闭已创建的共享宿主，避免留下运行时与线程。
    pub fn start(app: &mut App, options: LauncherStartOptions) -> Result<Self, String> {
        let mut host = DesktopHost::boot(BootOptions::default())
            .map_err(|error| format!("启动共享运行时宿主失败：{error}"))?;
        let handle = host
            .runtime_handle()
            .ok_or_else(|| "共享运行时在启动后不可用".to_owned())?;
        let bridge = LauncherUiBridge::new();
        let launcher_options = LauncherOptions {
            theme: options.theme,
            width: options.session.logical_width as f32,
            hide_shortcut: options.session.shortcut.clone(),
            ..LauncherOptions::default()
        };
        let driver = GpuiLauncherDriver::new(
            bridge.clone(),
            LauncherData::default(),
            launcher_options,
            app,
        );
        let view = driver.view().clone();
        let events: Arc<Mutex<VecDeque<LauncherEvent>>> = Arc::new(Mutex::new(VecDeque::new()));
        let subscription_events = Arc::clone(&events);
        let subscription = app.subscribe(&view, move |_view, event: &LauncherEvent, _cx| {
            subscription_events
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .push_back(event.clone());
        });
        let platform = match start_platform(bridge, &options) {
            Ok(platform) => platform,
            Err(error) => {
                let _ = host.shutdown();
                return Err(error);
            }
        };
        let refresh_interval = if options.refresh_interval.is_zero() {
            Duration::from_millis(250)
        } else {
            options.refresh_interval
        };
        let system = options
            .integration
            .system_port()
            .or_else(|| {
                options
                    .integration
                    .as_live_plugins()
                    .map(|live| live.system_port())
            })
            .unwrap_or_else(|| Arc::new(TestSystemPort::new()));
        let system_dark = system.system_prefers_dark();
        let system_locale = system.system_locale();
        let system_reduced_motion = system.system_reduced_motion();
        let integration = options.integration;
        let settings_host = integration
            .as_live_plugins()
            .map(|live| live.settings_host());
        let backend = LauncherBackend::new(
            handle,
            options.storage_paths,
            options.index_config,
            refresh_interval,
            options.show_when_ready,
            Arc::clone(&integration),
        );
        Ok(Self {
            host,
            platform,
            driver,
            backend,
            integration,
            settings_host,
            events,
            center_events: Arc::new(Mutex::new(VecDeque::new())),
            settings_events: Arc::new(Mutex::new(VecDeque::new())),
            host_events: Arc::new(Mutex::new(VecDeque::new())),
            center_window: None,
            settings_window: None,
            pending_center: false,
            pending_settings: false,
            active_panel: None,
            pending_panel: None,
            applied_settings: SettingsState::default(),
            startup_settings_applied: false,
            initial_shortcut: options.session.shortcut.clone(),
            theme: options.theme,
            system,
            system_dark,
            system_locale,
            system_reduced_motion,
            settings_targets_version: u64::MAX,
            pending_restore: None,
            restore_in_progress: false,
            restore_reopen_settings: false,
            restore_error: None,
            _subscription: subscription,
            quit_requested: false,
            last_shutdown: None,
        })
    }

    /// 当前视图实体；验收与宿主可读取状态、切换主题或订阅事件。
    pub fn view(&self) -> &Entity<LauncherView> {
        self.driver.view()
    }

    /// 当前真实 GPUI 窗口；隐藏后为 None，重新显示复用同一视图实体。
    pub fn window(&self) -> Option<WindowHandle<LauncherView>> {
        self.driver.window()
    }

    /// 当前平台会话状态快照（真实窗口矩形、热键、托盘、焦点恢复记录）。
    pub fn status(&self) -> SessionStatus {
        self.platform.status()
    }

    /// 平台隐藏宿主窗口原始句柄；私有桌面验收用它投递真实 WM_HOTKEY 测试独立快捷键。
    pub fn host_window_raw(&self) -> Option<isize> {
        self.platform.host_window_raw()
    }

    /// 存储/索引初始化是否完成。
    pub fn ready(&self) -> bool {
        self.backend.ready()
    }

    /// 当前权威持久状态（别名、固定、最近、历史）。
    pub fn state(&self) -> &LauncherPersistedState {
        self.backend.state()
    }

    /// 当前已被 P08 查询会话接受并展示的搜索结果。
    pub fn current_search(&self) -> Option<&SearchOutcome> {
        self.backend.current_search()
    }

    /// 当前应用条目目录，供验收检查真实图标字节与目标路径。
    pub fn catalog(&self) -> &HashMap<String, LauncherItem> {
        self.backend.catalog()
    }

    /// 首次索引打开报告。
    pub fn index_report(&self) -> Option<&OpenReport> {
        self.backend.index_report()
    }

    /// 最近一次持久化失败原因。
    pub fn last_persist_error(&self) -> Option<&str> {
        self.backend.last_persist_error()
    }

    /// 当前错误卡对应的条目/宿主主题 ID；用于验收确认错误出现与重扫清除。
    pub fn current_error_item(&self) -> Option<&str> {
        self.backend.current_error_item()
    }

    /// 设置或清除别名；P08 校验通过后更新持久状态并重排当前查询。
    ///
    /// P10 提供真实存储/搜索/重放链路，设置界面入口留给 P21 直接调用本方法。
    pub fn set_alias(&mut self, item_id: &str, alias: Option<&str>) -> Result<(), String> {
        self.backend.set_alias(item_id, alias)
    }

    /// 切换主题但不改变查询/选中/历史；下一帧窗口保持原位置与状态。
    pub fn set_theme(&mut self, cx: &mut AsyncApp, theme: ThemeKind) {
        let view = self.driver.view().clone();
        cx.update(|app| {
            view.update(app, |view, cx| view.set_theme(theme, cx));
        });
    }

    /// 最近一次 GPUI 窗口打开/更新错误，便于验收核对失败恢复。
    pub fn driver_last_error(&self) -> Option<&str> {
        self.driver.last_error()
    }

    /// 在共享执行器上显式请求一次 P07 增量刷新；完成结果回到主线程并保持选中/历史。
    pub fn refresh_index(&mut self) {
        self.backend.request_manual_refresh();
    }

    /// 暴露真实插件组合根，供验收读取同一引擎、中心和设置服务。
    pub fn live_plugins(&self) -> Option<&super::plugins::LivePlugins> {
        self.integration.as_live_plugins()
    }

    /// 当前插件中心真实窗口句柄；未打开时为 None。
    pub fn plugin_center_window(&self) -> Option<WindowHandle<PluginCenterView>> {
        self.center_window.as_ref().map(|state| state.window)
    }

    /// 当前插件中心视图实体，供验收读取后台状态/触发公开动作。
    pub fn plugin_center_view(&self) -> Option<Entity<PluginCenterView>> {
        self.center_window.as_ref().map(|state| state.view.clone())
    }

    /// 当前设置真实窗口句柄；未打开时为 None。
    pub fn settings_view_window(&self) -> Option<WindowHandle<SettingsView>> {
        self.settings_window.as_ref().map(|state| state.window)
    }

    /// 当前设置视图实体，供验收读取真实保存/应用反馈。
    pub fn settings_view_entity(&self) -> Option<Entity<SettingsView>> {
        self.settings_window
            .as_ref()
            .map(|state| state.view.clone())
    }

    /// 当前嵌在启动器窗口里的 NSH 面板实体；返回启动器后清空。
    pub fn active_panel_entity(&self) -> Option<Entity<PanelHost>> {
        self.active_panel.as_ref().map(|panel| panel.entity.clone())
    }

    /// 当前面板所属插件 ID；供验收确认打开与返回目标。
    pub fn active_panel_plugin(&self) -> Option<&str> {
        self.active_panel
            .as_ref()
            .map(|panel| panel.plugin_id.as_str())
    }

    /// 当前解析后的主题；设置应用后同步到中心/面板与 NSH 服务层。
    pub fn current_theme(&self) -> ThemeKind {
        self.theme
    }

    /// 主循环单次 tick：平台泵 → 视图事件 → 后台消息 → 设置端口 → 宿主窗口/面板动作 → 窗口驱动。
    ///
    /// 所有磁盘/网络/插件执行都在共享执行器或独立窗口工作线程中完成；主线程只处理
    /// GPUI 状态、平台外壳与设置端口应答，确保回调顺序与焦点/窗口状态一致。
    pub async fn tick(&mut self, cx: &mut AsyncApp) -> Result<LauncherTick, String> {
        if self.platform.poll_events()? {
            self.quit_requested = true;
        }
        let triggers = self.platform.as_shell().take_item_triggers();
        for item_id in triggers {
            let shell = self.platform.as_shell();
            self.backend.execute_shortcut_item(&item_id, shell);
        }
        let events: Vec<LauncherEvent> = drain_queue(&self.events);
        for event in events {
            if matches!(event, LauncherEvent::PanelBackRequested) {
                self.close_panel(cx);
            } else {
                let shell = self.platform.as_shell();
                self.backend.handle_event(event, shell);
            }
        }
        let messages = self.backend.take_messages();
        for message in messages {
            if let UiMessage::IndexReloadFinished {
                search,
                result,
                reply,
            } = message
            {
                self.finish_index_reload(&search, result, reply);
            } else {
                let shell = self.platform.as_shell();
                self.backend.handle_message(message, shell);
            }
        }
        {
            let shell = self.platform.as_shell();
            self.backend.sync_session_state(shell);
        }
        self.handle_settings_requests(cx);
        self.maybe_apply_startup_settings(cx);
        self.handle_host_events(cx).await;
        self.handle_center_events(cx);
        self.handle_settings_events(cx);
        self.process_pending_restore(cx).await;
        loop {
            let actions = self.integration.take_host_actions();
            if actions.is_empty() {
                break;
            }
            for action in actions {
                self.handle_host_action(cx, action);
            }
        }
        let updates = self.backend.take_view_updates();
        self.apply_view_updates(cx, updates);
        self.sync_settings_targets(cx);
        self.driver.tick(cx).await;
        self.try_open_pending_panel(cx);
        self.prune_closed_windows(cx);
        if self.backend.quit_requested() {
            self.quit_requested = true;
        }
        Ok(LauncherTick {
            quit_requested: self.quit_requested,
        })
    }

    /// 把后端队列里的视图更新一次性应用到同一 GPUI 实体，保持事件顺序与选中稳定。
    fn apply_view_updates(&mut self, cx: &mut AsyncApp, updates: Vec<ViewUpdate>) {
        if updates.is_empty() {
            return;
        }
        let view = self.driver.view().clone();
        cx.update(|app| {
            view.update(app, |view, cx| {
                for update in updates {
                    match update {
                        ViewUpdate::Data(data) => view.set_data(data, cx),
                        ViewUpdate::Search(outcome) => {
                            view.set_search_outcome(outcome, cx);
                        }
                        ViewUpdate::Error {
                            item_id,
                            title,
                            reason,
                        } => match title {
                            Some(title) => {
                                view.show_launch_error_with_title(item_id, title, reason, cx)
                            }
                            None => view.show_launch_error(item_id, reason, cx),
                        },
                        ViewUpdate::ClearError => view.clear_launch_error(cx),
                        ViewUpdate::ClearContext => view.clear_context(cx),
                        ViewUpdate::ContextMatches(items) => view.set_context_matches(items, cx),
                    }
                }
            });
        });
    }

    /// 处理 P21 设置工作线程发来的应用/回读请求，并回传真实主线程应用结果。
    ///
    /// 搜索目录变更需要后台重新打开 P07 索引，因此该分组把应答延后到真实索引加载
    /// 完成；其余分组在当前主线程 tick 内同步应用并回读。
    fn handle_settings_requests(&mut self, cx: &mut AsyncApp) {
        let Some(host) = self.settings_host.clone() else {
            return;
        };
        for request in host.take_requests() {
            let SettingsHostRequest {
                section,
                state,
                reply,
            } = request;
            if section == SettingsSection::Search {
                match state {
                    Some(candidate) => {
                        if candidate.search.index_directories
                            == self.applied_settings.search.index_directories
                        {
                            self.backend.apply_search_filters(&candidate.search);
                            self.applied_settings.search = candidate.search.clone();
                            let _ = reply.send(Ok(HostReadback::Search(candidate.search)));
                        } else {
                            self.backend
                                .reload_index_for_search(candidate.search, Some(reply));
                        }
                    }
                    None => {
                        let _ = reply.send(self.readback_current(section));
                    }
                }
                continue;
            }
            let result = match state {
                Some(candidate) => self.apply_settings_candidate(cx, section, &candidate),
                None => self.readback_current(section),
            };
            let _ = reply.send(result);
        }
    }

    /// 在 GPUI 主线程应用单个设置分组并返回实际回读；任何失败都不会伪造已生效状态。
    fn apply_settings_candidate(
        &mut self,
        cx: &mut AsyncApp,
        section: SettingsSection,
        state: &SettingsState,
    ) -> Result<HostReadback, PortError> {
        match section {
            SettingsSection::General => {
                let desired = &state.general;
                let current = self.system.is_start_on_boot().map_err(|error| {
                    PortError::new("boot-query", format!("无法读取开机启动状态：{error}"))
                })?;
                if desired.start_on_boot != current {
                    let actual = self
                        .system
                        .set_start_on_boot(desired.start_on_boot)
                        .map_err(|error| {
                            PortError::new("boot-apply", format!("无法应用开机启动设置：{error}"))
                        })?;
                    if actual != desired.start_on_boot {
                        return Err(PortError::new(
                            "boot-mismatch",
                            "开机启动设置写入后回读不一致，未报告为已生效",
                        ));
                    }
                    let reread = self.system.is_start_on_boot().map_err(|error| {
                        PortError::new("boot-query", format!("无法回读开机启动状态：{error}"))
                    })?;
                    if reread != desired.start_on_boot {
                        return Err(PortError::new(
                            "boot-mismatch",
                            "开机启动设置回读不一致，未报告为已生效",
                        ));
                    }
                }
                self.applied_settings.general = desired.clone();
                self.apply_language_settings(cx, desired.language);
                Ok(HostReadback::General(self.applied_settings.general.clone()))
            }
            SettingsSection::Appearance => {
                self.applied_settings.appearance = state.appearance.clone();
                self.apply_appearance_settings(cx, &state.appearance);
                Ok(HostReadback::Appearance(
                    self.applied_settings.appearance.clone(),
                ))
            }
            SettingsSection::Shortcut => {
                let desired = state.shortcut.clone();
                let old = self.applied_settings.shortcut.clone();
                let status = self.platform.status();
                let active = status
                    .shortcut
                    .active
                    .clone()
                    .unwrap_or_else(|| status.shortcut.requested.clone());
                let mut changed_global = false;
                if desired.global != active {
                    match self.platform.as_shell().rebind(&desired.global) {
                        Ok(new_status) => {
                            let label = new_status
                                .shortcut
                                .active
                                .clone()
                                .unwrap_or_else(|| desired.global.clone());
                            if label != desired.global {
                                return Ok(HostReadback::Shortcut(ShortcutReadback {
                                    global: label,
                                    item_shortcuts: old.item_shortcuts.clone(),
                                    conflict: None,
                                }));
                            }
                            changed_global = true;
                            self.update_hide_shortcut_view(cx, &label);
                        }
                        Err(_) => {
                            let suggestions = runba_platform::Shortcut::parse(&desired.global)
                                .map(|parsed| runba_platform::conflict_suggestions(&parsed))
                                .unwrap_or_default();
                            return Ok(HostReadback::Shortcut(ShortcutReadback {
                                global: active.clone(),
                                item_shortcuts: old.item_shortcuts.clone(),
                                conflict: Some(runba_settings_view::ShortcutConflict {
                                    requested: desired.global,
                                    active,
                                    suggestions,
                                }),
                            }));
                        }
                    }
                }
                let bindings: Vec<(String, String)> = desired
                    .item_shortcuts
                    .iter()
                    .map(|item| {
                        (
                            self.backend.resolve_settings_item_id(&item.item_id),
                            item.shortcut.clone(),
                        )
                    })
                    .collect();
                if let Err(reason) = self.platform.as_shell().set_item_shortcuts(&bindings) {
                    // 独立快捷键失败时平台保持旧注册；同时回滚本轮已改绑的全局键。
                    if changed_global {
                        let _ = self.platform.as_shell().rebind(&old.global);
                        let status = self.platform.status();
                        let label = status.shortcut.active.unwrap_or_else(|| old.global.clone());
                        self.update_hide_shortcut_view(cx, &label);
                    }
                    return Err(PortError::new(
                        "shortcut-conflict",
                        format!("无法注册独立快捷键：{reason}"),
                    ));
                }
                let current_status = self.platform.status();
                let label = current_status
                    .shortcut
                    .active
                    .clone()
                    .unwrap_or_else(|| desired.global.clone());
                if label != desired.global {
                    let old_bindings: Vec<(String, String)> = old
                        .item_shortcuts
                        .iter()
                        .map(|item| {
                            (
                                self.backend.resolve_settings_item_id(&item.item_id),
                                item.shortcut.clone(),
                            )
                        })
                        .collect();
                    let _ = self.platform.as_shell().set_item_shortcuts(&old_bindings);
                    return Err(PortError::new(
                        "shortcut-mismatch",
                        "全局快捷键回读与期望不一致，已回滚独立快捷键",
                    ));
                }
                self.applied_settings.shortcut = desired.clone();
                self.update_hide_shortcut_view(cx, &label);
                Ok(HostReadback::Shortcut(ShortcutReadback {
                    global: label,
                    item_shortcuts: desired.item_shortcuts,
                    conflict: None,
                }))
            }
            SettingsSection::Search => {
                if state.search.index_directories != self.applied_settings.search.index_directories
                {
                    return Err(PortError::new(
                        "index-reload",
                        "索引目录变更需要异步重载，未同步应用",
                    ));
                }
                self.backend.apply_search_filters(&state.search);
                self.applied_settings.search = state.search.clone();
                Ok(HostReadback::Search(self.applied_settings.search.clone()))
            }
            SettingsSection::Custom => {
                self.backend
                    .apply_custom_settings(&state.custom)
                    .map_err(|error| PortError::new("custom-apply", error))?;
                self.backend.apply_settings_aliases(&state.custom.aliases);
                self.applied_settings.custom = state.custom.clone();
                Ok(HostReadback::Custom(self.applied_settings.custom.clone()))
            }
            SettingsSection::Privacy => {
                self.applied_settings.privacy = state.privacy.clone();
                self.backend
                    .set_history_enabled(state.privacy.keep_search_history);
                Ok(HostReadback::Privacy(self.applied_settings.privacy.clone()))
            }
            SettingsSection::Plugins => {
                self.applied_settings.plugins = state.plugins.clone();
                Ok(HostReadback::Plugins(self.applied_settings.plugins.clone()))
            }
        }
    }

    /// 构造当前主线程实际生效的 P21 端口回读；开机启动与全局快捷键读取真实状态。
    fn readback_current(&self, section: SettingsSection) -> Result<HostReadback, PortError> {
        match section {
            SettingsSection::General => {
                let start_on_boot = self.system.is_start_on_boot().map_err(|error| {
                    PortError::new("boot-query", format!("无法读取开机启动状态：{error}"))
                })?;
                let mut general = self.applied_settings.general.clone();
                general.start_on_boot = start_on_boot;
                Ok(HostReadback::General(general))
            }
            SettingsSection::Shortcut => {
                let status = self.platform.status();
                let global = status
                    .shortcut
                    .active
                    .clone()
                    .unwrap_or_else(|| status.shortcut.requested.clone());
                Ok(HostReadback::Shortcut(ShortcutReadback {
                    global,
                    item_shortcuts: self.applied_settings.shortcut.item_shortcuts.clone(),
                    conflict: None,
                }))
            }
            _ => Ok(readback_for(section, &self.applied_settings)),
        }
    }

    /// 把外观设置同步到启动器视图宽度/字号/密度/动效、插件中心与已打开面板。
    ///
    /// 系统主题与减弱动效来自桌面系统端口：Test 环境为内存状态，生产环境在构造时
    /// 读取真实系统设置，但保存设置时不会反复弹窗或读取插件内容。
    fn apply_appearance_settings(
        &mut self,
        cx: &mut AsyncApp,
        appearance: &runba_settings_view::AppearanceSettings,
    ) {
        let kind = runba_settings_view::theme::resolve_theme(appearance.theme, self.system_dark);
        self.theme = kind;
        let width = appearance.window_width.pixels();
        let font_scale = appearance.font_size.scale();
        let fixed_columns = match appearance.icon_density {
            runba_settings_view::IconDensity::Auto => None,
            runba_settings_view::IconDensity::Six => Some(6),
            runba_settings_view::IconDensity::Eight => Some(8),
        };
        let motion_enabled = appearance.motion.enabled(self.system_reduced_motion);
        let view = self.driver.view().clone();
        let center = self.center_window.as_ref().map(|state| state.view.clone());
        let panel = self.active_panel.as_ref().map(|panel| panel.entity.clone());
        let panel_appearance = if kind == ThemeKind::Dark {
            Appearance::Dark
        } else {
            Appearance::Light
        };
        cx.update(|app| {
            view.update(app, |view, cx| {
                view.set_theme(kind, cx);
                view.set_logical_width(width, cx);
                view.set_font_scale(font_scale, cx);
                view.set_icon_density(fixed_columns, cx);
                view.set_motion_enabled(motion_enabled, cx);
            });
            if let Some(center) = center {
                center.update(app, |view, cx| view.set_theme(kind, cx));
            }
            if let Some(panel) = panel {
                panel.update(app, |host, cx| host.set_appearance(panel_appearance, cx));
            }
        });
        if let Some(live) = self.integration.as_live_plugins()
            && let Some(engine) = live.engine()
        {
            engine.set_theme_dark(kind == ThemeKind::Dark);
        }
    }

    /// 按设置值解析并应用启动器界面语言；不改变查询文本与当前选中项。
    fn apply_language_settings(
        &mut self,
        cx: &mut AsyncApp,
        setting: runba_settings_view::LanguageSetting,
    ) {
        let language = match runba_settings_view::resolve_language(setting, &self.system_locale) {
            runba_settings_view::Lang::ZhCn => LanguageKind::ZhCn,
            runba_settings_view::Lang::EnUs => LanguageKind::EnUs,
        };
        let view = self.driver.view().clone();
        cx.update(|app| {
            view.update(app, |view, cx| view.set_language(language, cx));
        });
    }

    /// 更新启动器视图品牌菜单中的隐藏快捷键文案，不触发重新注册。
    fn update_hide_shortcut_view(&mut self, cx: &mut AsyncApp, label: &str) {
        let view = self.driver.view().clone();
        let label = label.to_owned();
        cx.update(|app| {
            view.update(app, |view, cx| view.set_hide_shortcut(label, cx));
        });
    }

    /// 首次启动就绪后应用 P06 中持久化的主题/宽度/快捷键/别名/自定义/搜索/隐私设置。
    fn maybe_apply_startup_settings(&mut self, cx: &mut AsyncApp) {
        if self.startup_settings_applied || !self.backend.ready() {
            return;
        }
        let initial = self
            .integration
            .as_live_plugins()
            .and_then(|live| live.initial_settings());
        let Some(initial) = initial else {
            self.startup_settings_applied = true;
            return;
        };
        self.applied_settings = initial.clone();
        self.apply_appearance_settings(cx, &initial.appearance);
        self.apply_language_settings(cx, initial.general.language);
        self.backend
            .set_history_enabled(initial.privacy.keep_search_history);
        if !initial.custom.entries.is_empty()
            && let Err(error) = self.backend.apply_custom_settings(&initial.custom)
        {
            self.backend.report_host_error(
                "host:custom",
                "自定义命令",
                format!("无法恢复自定义命令：{error}"),
            );
        }
        self.backend.apply_settings_aliases(&initial.custom.aliases);
        if initial.search.index_directories.is_empty() {
            self.backend.apply_search_filters(&initial.search);
        } else {
            self.backend
                .reload_index_for_search(initial.search.clone(), None);
        }
        let status = self.platform.status();
        let active = status
            .shortcut
            .active
            .clone()
            .unwrap_or_else(|| status.shortcut.requested.clone());
        if initial.shortcut.global != active && status.shortcut.requested == self.initial_shortcut {
            if let Ok(new_status) = self.platform.as_shell().rebind(&initial.shortcut.global) {
                let label = new_status
                    .shortcut
                    .active
                    .unwrap_or_else(|| initial.shortcut.global.clone());
                self.update_hide_shortcut_view(cx, &label);
            } else {
                self.applied_settings.shortcut.global = active.clone();
                self.update_hide_shortcut_view(cx, &active);
            }
        } else {
            let label = self
                .platform
                .status()
                .shortcut
                .active
                .unwrap_or_else(|| initial.shortcut.global.clone());
            self.update_hide_shortcut_view(cx, &label);
        }
        let bindings: Vec<(String, String)> = initial
            .shortcut
            .item_shortcuts
            .iter()
            .map(|item| {
                (
                    self.backend.resolve_settings_item_id(&item.item_id),
                    item.shortcut.clone(),
                )
            })
            .collect();
        if let Err(reason) = self.platform.as_shell().set_item_shortcuts(&bindings) {
            self.applied_settings.shortcut.item_shortcuts.clear();
            self.backend.report_host_error(
                "host:shortcut",
                "独立快捷键",
                format!("无法恢复独立快捷键：{reason}"),
            );
        }
        self.startup_settings_applied = true;
        if let Some(error) = self.restore_error.take() {
            self.backend
                .report_host_error("host:restore", "配置恢复", error);
            self.restore_reopen_settings = false;
            self.show_launcher();
        } else if self.restore_reopen_settings {
            self.restore_reopen_settings = false;
            self.request_settings_window();
        }
    }

    /// 异步索引重载完成：成功时原子替换索引并回复设置回读，失败时保留旧索引并回滚。
    fn finish_index_reload(
        &mut self,
        search: &runba_settings_view::SearchSettings,
        result: Result<AppIndex, IndexError>,
        reply: Option<std::sync::mpsc::SyncSender<Result<HostReadback, PortError>>>,
    ) {
        let from_settings = reply.is_some();
        let outcome = match result {
            Ok(index) => {
                self.backend.apply_reloaded_index(index, search);
                if from_settings {
                    self.applied_settings.search = search.clone();
                }
                Ok(HostReadback::Search(search.clone()))
            }
            Err(error) => {
                let message = format!(
                    "无法应用新的索引目录（{}）：{}",
                    error.kind().as_str(),
                    error.message()
                );
                if !from_settings {
                    self.backend
                        .report_host_error("host:index", "应用索引", message.clone());
                }
                Err(PortError::new("index-reload", message))
            }
        };
        if let Some(reply) = reply {
            let _ = reply.send(outcome);
        }
    }

    /// 设置窗口打开期间按目录版本刷新名称候选，避免只显示旧插件/旧命令。
    fn sync_settings_targets(&mut self, cx: &mut AsyncApp) {
        let Some(state) = &self.settings_window else {
            return;
        };
        let version = self.backend.catalog_version();
        if version == self.settings_targets_version {
            return;
        }
        let targets = self.backend.settings_command_targets();
        let view = state.view.clone();
        cx.update(|app| {
            view.update(app, |view, cx| view.set_command_targets(targets, cx));
        });
        self.settings_targets_version = version;
    }

    /// 根据已确认应用/导入的完整状态同步主窗口外观、语言与隐藏快捷键文案。
    fn sync_view_state_from_settings(&mut self, cx: &mut AsyncApp, state: &SettingsState) {
        self.apply_appearance_settings(cx, &state.appearance);
        self.apply_language_settings(cx, state.general.language);
        let status = self.platform.status();
        let label = status
            .shortcut
            .active
            .unwrap_or_else(|| state.shortcut.global.clone());
        self.update_hide_shortcut_view(cx, &label);
    }

    /// 处理设置页发起的完整数据库备份恢复：释放全部连接 → 恢复文件 → 重开组合根。
    ///
    /// 恢复是不可逆的数据库替换，必须先通过主线程关闭窗口/面板并停止后台刷新、
    /// flush 持久化队列，再释放桌面插件引擎和设置服务持有的 SQLite 连接；恢复成功后
    /// 重新初始化并按恢复后的设置重新应用，最后重新打开设置窗口展示真实结果。
    async fn process_pending_restore(&mut self, cx: &mut AsyncApp) {
        if self.restore_in_progress {
            return;
        }
        let Some(backup_path) = self.pending_restore.take() else {
            return;
        };
        self.restore_in_progress = true;
        self.close_panel(cx);
        self.close_center_window(cx);
        self.close_settings_window(cx);
        self.pending_center = false;
        self.pending_settings = false;
        self.settings_targets_version = u64::MAX;
        if let Some(host) = &self.settings_host {
            host.discard_pending();
        }
        if self.platform.status().visible {
            let _ = self.platform.as_shell().hide();
        }
        self.backend.cancel_work();
        self.backend.flush_persistence();
        self.backend.release_for_restore();
        let Some(handle) = self.host.runtime_handle() else {
            self.restore_error = Some("共享运行时不可用，无法恢复配置备份".to_owned());
            self.restore_in_progress = false;
            self.backend.reset_after_restore();
            return;
        };
        let integration = Arc::clone(&self.integration);
        let release_result = handle
            .spawn_blocking(move || {
                if let Some(live) = integration.as_live_plugins() {
                    live.release_for_restore();
                }
            })
            .await;
        // 让 GPUI 完成已移除窗口实体的释放，避免旧 SettingsView 仍短暂持有 SQLite 连接。
        cx.background_executor()
            .timer(Duration::from_millis(20))
            .await;
        let paths = self.backend.storage_paths().clone();
        let restore_handle = handle.clone();
        let restore_result = handle
            .spawn_blocking(move || {
                runba_settings_view::restore_database_backup(
                    restore_handle,
                    paths,
                    backup_path,
                    SqliteConfig::default(),
                )
            })
            .await;
        self.restore_in_progress = false;
        self.startup_settings_applied = false;
        self.applied_settings = SettingsState::default();
        let error_message = match release_result {
            Err(join) => Some(format!("释放插件服务失败：{join}")),
            Ok(()) => match restore_result {
                Ok(Ok(_)) => None,
                Ok(Err(error)) => Some(format!(
                    "恢复配置备份失败（{}）：{}",
                    error.code(),
                    error.message()
                )),
                Err(join) => Some(format!("恢复配置后台任务异常终止：{join}")),
            },
        };
        if let Some(error) = error_message {
            self.restore_error = Some(error);
            self.restore_reopen_settings = false;
        } else {
            self.restore_error = None;
            self.restore_reopen_settings = true;
        }
        self.backend.reset_after_restore();
    }

    /// 打开页面数据准备完成后创建独立插件中心窗口。
    async fn open_center_window(
        &mut self,
        cx: &mut AsyncApp,
        initial: InitialData,
        query: Option<String>,
        import: Option<std::path::PathBuf>,
    ) -> Result<(), String> {
        let backend = self
            .integration
            .as_live_plugins()
            .and_then(|live| live.center_backend())
            .ok_or_else(|| "插件中心后台尚未就绪".to_owned())?;
        let theme = CenterTheme::new(self.theme);
        let view = cx.update(|app| {
            app.new(|cx| {
                PluginCenterView::new(
                    backend,
                    initial,
                    PluginCenterViewOptions {
                        theme,
                        auto_refresh: true,
                    },
                    cx,
                )
            })
        });
        let events = Arc::clone(&self.center_events);
        let subscription = cx.update(|app| {
            app.subscribe(&view, move |_view, event: &PluginCenterEvent, _cx| {
                events
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner())
                    .push_back(event.clone());
            })
        });
        let bounds = Bounds::new(point(px(120.0), px(80.0)), size(px(1120.0), px(760.0)));
        let window = open_plugin_center_window(cx, view.clone(), bounds, true, true, true).await?;
        self.center_window = Some(CenterWindowState {
            window,
            view: view.clone(),
            _subscription: subscription,
        });
        if let Some(path) = import {
            cx.update(|app| {
                view.update(app, |view, cx| view.import_local_path(path, cx));
            });
        }
        if let Some(query) = query {
            cx.update(|app| {
                view.update(app, |view, cx| view.set_query_text(&query, cx));
            });
        }
        Ok(())
    }

    /// 打开页面数据准备完成后创建独立设置窗口。
    async fn open_settings_window_from_initial(
        &mut self,
        cx: &mut AsyncApp,
        initial: SettingsInitial,
    ) -> Result<(), String> {
        let service = self
            .integration
            .as_live_plugins()
            .and_then(|live| live.settings_service())
            .ok_or_else(|| "设置服务尚未就绪".to_owned())?;
        let view = cx.update(|app| {
            app.new(|cx| {
                SettingsView::new(
                    service,
                    initial,
                    SettingsViewOptions {
                        system_dark: self.system_dark,
                        system_locale: self.system_locale.clone(),
                    },
                    cx,
                )
            })
        });
        let events = Arc::clone(&self.settings_events);
        let subscription = cx.update(|app| {
            app.subscribe(&view, move |_view, event: &SettingsViewEvent, _cx| {
                events
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner())
                    .push_back(event.clone());
            })
        });
        let bounds = Bounds::new(point(px(120.0), px(90.0)), size(px(1120.0), px(800.0)));
        let window = open_settings_window(cx, view.clone(), bounds, true, true, true).await?;
        self.settings_window = Some(SettingsWindowState {
            window,
            view,
            _subscription: subscription,
        });
        self.settings_targets_version = u64::MAX;
        Ok(())
    }

    /// 处理后台准备窗口初始数据回传；窗口创建失败时显示可恢复错误并恢复启动器。
    async fn handle_host_events(&mut self, cx: &mut AsyncApp) {
        let events = drain_queue(&self.host_events);
        for event in events {
            match event {
                HostEvent::CenterReady {
                    initial,
                    query,
                    import,
                } => {
                    self.pending_center = false;
                    if self.center_window.is_none()
                        && let Err(error) =
                            self.open_center_window(cx, *initial, query, import).await
                    {
                        self.backend.report_host_error(
                            "host:plugin-center",
                            "插件中心",
                            format!("打开插件中心失败：{error}"),
                        );
                        self.show_launcher();
                    }
                }
                HostEvent::SettingsReady { initial } => {
                    self.pending_settings = false;
                    if self.settings_window.is_none()
                        && let Err(error) =
                            self.open_settings_window_from_initial(cx, *initial).await
                    {
                        self.backend.report_host_error(
                            "host:settings",
                            "设置",
                            format!("打开设置窗口失败：{error}"),
                        );
                        self.show_launcher();
                    }
                }
            }
        }
    }

    /// 处理插件中心事件：命令索引刷新、立即使用与窗口返回。
    fn handle_center_events(&mut self, cx: &mut AsyncApp) {
        let events = drain_queue(&self.center_events);
        for event in events {
            match event {
                PluginCenterEvent::BackRequested | PluginCenterEvent::CloseRequested => {
                    self.close_center_window(cx);
                    self.show_launcher();
                }
                PluginCenterEvent::PluginsChanged { plugin_id: _ } => {
                    self.backend.reload_plugin_commands();
                    if let Some(state) = &self.settings_window {
                        let view = state.view.clone();
                        cx.update(|app| {
                            view.update(app, |view, cx| view.refresh_plugins(cx));
                        });
                    }
                }
                PluginCenterEvent::Uninstalled { plugin_id: _ } => {
                    self.backend.reload_plugin_commands();
                }
                PluginCenterEvent::UsePlugin { plugin_id, version } => {
                    self.use_plugin(cx, &plugin_id, &version);
                }
            }
        }
    }

    /// 处理设置窗口事件：历史清除、导入/恢复默认、权限变化、备份恢复与窗口返回。
    ///
    /// 应用/导入的实际宿主状态已在端口回调阶段生效并回读；这里只同步主窗口视图，
    /// 不再重复写检索配置或统计状态，避免相同事务被执行两次。
    fn handle_settings_events(&mut self, cx: &mut AsyncApp) {
        let events = drain_queue(&self.settings_events);
        for event in events {
            match event {
                SettingsViewEvent::BackRequested | SettingsViewEvent::CloseRequested => {
                    self.close_settings_window(cx);
                    self.show_launcher();
                }
                SettingsViewEvent::HistoryCleared(_) => {
                    self.backend.clear_history_in_memory();
                }
                SettingsViewEvent::PluginPermissionsChanged(outcome) => {
                    if let Some(live) = self.integration.as_live_plugins() {
                        live.revoke_explicit_resources_for(&outcome.plugin_id);
                    }
                    self.backend.reload_plugin_commands();
                    if self
                        .active_panel
                        .as_ref()
                        .is_some_and(|panel| panel.plugin_id == outcome.plugin_id)
                    {
                        self.close_panel(cx);
                        if self.driver.window().is_none() {
                            self.show_launcher();
                        }
                    }
                }
                SettingsViewEvent::ConfigImported(outcome)
                | SettingsViewEvent::DefaultsRestored(outcome) => {
                    self.applied_settings = outcome.state.clone();
                    self.sync_view_state_from_settings(cx, &outcome.state);
                }
                SettingsViewEvent::Applied(outcome) => {
                    self.applied_settings = outcome.state.clone();
                    self.sync_view_state_from_settings(cx, &outcome.state);
                }
                SettingsViewEvent::RestoreBackupRequested { backup_path } => {
                    self.pending_restore = Some(backup_path);
                    self.restore_reopen_settings = true;
                    self.close_panel(cx);
                    self.close_center_window(cx);
                    self.close_settings_window(cx);
                }
                SettingsViewEvent::ApplyFailed { .. }
                | SettingsViewEvent::PluginDataCleared(_)
                | SettingsViewEvent::ConfigExported(_)
                | SettingsViewEvent::BackupCreated(_)
                | SettingsViewEvent::PluginsRefreshed => {}
            }
        }
    }

    /// 执行插件接线排队的宿主动作。
    fn handle_host_action(&mut self, cx: &mut AsyncApp, action: HostAction) {
        match action {
            HostAction::OpenPluginCenter { query, import } => {
                self.request_plugin_center(cx, query, import);
            }
            HostAction::OpenSettings => {
                self.request_settings_window();
            }
            HostAction::UsePlugin { plugin_id, version } => {
                self.use_plugin(cx, &plugin_id, &version);
            }
            HostAction::OpenNshPanel {
                item_id: _,
                query: _,
                plugin_id,
                command_id,
                context,
                done,
            } => {
                let request = PendingPanelRequest {
                    plugin_id,
                    command_id,
                    context: *context,
                    done,
                };
                if let Some(previous) = self.pending_panel.replace(request) {
                    (previous.done)(PluginCallResult::Failed {
                        title: None,
                        reason: "新的插件面板请求替换了尚未打开的请求".to_owned(),
                    });
                }
                if self.driver.window().is_none() {
                    self.show_launcher();
                }
                self.try_open_pending_panel(cx);
            }
        }
    }

    /// 请求打开插件中心：已有窗口则聚焦/转发查询与导入，否则在共享阻塞池准备初始数据。
    fn request_plugin_center(
        &mut self,
        cx: &mut AsyncApp,
        query: Option<String>,
        import: Option<std::path::PathBuf>,
    ) {
        if let Some(state) = &self.center_window {
            let view = state.view.clone();
            let window = state.window;
            cx.update(|app| {
                let _ = window.update(app, |_root, window, _cx| {
                    window.activate_window();
                });
                view.update(app, |view, cx| {
                    if let Some(path) = import {
                        view.import_local_path(path, cx);
                    }
                    if let Some(query) = query {
                        view.set_query_text(&query, cx);
                    }
                });
            });
            return;
        }
        if self.pending_center {
            return;
        }
        let backend = self
            .integration
            .as_live_plugins()
            .and_then(|live| live.center_backend());
        let Some(backend) = backend else {
            self.backend.report_host_error(
                "host:plugin-center",
                "插件中心",
                "插件中心后台尚未就绪，请稍后重试或重新启动",
            );
            return;
        };
        let Some(handle) = self.host.runtime_handle() else {
            return;
        };
        self.pending_center = true;
        let _ = self.platform.as_shell().hide();
        let host_events = Arc::clone(&self.host_events);
        handle.spawn_blocking(move || {
            let initial = backend.initial_data();
            host_events
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .push_back(HostEvent::CenterReady {
                    initial: Box::new(initial),
                    query,
                    import,
                });
        });
    }

    /// 请求打开设置窗口：首次在共享阻塞池读取 SQLite/P11 初始快照，再开独立窗口。
    fn request_settings_window(&mut self) {
        if self.settings_window.is_some() || self.pending_settings {
            return;
        }
        let service = self
            .integration
            .as_live_plugins()
            .and_then(|live| live.settings_service());
        let Some(service) = service else {
            self.backend.report_host_error(
                "host:settings",
                "设置",
                "设置服务尚未就绪，请稍后重试或重新启动",
            );
            return;
        };
        let Some(handle) = self.host.runtime_handle() else {
            return;
        };
        self.pending_settings = true;
        let _ = self.platform.as_shell().hide();
        let host_events = Arc::clone(&self.host_events);
        handle.spawn_blocking(move || {
            let initial = service.initial_snapshot();
            host_events
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .push_back(HostEvent::SettingsReady {
                    initial: Box::new(initial),
                });
        });
    }

    /// 插件中心“立即使用”：优先在启动器窗口打开插件面板，否则触发可用命令或预填查询。
    fn use_plugin(&mut self, cx: &mut AsyncApp, plugin_id: &str, version: &str) {
        let _ = version;
        let (view_command, first_command) = {
            let Some(live) = self.integration.as_live_plugins() else {
                return;
            };
            (
                live.view_command_for_plugin(plugin_id),
                live.first_command_for_plugin(plugin_id),
            )
        };
        self.close_center_window(cx);
        if let Some(command) = view_command {
            self.show_launcher();
            self.backend.start_plugin_execute(&command.item, None, "");
            return;
        }
        if let Some(command) = first_command {
            if command.accepts.iter().any(|accept| accept == "empty") {
                self.backend.start_plugin_execute(&command.item, None, "");
            } else {
                self.show_launcher();
                let query = command
                    .search
                    .keywords
                    .first()
                    .cloned()
                    .unwrap_or_else(|| command.item.title.clone());
                let view = self.driver.view().clone();
                cx.update(|app| {
                    view.update(app, |view, cx| {
                        view.set_query_text(&query, cx);
                    });
                });
            }
            return;
        }
        self.show_launcher();
    }

    /// 关闭插件中心窗口（只移除该窗口，不退出应用）。
    fn close_center_window(&mut self, cx: &mut AsyncApp) {
        if let Some(state) = self.center_window.take() {
            cx.update(|app| {
                let _ = state.window.update(app, |_root, window, _cx| {
                    window.remove_window();
                });
            });
        }
    }

    /// 关闭设置窗口（只移除该窗口）。
    fn close_settings_window(&mut self, cx: &mut AsyncApp) {
        if let Some(state) = self.settings_window.take() {
            cx.update(|app| {
                let _ = state.window.update(app, |_root, window, _cx| {
                    window.remove_window();
                });
            });
        }
    }

    /// 检测独立窗口被系统关闭按钮直接移除的状态，释放句柄并恢复启动器。
    fn prune_closed_windows(&mut self, cx: &mut AsyncApp) {
        let center_alive = self
            .center_window
            .as_ref()
            .map(|state| cx.update(|app| state.window.update(app, |_, _, _| ()).is_ok()))
            .unwrap_or(true);
        if !center_alive {
            self.center_window = None;
            self.show_launcher();
        }
        let settings_alive = self
            .settings_window
            .as_ref()
            .map(|state| cx.update(|app| state.window.update(app, |_, _, _| ()).is_ok()))
            .unwrap_or(true);
        if !settings_alive {
            self.settings_window = None;
            self.show_launcher();
        }
    }

    /// 请求平台显示启动器窗口并恢复焦点；返回路径复用同一视图状态。
    fn show_launcher(&mut self) {
        if let Err(error) = self.platform.as_shell().show() {
            self.backend.report_host_error(
                "host:window",
                "启动器窗口",
                format!("重新显示启动器失败：{error}"),
            );
        }
    }

    /// 在真实启动器窗口内创建并嵌入 NSH 面板；成功返回实体，失败保留错误文本。
    fn open_panel_now(
        &mut self,
        cx: &mut AsyncApp,
        request: &PendingPanelRequest,
    ) -> Result<Entity<PanelHost>, String> {
        let engine = self
            .integration
            .as_live_plugins()
            .and_then(|live| live.engine())
            .ok_or_else(|| "插件宿主引擎尚未就绪".to_owned())?;
        let descriptor = engine
            .resolve_descriptor(&request.plugin_id)
            .map_err(|error| format!("{}（{}）", error.message(), error.code()))?;
        let command_title = descriptor
            .manifest
            .commands
            .iter()
            .find(|command| command.id.as_str() == request.command_id)
            .map(|command| command.title.clone())
            .unwrap_or_else(|| request.command_id.clone());
        let title = descriptor.plugin_name.clone();
        let launch = NshLaunch {
            command_id: request.command_id.clone(),
            context: request.context.clone(),
            locale: None,
            timeout_ms: None,
        };
        let options = PanelOpenOptions {
            appearance: if self.theme == ThemeKind::Dark {
                Appearance::Dark
            } else {
                Appearance::Light
            },
        };
        let window_handle = self
            .driver
            .window()
            .ok_or_else(|| "启动器窗口尚未显示".to_owned())?;
        let runtime = engine.nsh_runtime().clone();
        let result = cx.update(|app| {
            window_handle.update(
                app,
                |view, window, cx| -> Result<Entity<PanelHost>, String> {
                    let host = cx.new(PanelHost::new);
                    host.update(cx, |host, cx| {
                        host.open(
                            runtime.clone(),
                            descriptor.clone(),
                            launch.clone(),
                            options.clone(),
                            window,
                            cx,
                        )
                    })?;
                    view.show_panel(
                        title.clone(),
                        Some(command_title.clone()),
                        host.clone().into(),
                        cx,
                    );
                    host.update(cx, |host, cx| host.focus(window, cx));
                    Ok(host)
                },
            )
        });
        match result {
            Ok(Ok(host)) => Ok(host),
            Ok(Err(reason)) => Err(reason),
            Err(error) => Err(format!("启动器窗口更新失败：{error}")),
        }
    }

    /// 窗口可用时把待处理面板动作落到真实窗口，并把成功/失败回写启动器历史与错误卡。
    fn try_open_pending_panel(&mut self, cx: &mut AsyncApp) {
        if self.driver.window().is_none() {
            return;
        }
        let Some(request) = self.pending_panel.take() else {
            return;
        };
        let open_result = self.open_panel_now(cx, &request);
        let PendingPanelRequest {
            plugin_id,
            command_id: _,
            context: _,
            done,
        } = request;
        match open_result {
            Ok(entity) => {
                self.active_panel = Some(ActivePanel { entity, plugin_id });
                done(PluginCallResult::Completed {
                    hide_for_launch: false,
                });
            }
            Err(reason) => {
                done(PluginCallResult::Failed {
                    title: Some(plugin_id),
                    reason: format!("打开插件面板失败：{reason}"),
                });
            }
        }
    }

    /// 关闭嵌入式面板，停止实例并恢复启动器输入焦点与原查询/选中/滚动状态。
    fn close_panel(&mut self, cx: &mut AsyncApp) {
        let Some(panel) = self.active_panel.take() else {
            return;
        };
        let entity = panel.entity.clone();
        cx.update(|app| {
            entity.update(app, |host, cx| host.stop(cx));
        });
        let view = self.driver.view().clone();
        if let Some(handle) = self.driver.window() {
            cx.update(|app| {
                let _ = handle.update(app, |view, window, cx| {
                    view.hide_panel(cx);
                    window.focus(view.focus_handle(), cx);
                });
            });
        } else {
            cx.update(|app| {
                view.update(app, |view, cx| view.hide_panel(cx));
            });
        }
    }

    /// 幂等退出：取消查询/刷新/插件任务、flush 持久化、清理窗口与平台资源、关闭共享宿主。
    ///
    /// 插件引擎停止与设置宿主通道关闭在共享运行时仍存活时完成；退出前关闭独立
    /// 窗口并停止内嵌面板，确保 NSH 实例、脚本工作进程和数据库最后一次写入都被回收。
    pub async fn shutdown(&mut self, cx: &mut AsyncApp) -> LauncherShutdown {
        if let Some(last) = &self.last_shutdown {
            return last.clone();
        }
        let status = self.platform.status();
        self.backend.cancel_work();
        self.backend.flush_persistence();
        self.integration.cancel_instant();
        self.close_panel(cx);
        self.close_center_window(cx);
        self.close_settings_window(cx);
        if let Some(host) = self.settings_host.clone() {
            host.close();
        }
        let integration = Arc::clone(&self.integration);
        if let Some(handle) = self.host.runtime_handle() {
            let _ = handle.spawn_blocking(move || integration.shutdown()).await;
        } else {
            integration.shutdown();
        }
        let (cleanup, platform_error) = self.platform.shutdown_platform();
        let host_error = self
            .host
            .shutdown_async()
            .await
            .err()
            .map(|e| e.to_string());
        let host_error = match (platform_error, host_error) {
            (Some(platform), Some(host)) => Some(format!("{platform}；{host}")),
            (Some(platform), None) => Some(platform),
            (None, host) => host,
        };
        self.driver.shutdown_window(cx).await;
        let outcome = LauncherShutdown {
            status,
            cleanup,
            host_error,
        };
        self.last_shutdown = Some(outcome.clone());
        outcome
    }
}

/// 排空线程安全事件队列；锁中毒时仍取出已有事件避免窗口卡死。
fn drain_queue<T>(queue: &Arc<Mutex<VecDeque<T>>>) -> Vec<T> {
    queue
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .drain(..)
        .collect()
}

/// 从当前实际生效设置快照构造 P21 端口回读值；快捷键回读默认无冲突。
fn readback_for(section: SettingsSection, state: &SettingsState) -> HostReadback {
    match section {
        SettingsSection::General => HostReadback::General(state.general.clone()),
        SettingsSection::Appearance => HostReadback::Appearance(state.appearance.clone()),
        SettingsSection::Shortcut => HostReadback::Shortcut(ShortcutReadback {
            global: state.shortcut.global.clone(),
            item_shortcuts: state.shortcut.item_shortcuts.clone(),
            conflict: None,
        }),
        SettingsSection::Search => HostReadback::Search(state.search.clone()),
        SettingsSection::Custom => HostReadback::Custom(state.custom.clone()),
        SettingsSection::Privacy => HostReadback::Privacy(state.privacy.clone()),
        SettingsSection::Plugins => HostReadback::Plugins(state.plugins.clone()),
    }
}

/// 在 GPUI 主线程启动 Windows 平台会话；平台初始化仍保持 P05 单实例/托盘/热键语义。
#[cfg(windows)]
fn start_platform(
    bridge: LauncherUiBridge,
    options: &LauncherStartOptions,
) -> Result<Box<dyn RuntimeHost>, String> {
    let mut platform_config = options.session.clone();
    platform_config.show_on_start = false;
    let runtime = PlatformRuntime::start(platform_config, Box::new(bridge))?;
    Ok(Box::new(runtime))
}

/// 在 GPUI 主线程启动 Unix 平台会话；创建与轮询都留在主线程以满足 macOS 约束。
#[cfg(unix)]
fn start_platform(
    bridge: LauncherUiBridge,
    options: &LauncherStartOptions,
) -> Result<Box<dyn RuntimeHost>, String> {
    super::unix_platform::start_platform(bridge, &options.session)
}

/// 其他未实现平台明确报告不支持，不创建半启动会话。
#[cfg(not(any(windows, unix)))]
fn start_platform(
    _bridge: LauncherUiBridge,
    _options: &LauncherStartOptions,
) -> Result<Box<dyn RuntimeHost>, String> {
    Err("当前目标平台尚未实现真实桌面启动器会话".to_owned())
}

/// 运行真实 GPUI 会话直到平台/菜单请求退出，返回清理摘要。
///
/// 退出后由 CLI 打印与 P05 一致的会话摘要；初始化/平台启动失败在进入循环前
/// 就会返回错误并关闭已创建资源，不会留下后台 GPUI 事件循环。
pub fn run_gui_session(options: LauncherStartOptions) -> Result<LauncherRunOutcome, String> {
    let outcome: Arc<Mutex<Option<Result<LauncherRunOutcome, String>>>> =
        Arc::new(Mutex::new(None));
    let outcome_for_run = Arc::clone(&outcome);
    // 隐藏启动器时会移除最后一个窗口；必须使用显式退出，否则 GPUI 默认的
    // LastWindowClosed 会把“隐藏”误当成应用退出，导致托盘/热键/IPC 一起消失。
    gpui_kit::application()
        .with_quit_mode(gpui_kit::QuitMode::Explicit)
        .run(move |cx: &mut App| {
            let outcome = Arc::clone(&outcome_for_run);
            cx.spawn(async move |cx: &mut AsyncApp| {
                let result = run_session_foreground(cx, options).await;
                *outcome
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(result);
                cx.update(|app| app.quit());
            })
            .detach();
        });
    let result = outcome
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .take();
    result.unwrap_or_else(|| Err("GPUI 会话未产生退出结果".to_owned()))
}

/// 在 GPUI 前台任务里创建会话并驱动 tick 循环；退出时统一走 `shutdown`。
async fn run_session_foreground(
    cx: &mut AsyncApp,
    options: LauncherStartOptions,
) -> Result<LauncherRunOutcome, String> {
    let mut session = cx.update(|app| LauncherRuntime::start(app, options))?;
    let mut fatal_error = None;
    loop {
        match session.tick(cx).await {
            Ok(tick) => {
                if tick.quit_requested {
                    break;
                }
            }
            Err(error) => {
                fatal_error = Some(error);
                break;
            }
        }
        cx.background_executor()
            .timer(Duration::from_millis(16))
            .await;
    }
    let shutdown = session.shutdown(cx).await;
    if let Some(error) = fatal_error {
        return Err(error);
    }
    Ok(LauncherRunOutcome {
        status: shutdown.status,
        cleanup: shutdown.cleanup,
        host_error: shutdown.host_error,
    })
}
