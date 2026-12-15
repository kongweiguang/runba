// @author kongweiguang

//! GPUI 主线程会话：把 P05 平台运行时、P09 窗口驱动与真实启动器后端接到同一
//! 事件循环。所有 UI 操作只在 GPUI 主线程执行；后台任务使用 `DesktopHost` 的
//! 共享 Tokio 运行时，通过后端消息队列回到主线程，避免跨线程触碰窗口/实体。

use std::collections::{HashMap, VecDeque};
use std::path::{Path, PathBuf};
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
use runba_platform::windows::{PlatformRuntime, TimerResolutionGuard};
use runba_platform::{CleanupReport, SessionConfig, SessionStatus, Shortcut};
use runba_plugin_center::{
    CenterTheme, InitialData, PluginCenterEvent, PluginCenterView, PluginCenterViewOptions,
    open_plugin_center_window,
};
use runba_settings_view::{
    HostReadback, PluginPermissionOutcome, PortError, SettingsHostEffect, SettingsInitial,
    SettingsSection, SettingsState, SettingsView, SettingsViewEvent, SettingsViewOptions,
    ShortcutReadback, open_settings_window,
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

    /// 安装平台事件唤醒回调；Windows/Unix 已分别接入热键、IPC 与托盘事件，
    /// 未覆盖的平台实现保持空操作，主循环仍保留兜底超时推进定时工作。
    fn set_wake_notifier(&mut self, _wake: Arc<dyn Fn() + Send + Sync>) {}

    /// 平台隐藏宿主窗口原始句柄；Windows 集成验收可向它投递 WM_HOTKEY/WM_COMMAND。
    fn host_window_raw(&self) -> Option<isize> {
        None
    }

    /// 取走平台 IPC/文件关联转交的本地 `.runba` 路径，由主线程送入预检确认。
    fn take_open_files(&mut self) -> Vec<PathBuf> {
        Vec::new()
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

    /// 把平台热键/IPC/托盘事件接到桌面主循环的唤醒通道。
    fn set_wake_notifier(&mut self, wake: Arc<dyn Fn() + Send + Sync>) {
        PlatformRuntime::set_wake_notifier(self, wake);
    }

    /// 暴露真实隐藏宿主窗口句柄供私有桌面验收投递 WM_HOTKEY，验证独立快捷键链路。
    fn host_window_raw(&self) -> Option<isize> {
        Some(PlatformRuntime::host_window_raw(self))
    }

    /// 取走 Windows IPC 队列中已校验的本地插件包路径。
    fn take_open_files(&mut self) -> Vec<PathBuf> {
        PlatformRuntime::take_open_files(self)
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
    /// 平台事件或冷启动 argv 转交的插件包路径；等待后端/插件中心就绪后消费。
    pending_open_files: VecDeque<PathBuf>,
    applied_settings: SettingsState,
    startup_settings_applied: bool,
    initial_shortcut: String,
    initial_shortcut_explicit: bool,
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
    wake: Arc<tokio::sync::Notify>,
    wake_hook: Arc<dyn Fn() + Send + Sync>,
    #[cfg(windows)]
    timer_resolution: Option<TimerResolutionGuard>,
    _subscription: Subscription,
    _window_closed_subscription: Subscription,
    quit_requested: bool,
    last_shutdown: Option<LauncherShutdown>,
}

impl LauncherRuntime {
    /// 以全局会话入口启动并携带首个 `.runba` 路径；复用 `LauncherRuntime` 已导出接口。
    pub fn run_gui_session_with_open_file(
        options: LauncherStartOptions,
        shortcut_explicit: bool,
        initial_open_file: Option<PathBuf>,
    ) -> Result<LauncherRunOutcome, String> {
        run_gui_session_with_open_file(options, shortcut_explicit, initial_open_file)
    }

    /// 主循环无外部事件时的兜底等待超时。
    ///
    /// 热键、IPC、托盘、视图、后台搜索/索引/插件与设置端口都已通过 Notify 唤醒，
    /// 隐藏空闲不需要空转；5 分钟仅作为漏唤醒保险，避免 30 秒级兜底 tick 被
    /// Windows 15.6ms CPU 计时量化放大为可观的常驻占用，同时保留漏事件自愈能力。
    pub const ACTIVITY_FALLBACK_TIMEOUT: Duration = Duration::from_secs(300);

    /// 在 GPUI 主线程启动真实会话：先建视图/桥接，再接平台会话与异步初始化。
    ///
    /// 平台窗口与非隐藏启动在 `show_when_ready` / `--hidden` 对应的时机显示；
    /// 初始化失败会显示可重试错误卡，不会静默把空窗口当成功。任何平台启动失败
    /// 都会同步关闭已创建的共享宿主，避免留下运行时与线程。
    pub fn start(app: &mut App, options: LauncherStartOptions) -> Result<Self, String> {
        Self::start_with_shortcut_priority(app, options, false)
    }

    /// 按命令行显式快捷键策略启动会话；`--shortcut` 显式配置优先于持久化/默认设置，
    /// 避免启动设置阶段把用户明确传入的快捷键覆盖回 `Alt+Space`。
    pub fn start_with_shortcut_priority(
        app: &mut App,
        options: LauncherStartOptions,
        initial_shortcut_explicit: bool,
    ) -> Result<Self, String> {
        Self::start_with_shortcut_priority_and_open_file(
            app,
            options,
            initial_shortcut_explicit,
            None,
        )
    }

    /// 启动会话并可选携带首个本地 `.runba` 路径；路径在创建宿主前复核，失效即失败。
    pub fn start_with_shortcut_priority_and_open_file(
        app: &mut App,
        options: LauncherStartOptions,
        initial_shortcut_explicit: bool,
        initial_open_file: Option<PathBuf>,
    ) -> Result<Self, String> {
        let initial_open_file = initial_open_file
            .map(|path| runba_platform::validate_open_file_path(&path))
            .transpose()
            .map_err(|error| format!("无法打开插件包：{error}"))?;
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
        let wake = Arc::new(tokio::sync::Notify::new());
        let wake_hook: Arc<dyn Fn() + Send + Sync> = {
            let wake = Arc::clone(&wake);
            Arc::new(move || wake.notify_one())
        };
        let view = driver.view().clone();
        let events: Arc<Mutex<VecDeque<LauncherEvent>>> = Arc::new(Mutex::new(VecDeque::new()));
        let subscription_events = Arc::clone(&events);
        let subscription_wake = Arc::clone(&wake_hook);
        let subscription = app.subscribe(&view, move |_view, event: &LauncherEvent, _cx| {
            subscription_events
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .push_back(event.clone());
            subscription_wake();
        });
        // 任何 GPUI 窗口被系统关闭按钮或外部动作移除时立即唤醒主循环，
        // 让 prune_closed_windows 在下一 tick 清理句柄并恢复启动器，不能等 300 秒兜底。
        let window_closed_wake = Arc::clone(&wake_hook);
        let window_closed_subscription = app.on_window_closed(move |_app, _window_id| {
            window_closed_wake();
        });
        let mut platform = match start_platform(bridge, &options, initial_open_file.as_deref()) {
            Ok(platform) => platform,
            Err(error) => {
                let _ = host.shutdown();
                return Err(error);
            }
        };
        platform.set_wake_notifier(Arc::clone(&wake_hook));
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
        if let Some(live) = integration.as_live_plugins() {
            live.set_wake_notifier(Arc::clone(&wake_hook));
        }
        let settings_host = integration
            .as_live_plugins()
            .map(|live| live.settings_host());
        if let Some(host) = &settings_host {
            host.set_wake_notifier(Arc::clone(&wake_hook));
        }
        let mut backend = LauncherBackend::new(
            handle,
            options.storage_paths,
            options.index_config,
            refresh_interval,
            options.show_when_ready,
            Arc::clone(&integration),
        );
        backend.set_wake_notifier(Arc::clone(&wake_hook));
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
            pending_open_files: initial_open_file.into_iter().collect(),
            applied_settings: SettingsState::default(),
            startup_settings_applied: false,
            initial_shortcut: options.session.shortcut.clone(),
            initial_shortcut_explicit,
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
            wake,
            wake_hook,
            #[cfg(windows)]
            timer_resolution: None,
            _subscription: subscription,
            _window_closed_subscription: window_closed_subscription,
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

    /// 插件管理入口已改动活动状态后，立即刷新命令目录与搜索索引。
    ///
    /// 插件中心窗口经事件自动触发同一路径；P22 压力基准与其他无窗口管理入口
    /// 需要显式通知时复用本方法，避免另造一套命令缓存或搜索更新逻辑。
    pub fn refresh_plugin_commands(&mut self) {
        self.backend.reload_plugin_commands();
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

    /// 返回主循环下一次应当醒来的最大等待时间。
    ///
    /// 热键、IPC、托盘、视图事件、窗口关闭、后台刷新/搜索/图标完成、设置宿主请求
    /// 与插件任务都已接入 Notify；这里仅返回 300 秒漏唤醒兜底，不再因隐藏拆除
    /// 图形会话而插入短延迟唤醒。
    pub fn next_wait_timeout(&self) -> Duration {
        Self::ACTIVITY_FALLBACK_TIMEOUT
    }

    /// 等待下一次外部事件或兜底超时，返回 `true` 表示收到 Notify、`false` 表示超时。
    ///
    /// Windows/Unix 热键、IPC、托盘/Portal、视图事件、设置宿主请求与后台搜索/图标
    /// 消息都通过 Notify 立即唤醒主循环；调用方使用
    /// `ACTIVITY_FALLBACK_TIMEOUT`（5 分钟）作为没有外部事件时的保险超时，隐藏空闲
    /// 不再周期性空转。返回值供空闲采样区分真实事件与测量截止定时器，避免后者
    /// 额外触发一次主线程 tick 污染 CPU 统计。
    pub async fn wait_for_activity(&self, cx: &AsyncApp, timeout: Duration) -> bool {
        let notified = self.wake.notified();
        let timer = cx.background_executor().timer(timeout);
        futures::pin_mut!(notified, timer);
        match futures::future::select(notified, timer).await {
            futures::future::Either::Left(_) => true,
            futures::future::Either::Right(_) => false,
        }
    }

    /// 主循环单次 tick：平台泵 → 视图事件 → 后台消息 → 设置端口 → 宿主窗口/面板动作 → 窗口驱动。
    ///
    /// 所有磁盘/网络/插件执行都在共享执行器或独立窗口工作线程中完成；主线程只处理
    /// GPUI 状态、平台外壳与设置端口应答，确保回调顺序与焦点/窗口状态一致。
    pub async fn tick(&mut self, cx: &mut AsyncApp) -> Result<LauncherTick, String> {
        if self.platform.poll_events()? {
            self.quit_requested = true;
        }
        let incoming_open_files = self.platform.take_open_files();
        for path in incoming_open_files {
            self.enqueue_open_file(path);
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
                generation,
                expects_reply,
            } = message
            {
                self.finish_index_reload(&search, result, generation, expects_reply);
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
        #[cfg(windows)]
        self.prepare_gpu_for_windows(cx);
        self.handle_host_events(cx).await;
        self.handle_center_events(cx);
        self.handle_settings_events(cx);
        // 先取走服务层成功副作用再处理恢复：旧窗口关闭后的历史清除/权限撤销靠这里落地，
        // 且恢复前已取走的旧状态副作用会在随后 release/reset 中失效。
        self.handle_settings_service_effects(cx);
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
        self.try_process_pending_open_files(cx);
        let updates = self.backend.take_view_updates();
        self.apply_view_updates(cx, updates);
        self.sync_settings_targets(cx);
        #[cfg(windows)]
        self.prepare_gpu_for_windows(cx);
        self.sync_timer_resolution();
        self.driver.tick(cx).await;
        self.try_open_pending_panel(cx);
        self.prune_closed_windows(cx);
        self.sync_refresh_visibility();
        self.sync_timer_resolution();
        if self.backend.quit_requested() {
            self.quit_requested = true;
        }
        Ok(LauncherTick {
            quit_requested: self.quit_requested,
        })
    }

    /// 判断当前是否仍有需要 GPUI 图形会话的窗口或待打开窗口。
    ///
    /// 隐藏态必须等窗口驱动处理完隐藏命令后再释放 GPU，而插件中心/设置窗口和
    /// 待打开标记也属于可见窗口需求，避免在它们创建间隙误切换到 Headless。
    #[cfg(windows)]
    fn gpu_window_required(&self) -> bool {
        self.platform.status().visible
            || self.driver.window().is_some()
            || self.center_window.is_some()
            || self.settings_window.is_some()
            || self.pending_center
            || self.pending_settings
            || self.active_panel.is_some()
            || self.pending_panel.is_some()
    }

    /// 在打开窗口前按需连接 GPUI Windows 图形会话。
    ///
    /// Windows 上 GPUI 应用启动时保持 Headless，不创建 D3D11 设备与 VSync 线程；
    /// 首次需要真实窗口前才连接 GPU（懒加载），未创建过窗口的 `--hidden` 实例
    /// 因此保持低内存。首次连接后默认常驻期间保持图形会话，不在隐藏 1.5 秒后
    /// 拆除重建，保证真实间隔隐藏后的热键唤起仍为首帧目标内的热路径；只有显式
    /// 内存压力等确有需要的策略才允许通过 `request_windowing(Headless)` 回收。
    #[cfg(windows)]
    fn prepare_gpu_for_windows(&mut self, cx: &mut AsyncApp) {
        if !self.gpu_window_required() {
            return;
        }
        let windowed = cx.update(|app| app.graphical_environment().is_some());
        if windowed {
            return;
        }
        let request = cx.update(|app| {
            app.request_windowing(gpui_kit::WindowingRequest::Windowed(
                gpui_kit::GraphicalEnvironment::detect(),
            ))
        });
        if let Some(Err(error)) = futures::FutureExt::now_or_never(request) {
            self.backend.report_host_error(
                "host:window",
                "启动器窗口",
                format!("初始化图形会话失败：{error}"),
            );
        }
    }

    /// 按当前真实存在的启动器 GPUI 窗口同步索引周期刷新开关。
    ///
    /// 后端测试外壳可通过逻辑可见性驱动刷新；真实桌面会话必须在 driver.tick
    /// 处理完显示/隐藏/窗口创建后，以实际启动器窗口是否存在为准：可见时允许
    /// 周期刷新并在重新显示时立即补刷新，隐藏时暂停，避免隐藏空闲扫描。
    fn sync_refresh_visibility(&mut self) {
        self.backend
            .set_refresh_visible(self.driver.window().is_some());
    }

    /// 窗口可见时提升计时器精度、隐藏后立即恢复，避免常驻影响系统且保证首帧调度精确。
    ///
    /// 必须在窗口驱动之后再次调用：隐藏命令在同一 tick 内移除窗口，若只在驱动前
    /// 检查，1ms 计时器精度会残留到下一个无关事件才释放。
    #[cfg(windows)]
    fn sync_timer_resolution(&mut self) {
        let visible = self.gpu_window_required();
        if visible && self.timer_resolution.is_none() {
            self.timer_resolution = Some(TimerResolutionGuard::acquire());
        } else if !visible && self.timer_resolution.is_some() {
            self.timer_resolution = None;
        }
    }

    /// 非 Windows 平台不调用 Win32 计时器 API，保持主循环行为不变。
    #[cfg(not(windows))]
    fn sync_timer_resolution(&mut self) {}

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
                            // 启动/恢复的自定义目录重载仍在进行时，同目录过滤保存只能
                            // 更新其候选过滤规则，不能取消目录加载导致自定义目录丢失。
                            let _ = self
                                .backend
                                .apply_search_filters_keeping_matching_reload(&candidate.search);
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
                let _ = self
                    .backend
                    .apply_search_filters_keeping_matching_reload(&state.search);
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

    /// 判断启动时是否允许用持久化快捷键覆盖当前平台请求键。
    ///
    /// 显式 CLI `--shortcut` 必须绝对优先；未显式指定时仅在平台请求键与启动选项
    /// 一致且持久化设置键不同才事务改绑，避免把用户明确指定的冲突键改写成默认键。
    fn should_apply_persisted_shortcut(
        initial_shortcut_explicit: bool,
        persisted_global: &str,
        platform_active: &str,
        platform_requested: &str,
        normalized_initial: &str,
    ) -> bool {
        !initial_shortcut_explicit
            && persisted_global != platform_active
            && platform_requested == normalized_initial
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
        let normalized_initial = Shortcut::parse(&self.initial_shortcut)
            .map(|shortcut| shortcut.normalized())
            .unwrap_or_else(|_| self.initial_shortcut.clone());
        let should_rebind = Self::should_apply_persisted_shortcut(
            self.initial_shortcut_explicit,
            &initial.shortcut.global,
            &active,
            &status.shortcut.requested,
            &normalized_initial,
        );
        if should_rebind {
            if let Ok(new_status) = self.platform.as_shell().rebind(&initial.shortcut.global) {
                let label = new_status
                    .shortcut
                    .active
                    .unwrap_or_else(|| initial.shortcut.global.clone());
                self.update_hide_shortcut_view(cx, &label);
            } else {
                let latest = self.platform.status();
                let label = latest
                    .shortcut
                    .active
                    .unwrap_or_else(|| latest.shortcut.requested.clone());
                self.applied_settings.shortcut.global = label.clone();
                self.update_hide_shortcut_view(cx, &label);
            }
        } else {
            let label = self
                .platform
                .status()
                .shortcut
                .active
                .unwrap_or_else(|| active.clone());
            if self.initial_shortcut_explicit {
                // 显式 CLI 快捷键优先：回读与品牌菜单均以平台当前实际请求/生效值为准。
                self.applied_settings.shortcut.global = label.clone();
            }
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
            self.request_settings_window(cx);
        }
    }

    /// 异步索引重载完成：仅在代号仍当前且设置等待方仍存活时原子替换索引并回读。
    ///
    /// 超时回滚/等待方已关闭时 reply.send 返回错误，必须保留旧索引且不修改
    /// applied_settings；退出、恢复或新重载已递增代号时直接丢弃旧消息。
    fn finish_index_reload(
        &mut self,
        search: &runba_settings_view::SearchSettings,
        result: Result<AppIndex, IndexError>,
        generation: u64,
        expects_reply: bool,
    ) {
        if !self.backend.index_reload_is_current(generation) {
            return;
        }
        // 设置请求必须取回当前代次的回复发送端后才允许应用；超时或会话关闭后
        // 槽位已被取消/替换，这里不会再改动宿主索引与 applied_settings。
        let reply = if expects_reply {
            match self.backend.take_index_reply(generation) {
                Some(reply) => Some(reply),
                None => return,
            }
        } else {
            None
        };
        let from_settings = expects_reply;
        // 同目录过滤保存可能已更新在途重载候选规则；完成时应用最新快照并清掉登记。
        let effective_search = self
            .backend
            .take_pending_index_reload(generation)
            .unwrap_or_else(|| search.clone());
        match result {
            Ok(index) => {
                let readback = HostReadback::Search(effective_search.clone());
                let should_apply = match reply {
                    Some(reply) => reply.send(Ok(readback)).is_ok(),
                    None => true,
                };
                if should_apply {
                    self.backend.apply_reloaded_index(index, &effective_search);
                    if from_settings {
                        self.applied_settings.search = effective_search;
                    }
                }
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
                if let Some(reply) = reply {
                    let _ = reply.send(Err(PortError::new("index-reload", message)));
                }
            }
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
        let wake = Arc::clone(&self.wake_hook);
        let subscription = cx.update(|app| {
            app.subscribe(&view, move |_view, event: &PluginCenterEvent, _cx| {
                events
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner())
                    .push_back(event.clone());
                wake();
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
        let wake = Arc::clone(&self.wake_hook);
        let subscription = cx.update(|app| {
            app.subscribe(&view, move |_view, event: &SettingsViewEvent, _cx| {
                events
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner())
                    .push_back(event.clone());
                wake();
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
                // 历史清除与权限变化由共享设置服务的副作用队列统一落地，窗口提前关闭
                // 导致的视图事件缺失不会丢掉已提交事务的后续处理；此处忽略重复事件。
                SettingsViewEvent::HistoryCleared(_)
                | SettingsViewEvent::PluginPermissionsChanged(_) => {}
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

    /// 应用设置服务成功事务留下的宿主后续动作。
    ///
    /// 视图在会话关闭后会丢弃 worker 晚到消息且不再发射事件，因此历史清除、插件权限
    /// 变化必须由共享服务队列驱动；每帧在主线程幂等消费，不依赖设置窗口仍存在。
    fn handle_settings_service_effects(&mut self, cx: &mut AsyncApp) {
        let effects = self
            .integration
            .as_live_plugins()
            .and_then(|live| live.settings_service())
            .map(|service| service.take_host_effects())
            .unwrap_or_default();
        for effect in effects {
            match effect {
                SettingsHostEffect::HistoryCleared { generation, .. } => {
                    self.backend.clear_history_in_memory(generation);
                }
                SettingsHostEffect::PluginPermissionsChanged(outcome) => {
                    self.apply_plugin_permissions_changed(cx, &outcome);
                }
            }
        }
    }

    /// 权限授权/撤销成功后同步主窗口：释放被撤销权限的显式资源并刷新插件命令与面板。
    fn apply_plugin_permissions_changed(
        &mut self,
        cx: &mut AsyncApp,
        outcome: &PluginPermissionOutcome,
    ) {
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

    /// 执行插件接线排队的宿主动作。
    fn handle_host_action(&mut self, cx: &mut AsyncApp, action: HostAction) {
        match action {
            HostAction::OpenPluginCenter { query, import } => {
                self.request_plugin_center(cx, query, import);
            }
            HostAction::OpenSettings => {
                self.request_settings_window(cx);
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
        let wake = Arc::clone(&self.wake_hook);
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
            wake();
        });
    }

    /// 请求打开设置窗口：首次在共享阻塞池读取 SQLite/P11 初始快照，再开独立窗口。
    fn request_settings_window(&mut self, cx: &mut AsyncApp) {
        if let Some(state) = self.settings_window.as_ref() {
            let window = state.window;
            // 已有设置窗口时隐藏启动器并激活/聚焦目标设置窗口；快捷键意图由视图立即应用，
            // 避免 runtime 直接返回后用户点击菜单看似无响应。
            let _ = self.platform.as_shell().hide();
            cx.update(|app| {
                let _ = window.update(app, |view, window, cx| {
                    view.activate_from_host(window, cx);
                });
            });
            return;
        }
        if self.pending_settings {
            let _ = self.platform.as_shell().hide();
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
        let wake = Arc::clone(&self.wake_hook);
        handle.spawn_blocking(move || {
            let initial = service.initial_snapshot();
            host_events
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .push_back(HostEvent::SettingsReady {
                    initial: Box::new(initial),
                });
            wake();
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

    /// 把平台/冷启动转交的打开路径加入有界主线程队列，避免异常频率占满内存。
    fn enqueue_open_file(&mut self, path: PathBuf) {
        if self.pending_open_files.len() >= runba_platform::MAX_PENDING_OPEN_FILES {
            self.backend.report_host_error(
                "host:open-file",
                "打开插件包",
                format!(
                    "待处理的插件包过多（上限 {} 个），已忽略新的打开请求",
                    runba_platform::MAX_PENDING_OPEN_FILES
                ),
            );
            return;
        }
        if !self.pending_open_files.contains(&path) {
            self.pending_open_files.push_back(path);
        }
    }

    /// 在初始化完成且插件中心可用后消费一个打开路径并进入现有预检/确认弹层。
    ///
    /// 确认弹层由插件中心状态机保护：已有确认时再次调用导入会被拒绝而不覆盖当前
    /// 待确认包，用户取消后可重新打开同一路径；这里不直接调用任何安装方法。
    fn try_process_pending_open_files(&mut self, cx: &mut AsyncApp) {
        if self.pending_open_files.is_empty() || !self.backend.ready() || self.pending_center {
            return;
        }
        let Some(live) = self.integration.as_live_plugins() else {
            return;
        };
        if live.center_backend().is_none() {
            return;
        }
        let Some(path) = self.pending_open_files.pop_front() else {
            return;
        };
        match runba_platform::validate_open_file_path(&path) {
            Ok(path) => self.request_plugin_center(cx, None, Some(path)),
            Err(error) => {
                self.backend.report_host_error(
                    "host:open-file",
                    "打开插件包",
                    format!("无法打开插件包：{error}"),
                );
                self.show_launcher();
            }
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
                    // 面板 Esc 的组合态必须来自真实 AppView；把宿主查询闭包绑定到
                    // 当前面板，隐藏面板时随 PanelState 一起释放，不残留旧实体引用。
                    let host_for_probe = host.clone();
                    view.set_panel_composition_probe(Arc::new(move |window, app| {
                        host_for_probe.update(app, |host, cx| host.has_ime_composition(window, cx))
                    }));
                    // 激活/重显示时由视图把焦点转交当前真实 AppView，而不是写回
                    // 启动器隐藏查询框；该回调随 hide_panel 清除。
                    let host_for_focus = host.clone();
                    view.set_panel_focus_restorer(move |window, app| {
                        host_for_focus.update(app, |host, cx| host.focus_app(window, cx))
                    });
                    let _ = view.focus_active_input(window, cx);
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
                    let _ = view.focus_active_input(window, cx);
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
        self.integration.cancel_instant();
        self.close_panel(cx);
        self.close_center_window(cx);
        self.close_settings_window(cx);
        if let Some(host) = self.settings_host.clone() {
            host.close();
        }
        // 先关闭宿主通道并等待在途设置事务/worker 收尾，确保清除历史等已提交副作用
        // 全部入队；随后在主线程消费副作用再 flush，避免退出写回旧历史覆盖清除结果。
        if let Some(service) = self
            .integration
            .as_live_plugins()
            .and_then(|live| live.settings_service())
        {
            if let Some(handle) = self.host.runtime_handle() {
                let _ = handle
                    .spawn_blocking(move || service.wait_for_workers_idle())
                    .await;
            } else {
                service.wait_for_workers_idle();
            }
        }
        self.handle_settings_service_effects(cx);
        self.backend.flush_persistence();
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
        // 退出只释放可见期计时器精度；默认常驻期间保持图形会话，不在隐藏或
        // 会话收尾时拆除 GPU 设备，避免下一次窗口显示重新承担冷图形初始化。
        #[cfg(windows)]
        {
            self.timer_resolution = None;
        }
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
    initial_open_file: Option<&Path>,
) -> Result<Box<dyn RuntimeHost>, String> {
    let mut platform_config = options.session.clone();
    platform_config.show_on_start = false;
    let runtime = PlatformRuntime::start_with_open_file(
        platform_config,
        Box::new(bridge),
        initial_open_file.map(Path::to_path_buf),
    )?;
    Ok(Box::new(runtime))
}

/// 在 GPUI 主线程启动 Unix 平台会话；创建与轮询都留在主线程以满足 macOS 约束。
#[cfg(unix)]
fn start_platform(
    bridge: LauncherUiBridge,
    options: &LauncherStartOptions,
    initial_open_file: Option<&Path>,
) -> Result<Box<dyn RuntimeHost>, String> {
    super::unix_platform::start_platform(bridge, &options.session, initial_open_file)
}

/// 其他未实现平台明确报告不支持，不创建半启动会话。
#[cfg(not(any(windows, unix)))]
fn start_platform(
    _bridge: LauncherUiBridge,
    _options: &LauncherStartOptions,
    _initial_open_file: Option<&Path>,
) -> Result<Box<dyn RuntimeHost>, String> {
    Err("当前目标平台尚未实现真实桌面启动器会话".to_owned())
}

/// 运行真实 GPUI 会话直到平台/菜单请求退出，返回清理摘要。
///
/// 退出后由 CLI 打印与 P05 一致的会话摘要；初始化/平台启动失败在进入循环前
/// 就会返回错误并关闭已创建资源，不会留下后台 GPUI 事件循环。
pub fn run_gui_session(options: LauncherStartOptions) -> Result<LauncherRunOutcome, String> {
    run_gui_session_with_shortcut_priority(options, false)
}

/// 启动真实 GUI 会话并携带显式命令行快捷键优先级；不改变既有 `run_gui_session` 调用者。
pub fn run_gui_session_with_shortcut_priority(
    options: LauncherStartOptions,
    shortcut_explicit: bool,
) -> Result<LauncherRunOutcome, String> {
    run_gui_session_with_open_file(options, shortcut_explicit, None)
}

/// 启动真实 GUI 会话并可携带首个 `.runba` 路径，供 `runba <路径>` 冷启动使用。
pub fn run_gui_session_with_open_file(
    options: LauncherStartOptions,
    shortcut_explicit: bool,
    initial_open_file: Option<PathBuf>,
) -> Result<LauncherRunOutcome, String> {
    let outcome: Arc<Mutex<Option<Result<LauncherRunOutcome, String>>>> =
        Arc::new(Mutex::new(None));
    let outcome_for_run = Arc::clone(&outcome);
    // 隐藏启动器时会移除最后一个窗口；必须使用显式退出，否则 GPUI 默认的
    // LastWindowClosed 会把“隐藏”误当成应用退出，导致托盘/热键/IPC 一起消失。
    let application = gpui_kit::application().with_quit_mode(gpui_kit::QuitMode::Explicit);
    // Windows 启动时先保持 Headless：未显示窗口的隐藏进程不创建 D3D11 设备与
    // VSync 线程；首次展示或打开设置/插件中心前由 tick 按需连接图形会话。
    #[cfg(windows)]
    let application = application.with_windowing(gpui_kit::WindowingRequest::Headless);
    application.run(move |cx: &mut App| {
        let outcome = Arc::clone(&outcome_for_run);
        cx.spawn(async move |cx: &mut AsyncApp| {
            let result =
                run_session_foreground(cx, options, shortcut_explicit, initial_open_file).await;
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
    shortcut_explicit: bool,
    initial_open_file: Option<PathBuf>,
) -> Result<LauncherRunOutcome, String> {
    let mut session = cx.update(|app| {
        LauncherRuntime::start_with_shortcut_priority_and_open_file(
            app,
            options,
            shortcut_explicit,
            initial_open_file,
        )
    })?;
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
        let timeout = session.next_wait_timeout();
        let _ = session.wait_for_activity(cx, timeout).await;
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

#[cfg(test)]
mod tests {
    use super::LauncherRuntime;

    /// 显式 CLI 快捷键高于持久化/默认设置，即使两者相同或平台处于冲突也不得重绑覆盖。
    #[test]
    fn explicit_cli_shortcut_takes_priority_over_persisted_settings() {
        assert!(!LauncherRuntime::should_apply_persisted_shortcut(
            true,
            "Alt+Space",
            "Ctrl+Alt+Shift+F11",
            "Ctrl+Alt+Shift+F11",
            "Ctrl+Alt+Shift+F11",
        ));
        assert!(!LauncherRuntime::should_apply_persisted_shortcut(
            true,
            "Alt+Space",
            "Alt+Space",
            "Alt+Space",
            "Alt+Space",
        ));
    }

    /// 未显式指定时才应用持久化快捷键；平台请求键已被其他来源改动时不覆盖。
    #[test]
    fn persisted_shortcut_applies_only_for_implicit_matching_startup() {
        assert!(LauncherRuntime::should_apply_persisted_shortcut(
            false,
            "Ctrl+Alt+Shift+F8",
            "Alt+Space",
            "Alt+Space",
            "Alt+Space",
        ));
        assert!(!LauncherRuntime::should_apply_persisted_shortcut(
            false,
            "Ctrl+Alt+Shift+F8",
            "Alt+Space",
            "Ctrl+Alt+Shift+F11",
            "Alt+Space",
        ));
        // 持久化键与当前激活键相同则无需重绑；请求键不等于启动选项时也不抢夺平台状态。
        assert!(!LauncherRuntime::should_apply_persisted_shortcut(
            false,
            "Ctrl+Alt+Shift+F11",
            "Ctrl+Alt+Shift+F11",
            "Ctrl+Alt+Shift+F11",
            "Ctrl+Alt+Shift+F11",
        ));
        assert!(!LauncherRuntime::should_apply_persisted_shortcut(
            false,
            "Alt+Space",
            "Ctrl+Alt+Shift+F11",
            "Ctrl+Alt+Shift+F11",
            "Alt+Space",
        ));
    }
}
