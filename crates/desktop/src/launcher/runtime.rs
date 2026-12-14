// @author kongweiguang

//! GPUI 主线程会话：把 P05 平台运行时、P09 窗口驱动与真实启动器后端接到同一
//! 事件循环。所有 UI 操作只在 GPUI 主线程执行；后台任务使用 `DesktopHost` 的
//! 共享 Tokio 运行时，通过后端消息队列回到主线程，避免跨线程触碰窗口/实体。

use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use gpui_kit::{App, AsyncApp, Entity, Subscription, WindowHandle};
use runba_app_index::{IndexConfig, OpenReport};
use runba_infrastructure::StoragePaths;
use runba_launcher_view::adapter::{GpuiLauncherDriver, LauncherUiBridge};
use runba_launcher_view::{
    LauncherData, LauncherEvent, LauncherItem, LauncherOptions, LauncherView, SearchOutcome,
    ThemeKind,
};
#[cfg(windows)]
use runba_platform::windows::PlatformRuntime;
use runba_platform::{CleanupReport, SessionConfig, SessionStatus};

use crate::{BootOptions, DesktopHost};

use super::backend::{HostShell, LauncherBackend, ViewUpdate};
use super::integration::PluginIntegration;
use super::state::LauncherPersistedState;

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
}

/// 运行中的桌面启动器会话；拥有共享运行时、平台会话、GPUI 驱动和后端状态。
pub struct LauncherRuntime {
    host: DesktopHost,
    platform: Box<dyn RuntimeHost>,
    driver: GpuiLauncherDriver,
    backend: LauncherBackend,
    events: Arc<Mutex<VecDeque<LauncherEvent>>>,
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
        let backend = LauncherBackend::new(
            handle,
            options.storage_paths,
            options.index_config,
            refresh_interval,
            options.show_when_ready,
            options.integration,
        );
        Ok(Self {
            host,
            platform,
            driver,
            backend,
            events,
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

    /// 主循环单次 tick：平台泵 → 视图事件 → 后台消息 → 平台通知 → 窗口驱动。
    ///
    /// 顺序保证显示/隐藏意图在同一次循环内落到真实窗口，外部 IPC 请求也能在
    /// 同一线程被处理；主循环每 16ms 调用并在退出请求后走 `shutdown`。
    pub async fn tick(&mut self, cx: &mut AsyncApp) -> Result<LauncherTick, String> {
        if self.platform.poll_events()? {
            self.quit_requested = true;
        }
        let events: Vec<LauncherEvent> = {
            let mut guard = self
                .events
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            guard.drain(..).collect()
        };
        let messages = self.backend.take_messages();
        {
            let shell = self.platform.as_shell();
            for event in events {
                self.backend.handle_event(event, shell);
            }
            for message in messages {
                self.backend.handle_message(message, shell);
            }
            self.backend.sync_session_state(shell);
        }
        let updates = self.backend.take_view_updates();
        self.apply_view_updates(cx, updates);
        self.driver.tick(cx).await;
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
                        ViewUpdate::ContextMatches(items) => view.set_context_matches(items, cx),
                    }
                }
            });
        });
    }

    /// 幂等退出：取消查询/刷新、flush 持久化、关闭平台资源与共享宿主，最后关窗并退出 GPUI。
    ///
    /// flush 在共享 Tokio 运行时仍存活时完成，保证最后一次固定/别名/历史变更真正落盘；
    /// 平台清理先于 GPUI 窗口销毁，确保托盘/热键/IPC 与窗口状态一致回收。
    pub async fn shutdown(&mut self, cx: &mut AsyncApp) -> LauncherShutdown {
        if let Some(last) = &self.last_shutdown {
            return last.clone();
        }
        let status = self.platform.status();
        self.backend.cancel_work();
        self.backend.flush_persistence();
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
