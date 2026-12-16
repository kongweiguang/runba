// @author kongweiguang

//! GPUI 主线程会话：把 P05 平台运行时、P09 窗口驱动与真实启动器后端接到同一
//! 事件循环。所有 UI 操作只在 GPUI 主线程执行；后台任务使用 `DesktopHost` 的
//! 共享 Tokio 运行时，通过后端消息队列回到主线程，避免跨线程触碰窗口/实体。

use std::collections::{HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use gpui_kit::{
    App, AppContext as _, AsyncApp, Bounds, Entity, Keystroke, Modifiers, Subscription,
    WindowHandle, point, px, size,
};
use nsh_platform_gpui::Appearance;
use runba_app_index::{AppIndex, IndexConfig, IndexError, OpenReport};
use runba_infrastructure::{SqliteConfig, StoragePaths};
use runba_launcher_view::adapter::{GpuiLauncherDriver, LauncherUiBridge};
use runba_launcher_view::{
    LanguageKind, LauncherController, LauncherData, LauncherEvent, LauncherItem, LauncherOptions,
    LauncherView, SearchOutcome, ThemeKind,
};
use runba_nsh_runtime::NshLaunch;
#[cfg(windows)]
use runba_platform::windows::{PlatformRuntime, TimerResolutionGuard};
use runba_platform::{CleanupReport, SessionConfig, SessionStatus, Shortcut};
use runba_plugin_center::{
    CenterTheme, InitialData, LocalImportDispatchOutcome, PluginCenterEvent, PluginCenterView,
    PluginCenterViewOptions, open_plugin_center_window,
};
use runba_plugin_manager::PluginState;
use runba_settings_view::{
    HostReadback, PluginPermissionOutcome, PortError, SettingsHostEffect, SettingsInitial,
    SettingsSection, SettingsState, SettingsView, SettingsViewEvent, SettingsViewOptions,
    ShortcutReadback, open_settings_window,
};

use crate::{BootOptions, DesktopHost};

use super::backend::{HostShell, LauncherBackend, UiMessage, ViewUpdate};
use super::integration::{HostAction, PluginCallCallback, PluginCallResult, PluginIntegration};
use super::native_services::history::{PasteHandoffController, PasteHandoffHost};
use super::native_services::{
    AcceptedInteraction, InteractionRequestKind, InteractionSourceBinding,
};
// 仅调试验收字段与钩子使用该守卫类型；Release 不编译相关字段，避免未使用导入告警。
#[cfg(debug_assertions)]
use super::native_services::NativeModalGuard;
use super::panel::{
    DetachedPanelEvent, DetachedPanelView, PanelFailureStage, PanelHost, PanelHostAction,
    PanelOpenOptions, PanelUnavailable, open_detached_panel_window,
};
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
    command_id: String,
    context: runba_contracts::Context,
    plugin_name: String,
    command_title: String,
    pinned: bool,
}

/// 已分离到独立可缩放窗口的 NSH 面板状态，复用同一 `PanelHost` 实体。
struct DetachedPanelState {
    window: WindowHandle<DetachedPanelView>,
    view: Entity<DetachedPanelView>,
    host: Entity<PanelHost>,
    plugin_id: String,
    pinned: bool,
}

/// 待执行的面板分离请求；不安全时先弹提示，确认后才强制重新打开。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PanelDetachRequest {
    Auto,
    ForceFresh,
}

/// 等待启动器窗口就绪后再创建的 NSH 面板请求（例如插件中心“立即使用”）。
struct PendingPanelRequest {
    plugin_id: String,
    command_id: String,
    context: runba_contracts::Context,
    done: PluginCallCallback,
    /// command.invoke 打开目标 NSH 面板时携带调用链，实例创建后绑定用于循环防护。
    invocation_chain: Option<Vec<String>>,
}

/// 后台准备窗口初始数据后回传主线程的事件。
///
/// 每个事件携带创建时的 `host_event_generation`；数据库恢复会递增该代次，
/// 旧代次迟到事件只能丢弃，不能重置 flag 或覆盖恢复后的新状态。
enum HostEvent {
    CenterReady {
        generation: u64,
        initial: Box<InitialData>,
        query: Option<String>,
    },
    SettingsReady {
        generation: u64,
        initial: Box<SettingsInitial>,
    },
    PanelDisableFinished {
        generation: u64,
        plugin_id: String,
        result: Result<(), String>,
    },
}

/// 打开插件中心失败时的基础重试退避；首败 200ms 逐次翻倍并封顶 2s。
const OPEN_FILE_RETRY_BASE: Duration = Duration::from_millis(200);
/// 单次自动重试最大等待，避免失败时每帧热循环或短时间反复响铃/弹窗。
const OPEN_FILE_RETRY_MAX: Duration = Duration::from_secs(2);
/// 宿主错误卡中属于“打开插件包/插件中心失败”的稳定条目 ID，手动重试由运行时接管。
const HOST_PLUGIN_CENTER_ERROR_ID: &str = "host:plugin-center";
const HOST_OPEN_FILE_ERROR_ID: &str = "host:open-file";

/// 打开本地包的失败重试状态；只在首次失败报告错误卡，后续自动重试静默退避。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct OpenFileRetryState {
    attempts: u32,
    next_at: Instant,
    error_reported: bool,
}

/// 计算打开本地包失败的指数退避时长；纯函数供运行时和单元测试复用。
fn open_file_retry_delay(attempts: u32) -> Duration {
    let shift = attempts.saturating_sub(1).min(4);
    let multiplier = 1u32 << shift;
    (OPEN_FILE_RETRY_BASE * multiplier).min(OPEN_FILE_RETRY_MAX)
}

/// 判断后台窗口准备事件是否仍属于当前恢复代次；旧代次不得覆盖新状态。
fn host_event_is_current(event_generation: u64, current_generation: u64) -> bool {
    event_generation == current_generation
}

/// 合并插件中心准备期间到达的查询词：只接受新的显式关键词，不因无关键词请求清掉旧值。
///
/// 插件中心后台初始化跨多帧完成；用户在此期间再次主动提交“插件中心搜一搜”时，
/// 应把最新关键词带入即将创建的窗口，同时保留此前已经排队的非空查询词。
fn merge_pending_center_query(current: Option<String>, incoming: Option<String>) -> Option<String> {
    if incoming.is_some() {
        incoming
    } else {
        current
    }
}

/// 判断宿主错误条目是否应由运行时接管重试，而不是落入普通应用条目查找。
fn is_host_open_file_error(item_id: &str) -> bool {
    item_id == HOST_PLUGIN_CENTER_ERROR_ID || item_id == HOST_OPEN_FILE_ERROR_ID
}

/// 单调递增主线程 tick 编号；仅用于确保交接确认晚于隐藏请求至少一个 tick。
static PASTE_HANDOFF_TICK: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// 取得下一个主线程 tick 编号；跨会话单调递增，不读取窗口或用户内容。
fn next_paste_handoff_tick() -> u64 {
    PASTE_HANDOFF_TICK
        .fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        .wrapping_add(1)
}

/// 生产主线程交接宿主：只在 GPUI 主线程调用平台外壳与只读目标校验，不发送输入。
struct RuntimeHandoffHost<'a> {
    platform: &'a mut Box<dyn RuntimeHost>,
    driver: &'a GpuiLauncherDriver,
    backend: &'a mut LauncherBackend,
    integration: &'a Arc<dyn PluginIntegration>,
    wake: &'a Arc<tokio::sync::Notify>,
}

impl PasteHandoffHost for RuntimeHandoffHost<'_> {
    /// 请求隐藏启动器并清理未签发图片暂存；保留原目标直到交接成功/失败收尾。
    fn hide_launcher(&mut self) -> Result<(), String> {
        let result = self.platform.as_shell().hide();
        if result.is_ok()
            && let Some(live) = self.integration.as_live_plugins()
        {
            live.clear_staged_clipboard();
        }
        result
    }

    /// 交接失败/取消时恢复启动器窗口，不重新捕获旧目标；错误记录到现有宿主错误卡。
    ///
    /// 平台 `show()` 只把 Show 命令排入下一 tick 的窗口驱动；这里主动唤醒主循环，
    /// 避免回退后 `status.visible` 已为真但窗口尚未重建、主循环却休眠 300 秒。
    fn show_launcher(&mut self) {
        if let Err(error) = self.platform.as_shell().show() {
            self.backend.report_host_error(
                "host:window",
                "启动器窗口",
                format!("重新显示启动器失败：{error}"),
            );
        }
        self.wake.notify_one();
    }

    /// 只读检查 GPUI 窗口是否仍存在；不触发创建或聚焦。
    fn launcher_window_present(&self) -> bool {
        self.driver.window().is_some()
    }

    /// 只读复核目标窗口仍明确可用；不改变焦点或发送输入。
    fn target_is_valid(&self, target: runba_clipboard_native::InteractiveTarget) -> bool {
        super::native_services::history::paste_target_is_valid(target)
    }

    /// 只读复核目标仍是当前明确前台；无前台或仍为 Runba 自身时返回 false。
    fn target_is_foreground(&self, target: runba_clipboard_native::InteractiveTarget) -> bool {
        super::native_services::history::paste_target_is_foreground(target)
    }

    /// 清除宿主捕获目标，防止失败/成功/取消后旧目标被后续请求复用。
    fn clear_target(&mut self) {
        super::native_services::history::clear_previous_paste_target();
    }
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
    /// 窗口准备期间最近一次“插件中心搜一搜”携带的关键词；连续请求时保留最新值，
    /// 避免后台打开准备尚未完成就丢弃用户本次主动提交的搜索词。
    pending_center_query: Option<String>,
    pending_settings: bool,
    active_panel: Option<ActivePanel>,
    detached_panel: Option<DetachedPanelState>,
    pending_panel: Option<PendingPanelRequest>,
    pending_panel_detach: Option<PanelDetachRequest>,
    /// 脚本 window.detach 的已受理回执；等真实分离操作完成或失败后统一回传。
    pending_detach_interaction: Option<(String, AcceptedInteraction)>,
    panel_disable_in_flight: HashSet<String>,
    /// 平台事件或冷启动 argv 转交的插件包路径；仅在视图确认入队/启动后移除。
    pending_open_files: VecDeque<PathBuf>,
    /// 后台窗口准备事件代次；备份恢复递增后旧 CenterReady/SettingsReady 自动失效。
    host_event_generation: u64,
    /// 打开本地包失败后的退避状态；避免无句柄或窗口创建失败导致热循环。
    open_file_retry: Option<OpenFileRetryState>,
    /// 当前已展示且等待成功清除的打开错误卡条目 ID。
    open_file_error_item: Option<&'static str>,
    #[cfg(debug_assertions)]
    open_file_test_missing_handle_attempts: u32,
    #[cfg(debug_assertions)]
    open_file_test_center_failures: u32,
    #[cfg(debug_assertions)]
    open_file_test_failure_reports: u32,
    #[cfg(debug_assertions)]
    open_file_test_attempts: u32,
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
    #[cfg(debug_assertions)]
    native_modal_test_guard: Option<NativeModalGuard>,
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
            // 原生 rfd 模态在失焦事件产生时即抑制；即使后台对话框先关闭后主循环才
            // 处理事件，也不会把模态引起的临时失焦误判为普通切屏而隐藏父窗口。
            if matches!(event, LauncherEvent::WindowFocusLost)
                && super::native_services::native_modal_active()
            {
                return;
            }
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
            pending_center_query: None,
            pending_settings: false,
            active_panel: None,
            detached_panel: None,
            pending_panel: None,
            pending_panel_detach: None,
            pending_detach_interaction: None,
            panel_disable_in_flight: HashSet::new(),
            pending_open_files: initial_open_file.into_iter().collect(),
            host_event_generation: 0,
            open_file_retry: None,
            open_file_error_item: None,
            #[cfg(debug_assertions)]
            open_file_test_missing_handle_attempts: 0,
            #[cfg(debug_assertions)]
            open_file_test_center_failures: 0,
            #[cfg(debug_assertions)]
            open_file_test_failure_reports: 0,
            #[cfg(debug_assertions)]
            open_file_test_attempts: 0,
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
            #[cfg(debug_assertions)]
            native_modal_test_guard: None,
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

    /// 仅测试构建可用的确定性故障注入：模拟无运行时句柄与连续窗口创建失败。
    ///
    /// 生产构建不编译该入口；验收用它验证在途路径保留、退避重试和错误只报一次，
    /// 最终仍由真实 GPUI 私有桌面完成窗口创建。
    #[cfg(debug_assertions)]
    #[doc(hidden)]
    pub fn inject_open_file_faults_for_test(
        &mut self,
        missing_handle_attempts: u32,
        center_open_failures: u32,
    ) {
        self.open_file_test_missing_handle_attempts = missing_handle_attempts;
        self.open_file_test_center_failures = center_open_failures;
        self.open_file_test_failure_reports = 0;
        self.open_file_test_attempts = 0;
    }

    /// 返回运行时队列中尚未被视图确认接收的打开路径数量（仅测试构建）。
    #[cfg(debug_assertions)]
    #[doc(hidden)]
    pub fn pending_open_file_count_for_test(&self) -> usize {
        self.pending_open_files.len()
    }

    /// 返回当前打开失败退避已进行的自动重试次数（仅测试构建）。
    #[cfg(debug_assertions)]
    #[doc(hidden)]
    pub fn open_file_retry_attempts_for_test(&self) -> u32 {
        self.open_file_retry
            .map(|state| state.attempts)
            .unwrap_or(0)
    }

    /// 返回打开错误卡实际报告次数，用于验证多次失败期间不重复弹窗（仅测试构建）。
    #[cfg(debug_assertions)]
    #[doc(hidden)]
    pub fn open_file_failure_reports_for_test(&self) -> u32 {
        self.open_file_test_failure_reports
    }

    /// 返回本轮打开失败累计安排的重试次数，用于确认退避期间没有热循环（仅测试构建）。
    #[cfg(debug_assertions)]
    #[doc(hidden)]
    pub fn open_file_retry_total_attempts_for_test(&self) -> u32 {
        self.open_file_test_attempts
    }

    /// 测试向运行时待打开队列注入路径，模拟恢复前尚未转交的在途请求。
    #[cfg(debug_assertions)]
    #[doc(hidden)]
    pub fn queue_open_file_for_test(&mut self, path: PathBuf) {
        self.enqueue_open_file(path);
    }

    /// 测试直接关闭插件中心窗口，供无窗口故障重试用例准备起点。
    #[cfg(debug_assertions)]
    #[doc(hidden)]
    pub fn close_plugin_center_for_test(&mut self, cx: &mut AsyncApp) {
        self.close_center_window(cx);
        self.show_launcher();
    }

    /// 测试触发真实备份恢复路径；只设置待恢复路径，由下一次 tick 执行完整释放/恢复/重建。
    #[cfg(debug_assertions)]
    #[doc(hidden)]
    pub fn begin_restore_for_test(&mut self, backup_path: PathBuf) {
        self.pending_restore = Some(backup_path);
        self.restore_reopen_settings = false;
    }

    /// 测试查询恢复是否仍在进行或尚未开始执行。
    #[cfg(debug_assertions)]
    #[doc(hidden)]
    pub fn restore_in_progress_for_test(&self) -> bool {
        self.restore_in_progress || self.pending_restore.is_some()
    }

    /// 测试注入一个旧代次的迟到 CenterReady，验证恢复后不会重新弹出旧插件中心。
    /// 返回是否真实入队，避免插件中心未就绪时把“未注入”误判为已丢弃。
    #[cfg(debug_assertions)]
    #[doc(hidden)]
    pub fn enqueue_stale_center_ready_for_test(&mut self) -> bool {
        let Some(backend) = self
            .integration
            .as_live_plugins()
            .and_then(|live| live.center_backend())
        else {
            return false;
        };
        let initial = backend.initial_data();
        let generation = self.host_event_generation.wrapping_sub(1);
        self.host_events
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .push_back(HostEvent::CenterReady {
                generation,
                initial: Box::new(initial),
                query: None,
            });
        (self.wake_hook)();
        true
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

    /// 隔离桌面验收进入一次真实原生模态守卫；用于验证失焦抑制与退出后计数回收。
    #[cfg(debug_assertions)]
    #[doc(hidden)]
    pub fn begin_native_modal_for_testing(&mut self) -> bool {
        if self.native_modal_test_guard.is_some() {
            return false;
        }
        self.native_modal_test_guard = Some(super::native_services::enter_native_modal());
        true
    }

    /// 结束验收注入的原生模态守卫；返回之前是否存在守卫。
    #[cfg(debug_assertions)]
    #[doc(hidden)]
    pub fn end_native_modal_for_testing(&mut self) -> bool {
        self.native_modal_test_guard.take().is_some()
    }

    /// 当前原生模态计数是否为零（仅调试验收可用），用于确认取消/异常后无计数泄漏。
    #[cfg(debug_assertions)]
    #[doc(hidden)]
    pub fn native_modal_inactive_for_testing(&self) -> bool {
        !super::native_services::native_modal_active()
    }

    /// 调试验收绑定一条 NSH 实例祖先链，用于核对禁用/卸载与单面板关闭的链回收语义。
    #[cfg(debug_assertions)]
    #[doc(hidden)]
    pub fn bind_instance_chain_for_testing(&self, instance_id: &str, chain: Vec<String>) -> bool {
        let Some(live) = self.integration.as_live_plugins() else {
            return false;
        };
        if instance_id.trim().is_empty() || chain.is_empty() {
            return false;
        }
        live.interaction_queue()
            .bind_instance_chain(instance_id, chain);
        true
    }

    /// 调试验收读取实例祖先链；只读快照，不改变活动绑定。
    #[cfg(debug_assertions)]
    #[doc(hidden)]
    pub fn instance_chain_for_testing(&self, instance_id: &str) -> Option<Vec<String>> {
        self.integration
            .as_live_plugins()
            .and_then(|live| live.interaction_queue().instance_chain(instance_id))
    }

    /// 调试验收移除临时绑定的祖先链，避免影响后续面板实例回收检查。
    #[cfg(debug_assertions)]
    #[doc(hidden)]
    pub fn release_instance_chain_for_testing(&self, instance_id: &str) -> bool {
        let Some(live) = self.integration.as_live_plugins() else {
            return false;
        };
        live.interaction_queue().release_instance_chain(instance_id);
        true
    }

    /// 当前独立窗口面板的真实 `PanelHost`；未分离时为 None。
    pub fn detached_panel_entity(&self) -> Option<Entity<PanelHost>> {
        self.detached_panel.as_ref().map(|panel| panel.host.clone())
    }

    /// 在独立面板窗口上下文中执行一次只读/窗口操作；验收可据此调整真实窗口尺寸
    /// 或读取输入框文本，同时不把私有视图类型泄露到公共 API。
    pub fn with_detached_panel_window<R>(
        &mut self,
        cx: &mut AsyncApp,
        f: impl FnOnce(&mut gpui_kit::Window, &mut App) -> R,
    ) -> Option<R> {
        let window = self.detached_panel.as_ref()?.window;
        cx.update(|app| {
            app.update_window(window.into(), |_, window, app| f(window, app))
                .ok()
        })
    }

    /// 当前解析后的主题；设置应用后同步到中心/面板与 NSH 服务层。
    pub fn current_theme(&self) -> ThemeKind {
        self.theme
    }

    /// 取得当前 LivePlugins 的主线程交接协调器句柄；无插件集成时返回 None。
    fn paste_handoff_controller(&self) -> Option<Arc<Mutex<PasteHandoffController>>> {
        self.integration
            .as_live_plugins()
            .map(|live| live.paste_handoff_controller())
    }

    /// 查询主线程交接是否进行中；只短暂锁内存协调器，不阻塞窗口或后台线程。
    fn paste_handoff_active(&self) -> bool {
        self.paste_handoff_controller().is_some_and(|controller| {
            controller
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .is_active()
        })
    }

    /// 在可拆分的字段借用上执行一次主线程交接宿主调用，避免持有整份运行时引用。
    fn with_paste_handoff_host<R>(
        &mut self,
        operation: impl FnOnce(&mut PasteHandoffController, &mut RuntimeHandoffHost<'_>) -> R,
    ) -> Option<R> {
        let controller = self.paste_handoff_controller()?;
        let mut controller = controller
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let Self {
            platform,
            driver,
            backend,
            integration,
            wake,
            ..
        } = self;
        let mut host = RuntimeHandoffHost {
            platform,
            driver: &*driver,
            backend,
            integration: &*integration,
            wake: &*wake,
        };
        Some(operation(&mut controller, &mut host))
    }

    /// 在启动器不可见且无交接进行时、显示前捕获原前台目标；隔离环境永不读取真实前台。
    fn capture_paste_target_if_hidden(&mut self) {
        if self.paste_handoff_active() {
            return;
        }
        let enabled = self
            .integration
            .as_live_plugins()
            .is_some_and(|live| live.paste_handoff_enabled());
        if !enabled {
            return;
        }
        if self.driver.window().is_none() && !self.platform.status().visible {
            super::native_services::history::capture_previous_paste_target();
        }
    }

    /// 在 `driver.tick` 前非阻塞处理交接：完成收尾，或取出新请求并请求主线程隐藏。
    fn process_paste_handoff_before_driver_tick(&mut self, tick: u64) {
        self.with_paste_handoff_host(|controller, host| {
            controller.before_driver_tick(host, tick);
        });
    }

    /// 在 `driver.tick` 后推进交接：窗口真正移除且目标有效并前台匹配后才确认回执。
    fn process_paste_handoff_after_driver_tick(&mut self, tick: u64) {
        self.with_paste_handoff_host(|controller, host| {
            controller.after_driver_tick(host, tick);
        });
    }

    /// 撤权/禁用/卸载时立即取消主线程交接并恢复被交接隐藏的启动器显示。
    fn cancel_paste_handoff_on_revoke(&mut self) {
        self.with_paste_handoff_host(|controller, host| {
            controller.cancel_and_restore(host);
        });
    }

    /// 退出/数据库恢复前取消交接并唤醒等待线程，但不重新显示启动器。
    fn shutdown_paste_handoff(&mut self) {
        self.with_paste_handoff_host(|controller, host| {
            controller.shutdown(host);
        });
    }

    /// 启动器窗口隐藏时清理未签发图片暂存与普通隐藏后的捕获目标。
    ///
    /// 交接进行中必须保留原捕获目标直到后台发送/完成收尾，避免隐藏后重新捕获覆盖；
    /// 已签发句柄由插件生命周期管理，不在这里清空。
    fn cleanup_hidden_clipboard_state(&mut self) {
        if self.driver.window().is_some() {
            return;
        }
        if let Some(live) = self.integration.as_live_plugins() {
            live.clear_staged_clipboard();
        }
        if !self.paste_handoff_active() {
            super::native_services::history::clear_previous_paste_target();
        }
    }

    /// 返回主循环下一次应当醒来的最大等待时间。
    ///
    /// 普通空闲继续保持 300 秒漏唤醒兜底；粘贴交接活动时退回到协调器的下一 tick/
    /// 完成超时截止时间，平台已显示但窗口尚未重建时也短等待下一帧，避免取消或失败
    /// 回退后主循环休眠导致窗口不恢复或已隐藏交接等到 1.2 秒后台超时。
    pub fn next_wait_timeout(&self) -> Duration {
        let mut timeout = Self::ACTIVITY_FALLBACK_TIMEOUT;
        if let Some(controller) = self.paste_handoff_controller()
            && let Some(handoff_wait) = controller
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .next_wakeup_timeout()
        {
            timeout = timeout.min(handoff_wait);
        }
        if self.platform.status().visible && self.driver.window().is_none() {
            timeout = timeout.min(Duration::from_millis(16));
        }
        if let Some(retry) = self.open_file_retry {
            timeout = timeout.min(retry.next_at.saturating_duration_since(Instant::now()));
        }
        timeout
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
    /// GPUI 状态、平台外壳与设置端口应答；只有隐藏后真实新建窗口才选中旧查询，
    /// 普通焦点恢复和窗口重定位不改变用户的光标、选区或输入法状态。
    pub async fn tick(&mut self, cx: &mut AsyncApp) -> Result<LauncherTick, String> {
        let tick = next_paste_handoff_tick();
        // 平台热键可能在本 tick 的 poll_events 内直接显示窗口；先捕获显示前的前台目标。
        self.capture_paste_target_if_hidden();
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
            match event {
                LauncherEvent::PanelBackRequested => self.close_panel(cx),
                LauncherEvent::WindowFocusLost => self.handle_window_focus_lost(),
                LauncherEvent::PanelDetachRequested => self.request_panel_detach(false),
                LauncherEvent::PanelPinChanged { pinned } => {
                    if let Some(panel) = self.active_panel.as_mut() {
                        panel.pinned = pinned;
                    }
                }
                LauncherEvent::PanelDetachChoice { proceed } => {
                    if proceed {
                        self.request_panel_detach(true);
                    }
                }
                LauncherEvent::ContextChanged { context } => {
                    // 用户清空/替换/撤销上下文时立即回收未签发图片暂存；新剪贴板图片
                    // 上下文由资源表替换并保留当前令牌，文本/文件/拖入/清空均清除旧暂存。
                    if let Some(live) = self.integration.as_live_plugins() {
                        live.on_context_changed(context.as_ref());
                    }
                    let shell = self.platform.as_shell();
                    self.backend
                        .handle_event(LauncherEvent::ContextChanged { context }, shell);
                }
                LauncherEvent::RetryLaunch { item_id } if is_host_open_file_error(&item_id) => {
                    // 打开包/插件中心失败卡的手动重试由运行时接管：清掉旧错误并跳过
                    // 退避，在当前 tick 的 try_process_pending_open_files 立即重试保留路径。
                    let shell = self.platform.as_shell();
                    self.backend.handle_event(
                        LauncherEvent::RescanRequested {
                            failed_item_id: Some(item_id),
                        },
                        shell,
                    );
                    self.open_file_retry = None;
                    self.open_file_error_item = None;
                }
                event => {
                    let shell = self.platform.as_shell();
                    self.backend.handle_event(event, shell);
                }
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
        self.process_panel_actions(cx);
        self.process_interaction_requests(cx);
        self.handle_detached_panel_events(cx);
        if let Some(request) = self.pending_panel_detach.take() {
            self.handle_panel_detach_request(cx, request).await;
            self.finish_pending_detach_interaction();
        }
        let updates = self.backend.take_view_updates();
        self.apply_view_updates(cx, updates);
        self.sync_settings_targets(cx);
        #[cfg(windows)]
        self.prepare_gpu_for_windows(cx);
        self.sync_timer_resolution();
        // 在主线程请求隐藏启动器；本 tick 内绝不确认回执，等待 driver.tick 移除窗口
        // 及后续 tick 的目标/前台复核。
        self.process_paste_handoff_before_driver_tick(tick);
        let was_hidden = self.driver.window().is_none();
        self.driver.tick(cx).await;
        if was_hidden && let Some(window) = self.driver.window() {
            self.select_reopened_query(cx, window);
        }
        self.process_paste_handoff_after_driver_tick(tick);
        self.try_open_pending_panel(cx);
        self.prune_closed_windows(cx);
        self.sync_refresh_visibility();
        self.sync_timer_resolution();
        self.cleanup_hidden_clipboard_state();
        if self.backend.quit_requested() {
            self.quit_requested = true;
        }
        Ok(LauncherTick {
            quit_requested: self.quit_requested,
        })
    }

    /// 仅在真正隐藏后重新建立窗口时选中原查询，继续输入可直接覆盖。
    /// 面板、上下文、编辑浮层和 IME 组合均不改动；无剪贴板或系统按键注入。
    fn select_reopened_query(&self, cx: &mut AsyncApp, window: WindowHandle<LauncherView>) {
        let should_select = cx.update(|app| {
            let view = self.view().read(app);
            should_select_reopened_query(view.controller(), view.panel_active())
        });
        if !should_select {
            return;
        }
        let _ = cx.update(|app| {
            app.update_window(window.into(), |_, window, app| {
                window.dispatch_keystroke(
                    Keystroke {
                        key: "a".to_owned(),
                        key_char: None,
                        modifiers: Modifiers {
                            control: true,
                            ..Modifiers::default()
                        },
                    },
                    app,
                );
            })
        });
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
            || self.detached_panel.is_some()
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
                        ViewUpdate::WindowPinned(pinned) => view.set_window_pinned(pinned, cx),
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
        let detached = self
            .detached_panel
            .as_ref()
            .map(|panel| (panel.view.clone(), panel.host.clone()));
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
            if let Some((detached_view, detached_host)) = detached {
                detached_view.update(app, |view, cx| view.set_theme(kind, cx));
                detached_host.update(app, |host, cx| host.set_appearance(panel_appearance, cx));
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
        // 恢复先递增窗口准备事件代次并清空旧 UI/打开队列：恢复前已排队的路径、
        // 旧 CenterReady/SettingsReady 和旧视图事件都不得在恢复后重新弹窗或覆盖新状态。
        self.host_event_generation = self.host_event_generation.wrapping_add(1);
        self.clear_runtime_event_queues();
        // 恢复会用备份重建宿主与设置；旧环境得到的“最新/有更新/失败”状态已过期，
        // 回到未检查，避免恢复后继续展示旧提示点或禁用入口。
        let view = self.driver.view().clone();
        cx.update(|app| {
            view.update(app, |view, cx| {
                view.set_update_check_state(runba_launcher_view::UpdateCheckState::Initial, cx);
            });
        });
        self.pending_open_files.clear();
        self.open_file_retry = None;
        self.open_file_error_item = None;
        // 恢复会释放旧引擎并重建宿主：先取消交接/清目标与未签发暂存，再关闭窗口，
        // 避免后台等待线程阻塞引擎关闭或旧暂存跨代残留。
        self.shutdown_paste_handoff();
        if let Some(live) = self.integration.as_live_plugins() {
            live.clear_staged_clipboard();
        }
        self.close_panel(cx);
        self.close_detached_panel(cx, false);
        self.close_center_window(cx);
        self.close_settings_window(cx);
        self.pending_center = false;
        self.pending_center_query = None;
        self.pending_settings = false;
        // 旧禁用请求的完成事件按代次丢弃，这里同步清空在途标记，避免恢复后同名插件
        // 无法再次发起禁用。
        self.panel_disable_in_flight.clear();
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

    /// 清空主线程收件队列；数据库恢复开始时统一丢弃旧视图与窗口准备事件。
    fn clear_runtime_event_queues(&mut self) {
        self.events
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clear();
        self.center_events
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clear();
        self.settings_events
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clear();
        self.host_events
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clear();
    }

    /// 打开页面数据准备完成后创建独立插件中心窗口。
    async fn open_center_window(
        &mut self,
        cx: &mut AsyncApp,
        initial: InitialData,
        query: Option<String>,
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

    /// 打开插件中心窗口；测试构建可按注入次数模拟窗口创建失败，生产直接调用真实窗口。
    async fn open_center_window_with_faults(
        &mut self,
        cx: &mut AsyncApp,
        initial: InitialData,
        query: Option<String>,
    ) -> Result<(), String> {
        #[cfg(debug_assertions)]
        if self.open_file_test_center_failures > 0 {
            self.open_file_test_center_failures -= 1;
            return Err("注入的插件中心窗口创建失败（测试故障）".to_owned());
        }
        self.open_center_window(cx, initial, query).await
    }

    /// 处理后台准备窗口初始数据回传；旧代次事件直接丢弃，失败时保留路径并退避重试。
    async fn handle_host_events(&mut self, cx: &mut AsyncApp) {
        let events = drain_queue(&self.host_events);
        for event in events {
            match event {
                HostEvent::CenterReady {
                    generation,
                    initial,
                    query,
                } => {
                    if !host_event_is_current(generation, self.host_event_generation) {
                        continue;
                    }
                    self.pending_center = false;
                    if self.center_window.is_some() {
                        self.pending_center_query = None;
                        continue;
                    }
                    // 取准备期间最新主动提交的关键词；没有新值时沿用事件携带的原关键词。
                    let effective_query = self.pending_center_query.take().or(query);
                    match self
                        .open_center_window_with_faults(cx, *initial, effective_query)
                        .await
                    {
                        Ok(()) => {
                            self.finish_open_file_retry_success();
                        }
                        Err(error) => {
                            let reason = format!("打开插件中心失败：{error}");
                            if self.pending_open_files.is_empty() {
                                self.backend.report_host_error(
                                    HOST_PLUGIN_CENTER_ERROR_ID,
                                    "插件中心",
                                    reason,
                                );
                                self.show_launcher();
                            } else {
                                self.schedule_open_file_retry(Some((
                                    HOST_PLUGIN_CENTER_ERROR_ID,
                                    "插件中心",
                                    format!(
                                        "{reason}；已保留待打开插件包，将自动重试，也可点击重试"
                                    ),
                                )));
                            }
                        }
                    }
                }
                HostEvent::SettingsReady {
                    generation,
                    initial,
                } => {
                    if !host_event_is_current(generation, self.host_event_generation) {
                        continue;
                    }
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
                HostEvent::PanelDisableFinished {
                    generation,
                    plugin_id,
                    result,
                } => {
                    if !host_event_is_current(generation, self.host_event_generation) {
                        continue;
                    }
                    self.panel_disable_in_flight.remove(&plugin_id);
                    match result {
                        Ok(()) => {
                            if let Some(live) = self.integration.as_live_plugins() {
                                live.revoke_interactions_for_plugin(&plugin_id);
                            }
                            self.cancel_paste_handoff_on_revoke();
                            self.close_panels_for_plugin(cx, &plugin_id);
                            self.backend.reload_plugin_commands();
                            if self.driver.window().is_none()
                                && self.center_window.is_none()
                                && self.settings_window.is_none()
                                && self.detached_panel.is_none()
                            {
                                self.show_launcher();
                            }
                        }
                        Err(error) => {
                            self.set_panel_plugin_failure(
                                cx,
                                &plugin_id,
                                PanelFailureStage::Disable,
                                format!("禁用插件失败：{error}"),
                            );
                        }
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
                PluginCenterEvent::PluginsChanged { plugin_id } => {
                    if let Some(live) = self.integration.as_live_plugins() {
                        if self.plugin_is_active(&plugin_id) {
                            live.cancel_interactions_for_plugin(&plugin_id);
                        } else {
                            // 禁用/卸载/升级失败等导致不再 Active 的变化属于真实失效，
                            // 必须回收包含该插件的祖先链，而不只是释放它自己的面板链。
                            live.revoke_interactions_for_plugin(&plugin_id);
                        }
                    }
                    self.cancel_paste_handoff_on_revoke();
                    self.backend.reload_plugin_commands();
                    self.close_unavailable_plugin_panels(cx);
                    if let Some(state) = &self.settings_window {
                        let view = state.view.clone();
                        cx.update(|app| {
                            view.update(app, |view, cx| view.refresh_plugins(cx));
                        });
                    }
                }
                PluginCenterEvent::Uninstalled { plugin_id } => {
                    if let Some(live) = self.integration.as_live_plugins() {
                        live.revoke_interactions_for_plugin(&plugin_id);
                    }
                    self.cancel_paste_handoff_on_revoke();
                    self.backend.reload_plugin_commands();
                    self.close_unavailable_plugin_panels(cx);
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
                    self.close_detached_panel(cx, false);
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

    /// 判断权限事件是否造成权限收窄/撤销，而不是新增授权。
    ///
    /// P11 的 grant/revoke 都会递增 epoch；grant 后变更权限仍在有效集合中且插件
    /// 仍有效，不能撤销显式资源或关闭面板。只有插件失效、权限被列入 revoked 或
    /// 变更权限不再有效时，才走现有的撤权收口路径；epoch 代次校验本身保持不变。
    fn permission_change_revokes(outcome: &PluginPermissionOutcome) -> bool {
        !outcome.snapshot.effective
            || outcome
                .snapshot
                .revoked
                .iter()
                .any(|permission| permission == &outcome.permission)
            || !outcome
                .snapshot
                .effective_granted
                .iter()
                .any(|permission| permission == &outcome.permission)
    }

    /// 权限变化成功后同步主窗口：只有收窄/撤销才释放显式资源、取消交接并关闭面板。
    ///
    /// 新增授权（grant）只刷新命令/权限状态，保留当前嵌入/独立面板、显式资源表与
    /// 待完成交互；后续插件调用仍由现有服务栈按最新授权快照与 epoch 逐次核验。
    fn apply_plugin_permissions_changed(
        &mut self,
        cx: &mut AsyncApp,
        outcome: &PluginPermissionOutcome,
    ) {
        let revokes = Self::permission_change_revokes(outcome);
        if revokes {
            if let Some(live) = self.integration.as_live_plugins() {
                live.revoke_explicit_resources_for(&outcome.plugin_id);
            }
            // 权限收窄后立即取消该/全部待完成交接，避免仍等待隐藏或已确认的旧授权许可投递。
            self.cancel_paste_handoff_on_revoke();
        }
        self.backend.reload_plugin_commands();
        if !revokes {
            return;
        }
        let had_panel = self
            .active_panel
            .as_ref()
            .is_some_and(|panel| panel.plugin_id == outcome.plugin_id)
            || self
                .detached_panel
                .as_ref()
                .is_some_and(|panel| panel.plugin_id == outcome.plugin_id);
        if had_panel {
            self.close_panels_for_plugin(cx, &outcome.plugin_id);
            if self.driver.window().is_none() && self.detached_panel.is_none() {
                self.show_launcher();
            }
        }
    }

    /// 执行插件接线排队的宿主动作。
    fn handle_host_action(&mut self, cx: &mut AsyncApp, action: HostAction) {
        match action {
            HostAction::OpenPluginCenter { query, import } => {
                if let Some(path) = import {
                    self.enqueue_open_file(path);
                }
                self.request_plugin_center(cx, query);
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
                    invocation_chain: None,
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

    /// 启动插件中心初始数据准备；不在此处消费打开路径，路径留在运行时队列等待窗口。
    fn start_center_preparation(&mut self, query: Option<String>) -> Result<(), String> {
        let backend = self
            .integration
            .as_live_plugins()
            .and_then(|live| live.center_backend())
            .ok_or_else(|| "插件中心后台尚未就绪，请稍后重试或重新启动".to_owned())?;
        let handle = self
            .available_runtime_handle_for_center()
            .ok_or_else(|| "共享运行时尚未就绪，暂时无法打开插件中心".to_owned())?;
        let generation = self.host_event_generation;
        self.pending_center = true;
        self.pending_center_query = query.clone();
        let _ = self.platform.as_shell().hide();
        let host_events = Arc::clone(&self.host_events);
        let wake = Arc::clone(&self.wake_hook);
        handle.spawn_blocking(move || {
            let initial = backend.initial_data();
            host_events
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .push_back(HostEvent::CenterReady {
                    generation,
                    initial: Box::new(initial),
                    query,
                });
            wake();
        });
        Ok(())
    }

    /// 取得打开插件中心可用的共享运行时句柄；测试可注入一次无句柄失败，生产直接读取。
    fn available_runtime_handle_for_center(&mut self) -> Option<tokio::runtime::Handle> {
        #[cfg(debug_assertions)]
        if self.open_file_test_missing_handle_attempts > 0 {
            self.open_file_test_missing_handle_attempts -= 1;
            return None;
        }
        self.host.runtime_handle()
    }

    /// 请求打开插件中心：已有窗口则聚焦并转发查询，否则在共享阻塞池准备初始数据。
    ///
    /// 本地打开路径统一先进入 `pending_open_files`，窗口创建成功后才由
    /// `try_process_pending_open_files` 交给视图并依据回执出队；窗口初始化中或
    /// 创建失败时路径保留并退避重试，不会静默丢失。
    fn request_plugin_center(&mut self, cx: &mut AsyncApp, query: Option<String>) {
        if self.pending_center {
            // 多帧准备期间重复提交时只保留最新关键词，任务完成后统一带入中心。
            self.pending_center_query =
                merge_pending_center_query(self.pending_center_query.take(), query);
            return;
        }
        if let Some(state) = &self.center_window {
            let view = state.view.clone();
            let window = state.window;
            let _ = self.platform.as_shell().hide();
            cx.update(|app| {
                let _ = window.update(app, |_root, window, _cx| {
                    window.activate_window();
                });
                view.update(app, |view, cx| {
                    if let Some(query) = query {
                        view.set_query_text(&query, cx);
                    }
                });
            });
            return;
        }
        if let Err(error) = self.start_center_preparation(query) {
            let reason = format!("打开插件中心失败：{error}");
            if self.pending_open_files.is_empty() {
                self.backend
                    .report_host_error(HOST_PLUGIN_CENTER_ERROR_ID, "插件中心", reason);
                self.show_launcher();
            } else {
                self.schedule_open_file_retry(Some((
                    HOST_PLUGIN_CENTER_ERROR_ID,
                    "插件中心",
                    format!("{reason}；已保留待打开插件包，将自动重试，也可点击重试"),
                )));
            }
        }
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
        let generation = self.host_event_generation;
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
                    generation,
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
        let detached_alive = self
            .detached_panel
            .as_ref()
            .map(|state| cx.update(|app| state.window.update(app, |_, _, _| ()).is_ok()))
            .unwrap_or(true);
        if !detached_alive {
            // 系统关闭独立面板窗口等价于用户关闭：停止并释放实例后回到启动器。
            self.close_detached_panel(cx, true);
        }
    }

    /// 请求平台显示启动器窗口并恢复焦点；返回路径复用同一视图状态。
    ///
    /// 交接进行中由主线程交接协调器独占隐藏/恢复时机，其他路径不得抢回显示；
    /// 显示前先捕获原前台目标，确保隐藏启动器后仍能安全核对原窗口。
    fn show_launcher(&mut self) {
        if self.paste_handoff_active() {
            return;
        }
        self.capture_paste_target_if_hidden();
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

    /// 当前是否已过打开包失败后的退避时间；无退避状态时立即可尝试。
    fn open_file_retry_ready(&self) -> bool {
        self.open_file_retry
            .is_none_or(|state| Instant::now() >= state.next_at)
    }

    /// 清掉打开错误卡（若有）并同步清空后端错误卡状态，避免重试成功后旧错误残留。
    fn clear_open_file_error_card(&mut self) {
        if let Some(item_id) = self.open_file_error_item.take() {
            let shell = self.platform.as_shell();
            self.backend.handle_event(
                LauncherEvent::RescanRequested {
                    failed_item_id: Some(item_id.to_owned()),
                },
                shell,
            );
        }
    }

    /// 打开路径确认入队/启动后清掉失败退避与旧错误卡，不影响后续路径。
    fn finish_open_file_retry_success(&mut self) {
        self.open_file_retry = None;
        self.clear_open_file_error_card();
    }

    /// 记录一次打开包失败并按指数退避安排自动重试；同一失败周期错误卡只弹一次。
    fn schedule_open_file_retry(&mut self, error: Option<(&'static str, &'static str, String)>) {
        let now = Instant::now();
        let previous = self.open_file_retry;
        let attempts = previous
            .map(|state| state.attempts)
            .unwrap_or(0)
            .saturating_add(1);
        let delay = open_file_retry_delay(attempts);
        let mut error_reported = previous.is_some_and(|state| state.error_reported);
        if let Some((item_id, title, reason)) = error
            && !error_reported
        {
            self.backend.report_host_error(item_id, title, reason);
            self.open_file_error_item = Some(item_id);
            #[cfg(debug_assertions)]
            {
                self.open_file_test_failure_reports =
                    self.open_file_test_failure_reports.saturating_add(1);
            }
            error_reported = true;
            self.show_launcher();
        }
        #[cfg(debug_assertions)]
        {
            self.open_file_test_attempts = self.open_file_test_attempts.saturating_add(1);
        }
        self.open_file_retry = Some(OpenFileRetryState {
            attempts,
            next_at: now + delay,
            error_reported,
        });
        let wake = Arc::clone(&self.wake_hook);
        if let Some(handle) = self.host.runtime_handle() {
            handle.spawn(async move {
                tokio::time::sleep(delay).await;
                wake();
            });
        }
    }

    /// 在初始化完成且插件中心可用后转交队首打开路径，仅在视图确认接收后出队。
    ///
    /// 窗口尚未打开时仅启动准备并保留队列；窗口创建失败、共享句柄暂不可用
    /// 或视图队列已满时保留队首路径并指数退避重试；成功入队/启动后才移除。
    /// 已打开的插件中心窗口由视图有界 FIFO 队列处理忙碌态并逐个确认，运行时不
    /// 直接安装或覆盖确认，后续每个安装仍必须由用户逐个确认。
    fn try_process_pending_open_files(&mut self, cx: &mut AsyncApp) {
        if self.pending_open_files.is_empty()
            || !self.backend.ready()
            || self.pending_center
            || self.restore_in_progress
            || self.pending_restore.is_some()
        {
            return;
        }
        if !self.open_file_retry_ready() {
            return;
        }
        let Some(live) = self.integration.as_live_plugins() else {
            return;
        };
        if live.center_backend().is_none() {
            return;
        }
        let Some(path) = self.pending_open_files.front().cloned() else {
            return;
        };
        let path = match runba_platform::validate_open_file_path(&path) {
            Ok(path) => path,
            Err(error) => {
                self.pending_open_files.pop_front();
                self.finish_open_file_retry_success();
                self.backend.report_host_error(
                    HOST_OPEN_FILE_ERROR_ID,
                    "打开插件包",
                    format!("无法打开插件包：{error}"),
                );
                self.show_launcher();
                return;
            }
        };
        if let Some(state) = &self.center_window {
            let view = state.view.clone();
            let outcome = cx.update(|app| {
                view.update(app, |view, cx| view.try_import_local_path(path.clone(), cx))
            });
            match outcome {
                LocalImportDispatchOutcome::Started
                | LocalImportDispatchOutcome::Queued { .. }
                | LocalImportDispatchOutcome::DuplicateActive
                | LocalImportDispatchOutcome::DuplicateQueued { .. } => {
                    self.pending_open_files.pop_front();
                    self.finish_open_file_retry_success();
                }
                LocalImportDispatchOutcome::RejectedFull { .. } => {
                    // 视图已展示“打开队列已满”回执；路径继续保留并退避重试，
                    // 不重复报告错误卡也不在退避前再次调用视图。
                    self.schedule_open_file_retry(None);
                }
            }
            return;
        }
        if let Err(error) = self.start_center_preparation(None) {
            self.schedule_open_file_retry(Some((
                HOST_PLUGIN_CENTER_ERROR_ID,
                "插件中心",
                format!("打开插件中心失败：{error}；已保留待打开插件包，将自动重试，也可点击重试"),
            )));
        }
    }

    /// 主窗口失焦事件：固定、子窗口、还原/打开流程中抑制；否则隐藏启动器。
    fn handle_window_focus_lost(&mut self) {
        if self.driver.window().is_none() || self.focus_hide_suppressed() {
            return;
        }
        let _ = self.platform.as_shell().hide();
    }

    /// 汇总运行时侧抑制条件：原生模态、持久固定、面板固定、独立子窗口、还原事务与待处理子窗口。
    fn focus_hide_suppressed(&self) -> bool {
        super::native_services::native_modal_active()
            || self.backend.state().window_pinned
            || self.active_panel.as_ref().is_some_and(|panel| panel.pinned)
            || self.detached_panel.is_some()
            || self.center_window.is_some()
            || self.settings_window.is_some()
            || self.pending_center
            || self.pending_settings
            || self.pending_panel_detach.is_some()
            || self.restore_in_progress
            || self.pending_restore.is_some()
    }

    /// 请求分离当前嵌入面板；真正执行留到 tick 中按顺序处理窗口创建与旧视图收起。
    fn request_panel_detach(&mut self, force_fresh: bool) {
        if self.detached_panel.is_some() || self.active_panel.is_none() {
            return;
        }
        if self.pending_panel_detach.is_none() || force_fresh {
            self.pending_panel_detach = Some(if force_fresh {
                PanelDetachRequest::ForceFresh
            } else {
                PanelDetachRequest::Auto
            });
        }
    }

    /// 判断当前嵌入面板能否原地转移实体；真实窗口与 IME 组合状态由 PanelHost 给出。
    fn panel_can_transfer_in_place(&mut self, cx: &mut AsyncApp) -> bool {
        let Some(host) = self.active_panel.as_ref().map(|panel| panel.entity.clone()) else {
            return false;
        };
        let Some(window) = self.driver.window() else {
            return false;
        };
        cx.update(|app| {
            window
                .update(app, |_view, window, cx| {
                    host.update(cx, |host, cx| host.can_transfer_in_place(window, cx))
                })
                .unwrap_or(false)
        })
    }

    /// 生成不能安全原位转移时给用户看的真实原因；不包含插件输入内容。
    fn panel_detach_prompt_reason(
        &mut self,
        cx: &mut AsyncApp,
        host: &Entity<PanelHost>,
    ) -> String {
        let error = cx.update(|app| host.read(app).error().map(str::to_owned));
        let composing = self
            .driver
            .window()
            .and_then(|window| {
                cx.update(|app| {
                    window
                        .update(app, |_view, window, cx| {
                            host.update(cx, |host, cx| host.has_ime_composition(window, cx))
                        })
                        .ok()
                })
            })
            .unwrap_or(false);
        if composing {
            "面板正在输入法组合中，直接转移可能丢失当前输入。取消可保留当前面板，确认将在新窗口重新打开。"
                .to_owned()
        } else if error.is_some() {
            "当前面板处于错误或停止状态，无法原位转移运行状态。取消可保留当前错误页，确认将在新窗口重新打开。"
                .to_owned()
        } else {
            "当前面板无法安全转移其运行状态。取消可保留当前面板，确认将在新窗口重新打开。"
                .to_owned()
        }
    }

    /// 把面板实体重新挂回启动器视图并恢复探针/焦点回调；不重建插件实例。
    fn show_embedded_panel_view(
        &mut self,
        cx: &mut AsyncApp,
        host: Entity<PanelHost>,
        title: String,
        subtitle: Option<String>,
        pinned: bool,
    ) {
        let Some(window) = self.driver.window() else {
            return;
        };
        cx.update(|app| {
            let _ = window.update(app, |view, window, cx| {
                install_panel_view(view, window, cx, host, title, subtitle);
                if pinned {
                    view.set_panel_pinned(true, cx);
                }
            });
        });
    }

    /// 强制分离失败时恢复原嵌入面板与启动器窗口，并丢弃临时分离窗口产生的失焦事件。
    ///
    /// 失败路径从未隐藏旧面板，这里重绑同一 `PanelHost` 以恢复探测器/焦点并保留输入；
    /// 临时独立窗口关闭会留下一次 WindowFocusLost，必须清除并重新激活启动器，避免
    /// 未固定主窗口被误隐藏而连带丢失原面板可见性。
    fn restore_embedded_after_detach_failure(&mut self, cx: &mut AsyncApp) {
        if let Some(old) = self.active_panel.as_ref() {
            let old_host = old.entity.clone();
            let old_title = old.plugin_name.clone();
            let old_subtitle = Some(old.command_title.clone());
            let old_pinned = old.pinned;
            self.show_launcher();
            self.show_embedded_panel_view(cx, old_host, old_title, old_subtitle, old_pinned);
        } else {
            self.show_launcher();
        }
        self.events
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .retain(|event| !matches!(event, LauncherEvent::WindowFocusLost));
    }

    /// 从启动器视图移除面板外壳但保留实体；用于转移前避免同一 AppView 双窗口绘制。
    fn hide_embedded_panel_view(&mut self, cx: &mut AsyncApp) {
        let view = self.driver.view().clone();
        if let Some(window) = self.driver.window() {
            cx.update(|app| {
                let _ = window.update(app, |view, window, cx| {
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

    /// 关闭独立面板窗口并停止/释放真实 NSH 实例；窗口已被系统移除时仍安全清理。
    fn close_detached_panel(&mut self, cx: &mut AsyncApp, show_launcher: bool) {
        self.pending_panel_detach = None;
        if self
            .pending_detach_interaction
            .as_ref()
            .is_some_and(|(plugin_id, _)| {
                self.detached_panel
                    .as_ref()
                    .is_some_and(|panel| panel.plugin_id == *plugin_id)
            })
        {
            self.pending_detach_interaction = None;
        }
        let Some(state) = self.detached_panel.take() else {
            return;
        };
        if let Some(live) = self.integration.as_live_plugins() {
            live.cancel_interactions_for_plugin(&state.plugin_id);
        }
        let host = state.host.clone();
        cx.update(|app| {
            host.update(app, |host, cx| host.stop(cx));
        });
        cx.update(|app| {
            let _ = state.window.update(app, |_view, window, _cx| {
                window.remove_window();
            });
        });
        if show_launcher {
            self.show_launcher();
        }
    }

    /// 查询插件当前是否仍为 Active；用于区分普通变化与真正失效后的链回收。
    fn plugin_is_active(&self, plugin_id: &str) -> bool {
        self.integration
            .as_live_plugins()
            .and_then(|live| live.engine())
            .is_some_and(|engine| {
                engine
                    .manager()
                    .get_plugin(plugin_id)
                    .is_ok_and(|details| details.summary.state == PluginState::Active)
            })
    }

    /// 关闭某插件的嵌入式或独立面板；禁用、卸载与撤权统一走这里保证实例回收。
    fn close_panels_for_plugin(&mut self, cx: &mut AsyncApp, plugin_id: &str) {
        if let Some(live) = self.integration.as_live_plugins() {
            live.cancel_interactions_for_plugin(plugin_id);
        }
        self.cancel_paste_handoff_on_revoke();
        if self
            .pending_detach_interaction
            .as_ref()
            .is_some_and(|(pending_plugin, _)| pending_plugin == plugin_id)
        {
            self.pending_detach_interaction = None;
        }
        if self
            .active_panel
            .as_ref()
            .is_some_and(|panel| panel.plugin_id == plugin_id)
        {
            self.close_panel(cx);
        }
        if self
            .detached_panel
            .as_ref()
            .is_some_and(|panel| panel.plugin_id == plugin_id)
        {
            self.close_detached_panel(cx, false);
        }
    }

    /// 插件中心禁用/卸载变化后，关闭已不再 Active 插件对应的所有面板。
    fn close_unavailable_plugin_panels(&mut self, cx: &mut AsyncApp) {
        let Some(engine) = self
            .integration
            .as_live_plugins()
            .and_then(|live| live.engine())
        else {
            return;
        };
        let mut plugin_ids: Vec<String> = Vec::new();
        if let Some(panel) = &self.active_panel {
            plugin_ids.push(panel.plugin_id.clone());
        }
        if let Some(panel) = &self.detached_panel
            && !plugin_ids.contains(&panel.plugin_id)
        {
            plugin_ids.push(panel.plugin_id.clone());
        }
        for plugin_id in plugin_ids {
            let active = engine
                .manager()
                .get_plugin(&plugin_id)
                .is_ok_and(|details| details.summary.state == PluginState::Active);
            if !active {
                if let Some(live) = self.integration.as_live_plugins() {
                    live.revoke_interactions_for_plugin(&plugin_id);
                }
                self.close_panels_for_plugin(cx, &plugin_id);
            }
        }
    }

    /// 把外部操作失败写到对应插件当前面板（嵌入或独立窗口），保留可操作错误页。
    fn set_panel_plugin_failure(
        &mut self,
        cx: &mut AsyncApp,
        plugin_id: &str,
        stage: PanelFailureStage,
        message: String,
    ) {
        if let Some(host) = self
            .active_panel
            .as_ref()
            .filter(|panel| panel.plugin_id == plugin_id)
            .map(|panel| panel.entity.clone())
        {
            cx.update(|app| host.update(app, |host, cx| host.set_failure(stage, message, cx)));
            return;
        }
        if let Some(host) = self
            .detached_panel
            .as_ref()
            .filter(|panel| panel.plugin_id == plugin_id)
            .map(|panel| panel.host.clone())
        {
            cx.update(|app| host.update(app, |host, cx| host.set_failure(stage, message, cx)));
        }
    }

    /// 轮询嵌入与独立面板的错误页动作及 NSH hide/detach 动作并交给真实窗口执行。
    fn process_panel_actions(&mut self, cx: &mut AsyncApp) {
        loop {
            let Some(host) = self.active_panel.as_ref().map(|panel| panel.entity.clone()) else {
                break;
            };
            let Some(action) =
                cx.update(|app| host.update(app, |host, _| host.take_pending_action()))
            else {
                break;
            };
            match action {
                PanelHostAction::Retry => self.retry_embedded_panel(cx, false),
                PanelHostAction::Reload => self.retry_embedded_panel(cx, true),
                PanelHostAction::Disable => {
                    if let Some(plugin_id) = self
                        .active_panel
                        .as_ref()
                        .map(|panel| panel.plugin_id.clone())
                    {
                        self.disable_panel_plugin(cx, &plugin_id);
                    }
                }
                PanelHostAction::Hide => {
                    let _ = self.platform.as_shell().hide();
                }
                PanelHostAction::Detach => self.request_panel_detach(false),
            }
        }
        loop {
            let Some((host, plugin_id, window)) = self
                .detached_panel
                .as_ref()
                .map(|panel| (panel.host.clone(), panel.plugin_id.clone(), panel.window))
            else {
                break;
            };
            let Some(action) =
                cx.update(|app| host.update(app, |host, _| host.take_pending_action()))
            else {
                break;
            };
            match action {
                PanelHostAction::Retry => self.retry_detached_panel(cx, false),
                PanelHostAction::Reload => self.retry_detached_panel(cx, true),
                PanelHostAction::Disable => self.disable_panel_plugin(cx, &plugin_id),
                PanelHostAction::Hide => {
                    cx.update(|app| {
                        let _ = window.update(app, |_view, window, _cx| {
                            window.minimize_window();
                        });
                    });
                }
                PanelHostAction::Detach => {
                    cx.update(|app| {
                        let _ = window.update(app, |_view, window, _cx| {
                            window.activate_window();
                        });
                    });
                }
            }
        }
    }

    /// 非阻塞处理脚本 window.hide/detach 与跨插件 command.invoke 请求。
    ///
    /// 权限初检已由主线程队列外的主服务栈完成；这里再核对来源插件/实例/epoch、
    /// 目标命令与真实窗口归属后受理（accept）。窗口动作在本 tick 落地，目标命令由
    /// 后台阻塞池或面板打开路径真正完成后才回传完成回执，GPUI 主线程从不久等。
    fn process_interaction_requests(&mut self, cx: &mut AsyncApp) {
        let Some(queue) = self
            .integration
            .as_live_plugins()
            .map(|live| live.interaction_queue())
        else {
            return;
        };
        for request in queue.take_requests() {
            let validation = match self.integration.as_live_plugins() {
                Some(live) => live.validate_interaction_request(&request),
                None => Err(runba_nsh_runtime::HostServiceError::new(
                    runba_contracts::ErrorCode::Unavailable,
                    "插件宿主引擎尚未就绪",
                )),
            };
            if let Err(error) = validation {
                let _ = request.reject(error);
                continue;
            }
            match request.kind().clone() {
                InteractionRequestKind::WindowAction(action) => {
                    self.handle_interaction_window_action(cx, request, action);
                }
                InteractionRequestKind::InvokeCommand {
                    target_plugin,
                    command_id,
                } => {
                    self.handle_interaction_command(cx, request, &target_plugin, &command_id);
                }
            }
        }
    }

    /// 按源插件真实面板执行脚本窗口动作；无对应面板或 NSH 实例不匹配时明确拒绝。
    fn handle_interaction_window_action(
        &mut self,
        cx: &mut AsyncApp,
        request: super::native_services::InteractionRequest,
        action: runba_plugin_host::WindowAction,
    ) {
        let plugin_id = request.source_context().plugin_id.clone();
        let source_instance = request.source_context().instance_id.clone();
        let binding = request.source_binding().clone();
        let active = self
            .active_panel
            .as_ref()
            .filter(|panel| panel.plugin_id == plugin_id)
            .map(|panel| panel.entity.clone());
        let detached = self
            .detached_panel
            .as_ref()
            .filter(|panel| panel.plugin_id == plugin_id)
            .map(|panel| (panel.host.clone(), panel.window));
        if matches!(action, runba_plugin_host::WindowAction::Detach)
            && active.is_none()
            && detached.is_none()
        {
            let _ = request.reject(runba_nsh_runtime::HostServiceError::new(
                runba_contracts::ErrorCode::NotFound,
                "插件当前没有可分离的窗口",
            ));
            return;
        }
        if active.is_none() && detached.is_none() {
            if matches!(binding, InteractionSourceBinding::Nsh) {
                let _ = request.reject(runba_nsh_runtime::HostServiceError::new(
                    runba_contracts::ErrorCode::NotFound,
                    "插件当前没有可控制的窗口",
                ));
                return;
            }
            // 脚本没有独立面板时，window.hide 只隐藏当前承接其命令执行的启动器窗口；
            // window.detach 已在上面明确拒绝，避免凭空创建无主窗口。
        } else if let InteractionSourceBinding::Nsh = binding {
            let panel_instance = if let Some(host) = &active {
                cx.update(|app| host.read(app).instance_id().map(str::to_owned))
            } else if let Some((host, _)) = &detached {
                cx.update(|app| host.read(app).instance_id().map(str::to_owned))
            } else {
                None
            };
            if panel_instance.as_deref() != Some(source_instance.as_str()) {
                let _ = request.reject(runba_nsh_runtime::HostServiceError::new(
                    runba_contracts::ErrorCode::PermissionDenied,
                    "来源 NSH 实例与当前插件窗口不一致",
                ));
                return;
            }
        }
        let Some(accepted) = request.accept() else {
            return;
        };
        match action {
            runba_plugin_host::WindowAction::Hide => {
                // 嵌入面板或纯脚本命令（无独立面板）都隐藏启动器窗口；独立面板
                // 只最小化自己的窗口，不误隐藏其他主持久窗口。
                if (active.is_some() || detached.is_none())
                    && let Err(error) = self.platform.as_shell().hide()
                {
                    let _ = accepted.complete(Err(runba_nsh_runtime::HostServiceError::new(
                        runba_contracts::ErrorCode::Unavailable,
                        format!("隐藏启动器窗口失败：{error}"),
                    )));
                    return;
                }
                if let Some((_, window)) = detached {
                    let minimized = cx.update(|app| {
                        window
                            .update(app, |_view, window, _cx| window.minimize_window())
                            .is_ok()
                    });
                    if !minimized {
                        let _ = accepted.complete(Err(runba_nsh_runtime::HostServiceError::new(
                            runba_contracts::ErrorCode::Unavailable,
                            "最小化独立插件面板失败",
                        )));
                        return;
                    }
                }
                let _ = accepted.complete(Ok(()));
            }
            runba_plugin_host::WindowAction::Detach => {
                if let Some((_, window)) = detached {
                    let activated = cx.update(|app| {
                        window
                            .update(app, |_view, window, _cx| window.activate_window())
                            .is_ok()
                    });
                    let _ = if activated {
                        accepted.complete(Ok(()))
                    } else {
                        accepted.complete(Err(runba_nsh_runtime::HostServiceError::new(
                            runba_contracts::ErrorCode::Unavailable,
                            "激活独立插件面板失败",
                        )))
                    };
                    return;
                }
                if active.is_some() {
                    if !self.panel_can_transfer_in_place(cx) {
                        let _ = accepted.complete(Err(runba_nsh_runtime::HostServiceError::new(
                            runba_contracts::ErrorCode::Unavailable,
                            "面板当前无法安全分离，请从面板顶栏操作",
                        )));
                        return;
                    }
                    if self.pending_panel_detach.is_some()
                        || self.pending_detach_interaction.is_some()
                    {
                        let _ = accepted.complete(Err(runba_nsh_runtime::HostServiceError::new(
                            runba_contracts::ErrorCode::Conflict,
                            "已有面板分离操作正在进行",
                        )));
                        return;
                    }
                    self.pending_panel_detach = Some(PanelDetachRequest::Auto);
                    self.pending_detach_interaction = Some((plugin_id, accepted));
                }
            }
        }
    }

    /// 校验并调度跨插件目标命令：NSH view 主线程打开面板，其余目标进共享阻塞池。
    fn handle_interaction_command(
        &mut self,
        cx: &mut AsyncApp,
        request: super::native_services::InteractionRequest,
        target_plugin: &str,
        command_id: &str,
    ) {
        let invocation_chain = request.invocation_chain().to_vec();
        let target = match self
            .integration
            .as_live_plugins()
            .map(|live| live.validate_invoked_command(target_plugin, command_id))
        {
            Some(Ok(target)) => target,
            Some(Err(error)) => {
                let _ = request.reject(error);
                return;
            }
            None => {
                let _ = request.reject(runba_nsh_runtime::HostServiceError::new(
                    runba_contracts::ErrorCode::Unavailable,
                    "插件宿主引擎尚未就绪",
                ));
                return;
            }
        };
        let Some(accepted) = request.accept() else {
            return;
        };
        if target.runtime == runba_contracts::Runtime::Nsh
            && target.mode == runba_contracts::CommandMode::View
        {
            let plugin_id = target.plugin_id;
            let command_id = target.command_id;
            let done: PluginCallCallback = Box::new(move |result| match result {
                PluginCallResult::Completed { .. } => {
                    let _ = accepted.complete(Ok(()));
                }
                PluginCallResult::Failed { reason, .. } => {
                    let _ = accepted.complete(Err(runba_nsh_runtime::HostServiceError::new(
                        runba_contracts::ErrorCode::Unavailable,
                        format!("打开目标命令面板失败：{reason}"),
                    )));
                }
            });
            let pending = PendingPanelRequest {
                plugin_id,
                command_id,
                context: runba_contracts::Context {
                    kind: runba_contracts::ContextKind::Empty,
                    handle: None,
                    handles: None,
                    text: None,
                    url: None,
                },
                done,
                invocation_chain: Some(invocation_chain),
            };
            if let Some(previous) = self.pending_panel.replace(pending) {
                (previous.done)(PluginCallResult::Failed {
                    title: None,
                    reason: "新的目标命令面板请求替换了尚未打开的请求".to_owned(),
                });
            }
            if self.driver.window().is_none() {
                self.show_launcher();
            }
            self.try_open_pending_panel(cx);
        } else {
            let Some(live) = self.integration.as_live_plugins() else {
                let _ = accepted.complete(Err(runba_nsh_runtime::HostServiceError::new(
                    runba_contracts::ErrorCode::Unavailable,
                    "插件宿主引擎尚未就绪",
                )));
                return;
            };
            live.dispatch_invoked_command(target, invocation_chain, accepted);
        }
    }

    /// 面板分离操作结束后回传脚本 window.detach 的真实结果；失败不伪装成功。
    fn finish_pending_detach_interaction(&mut self) {
        let Some((plugin_id, accepted)) = self.pending_detach_interaction.take() else {
            return;
        };
        let active_still = self
            .active_panel
            .as_ref()
            .is_some_and(|panel| panel.plugin_id == plugin_id);
        let detached = self
            .detached_panel
            .as_ref()
            .is_some_and(|panel| panel.plugin_id == plugin_id);
        if detached && !active_still {
            let _ = accepted.complete(Ok(()));
        } else {
            let _ = accepted.complete(Err(runba_nsh_runtime::HostServiceError::new(
                runba_contracts::ErrorCode::Unavailable,
                "分离插件面板失败",
            )));
        }
    }

    /// 轮询独立面板视图的关闭/固定事件；窗口系统关闭留给 prune 统一收口。
    fn handle_detached_panel_events(&mut self, cx: &mut AsyncApp) {
        let Some(view) = self.detached_panel.as_ref().map(|panel| panel.view.clone()) else {
            return;
        };
        let events = cx.update(|app| view.update(app, |view, _cx| view.take_events()));
        for event in events {
            match event {
                DetachedPanelEvent::PinChanged(pinned) => {
                    if let Some(panel) = self.detached_panel.as_mut() {
                        panel.pinned = pinned;
                    }
                }
                DetachedPanelEvent::CloseRequested => {
                    self.close_detached_panel(cx, true);
                    break;
                }
            }
        }
    }

    /// 读取面板当前实例/保存的调用链快照；不修改队列映射，供重建前保留祖先链。
    fn panel_invocation_chain_snapshot(
        &self,
        cx: &mut AsyncApp,
        host: &Entity<PanelHost>,
    ) -> Option<Vec<String>> {
        let (instance_id, stored) = cx.update(|app| {
            let panel = host.read(app);
            (
                panel.instance_id().map(str::to_owned),
                panel.invocation_chain(),
            )
        });
        let bound = instance_id.as_deref().and_then(|id| {
            self.integration
                .as_live_plugins()
                .map(|live| live.interaction_queue())
                .and_then(|queue| queue.instance_chain(id))
        });
        bound.or(stored)
    }

    /// 取回旧实例调用链并移除旧实例键；面板重试释放旧实例前调用，防止旧链滞留。
    fn take_panel_invocation_chain(
        &self,
        cx: &mut AsyncApp,
        host: &Entity<PanelHost>,
    ) -> Option<Vec<String>> {
        let (instance_id, stored) = cx.update(|app| {
            let panel = host.read(app);
            (
                panel.instance_id().map(str::to_owned),
                panel.invocation_chain(),
            )
        });
        let mut chain = stored;
        if let Some(live) = self.integration.as_live_plugins()
            && let Some(instance_id) = instance_id.as_deref()
            && let Some(bound) = live.interaction_queue().take_instance_chain(instance_id)
        {
            chain = Some(bound);
        }
        chain
    }

    /// 将调用链写回面板并在新实例已创建时绑定；实例尚未创建时保留在面板等待下次重试。
    fn apply_panel_invocation_chain(
        &self,
        cx: &mut AsyncApp,
        host: &Entity<PanelHost>,
        chain: Option<Vec<String>>,
    ) {
        let instance_id = cx.update(|app| {
            host.update(app, |panel, _| {
                panel.set_invocation_chain(chain.clone());
                panel.instance_id().map(str::to_owned)
            })
        });
        if let (Some(chain), Some(instance_id), Some(live)) =
            (chain, instance_id, self.integration.as_live_plugins())
        {
            live.interaction_queue()
                .bind_instance_chain(&instance_id, chain);
        }
    }

    /// 重新解析当前描述符并重试嵌入面板；重新加载仅对仍存活的 AppView 原地读盘。
    fn retry_embedded_panel(&mut self, cx: &mut AsyncApp, reload: bool) {
        let Some(host) = self.active_panel.as_ref().map(|panel| panel.entity.clone()) else {
            return;
        };
        if reload && cx.update(|app| host.read(app).can_reload()) {
            let _ = cx.update(|app| host.update(app, |host, cx| host.reload(cx)));
            return;
        }
        let Some(plugin_id) = self
            .active_panel
            .as_ref()
            .map(|panel| panel.plugin_id.clone())
        else {
            return;
        };
        let Some(engine) = self
            .integration
            .as_live_plugins()
            .and_then(|live| live.engine())
        else {
            return;
        };
        let runtime = engine.nsh_runtime().clone();
        let resolved = engine.resolve_descriptor(&plugin_id);
        match resolved {
            Ok(descriptor) => {
                let Some(window) = self.driver.window() else {
                    cx.update(|app| {
                        host.update(app, |host, cx| {
                            host.set_failure(
                                PanelFailureStage::Open,
                                "启动器窗口已关闭，无法重试面板",
                                cx,
                            )
                        })
                    });
                    return;
                };
                // 重试会先停止旧实例并换新 ID；取回旧链后无论成败都把链保留在面板，
                // 新实例创建成功时立即重新绑定，失败时等待用户下次重试而不是丢失祖先。
                let inherited_chain = self.take_panel_invocation_chain(cx, &host);
                let result = cx.update(|app| {
                    window.update(app, |_view, window, cx| {
                        host.update(cx, |host, cx| {
                            host.retry_open(runtime.clone(), descriptor.clone(), window, cx)
                        })
                    })
                });
                self.apply_panel_invocation_chain(cx, &host, inherited_chain);
                if let Err(error) = result {
                    cx.update(|app| {
                        host.update(app, |host, cx| {
                            host.set_failure(
                                PanelFailureStage::Open,
                                format!("启动器窗口更新失败：{error}"),
                                cx,
                            )
                        })
                    });
                }
            }
            Err(error) => {
                let message = format!("重新解析插件失败：{}（{}）", error.message(), error.code());
                cx.update(|app| {
                    host.update(app, |host, cx| {
                        host.record_external_failure(PanelFailureStage::Open, message, cx)
                    })
                });
            }
        }
    }

    /// 独立面板恢复与嵌入面板共用同一描述符/安全模式语义，但在独立窗口内重建视图。
    fn retry_detached_panel(&mut self, cx: &mut AsyncApp, reload: bool) {
        let Some((host, window, plugin_id)) = self
            .detached_panel
            .as_ref()
            .map(|panel| (panel.host.clone(), panel.window, panel.plugin_id.clone()))
        else {
            return;
        };
        if reload && cx.update(|app| host.read(app).can_reload()) {
            let _ = cx.update(|app| host.update(app, |host, cx| host.reload(cx)));
            return;
        }
        let Some(engine) = self
            .integration
            .as_live_plugins()
            .and_then(|live| live.engine())
        else {
            return;
        };
        let runtime = engine.nsh_runtime().clone();
        match engine.resolve_descriptor(&plugin_id) {
            Ok(descriptor) => {
                let inherited_chain = self.take_panel_invocation_chain(cx, &host);
                let result = cx.update(|app| {
                    window.update(app, |view, window, cx| {
                        let host = view.host();
                        let result = host.update(cx, |host, cx| {
                            host.retry_open(runtime.clone(), descriptor.clone(), window, cx)
                        });
                        cx.notify();
                        result
                    })
                });
                self.apply_panel_invocation_chain(cx, &host, inherited_chain);
                if let Err(error) = result {
                    cx.update(|app| {
                        host.update(app, |host, cx| {
                            host.set_failure(
                                PanelFailureStage::Open,
                                format!("独立面板窗口更新失败：{error}"),
                                cx,
                            )
                        })
                    });
                }
            }
            Err(error) => {
                let message = format!("重新解析插件失败：{}（{}）", error.message(), error.code());
                cx.update(|app| {
                    host.update(app, |host, cx| {
                        host.record_external_failure(PanelFailureStage::Open, message, cx)
                    })
                });
            }
        }
    }

    /// 在共享阻塞池禁用插件并在完成后回收面板/命令；同插件并发请求去重。
    fn disable_panel_plugin(&mut self, cx: &mut AsyncApp, plugin_id: &str) {
        if self.panel_disable_in_flight.contains(plugin_id) {
            return;
        }
        let Some(backend) = self
            .integration
            .as_live_plugins()
            .and_then(|live| live.center_backend())
        else {
            self.set_panel_plugin_failure(
                cx,
                plugin_id,
                PanelFailureStage::Disable,
                "插件中心后台尚未就绪，无法禁用插件".to_owned(),
            );
            return;
        };
        let Some(handle) = self.host.runtime_handle() else {
            self.set_panel_plugin_failure(
                cx,
                plugin_id,
                PanelFailureStage::Disable,
                "共享运行时不可用，无法禁用插件".to_owned(),
            );
            return;
        };
        self.panel_disable_in_flight.insert(plugin_id.to_owned());
        let plugin_id = plugin_id.to_owned();
        let generation = self.host_event_generation;
        let queue = Arc::clone(&self.host_events);
        let wake = Arc::clone(&self.wake_hook);
        handle.spawn_blocking(move || {
            let result = backend
                .disable_plugin(&plugin_id)
                .map(|_| ())
                .map_err(|error| error.to_string());
            queue
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .push_back(HostEvent::PanelDisableFinished {
                    generation,
                    plugin_id,
                    result,
                });
            wake();
        });
    }

    /// 把待处理分离请求落到真实窗口：安全时原地移动实体保留输入，否则按确认重建。
    async fn handle_panel_detach_request(
        &mut self,
        cx: &mut AsyncApp,
        request: PanelDetachRequest,
    ) {
        let Some(panel) = self.active_panel.as_ref() else {
            return;
        };
        let host = panel.entity.clone();
        let plugin_id = panel.plugin_id.clone();
        let command_id = panel.command_id.clone();
        let context = panel.context.clone();
        let command_title = panel.command_title.clone();
        let pinned = panel.pinned;
        let can_transfer =
            request == PanelDetachRequest::Auto && self.panel_can_transfer_in_place(cx);
        if request == PanelDetachRequest::Auto && !can_transfer {
            let reason = self.panel_detach_prompt_reason(cx, &host);
            if let Some(window) = self.driver.window() {
                cx.update(|app| {
                    let _ = window.update(app, |view, _window, cx| {
                        view.show_panel_detach_prompt(reason, cx);
                    });
                });
            }
            return;
        }
        let theme = self.theme;
        if can_transfer {
            let Some(panel) = self.active_panel.take() else {
                return;
            };
            self.hide_embedded_panel_view(cx);
            let detached_view = cx.update(|app| {
                app.new(|cx| {
                    DetachedPanelView::new(
                        panel.entity.clone(),
                        panel.plugin_name.clone(),
                        Some(panel.command_title.clone()),
                        panel.pinned,
                        theme,
                        cx,
                    )
                })
            });
            let bounds = Bounds::new(point(px(140.0), px(90.0)), size(px(920.0), px(620.0)));
            match open_detached_panel_window(
                cx,
                detached_view.clone(),
                bounds,
                panel.plugin_name.clone(),
                true,
                true,
            )
            .await
            {
                Ok(window) => {
                    self.detached_panel = Some(DetachedPanelState {
                        window,
                        view: detached_view,
                        host: panel.entity,
                        plugin_id: panel.plugin_id,
                        pinned: panel.pinned,
                    });
                }
                Err(error) => {
                    self.show_embedded_panel_view(
                        cx,
                        panel.entity.clone(),
                        panel.plugin_name.clone(),
                        Some(panel.command_title.clone()),
                        panel.pinned,
                    );
                    self.active_panel = Some(panel);
                    self.backend.report_host_error(
                        "host:panel",
                        "插件面板",
                        format!("独立打开失败：{error}"),
                    );
                }
            }
            return;
        }
        // 不能安全原位转移（错误/停止/IME 组合）时：确认后才用当前描述符在新窗口重建。
        let Some(engine) = self
            .integration
            .as_live_plugins()
            .and_then(|live| live.engine())
        else {
            return;
        };
        let descriptor = match engine.resolve_descriptor(&plugin_id) {
            Ok(descriptor) => descriptor,
            Err(error) => {
                let message = format!("重新解析插件失败：{}（{}）", error.message(), error.code());
                cx.update(|app| {
                    host.update(app, |host, cx| {
                        host.record_external_failure(PanelFailureStage::Open, message, cx)
                    })
                });
                return;
            }
        };
        let runtime = engine.nsh_runtime().clone();
        let launch = NshLaunch {
            command_id: command_id.clone(),
            context: context.clone(),
            locale: None,
            timeout_ms: None,
        };
        let options = PanelOpenOptions {
            appearance: if theme == ThemeKind::Dark {
                Appearance::Dark
            } else {
                Appearance::Light
            },
        };
        let resolved_title = descriptor.plugin_name.clone();
        let resolved_subtitle = descriptor
            .manifest
            .commands
            .iter()
            .find(|command| command.id.as_str() == command_id)
            .map(|command| command.title.clone())
            .unwrap_or_else(|| command_title.clone());
        // 强制重建前保留旧面板祖先链；旧实例仍存活到新窗口打开，因此这里只取快照，
        // 等新实例创建/失败后再绑定新键并移除旧键，避免失败时提前丢失循环防护。
        let inherited_chain = self.panel_invocation_chain_snapshot(cx, &host);
        let new_host = cx.update(|app| app.new(PanelHost::new));
        cx.update(|app| {
            new_host.update(app, |panel, _| {
                panel.set_invocation_chain(inherited_chain.clone());
            });
        });
        let detached_view = cx.update(|app| {
            app.new(|cx| {
                DetachedPanelView::new(
                    new_host.clone(),
                    resolved_title.clone(),
                    Some(resolved_subtitle.clone()),
                    pinned,
                    theme,
                    cx,
                )
            })
        });
        let bounds = Bounds::new(point(px(140.0), px(90.0)), size(px(920.0), px(620.0)));
        match open_detached_panel_window(
            cx,
            detached_view.clone(),
            bounds,
            resolved_title.clone(),
            true,
            true,
        )
        .await
        {
            Ok(window) => {
                let runtime_for_open = runtime.clone();
                let descriptor_for_open = descriptor.clone();
                let launch_for_open = launch.clone();
                let options_for_open = options.clone();
                let opened = cx.update(|app| {
                    window.update(app, |view, window, cx| {
                        let host = view.host();
                        let result = host.update(cx, |host, cx| {
                            host.open(
                                runtime_for_open,
                                descriptor_for_open,
                                launch_for_open,
                                options_for_open,
                                window,
                                cx,
                            )
                        });
                        cx.notify();
                        result
                    })
                });
                let open_failure = match &opened {
                    Ok(Ok(())) => None,
                    Ok(Err(error)) => Some(error.clone()),
                    Err(error) => Some(format!("独立面板窗口更新失败：{error}")),
                };
                if let Some(error) = open_failure {
                    // 新实例读取/校验失败时，原嵌入面板与输入必须保持存活；先停止失败
                    // 的新宿主、移除新窗口，再把原实体重新挂回启动器并显示错误卡。
                    cx.update(|app| {
                        new_host.update(app, |host, cx| host.stop(cx));
                    });
                    cx.update(|app| {
                        let _ = window.update(app, |_view, window, _cx| {
                            window.remove_window();
                        });
                    });
                    self.restore_embedded_after_detach_failure(cx);
                    self.backend.report_host_error(
                        "host:panel",
                        "插件面板",
                        format!("强制独立打开失败：{error}"),
                    );
                    return;
                }
                // 新实例创建成功后才迁移祖先链并停止旧实例；失败路径不会碰旧链与旧面板。
                self.apply_panel_invocation_chain(cx, &new_host, inherited_chain);
                if let Some(old) = self.active_panel.take() {
                    let _ = self.take_panel_invocation_chain(cx, &old.entity);
                    let old_host = old.entity.clone();
                    cx.update(|app| {
                        old_host.update(app, |host, cx| host.stop(cx));
                    });
                    self.hide_embedded_panel_view(cx);
                }
                self.detached_panel = Some(DetachedPanelState {
                    window,
                    view: detached_view,
                    host: new_host,
                    plugin_id,
                    pinned,
                });
            }
            Err(error) => {
                // 窗口创建失败同样保留原嵌入视图与输入，只报告可恢复错误卡。
                self.restore_embedded_after_detach_failure(cx);
                self.backend.report_host_error(
                    "host:panel",
                    "插件面板",
                    format!("强制独立打开失败：{error}"),
                );
            }
        }
    }

    /// 在真实启动器窗口内创建并嵌入 NSH 面板；实例失败也保留错误页供恢复。
    fn open_panel_now(
        &mut self,
        cx: &mut AsyncApp,
        request: &PendingPanelRequest,
    ) -> Result<(Entity<PanelHost>, String, String), String> {
        let engine = self
            .integration
            .as_live_plugins()
            .and_then(|live| live.engine())
            .ok_or_else(|| "插件宿主引擎尚未就绪".to_owned())?;
        let runtime = engine.nsh_runtime().clone();
        let resolved = engine.resolve_descriptor(&request.plugin_id);
        let plugin_id = request.plugin_id.clone();
        let command_id = request.command_id.clone();
        let launch = NshLaunch {
            command_id: command_id.clone(),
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
        let result = cx.update(|app| {
            window_handle.update(
                app,
                |view, window, cx| -> Result<(Entity<PanelHost>, String, String), String> {
                    let host = cx.new(PanelHost::new);
                    match resolved {
                        Ok(descriptor) => {
                            let command_title = descriptor
                                .manifest
                                .commands
                                .iter()
                                .find(|command| command.id.as_str() == command_id)
                                .map(|command| command.title.clone())
                                .unwrap_or_else(|| command_id.clone());
                            let plugin_name = descriptor.plugin_name.clone();
                            let _ = host.update(cx, |host, cx| {
                                host.open(
                                    runtime.clone(),
                                    descriptor.clone(),
                                    launch.clone(),
                                    options.clone(),
                                    window,
                                    cx,
                                )
                            });
                            install_panel_view(
                                view,
                                window,
                                cx,
                                host.clone(),
                                plugin_name.clone(),
                                Some(command_title.clone()),
                            );
                            Ok((host, plugin_name, command_title))
                        }
                        Err(error) => {
                            let message =
                                format!("插件不可用：{}（{}）", error.message(), error.code());
                            let plugin_name = plugin_id.clone();
                            let command_title = command_id.clone();
                            host.update(cx, |host, cx| {
                                host.mark_unavailable(
                                    PanelUnavailable {
                                        runtime: Some(runtime.clone()),
                                        plugin_id: plugin_id.clone(),
                                        command_id: command_id.clone(),
                                        launch: launch.clone(),
                                        options: options.clone(),
                                        message,
                                    },
                                    cx,
                                )
                            });
                            install_panel_view(
                                view,
                                window,
                                cx,
                                host.clone(),
                                plugin_name.clone(),
                                Some(command_title.clone()),
                            );
                            Ok((host, plugin_name, command_title))
                        }
                    }
                },
            )
        });
        match result {
            Ok(Ok(opened)) => Ok(opened),
            Ok(Err(reason)) => Err(reason),
            Err(error) => Err(format!("启动器窗口更新失败：{error}")),
        }
    }

    /// 窗口可用时把待处理面板动作落到真实窗口，并把成功/失败回写启动器历史与错误卡。
    fn try_open_pending_panel(&mut self, cx: &mut AsyncApp) {
        // 粘贴交接隐藏期间延迟打开面板，避免恢复/重显旧目标前抢走前台或重建窗口。
        if self.paste_handoff_active() || self.driver.window().is_none() {
            return;
        }
        let Some(request) = self.pending_panel.take() else {
            return;
        };
        let open_result = self.open_panel_now(cx, &request);
        let PendingPanelRequest {
            plugin_id,
            command_id,
            context,
            done,
            invocation_chain,
        } = request;
        match open_result {
            Ok((entity, plugin_name, command_title)) => {
                if let Some(previous) = self.active_panel.take() {
                    if let Some(previous_id) =
                        cx.update(|app| previous.entity.read(app).instance_id().map(str::to_owned))
                        && let Some(live) = self.integration.as_live_plugins()
                    {
                        live.interaction_queue()
                            .release_instance_chain(&previous_id);
                    }
                    let previous_host = previous.entity.clone();
                    cx.update(|app| {
                        previous_host.update(app, |host, cx| host.stop(cx));
                    });
                }
                let error = cx.update(|app| entity.read(app).error().map(str::to_owned));
                let host_for_chain = entity.clone();
                self.active_panel = Some(ActivePanel {
                    entity,
                    plugin_id,
                    command_id,
                    context,
                    plugin_name: plugin_name.clone(),
                    command_title,
                    pinned: false,
                });
                // 即使首次实例创建失败也把链保存在错误面板上，后续重试可继续迁移；
                // 实例存在时同步绑定到新实例 ID，保持 B → 祖先冲突检测。
                self.apply_panel_invocation_chain(cx, &host_for_chain, invocation_chain);
                match error {
                    Some(reason) => done(PluginCallResult::Failed {
                        title: Some(plugin_name),
                        reason: format!("打开插件面板失败：{reason}"),
                    }),
                    None => done(PluginCallResult::Completed {
                        hide_for_launch: false,
                    }),
                }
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
        self.pending_panel_detach = None;
        if self
            .pending_detach_interaction
            .as_ref()
            .is_some_and(|(plugin_id, _)| {
                self.active_panel
                    .as_ref()
                    .is_some_and(|panel| panel.plugin_id == *plugin_id)
            })
        {
            self.pending_detach_interaction = None;
        }
        let Some(panel) = self.active_panel.take() else {
            return;
        };
        if let Some(live) = self.integration.as_live_plugins() {
            live.cancel_interactions_for_plugin(&panel.plugin_id);
        }
        let entity = panel.entity.clone();
        cx.update(|app| {
            entity.update(app, |host, cx| host.stop(cx));
        });
        self.hide_embedded_panel_view(cx);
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
        // 退出前先回绝/取消等待主线程的交接并清目标、未签发图片暂存，确保后台引擎
        // 命令线程可立即收尾后再进入窗口与宿主清理，不悬挂到队列超时。
        self.shutdown_paste_handoff();
        if let Some(live) = self.integration.as_live_plugins() {
            live.clear_staged_clipboard();
        }
        self.backend.cancel_work();
        self.integration.cancel_instant();
        if let Some(live) = self.integration.as_live_plugins() {
            let queue = live.interaction_queue();
            queue.cancel_all();
            queue.clear_instance_chains();
        }
        if let Some(pending) = self.pending_panel.take() {
            (pending.done)(PluginCallResult::Failed {
                title: None,
                reason: "会话正在退出，取消尚未打开的插件面板".to_owned(),
            });
        }
        self.pending_panel_detach = None;
        self.pending_detach_interaction = None;
        self.close_panel(cx);
        self.close_detached_panel(cx, false);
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

/// 把面板实体绑定到启动器面板外壳，并安装真实 AppView 的 Esc 组合态探针与焦点恢复回调。
///
/// 成功打开、原位分离失败恢复与重试共用同一绑定，避免焦点回调或探针指向已被替换的旧实体。
fn install_panel_view(
    view: &mut LauncherView,
    window: &mut gpui_kit::Window,
    cx: &mut gpui_kit::Context<LauncherView>,
    host: Entity<PanelHost>,
    title: String,
    subtitle: Option<String>,
) {
    view.show_panel(title, subtitle, host.clone().into(), cx);
    let host_for_probe = host.clone();
    view.set_panel_composition_probe(Arc::new(move |window, app| {
        host_for_probe.update(app, |host, cx| host.has_ime_composition(window, cx))
    }));
    let host_for_focus = host;
    view.set_panel_focus_restorer(move |window, app| {
        host_for_focus.update(app, |host, cx| host.focus_app(window, cx))
    });
    let _ = view.focus_active_input(window, cx);
}

/// 恢复启动器输入时不干扰插件面板、上下文、浮层或输入法，且不为空查询派发操作。
fn should_select_reopened_query(controller: &LauncherController, panel_active: bool) -> bool {
    !panel_active
        && controller.context().is_none()
        && !controller.overlay_open()
        && !controller.is_composing()
        && !controller.query().is_empty()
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
    use super::{
        LauncherRuntime, host_event_is_current, merge_pending_center_query, open_file_retry_delay,
    };
    use std::time::Duration;

    /// 重开后仅普通查询可全选；输入法组合和面板均保留各自输入状态。
    #[test]
    fn reopen_query_selection_preserves_input_exceptions() {
        use runba_launcher_view::LauncherData;
        use runba_launcher_view::controller::{KeyChord, LauncherController, LauncherOptions};
        let mut controller =
            LauncherController::new(LauncherData::default(), LauncherOptions::default());
        assert!(!super::should_select_reopened_query(&controller, false));
        controller.set_query_text("微信");
        assert!(super::should_select_reopened_query(&controller, false));
        assert!(!super::should_select_reopened_query(&controller, true));
        assert!(controller.open_brand_menu());
        assert!(!super::should_select_reopened_query(&controller, false));
        controller.close_brand_menu();
        assert!(controller.handle_key(&KeyChord::plain("a").ctrl()));
        assert_eq!(controller.text_selection(), 0.."微信".len());
        assert!(controller.ime_replace_text(None, "wx"));
        assert_eq!(controller.query(), "wx");
        assert!(controller.ime_replace_and_mark(None, "ni", None));
        assert!(!super::should_select_reopened_query(&controller, false));
    }

    /// 插件中心准备期间的新关键词覆盖旧值，无关键词请求不得清掉已携带的查询词。
    #[test]
    fn pending_center_query_keeps_latest_keyword() {
        assert_eq!(
            merge_pending_center_query(Some("wx".to_owned()), Some("json".to_owned())),
            Some("json".to_owned())
        );
        assert_eq!(
            merge_pending_center_query(Some("wx".to_owned()), None),
            Some("wx".to_owned())
        );
        assert_eq!(
            merge_pending_center_query(None, Some("json".to_owned())),
            Some("json".to_owned())
        );
        assert_eq!(merge_pending_center_query(None, None), None);
    }

    /// 打开包失败退避必须按指数增长并有上限，避免共享句柄/窗口创建持续失败时热循环。
    #[test]
    fn open_file_retry_delay_is_exponential_and_bounded() {
        assert_eq!(open_file_retry_delay(1), Duration::from_millis(200));
        assert_eq!(open_file_retry_delay(2), Duration::from_millis(400));
        assert_eq!(open_file_retry_delay(3), Duration::from_millis(800));
        assert_eq!(open_file_retry_delay(4), Duration::from_millis(1600));
        assert_eq!(open_file_retry_delay(5), Duration::from_millis(2000));
        assert_eq!(open_file_retry_delay(u32::MAX), Duration::from_millis(2000));
    }

    /// 恢复会推进代次，旧代次的 CenterReady/SettingsReady 必须被判为过期而丢弃。
    #[test]
    fn stale_host_event_generation_is_rejected() {
        assert!(host_event_is_current(3, 3));
        assert!(!host_event_is_current(2, 3));
        assert!(!host_event_is_current(4, 3));
    }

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
