// @author kongweiguang

//! 会话主循环：单实例、IPC 请求处理、可见状态、菜单更新与焦点恢复编排。

use std::collections::BTreeSet;
use std::fs;
use std::io::{ErrorKind, Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::fs::MetadataExt;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use crate::open_file::{MAX_PENDING_OPEN_FILES, validate_open_file_path};
use crate::session::{
    HotkeyState, HotkeyStatus, SessionRequest, SessionResponse, SessionStatus, TrayStatus,
};

use super::desktop::{
    self, DEFAULT_WINDOW_HEIGHT, DEFAULT_WINDOW_WIDTH, DesktopSession, FocusTarget, WindowPlacement,
};
use super::ipc;
use super::menu;
use super::native::{HotkeyReport, NativeEvent, NativeReport, NativeRuntime, TrayReport};
use super::paths::{self, LockFailure, RuntimePaths};
use super::shortcut::{self, ShortcutStatus};
use super::wake::{FdWatcher, WakeHandle, WatchTarget};

/// 会话启动可选项；默认启动即显示窗口，与共享 `SessionConfig::show_on_start` 一致。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SessionOptions {
    pub show_on_start: bool,
    /// 是否由同线程 GPUI 主循环托管 AppKit 事件；macOS 嵌入时跳过 `MacNative`
    /// 自己的 AppKit/Carbon 事件泵，避免从 GPUI/winit 事件队列抢走鼠标键盘事件。
    pub embed_in_gpui: bool,
}

impl Default for SessionOptions {
    /// 默认前台启动显示窗口，隐藏登录自启用调用方显式覆盖该项。
    fn default() -> Self {
        Self {
            show_on_start: true,
            embed_in_gpui: false,
        }
    }
}

/// 一次非阻塞平台会话轮询的结果。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UnixSessionPoll {
    /// 本 tick 没有请求或原生事件。
    Idle,
    /// 显隐/菜单/快捷键状态发生变化或处理了 IPC 请求。
    Changed,
    /// 收到托盘、原生菜单、IPC 或显式退出请求；由调用方执行清理。
    QuitRequested,
}

/// 启动 Unix 会话的结果：可能转发给已有实例，或返回可逐步驱动的会话句柄。
pub enum UnixSessionStart {
    /// 已有同 profile 实例，已转发 `show` 或打开插件包请求；调用方正常退出即可。
    Forwarded,
    /// 本进程成为主实例，持有可逐步 `poll` 的会话。
    Started(Box<UnixSession>),
}

/// 可在主线程逐步驱动的 Unix 平台会话。
///
/// 与阻塞式 `run_session_with_ui_options` 共用同一套单实例锁、IPC、原生托盘/
/// 热键和 `SessionUi` 状态机；GPUI 组合根在主线程创建它（满足 macOS AppKit/
/// Carbon 主线程约束），每个前台 tick 调用 `poll`，退出时调用 `shutdown`。
/// `listener`/`socket_guard`/`lock` 用 `Option` 持有，便于 `poll` 暂时取出监听器
/// 处理连接同时仍能安全清理与 Drop 兜底。
pub struct UnixSession {
    listener: Option<UnixListener>,
    socket_guard: Option<ipc::SocketGuard>,
    lock: Option<paths::SessionLock>,
    session: Session<Box<dyn SessionUi>>,
    wake: WakeHandle,
    ipc_watcher: Option<FdWatcher>,
    shutdown_done: bool,
}

impl UnixSession {
    /// 解析运行目录并启动主实例；已有同 profile 实例时转发显示请求并返回 Forwarded。
    pub fn start(
        profile: &str,
        shortcut: &str,
        options: SessionOptions,
        ui: Box<dyn SessionUi>,
    ) -> Result<UnixSessionStart, String> {
        Self::start_with_open_file(
            profile,
            shortcut,
            options,
            ui,
            None,
            env!("CARGO_PKG_VERSION").to_owned(),
        )
    }

    /// 桌面组合根启动入口：可附带首个 `.runba` 路径和桌面产品版本号。
    ///
    /// 首次启动把路径并入会话待处理队列，已有实例则通过 IPC 转发而不是只转发 show；
    /// 同时收集 macOS Finder 在启动前暂存的打开事件，确保不能只依赖 argv。
    pub fn start_with_open_file(
        profile: &str,
        shortcut: &str,
        options: SessionOptions,
        ui: Box<dyn SessionUi>,
        initial_open_file: Option<PathBuf>,
        product_version: impl Into<String>,
    ) -> Result<UnixSessionStart, String> {
        paths::validate_profile(profile)?;
        let mode = desktop::detect_session();
        let paths = paths::prepare(profile, mode)?;
        Self::start_with_paths_and_open_file(
            paths,
            mode,
            shortcut,
            options,
            ui,
            initial_open_file,
            product_version.into(),
        )
    }

    /// 使用已准备路径启动主实例；供 CLI/GPUI 与隔离测试复用同一初始化与清理路径。
    pub(crate) fn start_with_paths(
        paths: RuntimePaths,
        mode: DesktopSession,
        shortcut: &str,
        options: SessionOptions,
        ui: Box<dyn SessionUi>,
    ) -> Result<UnixSessionStart, String> {
        Self::start_with_paths_and_open_file(
            paths,
            mode,
            shortcut,
            options,
            ui,
            None,
            env!("CARGO_PKG_VERSION").to_owned(),
        )
    }

    /// 启动主实例并把 argv 与系统打开事件中的 `.runba` 路径一并带入会话或转发。
    fn start_with_paths_and_open_file(
        paths: RuntimePaths,
        mode: DesktopSession,
        shortcut: &str,
        options: SessionOptions,
        ui: Box<dyn SessionUi>,
        initial_open_file: Option<PathBuf>,
        product_version: String,
    ) -> Result<UnixSessionStart, String> {
        let spec = shortcut::parse_spec(shortcut, mode)?;
        let status = shortcut::status_from_spec(&spec, mode);
        let mut pending_initial = Vec::new();
        if let Some(path) = initial_open_file {
            // 显式 argv 路径失效时直接失败，不能静默启动一个没有任务的会话。
            pending_initial.push(validate_open_file_path(&path)?);
        }
        for path in super::native::take_platform_open_files() {
            match validate_open_file_path(&path) {
                Ok(path) => {
                    if pending_initial.len() < MAX_PENDING_OPEN_FILES
                        && !pending_initial.contains(&path)
                    {
                        pending_initial.push(path);
                    }
                }
                Err(error) => {
                    eprintln!("Runba：忽略无效的系统文件打开请求：{error}");
                }
            }
        }
        let lock = {
            let deadline = Instant::now() + START_LOCK_WAIT;
            loop {
                match paths::acquire_session_lock(&paths.lock_path, paths.uid) {
                    Ok(lock) => break lock,
                    Err(LockFailure::AlreadyRunning) => {
                        let forward = if pending_initial.is_empty() {
                            client_with_paths(&paths, "show")
                        } else {
                            forward_open_files_with_paths(&paths, &pending_initial)
                        };
                        match forward {
                            Ok(()) => return Ok(UnixSessionStart::Forwarded),
                            Err(error) => {
                                if Instant::now() >= deadline {
                                    // 转发请求可能阻塞到旧会话关闭；返回前再抢一次锁，避免错过刚释放的锁。
                                    match paths::acquire_session_lock(&paths.lock_path, paths.uid) {
                                        Ok(lock) => break lock,
                                        Err(LockFailure::AlreadyRunning) => {
                                            let action = if pending_initial.is_empty() {
                                                "显示请求"
                                            } else {
                                                "打开插件包请求"
                                            };
                                            return Err(format!(
                                                "已有运行中的 Runba 实例（profile={}），但转发{action}失败：{error}",
                                                paths.profile_label
                                            ));
                                        }
                                        Err(LockFailure::Error(lock_error)) => {
                                            return Err(lock_error);
                                        }
                                    }
                                }
                                if !pending_initial.is_empty()
                                    && !is_retryable_forward_error(&error)
                                {
                                    return Err(format!(
                                        "已有运行中的 Runba 实例（profile={}），但拒绝打开插件包请求：{error}",
                                        paths.profile_label
                                    ));
                                }
                                std::thread::sleep(START_LOCK_POLL);
                            }
                        }
                    }
                    Err(LockFailure::Error(error)) => return Err(error),
                }
            }
        };
        let (listener, mut socket_guard) = ipc::bind_listener(&paths.socket_path, paths.uid)?;
        let initial_menu = menu::menu_entries(false, &status);
        let wake = WakeHandle::new();
        let (native, native_report) = NativeRuntime::start(
            mode,
            &spec,
            &paths.profile_label,
            &initial_menu,
            options.embed_in_gpui,
            wake.clone(),
        );
        let mut session = Session {
            ui,
            status,
            mode,
            profile: paths.profile_label.clone(),
            version: product_version,
            visible: false,
            focus_target: None,
            notices: BTreeSet::new(),
            native,
            quit_requested: false,
            pending_clients: Vec::new(),
            item_shortcuts: Vec::new(),
            item_triggers: Vec::new(),
            pending_open_files: pending_initial,
        };
        session.apply_native_report(native_report);
        session.publish_menu();
        for line in &session.status.instructions {
            eprintln!("Runba：{line}");
        }
        if options.show_on_start
            && let Err(error) = session.show_window()
        {
            session.ui.quit();
            session.native.shutdown();
            drop(listener);
            let cleanup = socket_guard.remove();
            return Err(match cleanup {
                Ok(()) => error,
                Err(cleanup_error) => format!("{error}；清理失败：{cleanup_error}"),
            });
        }
        let ipc_watcher =
            match FdWatcher::spawn("runba-ipc-wake", listener.as_raw_fd(), wake.clone()) {
                Ok(watcher) => Some(watcher),
                Err(error) => {
                    eprintln!("Runba：IPC 唤醒线程启动失败，回退定时轮询：{error}");
                    None
                }
            };
        Ok(UnixSessionStart::Started(Box::new(Self {
            listener: Some(listener),
            socket_guard: Some(socket_guard),
            lock: Some(lock),
            session,
            wake,
            ipc_watcher,
            shutdown_done: false,
        })))
    }

    /// 非阻塞推进一次会话：处理原生事件、Socket IPC 与原生快捷键状态。
    pub fn poll(&mut self) -> Result<UnixSessionPoll, String> {
        if self.shutdown_done || self.session.quit_requested {
            return Ok(UnixSessionPoll::QuitRequested);
        }
        let listener = self.listener.take();
        let result = self.session.poll_once(listener.as_ref());
        self.listener = listener;
        if !self.session.quit_requested {
            self.refresh_ipc_watcher();
            self.session.rearm_native_wake();
        }
        result
    }

    /// 把监听套接字与所有待处理连接的最新读写方向同步给 IPC 监视线程。
    ///
    /// 已接受但尚未收到完整请求的连接必须继续被 `poll(2)` 监视可读，否则客户端延迟写入
    /// 不会唤醒主循环，连接会在 1 秒兜底定时器醒来后被误判超时；写回执阻塞时改监视可写。
    fn refresh_ipc_watcher(&mut self) {
        let mut targets = Vec::with_capacity(1 + self.session.pending_clients.len());
        if let Some(listener) = &self.listener {
            targets.push(WatchTarget::readable(listener.as_raw_fd()));
        }
        for client in &self.session.pending_clients {
            if client.output.is_empty() {
                targets.push(WatchTarget::readable(client.stream.as_raw_fd()));
            } else {
                targets.push(WatchTarget::writable(client.stream.as_raw_fd()));
            }
        }
        if let Some(watcher) = &mut self.ipc_watcher {
            watcher.update(&targets);
        }
    }

    /// 安装主循环唤醒回调；供 `RuntimeHost::set_wake_notifier` 接入 GPUI Notify。
    ///
    /// 安装时立即唤醒一次以处理安装前已就绪的 IPC/X11/托盘事件；回调不得阻塞。
    pub fn set_wake_notifier(&mut self, wake: Arc<dyn Fn() + Send + Sync>) {
        self.wake.install(wake);
    }

    /// 编程式显示窗口并走同一平台定位/焦点捕获/菜单发布路径。
    pub fn show_window(&mut self) -> Result<bool, String> {
        self.session.show_window()
    }

    /// 编程式隐藏窗口并恢复捕获焦点。
    pub fn hide_window(&mut self) -> Result<bool, String> {
        self.session.hide_window()
    }

    /// 应用启动成功后隐藏但不恢复旧前台窗口，把焦点留给目标应用。
    pub fn hide_for_launch(&mut self) -> Result<bool, String> {
        self.session.hide_for_launch()
    }

    /// 请求退出会话；下一次 `poll` 返回 QuitRequested。
    pub fn request_quit(&mut self) {
        self.session.quit_requested = true;
    }

    /// 当前逻辑可见性（由会话平台状态持有，不依赖 UI 回调完成）。
    pub fn visible(&self) -> bool {
        self.session.visible
    }

    /// 当前原生快捷键/托盘/Portal 状态快照。
    pub fn shortcut_status(&self) -> &ShortcutStatus {
        &self.session.status
    }

    /// 返回共享设置模型可回读的请求/生效快捷键规范标签；平台显示名（Option/Command）不直接外泄。
    pub fn shared_shortcut_labels(&self) -> (String, Option<String>) {
        let requested = self.session.status.shared_requested_label();
        let active = if self.session.status.native_registration {
            self.session.status.shared_active_label()
        } else {
            None
        };
        (requested, active)
    }

    /// 事务式改绑全局快捷键；由 `UnixHostShell::rebind` 调用，失败不改变旧状态和菜单。
    pub fn rebind_shortcut(&mut self, shortcut: &str) -> Result<(), String> {
        self.session.rebind_shortcut(shortcut)
    }

    /// 事务式替换独立条目快捷键；输入使用共享规范写法，成功回读也保存共享规范写法。
    pub fn set_item_shortcuts(&mut self, bindings: &[(String, String)]) -> Result<(), String> {
        self.session.set_item_shortcuts(bindings)
    }

    /// 当前已注册独立快捷键的共享规范标签快照，供设置回读与回归测试使用。
    pub fn item_shortcuts(&self) -> Vec<(String, String)> {
        self.session.native.item_shortcuts()
    }

    /// 取出独立条目快捷键触发的条目 ID；供桌面主线程在下一 tick 执行对应条目。
    pub fn take_item_triggers(&mut self) -> Vec<String> {
        std::mem::take(&mut self.session.item_triggers)
    }

    /// 把本地 `.runba` 路径加入待处理队列；调用方负责在消费前复核文件仍然有效。
    pub fn queue_open_file(&mut self, path: PathBuf) {
        if self.session.pending_open_files.len() < MAX_PENDING_OPEN_FILES {
            self.session.pending_open_files.push(path);
        }
    }

    /// 取出待处理打开文件；供桌面运行时进入同一预检/确认链路。
    pub fn take_open_files(&mut self) -> Vec<PathBuf> {
        std::mem::take(&mut self.session.pending_open_files)
    }

    /// 当前会话状态快照；供 CLI `status` 与桌面后端共享同一字段形状。
    pub fn status_snapshot(&self) -> SessionStatus {
        self.session.status_snapshot()
    }

    /// 阻塞轮询循环；仅供 `run_session_with_ui_options` 与旧测试使用。
    ///
    /// 通过 Condvar 等待后台 fd 监视线程/原生回调唤醒，保留 1 秒兜底超时，不再固定 10ms 轮询。
    pub(crate) fn run_blocking(&mut self) -> Result<(), String> {
        let signal = Arc::new((Mutex::new(false), Condvar::new()));
        let wake_signal = Arc::clone(&signal);
        self.wake.install(Arc::new(move || {
            let (lock, cvar) = &*wake_signal;
            let mut ready = lock.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
            *ready = true;
            cvar.notify_all();
        }));
        while !self.session.quit_requested {
            let _ = self.poll()?;
            if self.session.quit_requested {
                break;
            }
            let (lock, cvar) = &*signal;
            let mut ready = lock.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
            if !*ready {
                let (guard, _) = cvar
                    .wait_timeout(ready, Duration::from_secs(1))
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                ready = guard;
            }
            *ready = false;
        }
        Ok(())
    }

    /// 显式退出清理：停止监视线程并关闭待处理 IPC 连接、隐藏/恢复焦点、通知 UI/原生资源、删除套接字并释放单实例锁。
    pub fn shutdown(&mut self) -> Result<(), String> {
        if self.shutdown_done {
            return Ok(());
        }
        self.shutdown_done = true;
        if let Some(mut watcher) = self.ipc_watcher.take() {
            watcher.stop();
        }
        self.session.pending_clients.clear();
        self.session.shutdown_ui();
        self.session.native.shutdown();
        self.listener.take();
        let socket_result = self
            .socket_guard
            .take()
            .map(|mut guard| guard.remove())
            .unwrap_or(Ok(()));
        self.lock.take();
        socket_result
    }
}

impl Drop for UnixSession {
    /// 异常路径兜底停止监视线程、关闭待处理连接、隐藏窗口/通知 UI 并清理套接字，避免遗留焦点或假在线端点。
    fn drop(&mut self) {
        if !self.shutdown_done {
            self.shutdown_done = true;
            if let Some(mut watcher) = self.ipc_watcher.take() {
                watcher.stop();
            }
            self.session.pending_clients.clear();
            self.session.shutdown_ui();
            self.session.native.shutdown();
            if let Some(mut guard) = self.socket_guard.take() {
                let _ = guard.remove();
            }
        }
    }
}

/// 会话与界面之间的接线抽象：P09 用通道代理实现它，把事件投递到 GPUI 前台线程。
///
/// 方法在平台会话线程调用，实现必须快速返回，不能阻塞等待界面线程；`show`
/// 返回 `Ok` 只表示请求已交给界面层，默认无窗口实现只维护逻辑可见状态。
pub trait SessionUi: Send + 'static {
    /// 显示启动器窗口；`placement.monitor` 为空时应由界面/合成器自行选择位置。
    fn show(&mut self, placement: &WindowPlacement) -> Result<(), String>;

    /// 隐藏启动器窗口；若平台层同时负责焦点恢复，会在调用后恢复之前捕获的应用。
    fn hide(&mut self) -> Result<(), String>;

    /// 更新原生菜单/托盘模型；默认忽略，由 P09 覆写以渲染实际菜单项。
    fn update_menu(&mut self, _items: &[menu::MenuEntry]) {}

    /// 会话退出前通知界面事件循环关闭；默认忽略。
    fn quit(&mut self) {}

    /// 是否由平台层在显示前捕获、隐藏后恢复其他应用焦点；默认开启，代理可关闭。
    fn manages_focus(&self) -> bool {
        true
    }
}

/// 默认无窗口 UI：只维护逻辑显隐并明确提示 P09 尚未接线，不冒充真实窗口。
pub(crate) struct HeadlessUi {
    announced: bool,
}

impl HeadlessUi {
    /// 创建尚未向用户提示过的无窗口 UI。
    pub(crate) fn new() -> Self {
        Self { announced: false }
    }
}

impl SessionUi for Box<dyn SessionUi> {
    /// 转发显示到内部代理，保持 trait object 与泛型会话路径共用同一状态机。
    fn show(&mut self, placement: &WindowPlacement) -> Result<(), String> {
        self.as_mut().show(placement)
    }

    /// 转发隐藏到内部代理。
    fn hide(&mut self) -> Result<(), String> {
        self.as_mut().hide()
    }

    /// 转发菜单快照。
    fn update_menu(&mut self, items: &[menu::MenuEntry]) {
        self.as_mut().update_menu(items);
    }

    /// 转发退出通知。
    fn quit(&mut self) {
        self.as_mut().quit();
    }

    /// 透传焦点管理策略，保留代理对平台焦点恢复的选择。
    fn manages_focus(&self) -> bool {
        self.as_ref().manages_focus()
    }
}

impl SessionUi for HeadlessUi {
    /// 无窗口模式仅记录受理结果；首次调用时说明未渲染窗口，避免把状态切换误当实机验收。
    fn show(&mut self, placement: &WindowPlacement) -> Result<(), String> {
        if !self.announced {
            eprintln!(
                "Runba：P09 窗口尚未接线，start/toggle 仅更新会话可见状态（请求位置 x={} y={}，{}x{}）。",
                placement.x, placement.y, placement.width, placement.height
            );
            self.announced = true;
        }
        Ok(())
    }

    /// 无窗口模式没有需要隐藏的原生窗口。
    fn hide(&mut self) -> Result<(), String> {
        Ok(())
    }

    /// 无窗口模式不控制系统焦点，避免普通 IPC 测试抢走用户当前应用。
    fn manages_focus(&self) -> bool {
        false
    }
}

/// 解析命令并驱动对应会话路径；所有命令共享 profile 校验与 IPC 协议。
///
/// 先校验 profile 与命令再触碰文件系统，使非法参数不会创建目录；语义与 Windows
/// 入口保持一致：`start` 重复启动转发显示并成功，`toggle` 无实例报错，
/// `quit` 无实例幂等成功。
pub(crate) fn execute<U: SessionUi>(
    command: &str,
    profile: &str,
    shortcut: &str,
    options: SessionOptions,
    ui: U,
) -> Result<(), String> {
    paths::validate_profile(profile)?;
    match command {
        "start" => {
            let mode = desktop::detect_session();
            let paths = paths::prepare(profile, mode)?;
            match UnixSession::start_with_paths(paths, mode, shortcut, options, Box::new(ui))? {
                UnixSessionStart::Forwarded => Ok(()),
                UnixSessionStart::Started(mut session) => {
                    let loop_result = session.run_blocking();
                    let cleanup_result = session.shutdown();
                    combine_cleanup_results(loop_result, cleanup_result)
                }
            }
        }
        "toggle" => client(profile, "toggle", false),
        "quit" => quit_session(profile),
        other => Err(format!(
            "不支持的会话命令 `{other}`；可用命令为 start / toggle / quit"
        )),
    }
}

/// 客户端命令：解析同一 profile 的套接字并等待会话回执。
fn client(profile: &str, request: &str, allow_missing: bool) -> Result<(), String> {
    let mode = desktop::detect_session();
    let paths = paths::resolve(profile, mode)?;
    client_with_paths_option(&paths, request, allow_missing)
}

/// 有界等待旧会话释放套接字与单实例锁；socket inode 变化说明新实例已接管，不误等新锁。
fn quit_session(profile: &str) -> Result<(), String> {
    let mode = desktop::detect_session();
    let paths = paths::resolve(profile, mode)?;
    quit_with_paths(&paths, QUIT_WAIT_TIMEOUT)
}

/// quit 请求发送成功后等待会话清理完成；用于保证 quit 返回后立即 start 不会命中旧锁。
pub(crate) fn quit_with_paths(paths: &RuntimePaths, timeout: Duration) -> Result<(), String> {
    let previous_socket = socket_identity(&paths.socket_path);
    match client_with_paths(paths, "quit") {
        Ok(()) => wait_for_session_release(paths, previous_socket, timeout),
        Err(error) if error.contains("没有运行中的 Runba 会话") => Ok(()),
        Err(error) => Err(error),
    }
}

/// 读取 Unix 套接字路径的 (设备, inode) 标识；路径不存在或非套接字返回 None。
fn socket_identity(path: &Path) -> Option<(u64, u64)> {
    use std::os::unix::fs::FileTypeExt;

    let metadata = fs::symlink_metadata(path).ok()?;
    if !metadata.file_type().is_socket() {
        return None;
    }
    Some((metadata.dev(), metadata.ino()))
}

/// 有界等待旧会话完成退出清理：旧套接字移除后确认锁已释放，或套接字已被新实例替换。
///
/// 启动瞬间套接字尚未被捕获时，若随后观察到新套接字，则把它作为本次 quit 的目标等待其释放，
/// 防止并发 start 时把新会话误当“已接管”而提前返回。
fn wait_for_session_release(
    paths: &RuntimePaths,
    mut previous_socket: Option<(u64, u64)>,
    timeout: Duration,
) -> Result<(), String> {
    let deadline = Instant::now() + timeout;
    loop {
        let current = socket_identity(&paths.socket_path);
        if previous_socket.is_none()
            && let Some(target) = current
        {
            previous_socket = Some(target);
        }
        let old_released = match (&previous_socket, &current) {
            (Some(old), Some(new)) if old != new => return Ok(()),
            (Some(_), Some(_)) => false,
            (Some(_), None) => true,
            (None, _) => false,
        };
        if old_released && current.is_none() {
            match paths::session_lock_released(&paths.lock_path, paths.uid) {
                Ok(true) => return Ok(()),
                Ok(false) => {}
                Err(error) => {
                    return Err(format!("无法确认会话锁已释放：{error}"));
                }
            }
        }
        if Instant::now() >= deadline {
            return Err(format!(
                "等待 Runba 会话退出清理超时（profile={}）；请确认旧进程已退出后重试",
                paths.profile_label
            ));
        }
        std::thread::sleep(QUIT_POLL_INTERVAL);
    }
}

/// 按需把“没有运行实例”视为成功；仅 `quit` 幂等使用，`toggle` 仍必须报错。
fn client_with_paths_option(
    paths: &RuntimePaths,
    request: &str,
    allow_missing: bool,
) -> Result<(), String> {
    match client_with_paths(paths, request) {
        Ok(()) => Ok(()),
        Err(error) if allow_missing && error.contains("没有运行中的 Runba 会话") => Ok(()),
        Err(error) => Err(error),
    }
}

/// 使用已派生的路径发送请求；测试通过它复用真实套接字协议而不触碰正式目录。
pub(crate) fn client_with_paths(paths: &RuntimePaths, request: &str) -> Result<(), String> {
    let response = ipc::send_request(&paths.socket_path, paths.uid, request, &paths.profile_label)?;
    if response == "ok"
        || response == "ok visible=0"
        || response == "ok visible=1"
        || response == "ok visible=true"
        || response == "ok visible=false"
    {
        Ok(())
    } else if let Some(message) = response.strip_prefix("err ") {
        Err(message.to_owned())
    } else {
        Err(format!("会话返回了无法识别的响应：{response}"))
    }
}

/// 发送返回 `SessionResponse` JSON 的 Unix IPC 请求并校验成功状态字段。
fn client_status_request_with_paths(
    paths: &RuntimePaths,
    request: &str,
) -> Result<SessionStatus, String> {
    let response = ipc::send_request(&paths.socket_path, paths.uid, request, &paths.profile_label)?;
    if let Some(message) = response.strip_prefix("err ") {
        return Err(message.to_owned());
    }
    let parsed = SessionResponse::from_json_line(&response)?;
    if !parsed.ok {
        return Err(parsed
            .error
            .unwrap_or_else(|| "实例未说明拒绝原因".to_owned()));
    }
    parsed
        .status
        .ok_or_else(|| "成功响应缺少状态字段".to_owned())
}

/// 通过已解析 profile 套接字转发一个或多个打开插件包请求；已有实例按顺序入队。
fn forward_open_files_with_paths(paths: &RuntimePaths, files: &[PathBuf]) -> Result<(), String> {
    for path in files {
        let request = SessionRequest::OpenFile(path.clone()).to_line();
        client_status_request_with_paths(paths, &request)?;
    }
    Ok(())
}

/// 判断转发失败是否属于旧实例尚未建立套接字等可重试竞态，而非明确拒绝参数。
fn is_retryable_forward_error(error: &str) -> bool {
    error.contains("没有运行中的 Runba 会话")
        || error.contains("连接")
        || error.contains("读取会话响应")
        || error.contains("会话在返回响应前关闭")
        || error.contains("无法设置会话")
}

/// 解析默认桌面会话的 profile 路径并请求状态快照；没有实例时报明确错误。
pub(crate) fn request_status(profile: &str) -> Result<SessionStatus, String> {
    paths::validate_profile(profile)?;
    let mode = desktop::detect_session();
    let paths = paths::resolve(profile, mode)?;
    client_status_request_with_paths(&paths, "status")
}

/// 通过 Unix IPC 请求事务式改绑快捷键并返回回读状态；客户端先拒绝控制字符注入。
pub(crate) fn request_rebind(profile: &str, shortcut: &str) -> Result<SessionStatus, String> {
    paths::validate_profile(profile)?;
    let shortcut = shortcut.trim();
    if shortcut.is_empty() {
        return Err("rebind 需要提供快捷键，例如 `runba rebind Ctrl+Alt+Space`".to_owned());
    }
    if shortcut.len() > 256 || shortcut.chars().any(char::is_control) {
        return Err("rebind 快捷键必须是 256 字节以内的单行文本".to_owned());
    }
    let mode = desktop::detect_session();
    let paths = paths::resolve(profile, mode)?;
    let request = SessionRequest::Rebind(shortcut.to_owned()).to_line();
    client_status_request_with_paths(&paths, &request)
}

/// 向已有实例转发单个绝对 `.runba` 路径；路径在发送前与接收端都会复核。
pub(crate) fn forward_open_file(profile: &str, path: &Path) -> Result<(), String> {
    paths::validate_profile(profile)?;
    let path = validate_open_file_path(path)?;
    let request = SessionRequest::OpenFile(path).to_line();
    let mode = desktop::detect_session();
    let paths = paths::resolve(profile, mode)?;
    client_status_request_with_paths(&paths, &request).map(|_| ())
}

/// 启动单实例会话核心：先校验快捷键与单实例，再初始化监听、菜单和初始显隐。
///
/// 同 profile 已有实例时转发 `show` 并视为成功，避免前台重复启动形成两个常驻进程；
/// 只有转发本身失败才返回错误。初始显示失败会清理套接字与锁，不留下“半活”会话。
#[cfg(test)]
pub(crate) fn primary_with_paths_options<U: SessionUi>(
    paths: RuntimePaths,
    mode: DesktopSession,
    shortcut: &str,
    show_on_start: bool,
    ui: U,
) -> Result<(), String> {
    let options = SessionOptions {
        show_on_start,
        embed_in_gpui: false,
    };
    match UnixSession::start_with_paths(paths, mode, shortcut, options, Box::new(ui))? {
        UnixSessionStart::Forwarded => Ok(()),
        UnixSessionStart::Started(mut session) => {
            let loop_result = session.run_blocking();
            let cleanup_result = session.shutdown();
            combine_cleanup_results(loop_result, cleanup_result)
        }
    }
}

/// 合并轮询循环错误与退出清理错误，避免任一项失败被静默吞掉。
fn combine_cleanup_results(
    loop_result: Result<(), String>,
    cleanup: Result<(), String>,
) -> Result<(), String> {
    match (loop_result, cleanup) {
        (Err(loop_error), Err(socket_error)) => {
            Err(format!("{loop_error}；退出清理失败：{socket_error}"))
        }
        (Err(error), Ok(())) | (Ok(()), Err(error)) => Err(error),
        (Ok(()), Ok(())) => Ok(()),
    }
}

/// 单个主实例的运行态；只由会话线程访问，不需要内部加锁。
struct Session<U: SessionUi> {
    ui: U,
    status: ShortcutStatus,
    mode: DesktopSession,
    profile: String,
    version: String,
    visible: bool,
    focus_target: Option<FocusTarget>,
    notices: BTreeSet<String>,
    native: NativeRuntime,
    quit_requested: bool,
    pending_clients: Vec<PendingClient>,
    /// 成功生效的独立快捷键共享规范快照，用于设置回读、冲突校验与失败保留。
    item_shortcuts: Vec<(String, String)>,
    /// 已触发但尚未被桌面主线程取走的条目 ID 队列。
    item_triggers: Vec<String>,
    /// 系统文件关联、argv 或 IPC 转交的待处理 `.runba` 路径队列。
    pending_open_files: Vec<PathBuf>,
}

/// 主线程上每次最多接受的连接数与总待处理连接上限，避免慢连接或连接洪泛拖住会话。
const IPC_ACCEPT_BUDGET: usize = 32;
const MAX_PENDING_CLIENTS: usize = 32;
/// 单个 IPC 连接从接受到完成单行读写的非阻塞总时限；超时只丢弃该连接，不阻塞主线程。
const IPC_CLIENT_DEADLINE: Duration = Duration::from_secs(1);
/// 启动锁竞争时等待旧会话完成退出的有界重试窗口与间隔。
const START_LOCK_WAIT: Duration = Duration::from_secs(2);
const START_LOCK_POLL: Duration = Duration::from_millis(20);
/// quit 客户端等待服务端退出清理释放套接字/锁的上界。
const QUIT_WAIT_TIMEOUT: Duration = Duration::from_secs(10);
const QUIT_POLL_INTERVAL: Duration = Duration::from_millis(10);

/// 非阻塞 IPC 客户端状态机；主线程只做非阻塞读写，不等待慢客户端或异常断开。
struct PendingClient {
    stream: UnixStream,
    input: Vec<u8>,
    output: Vec<u8>,
    written: usize,
    quit: bool,
    deadline: Instant,
}

impl<U: SessionUi> Session<U> {
    /// 处理一轮原生事件与 IPC 非阻塞读写；慢连接只占用本次 poll 的少量检查，不阻塞主线程。
    fn poll_once(&mut self, listener: Option<&UnixListener>) -> Result<UnixSessionPoll, String> {
        let mut processed = false;
        let native_events = self.native.poll();
        if !native_events.is_empty() {
            processed = true;
        }
        for event in native_events {
            if self.handle_native_event(event) {
                self.quit_requested = true;
                return Ok(UnixSessionPoll::QuitRequested);
            }
        }

        let mut pending = std::mem::take(&mut self.pending_clients);
        if let Some(listener) = listener {
            for _ in 0..IPC_ACCEPT_BUDGET {
                if pending.len() >= MAX_PENDING_CLIENTS {
                    break;
                }
                match listener.accept() {
                    Ok((stream, _)) => {
                        processed = true;
                        if stream.set_nonblocking(true).is_ok() {
                            pending.push(PendingClient {
                                stream,
                                input: Vec::new(),
                                output: Vec::new(),
                                written: 0,
                                quit: false,
                                deadline: Instant::now() + IPC_CLIENT_DEADLINE,
                            });
                        }
                    }
                    Err(error) if error.kind() == ErrorKind::WouldBlock => break,
                    Err(error) if error.kind() == ErrorKind::Interrupted => continue,
                    Err(error) => {
                        self.pending_clients = pending;
                        return Err(format!("会话套接字监听失败：{error}"));
                    }
                }
            }
        }

        let mut remaining = Vec::with_capacity(pending.len());
        for mut client in pending {
            let mut keep = true;

            if client.output.is_empty() {
                let mut buffer = [0u8; 64];
                let mut closed = false;
                let mut request_result = None;
                loop {
                    match client.stream.read(&mut buffer) {
                        Ok(0) => {
                            closed = true;
                            break;
                        }
                        Ok(read) => {
                            processed = true;
                            for &byte in &buffer[..read] {
                                if byte == b'\n' {
                                    request_result = Some(ipc::decode_request(
                                        std::mem::take(&mut client.input),
                                        ipc::MAX_REQUEST_BYTES,
                                    ));
                                    break;
                                }
                                client.input.push(byte);
                                if client.input.len() > ipc::MAX_REQUEST_BYTES {
                                    request_result = Some(Err(format!(
                                        "请求超过 {} 字节上限",
                                        ipc::MAX_REQUEST_BYTES
                                    )));
                                    break;
                                }
                            }
                            if request_result.is_some() {
                                break;
                            }
                        }
                        Err(error) if error.kind() == ErrorKind::Interrupted => continue,
                        Err(error) if error.kind() == ErrorKind::WouldBlock => break,
                        Err(error) => {
                            request_result = Some(Err(format!("读取请求失败：{error}")));
                            break;
                        }
                    }
                }
                if request_result.is_none() && closed {
                    request_result = Some(if client.input.is_empty() {
                        Err("连接在发送请求前关闭".to_owned())
                    } else {
                        ipc::decode_request(
                            std::mem::take(&mut client.input),
                            ipc::MAX_REQUEST_BYTES,
                        )
                    });
                }
                if let Some(result) = request_result {
                    let (line, quit) = match result {
                        Ok(request) => self.handle_ipc_request(&request),
                        Err(error) => (ipc::error_line(&error), false),
                    };
                    client.output = ipc::response_bytes(&line);
                    client.written = 0;
                    client.quit = quit;
                    client.deadline = Instant::now() + IPC_CLIENT_DEADLINE;
                    processed = true;
                } else if closed {
                    keep = false;
                }
            }

            if keep && !client.output.is_empty() {
                let mut write_failed = false;
                loop {
                    if client.written >= client.output.len() {
                        break;
                    }
                    match client.stream.write(&client.output[client.written..]) {
                        Ok(0) => {
                            write_failed = true;
                            break;
                        }
                        Ok(written) => {
                            client.written += written;
                            processed = true;
                        }
                        Err(error) if error.kind() == ErrorKind::Interrupted => continue,
                        Err(error) if error.kind() == ErrorKind::WouldBlock => break,
                        Err(_) => {
                            write_failed = true;
                            break;
                        }
                    }
                }
                if client.written >= client.output.len() || write_failed {
                    processed = true;
                    if client.quit {
                        self.quit_requested = true;
                    }
                    keep = false;
                }
            }

            // 先尝试一次非阻塞读写再检查超时，避免刚到达的数据因定时器先后顺序被丢弃。
            if keep && Instant::now() >= client.deadline {
                processed = true;
                if client.quit {
                    self.quit_requested = true;
                }
                keep = false;
            }

            if keep {
                remaining.push(client);
            }
        }
        self.pending_clients = remaining;

        if self.quit_requested {
            Ok(UnixSessionPoll::QuitRequested)
        } else if processed {
            Ok(UnixSessionPoll::Changed)
        } else {
            Ok(UnixSessionPoll::Idle)
        }
    }

    /// 在会话线程执行一条已解码 IPC 请求，返回单行响应与是否退出。
    ///
    /// 退出响应先写入非阻塞输出缓冲，全部写出后才设置 `quit_requested`，确保客户端
    /// 收到 quit 回执前服务器不会先清理套接字。
    fn handle_ipc_request(&mut self, request: &str) -> (String, bool) {
        match request {
            "toggle" => (visibility_line(self.toggle()), false),
            "show" => (visibility_line(self.show_window()), false),
            "hide" => (visibility_line(self.hide_window()), false),
            "ping" => ("ok".to_owned(), false),
            "quit" => ("ok".to_owned(), true),
            "status" => (json_response_line(Ok(self.status_snapshot())), false),
            other => {
                if other == "rebind" || other.starts_with("rebind ") {
                    let shortcut = other.strip_prefix("rebind").unwrap_or_default().trim();
                    let result = if shortcut.is_empty() {
                        Err("rebind 需要提供快捷键，例如 `rebind Ctrl+Alt+Space`".to_owned())
                    } else if shortcut.len() > 256 || shortcut.chars().any(char::is_control) {
                        Err("rebind 快捷键必须是 256 字节以内的单行文本".to_owned())
                    } else {
                        self.rebind_shortcut(shortcut)
                            .map(|()| self.status_snapshot())
                    };
                    (json_response_line(result), false)
                } else if other.starts_with("open-file") {
                    let result = SessionRequest::parse_line(other)
                        .and_then(|parsed| match parsed {
                            SessionRequest::OpenFile(path) => validate_open_file_path(&path),
                            _ => Err("open-file 请求格式无效".to_owned()),
                        })
                        .and_then(|path| {
                            if !self.pending_open_files.contains(&path) {
                                if self.pending_open_files.len() >= MAX_PENDING_OPEN_FILES {
                                    return Err(format!(
                                        "待处理的插件包过多（上限 {MAX_PENDING_OPEN_FILES} 个），请先完成当前操作"
                                    ));
                                }
                                self.pending_open_files.push(path);
                            }
                            Ok(self.status_snapshot())
                        });
                    (json_response_line(result), false)
                } else {
                    (ipc::error_line(&format!("未知请求：{other}")), false)
                }
            }
        }
    }

    /// 事务式改绑全局快捷键；解析、独立键冲突或原生注册失败均保持旧状态与菜单。
    fn rebind_shortcut(&mut self, shortcut_text: &str) -> Result<(), String> {
        let spec = shortcut::parse_spec(shortcut_text, self.mode)?;
        for (_, item_text) in &self.item_shortcuts {
            if let Ok(item_spec) = shortcut::parse_spec(item_text, self.mode)
                && item_spec.canonical == spec.canonical
            {
                let old = self
                    .status
                    .native_shortcut
                    .clone()
                    .unwrap_or_else(|| self.status.requested.clone());
                return Err(format!(
                    "快捷键 {} 已被独立条目快捷键占用；已保留原快捷键 `{old}`；请先移除对应条目快捷键或改用其他组合",
                    spec.display
                ));
            }
        }
        if let Err(error) = self.native.rebind(&spec) {
            let old = self
                .status
                .native_shortcut
                .clone()
                .unwrap_or_else(|| self.status.requested.clone());
            let suggestions = shortcut::suggestions_for(&spec, self.mode);
            let hint = if suggestions.is_empty() {
                String::new()
            } else {
                format!("；可尝试 {}", suggestions.join("、"))
            };
            return Err(format!(
                "无法改用快捷键 `{}`：{error}；已保留原快捷键 `{old}` 与备用入口（托盘菜单、runba toggle、runba quit）{hint}",
                spec.display
            ));
        }
        self.status.requested = spec.display.clone();
        self.status.native_registration = true;
        self.status.native_shortcut = Some(spec.display.clone());
        self.status.conflict = None;
        self.retain_non_stale_instructions();
        self.push_status_instruction(format!("原生全局快捷键已注册：{}。", spec.display));
        self.notice(format!("原生全局快捷键已注册：{}", spec.display));
        self.publish_menu();
        Ok(())
    }

    /// 校验并事务式替换独立快捷键；失败时 native 与 `item_shortcuts` 都保持旧集合。
    fn set_item_shortcuts(&mut self, bindings: &[(String, String)]) -> Result<(), String> {
        const MAX_ITEM_SHORTCUTS: usize = 64;
        if bindings.len() > MAX_ITEM_SHORTCUTS {
            return Err(format!(
                "独立快捷键不能超过 {MAX_ITEM_SHORTCUTS} 条；已保留原绑定"
            ));
        }
        let global_label = self
            .status
            .native_shortcut
            .clone()
            .unwrap_or_else(|| self.status.requested.clone());
        let global_canonical = shortcut::parse_spec(&global_label, self.mode)
            .ok()
            .map(|spec| spec.canonical);
        let mut seen_ids = BTreeSet::new();
        let mut seen_specs = BTreeSet::new();
        let mut parsed = Vec::with_capacity(bindings.len());
        for (item_id, text) in bindings {
            if item_id.is_empty()
                || item_id.len() > 256
                || item_id.trim() != item_id
                || item_id.chars().any(char::is_control)
            {
                return Err(format!("独立快捷键条目 ID 无效：{item_id}；已保留原绑定"));
            }
            if !seen_ids.insert(item_id.clone()) {
                return Err(format!(
                    "条目 `{item_id}` 存在重复独立快捷键绑定；已保留原绑定"
                ));
            }
            let spec = shortcut::parse_spec(text, self.mode)
                .map_err(|reason| format!("独立快捷键 `{text}` 无效：{reason}；已保留原绑定"))?;
            if global_canonical.as_deref() == Some(spec.canonical.as_str()) {
                return Err(format!(
                    "快捷键 {} 已被全局唤起键占用；已保留原绑定；可更换组合或改用托盘菜单/runba toggle 备用入口",
                    spec.display
                ));
            }
            if !seen_specs.insert(spec.canonical.to_ascii_lowercase()) {
                return Err(format!(
                    "独立快捷键 {} 重复绑定；已保留原绑定",
                    spec.display
                ));
            }
            parsed.push((item_id.clone(), spec));
        }
        self.native.set_item_shortcuts(&parsed)?;
        self.item_shortcuts = parsed
            .iter()
            .map(|(item_id, spec)| (item_id.clone(), spec.shared_label()))
            .collect();
        Ok(())
    }

    /// 切换窗口显隐并在成功路径上维护菜单、焦点令牌和持久状态。
    fn toggle(&mut self) -> Result<bool, String> {
        if self.visible {
            self.hide_window()
        } else {
            self.show_window()
        }
    }

    /// 显示窗口并记录焦点令牌；已可见时保持幂等，避免重复启动转发清空旧焦点。
    fn show_window(&mut self) -> Result<bool, String> {
        if self.visible {
            return Ok(true);
        }
        let focus_target = if self.ui.manages_focus() {
            match desktop::capture_focus_for(self.mode) {
                Ok(target) => target,
                Err(error) => {
                    self.notice(format!("捕获前台焦点降级：{error}"));
                    None
                }
            }
        } else {
            None
        };
        let placement = desktop::compute_window_placement_for(
            self.mode,
            DEFAULT_WINDOW_WIDTH,
            DEFAULT_WINDOW_HEIGHT,
        );
        if let Some(reason) = placement.degraded.clone() {
            self.notice(format!("窗口定位降级：{reason}"));
        }
        match self.ui.show(&placement) {
            Ok(()) => {
                self.visible = true;
                self.focus_target = focus_target;
                self.publish_menu();
                Ok(true)
            }
            Err(error) => {
                // 窗口未能显示时丢弃捕获令牌，不主动激活其他应用以免再次改变焦点。
                Err(format!("显示窗口失败：{error}"))
            }
        }
    }

    /// 隐藏窗口并恢复先前捕获的焦点；已隐藏时保持幂等。
    fn hide_window(&mut self) -> Result<bool, String> {
        if !self.visible {
            return Ok(false);
        }
        self.ui
            .hide()
            .map_err(|error| format!("隐藏窗口失败：{error}"))?;
        self.visible = false;
        if self.ui.manages_focus() {
            if let Some(target) = self.focus_target.take()
                && let Err(error) = desktop::restore_focus_for(self.mode, &target)
            {
                self.notice(format!("恢复焦点降级：{error}"));
            }
        } else {
            self.focus_target = None;
        }
        self.publish_menu();
        Ok(false)
    }

    /// 启动应用成功后隐藏启动器，但不恢复旧前台窗口，把焦点留给目标应用。
    fn hide_for_launch(&mut self) -> Result<bool, String> {
        self.focus_target = None;
        if !self.visible {
            return Ok(false);
        }
        self.ui
            .hide()
            .map_err(|error| format!("隐藏窗口失败：{error}"))?;
        self.visible = false;
        self.publish_menu();
        Ok(false)
    }

    /// 把当前菜单模型推送给 UI 和原生托盘，两处文案保持同一来源。
    fn publish_menu(&mut self) {
        let items = menu::menu_entries(self.visible, &self.status);
        self.ui.update_menu(&items);
        self.native.update_menu(&items);
    }

    /// 主线程排空原生事件后重新布防 X11 等 fd 监视线程，避免可读 fd 忙等。
    fn rearm_native_wake(&mut self) {
        self.native.rearm_wake_watchers();
    }

    /// 处理单条原生事件；返回 true 表示会话应退出。独立方法便于测试事件到 SessionUi 的映射。
    fn handle_native_event(&mut self, event: NativeEvent) -> bool {
        match event {
            NativeEvent::OpenFile(path) => {
                match validate_open_file_path(&path) {
                    Ok(path) => {
                        if !self.pending_open_files.contains(&path) {
                            if self.pending_open_files.len() < MAX_PENDING_OPEN_FILES {
                                self.pending_open_files.push(path);
                            } else {
                                self.notice(format!(
                                    "待处理的插件包过多（上限 {MAX_PENDING_OPEN_FILES} 个），已忽略新的打开请求"
                                ));
                            }
                        }
                    }
                    Err(error) => {
                        self.notice(format!("忽略无效的文件打开请求：{error}"));
                    }
                }
                false
            }
            NativeEvent::Toggle => {
                if let Err(error) = self.toggle() {
                    self.notice(format!("原生唤起失败：{error}"));
                }
                false
            }
            NativeEvent::Quit => true,
            NativeEvent::ItemTrigger(item_id) => {
                self.item_triggers.push(item_id);
                false
            }
            NativeEvent::ShortcutRegistered {
                active,
                detail,
                portal,
            } => {
                self.apply_shortcut_registered(active, detail, portal);
                false
            }
            NativeEvent::ShortcutFailed {
                reason,
                conflict,
                suggestions,
                portal,
            } => {
                self.apply_shortcut_failed(reason, conflict, suggestions, portal);
                false
            }
        }
    }

    /// 合并启动阶段的原生注册结果；注册成功会移除预检文案中的“未注册”旧说法。
    fn apply_native_report(&mut self, report: NativeReport) {
        match report.hotkey {
            HotkeyReport::Active { active, detail } => {
                self.status.native_registration = true;
                self.status.native_shortcut = Some(active.clone());
                self.status.conflict = None;
                self.retain_non_stale_instructions();
                self.push_status_instruction(format!("原生全局快捷键已注册：{active}。"));
                if let Some(detail) = detail {
                    self.push_status_instruction(detail);
                }
                self.notice(format!("原生全局快捷键已注册：{active}"));
            }
            HotkeyReport::Conflict {
                reason,
                suggestions,
            } => {
                self.retain_non_stale_instructions();
                self.status.native_registration = false;
                self.status.native_shortcut = None;
                self.status.conflict = Some(reason.clone());
                self.push_status_instruction(conflict_instruction(&reason, &suggestions));
                self.notice(format!("原生快捷键冲突：{reason}"));
            }
            HotkeyReport::Unavailable { reason } => {
                self.retain_non_stale_instructions();
                self.status.native_registration = false;
                self.status.native_shortcut = None;
                self.push_status_instruction(format!(
                    "原生全局快捷键未注册：{reason}；仍可用 runba toggle 或托盘菜单。"
                ));
                self.notice(format!("原生快捷键不可用：{reason}"));
            }
            HotkeyReport::Pending { detail } => {
                self.retain_non_stale_instructions();
                self.status.native_registration = false;
                self.push_status_instruction(detail);
            }
            HotkeyReport::Skipped => {}
        }
        match report.tray {
            TrayReport::Active { detail } => {
                self.status.tray_available = true;
                self.status.tray_reason = None;
                self.push_status_instruction(detail);
            }
            TrayReport::Unavailable { reason } => {
                self.status.tray_available = false;
                self.status.tray_reason = Some(reason.clone());
                self.push_status_instruction(format!(
                    "托盘/菜单不可用：{reason}；仍可用全局快捷键或 runba toggle/quit。"
                ));
                self.notice(format!("托盘不可用：{reason}"));
            }
            TrayReport::Skipped => {}
        }
    }

    /// 应用 Wayland Portal 异步注册成功事件并刷新托盘菜单。
    fn apply_shortcut_registered(
        &mut self,
        active: String,
        detail: String,
        portal: Option<super::shortcut::PortalStatus>,
    ) {
        self.status.native_registration = true;
        self.status.native_shortcut = Some(active.clone());
        self.status.conflict = None;
        if let Some(portal) = portal {
            self.status.portal = Some(portal);
        }
        self.retain_non_stale_instructions();
        self.push_status_instruction(format!("原生全局快捷键已注册：{active}。"));
        self.push_status_instruction(detail);
        self.notice(format!("Portal 全局快捷键已注册：{active}"));
        self.publish_menu();
    }

    /// 应用异步注册失败或被桌面关闭事件，保留手动绑定和托盘入口。
    fn apply_shortcut_failed(
        &mut self,
        reason: String,
        conflict: bool,
        suggestions: Vec<String>,
        portal: Option<super::shortcut::PortalStatus>,
    ) {
        self.status.native_registration = false;
        self.status.native_shortcut = None;
        if conflict {
            self.status.conflict = Some(reason.clone());
        }
        if let Some(portal) = portal {
            self.status.portal = Some(portal);
        }
        self.retain_non_stale_instructions();
        self.push_status_instruction(conflict_instruction(&reason, &suggestions));
        self.notice(format!("原生快捷键注册失败：{reason}"));
        self.publish_menu();
    }

    /// 成功注册后删除预检阶段“尚未注册/只读探测”的过期说明，保留手动回退建议。
    fn retain_non_stale_instructions(&mut self) {
        self.status.instructions.retain(|line| {
            !line.contains("未在本模块注册")
                && !line.contains("原生全局热键未")
                && !line.contains("X11 原生抓键需要")
                && !line.contains("仅做只读探测")
                && !line.contains("未建立持久 D-Bus")
        });
    }

    /// 追加一条去重后的状态说明，避免启动时重复打印同一平台限制。
    fn push_status_instruction(&mut self, line: String) {
        if !line.trim().is_empty() && !self.status.instructions.contains(&line) {
            self.status.instructions.push(line);
        }
    }

    /// 退出时对可见窗口执行隐藏与焦点恢复，然后通知 UI 关闭；清理失败只记录降级。
    fn shutdown_ui(&mut self) {
        if self.visible {
            if let Err(error) = self.ui.hide() {
                self.notice(format!("退出时隐藏窗口失败：{error}"));
            }
            self.visible = false;
            if self.ui.manages_focus()
                && let Some(target) = self.focus_target.take()
                && let Err(error) = desktop::restore_focus_for(self.mode, &target)
            {
                self.notice(format!("退出时恢复焦点降级：{error}"));
            }
        }
        self.ui.quit();
        self.native.shutdown();
    }

    /// 去重输出降级说明，避免每次 toggle 都重复刷屏同一条平台限制。
    fn notice(&mut self, message: String) {
        if self.notices.insert(message.clone()) {
            eprintln!("Runba：{message}");
        }
    }

    /// 从平台会话状态构造与 Windows 相同形状的状态快照，供 Unix IPC `status` 复用。
    fn status_snapshot(&self) -> SessionStatus {
        let shortcut = &self.status;
        let (requested, active_label) = (
            shortcut.shared_requested_label(),
            shortcut.shared_active_label(),
        );
        let hotkey = if shortcut.native_registration {
            let active = active_label.unwrap_or_else(|| requested.clone());
            HotkeyStatus {
                requested,
                active: Some(active),
                state: HotkeyState::Active,
                reason: None,
                suggestions: Vec::new(),
            }
        } else if let Some(conflict) = &shortcut.conflict {
            let suggestions = crate::Shortcut::parse(&requested)
                .map(|parsed| crate::conflict_suggestions(&parsed))
                .unwrap_or_default();
            HotkeyStatus {
                requested,
                active: None,
                state: HotkeyState::Conflict,
                reason: Some(conflict.clone()),
                suggestions,
            }
        } else {
            HotkeyStatus::inactive(requested)
        };
        SessionStatus {
            running: true,
            pid: std::process::id(),
            profile: self.profile.clone(),
            version: self.version.clone(),
            visible: self.visible,
            shortcut: hotkey,
            tray: TrayStatus {
                available: shortcut.tray_available,
                reason: shortcut.tray_reason.clone(),
            },
            fallback_entries: vec![
                "托盘菜单".to_owned(),
                "runba toggle".to_owned(),
                "runba quit".to_owned(),
            ],
            last_placement: None,
            visible_rect: None,
            last_focus_restore: None,
        }
    }
}

/// 把状态或错误编码为单行 JSON 响应，供 Unix IPC `status`/`rebind`/`open-file` 共用。
fn json_response_line(result: Result<SessionStatus, String>) -> String {
    let response = match result {
        Ok(status) => SessionResponse::ok(status),
        Err(error) => SessionResponse::error(error),
    };
    response
        .to_json_line()
        .unwrap_or_else(|_| r#"{"ok":false,"error":"响应序列化失败"}"#.to_owned())
}

/// 统一构造冲突说明；有候选时附上稳定可解析的改键建议。
fn conflict_instruction(reason: &str, suggestions: &[String]) -> String {
    if suggestions.is_empty() {
        format!("{reason}；仍可用托盘菜单或 runba toggle/quit。")
    } else {
        format!(
            "{reason}；可改用 {}；仍可用托盘菜单或 runba toggle/quit。",
            suggestions.join("、")
        )
    }
}

/// 把显隐操作结果编码为单行 IPC 回执；成功时返回最新可见状态。
fn visibility_line(result: Result<bool, String>) -> String {
    match result {
        Ok(visible) => format!("ok visible={}", if visible { "1" } else { "0" }),
        Err(error) => ipc::error_line(&error),
    }
}

#[cfg(test)]
mod tests {
    use std::io::{Read, Write};
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::sync::{Arc, Mutex};

    use super::*;
    use crate::unix::paths;

    static NEXT_TEMP: AtomicU64 = AtomicU64::new(0);

    #[derive(Debug, Clone, PartialEq)]
    enum UiEvent {
        Show(WindowPlacement),
        Hide,
        Menu(Vec<String>),
        Quit,
    }

    /// 测试 UI 只记录平台回调，模拟 P09 通道代理但不操作任何真实窗口。
    struct RecordingUi {
        events: Arc<Mutex<Vec<UiEvent>>>,
    }

    impl RecordingUi {
        /// 创建共享事件记录器。
        fn new() -> (Self, Arc<Mutex<Vec<UiEvent>>>) {
            let events = Arc::new(Mutex::new(Vec::new()));
            (
                Self {
                    events: events.clone(),
                },
                events,
            )
        }
    }

    impl SessionUi for RecordingUi {
        /// 记录定位结果并立即成功，模拟代理返回已入队。
        fn show(&mut self, placement: &WindowPlacement) -> Result<(), String> {
            self.events
                .lock()
                .expect("事件锁有效")
                .push(UiEvent::Show(placement.clone()));
            Ok(())
        }

        /// 记录隐藏事件。
        fn hide(&mut self) -> Result<(), String> {
            self.events.lock().expect("事件锁有效").push(UiEvent::Hide);
            Ok(())
        }

        /// 记录菜单文案快照供状态断言。
        fn update_menu(&mut self, items: &[menu::MenuEntry]) {
            self.events.lock().expect("事件锁有效").push(UiEvent::Menu(
                items.iter().map(|item| item.label.clone()).collect(),
            ));
        }

        /// 记录会话结束通知。
        fn quit(&mut self) {
            self.events.lock().expect("事件锁有效").push(UiEvent::Quit);
        }

        /// 测试不触碰真实桌面焦点工具。
        fn manages_focus(&self) -> bool {
            false
        }
    }

    /// 创建带唯一名字的隔离临时基础目录，结束后由测试清理。
    fn temp_base(tag: &str) -> std::path::PathBuf {
        let base = std::env::temp_dir().join(format!(
            "runba-p05u-session-{tag}-{}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .expect("系统时间有效")
                .as_nanos(),
            NEXT_TEMP.fetch_add(1, Ordering::SeqCst)
        ));
        std::fs::create_dir_all(&base).expect("创建测试临时根目录");
        base
    }

    /// 等待主会话套接字就绪，避免测试用固定 sleep 猜测线程启动时间。
    fn wait_for_socket(path: &std::path::Path) {
        for _ in 0..200 {
            if path.exists() {
                return;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        panic!("会话套接字 {} 未在预期时间内出现", path.display());
    }

    /// 从真实 Unix 套接字读取一行响应并设置读超时，防止协议回归时测试永久挂起。
    fn read_line_with_timeout(
        stream: &mut UnixStream,
        timeout: Duration,
    ) -> Result<String, String> {
        stream
            .set_read_timeout(Some(timeout))
            .map_err(|error| format!("设置读超时失败：{error}"))?;
        let mut bytes = Vec::new();
        let mut chunk = [0u8; 64];
        loop {
            match stream.read(&mut chunk) {
                Ok(0) => return Err("连接在返回完整响应前关闭".to_owned()),
                Ok(read) => {
                    for &byte in &chunk[..read] {
                        if byte == b'\n' {
                            return String::from_utf8(bytes)
                                .map_err(|_| "响应不是有效 UTF-8".to_owned());
                        }
                        bytes.push(byte);
                    }
                }
                Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(error) => return Err(format!("读取响应失败：{error}")),
            }
        }
    }

    /// 逐步驱动句柄必须在主线程 poll 中处理真实 IPC toggle/show/hide，
    /// hide_for_launch 不写焦点恢复，shutdown 清理套接字与锁。
    #[test]
    fn stepwise_session_polls_ipc_and_hides_for_launch() {
        let base = temp_base("stepwise");
        let uid = paths::current_uid().expect("读取 UID");
        let paths = paths::for_base(&base, "work", uid, true).expect("准备路径");
        let (ui, events) = RecordingUi::new();
        let options = SessionOptions {
            show_on_start: false,
            embed_in_gpui: true,
        };
        let mut session = match UnixSession::start_with_paths(
            paths.clone(),
            DesktopSession::Unknown,
            "Alt+Space",
            options,
            Box::new(ui),
        )
        .expect("启动逐步会话")
        {
            UnixSessionStart::Forwarded => panic!("新 profile 不应转发"),
            UnixSessionStart::Started(session) => session,
        };
        assert!(!session.visible());
        assert!(matches!(
            session.poll().expect("空轮询"),
            UnixSessionPoll::Idle
        ));
        assert!(session.show_window().expect("显示"));
        assert!(session.visible());
        assert!(
            events
                .lock()
                .expect("事件锁")
                .iter()
                .any(|event| matches!(event, UiEvent::Show(_)))
        );
        session.hide_for_launch().expect("启动成功隐藏");
        assert!(!session.visible());
        assert!(
            events
                .lock()
                .expect("事件锁")
                .iter()
                .any(|event| matches!(event, UiEvent::Hide))
        );
        let client_paths = paths.clone();
        let handle = std::thread::spawn(move || client_with_paths(&client_paths, "toggle"));
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        loop {
            let poll = session.poll().expect("处理 IPC");
            if handle.is_finished() {
                let _ = poll;
                break;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "逐步 poll 未在时限内处理 IPC toggle"
            );
            std::thread::sleep(Duration::from_millis(2));
        }
        handle.join().expect("客户端线程").expect("toggle 回执");
        assert!(session.visible(), "toggle 应重新显示");
        session.request_quit();
        assert_eq!(
            session.poll().expect("退出轮询"),
            UnixSessionPoll::QuitRequested
        );
        session.shutdown().expect("清理会话");
        assert!(!paths.socket_path.exists(), "shutdown 应删除套接字");
        let _ = std::fs::remove_dir_all(base);
    }

    /// 单实例、toggle 往返、菜单更新、quit 回执与套接字清理应在临时目录中闭环。
    #[test]
    fn session_start_toggle_quit_and_single_instance() {
        let base = temp_base("flow");
        let uid = paths::current_uid().expect("读取 UID");
        let paths = paths::for_base(&base, "work", uid, true).expect("准备路径");
        let (ui, events) = RecordingUi::new();
        let primary_paths = paths.clone();
        let handle = std::thread::spawn(move || {
            primary_with_paths_options(
                primary_paths,
                DesktopSession::Unknown,
                "Alt+Space",
                true,
                ui,
            )
        });
        wait_for_socket(&paths.socket_path);

        primary_with_paths_options(
            paths.clone(),
            DesktopSession::Unknown,
            "Alt+Space",
            true,
            RecordingUi::new().0,
        )
        .expect("重复 start 应转发 show 并成功");

        client_with_paths(&paths, "toggle").expect("第一次 toggle 应隐藏");
        client_with_paths(&paths, "toggle").expect("第二次 toggle 应显示");
        client_with_paths(&paths, "toggle").expect("第三次 toggle 应隐藏");
        client_with_paths(&paths, "quit").expect("quit 应回执");
        handle
            .join()
            .expect("主线程不应 panic")
            .expect("会话应正常退出");

        assert!(!paths.socket_path.exists(), "退出后应清理套接字");
        let recorded = events.lock().expect("事件锁有效").clone();
        let shows = recorded
            .iter()
            .filter(|event| matches!(event, UiEvent::Show(_)))
            .count();
        let hides = recorded
            .iter()
            .filter(|event| matches!(event, UiEvent::Hide))
            .count();
        assert_eq!(shows, 2);
        assert!(hides >= 2, "两次隐藏（toggle 与退出清理）都应记录");
        assert!(matches!(recorded.last(), Some(UiEvent::Quit)));
        assert!(recorded
            .iter()
            .any(|event| matches!(event, UiEvent::Menu(labels) if labels.iter().any(|label| label.contains("隐藏 Runba")))));

        // 释放锁后同一 profile 可以重新启动，验证退出顺序没有遗留锁。
        let (ui2, _events2) = RecordingUi::new();
        let primary_paths = paths.clone();
        let handle2 = std::thread::spawn(move || {
            primary_with_paths_options(
                primary_paths,
                DesktopSession::Unknown,
                "Alt+Space",
                true,
                ui2,
            )
        });
        wait_for_socket(&paths.socket_path);
        client_with_paths(&paths, "quit").expect("第二次会话 quit");
        handle2
            .join()
            .expect("主线程不应 panic")
            .expect("会话应正常退出");
        let _ = std::fs::remove_dir_all(base);
    }

    /// 原生事件必须真正走到 SessionUi/Session 状态；未知会话跳过原生系统资源，测试可安全注入。
    #[test]
    fn native_events_drive_session_ui_and_status() {
        let (ui, events) = RecordingUi::new();
        let spec = shortcut::parse_spec("Alt+Space", DesktopSession::Unknown).expect("快捷键");
        let status = shortcut::status_from_spec(&spec, DesktopSession::Unknown);
        let (native, _) = NativeRuntime::start(
            DesktopSession::Unknown,
            &spec,
            "test",
            &[],
            false,
            WakeHandle::new(),
        );
        let mut session = Session {
            ui,
            status,
            mode: DesktopSession::Unknown,
            profile: "test".to_owned(),
            version: "1.0.0".to_owned(),
            visible: false,
            focus_target: None,
            notices: BTreeSet::new(),
            native,
            quit_requested: false,
            pending_clients: Vec::new(),
            item_shortcuts: Vec::new(),
            item_triggers: Vec::new(),
            pending_open_files: Vec::new(),
        };

        assert!(!session.handle_native_event(NativeEvent::Toggle));
        assert!(session.visible, "托盘/热键 Toggle 应显示窗口");
        assert!(
            events
                .lock()
                .expect("事件锁有效")
                .iter()
                .any(|event| matches!(event, UiEvent::Show(_)))
        );
        assert!(!session.handle_native_event(NativeEvent::Toggle));
        assert!(!session.visible, "再次 Toggle 应隐藏窗口");

        session.apply_native_report(NativeReport {
            hotkey: HotkeyReport::Active {
                active: "Alt+Space".to_owned(),
                detail: Some("测试注册成功".to_owned()),
            },
            tray: TrayReport::Active {
                detail: "测试托盘".to_owned(),
            },
        });
        assert!(session.status.native_registration);
        assert_eq!(session.status.native_shortcut.as_deref(), Some("Alt+Space"));
        assert!(session.status.tray_available);
        let active_menu = menu::menu_entries(false, &session.status);
        assert!(
            active_menu[1].label.contains("已注册"),
            "{}",
            active_menu[1].label
        );

        session.apply_shortcut_failed(
            "测试冲突".to_owned(),
            true,
            vec!["Ctrl+Alt+Space".to_owned()],
            Some(super::shortcut::PortalStatus {
                available: true,
                detail: "测试 Portal".to_owned(),
            }),
        );
        assert!(!session.status.native_registration);
        assert_eq!(session.status.conflict.as_deref(), Some("测试冲突"));
        assert!(
            session
                .status
                .instructions
                .iter()
                .any(|line| line.contains("Ctrl+Alt+Space"))
        );
        assert!(!session.handle_native_event(NativeEvent::ItemTrigger("item:demo".to_owned())));
        assert_eq!(session.item_triggers, vec!["item:demo".to_owned()]);
        assert!(session.handle_native_event(NativeEvent::Quit));
    }

    /// 客户端无法连接或响应错误时应返回可读错误，不能把未受理当成成功。
    #[test]
    fn client_rejects_missing_session_and_unknown_response() {
        let base = temp_base("client");
        let uid = paths::current_uid().expect("读取 UID");
        let paths = paths::for_base(&base, "missing", uid, true).expect("准备路径");
        let error = client_with_paths(&paths, "toggle").expect_err("没有会话应报错");
        assert!(error.contains("没有运行中的 Runba 会话"), "{error}");
        client_with_paths_option(&paths, "quit", true).expect("quit 无实例应幂等成功");
        assert!(client_with_paths_option(&paths, "quit", false).is_err());
        let _ = std::fs::remove_dir_all(base);
    }

    /// 只连接不发送的慢客户端不能阻塞主线程 poll，也不能阻止正常 toggle 请求完成。
    #[test]
    fn slow_ipc_clients_do_not_block_poll_or_toggle() {
        let base = temp_base("slow-ipc");
        let uid = paths::current_uid().expect("读取 UID");
        let paths = paths::for_base(&base, "work", uid, true).expect("准备路径");
        let (ui, _events) = RecordingUi::new();
        let options = SessionOptions {
            show_on_start: false,
            embed_in_gpui: true,
        };
        let mut session = match UnixSession::start_with_paths(
            paths.clone(),
            DesktopSession::Unknown,
            "Alt+Space",
            options,
            Box::new(ui),
        )
        .expect("启动逐步会话")
        {
            UnixSessionStart::Forwarded => panic!("新 profile 不应转发"),
            UnixSessionStart::Started(session) => session,
        };

        let mut slow_clients = Vec::new();
        for _ in 0..4 {
            slow_clients.push(UnixStream::connect(&paths.socket_path).expect("慢连接应可建立"));
        }
        let started = Instant::now();
        let first_poll = session.poll().expect("首次非阻塞轮询");
        assert!(matches!(
            first_poll,
            UnixSessionPoll::Idle | UnixSessionPoll::Changed
        ));
        assert!(
            started.elapsed() < Duration::from_millis(500),
            "慢连接使 poll 阻塞 {:?}",
            started.elapsed()
        );

        let client_paths = paths.clone();
        let handle = std::thread::spawn(move || client_with_paths(&client_paths, "toggle"));
        let deadline = Instant::now() + Duration::from_secs(2);
        loop {
            let _ = session.poll().expect("处理 IPC");
            if handle.is_finished() {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "慢连接在场时 toggle 未在时限内完成"
            );
            std::thread::sleep(Duration::from_millis(2));
        }
        handle.join().expect("客户端线程").expect("toggle 回执");
        assert!(session.visible(), "toggle 应成功显示");

        drop(slow_clients);
        session.request_quit();
        let _ = session.poll();
        session.shutdown().expect("清理会话");
        assert!(!paths.socket_path.exists(), "shutdown 应删除套接字");
        let _ = std::fs::remove_dir_all(base);
    }

    /// IPC 就绪必须立即触发安装的唤醒回调（不调用 poll），shutdown 回收线程后同路径可立即重启。
    #[test]
    fn ipc_watcher_wakes_notifier_and_shutdown_allows_restart() {
        let base = temp_base("ipc-wake");
        let uid = paths::current_uid().expect("读取 UID");
        let paths = paths::for_base(&base, "work", uid, true).expect("准备路径");
        let options = SessionOptions {
            show_on_start: false,
            embed_in_gpui: true,
        };
        let mut session = match UnixSession::start_with_paths(
            paths.clone(),
            DesktopSession::Unknown,
            "Alt+Space",
            options,
            Box::new(RecordingUi::new().0),
        )
        .expect("启动逐步会话")
        {
            UnixSessionStart::Forwarded => panic!("新 profile 不应转发"),
            UnixSessionStart::Started(session) => session,
        };
        let (wake_tx, wake_rx) = std::sync::mpsc::channel::<()>();
        session.set_wake_notifier(Arc::new(move || {
            let _ = wake_tx.send(());
        }));
        // install 自身会立即唤醒一次以处理安装前已就绪事件，先清空再验证 IPC 连接唤醒。
        let _ = wake_rx.try_recv();

        let client = UnixStream::connect(&paths.socket_path).expect("连接 IPC");
        let started = Instant::now();
        wake_rx
            .recv_timeout(Duration::from_millis(500))
            .expect("IPC 就绪应立即唤醒主循环回调");
        assert!(
            started.elapsed() < Duration::from_millis(500),
            "IPC 唤醒延迟过长：{:?}",
            started.elapsed()
        );
        // 主线程收到唤醒后才 poll 接受连接并重新布防，不能靠 watcher 忙等重复通知。
        let _ = session.poll().expect("处理 IPC 连接");
        drop(client);
        session.shutdown().expect("停止会话与监视线程");
        assert!(!paths.socket_path.exists(), "shutdown 应删除套接字");

        let mut restarted = match UnixSession::start_with_paths(
            paths.clone(),
            DesktopSession::Unknown,
            "Alt+Space",
            options,
            Box::new(RecordingUi::new().0),
        )
        .expect("立即重启应成功")
        {
            UnixSessionStart::Started(session) => session,
            UnixSessionStart::Forwarded => panic!("旧会话清理后不应再转发到旧实例"),
        };
        restarted.shutdown().expect("清理重启后的会话");
        let _ = std::fs::remove_dir_all(base);
    }

    /// quit 必须等待服务端真正清理锁/套接字后才返回，随后立即重启成功。
    #[test]
    fn quit_waits_for_cleanup_and_immediate_restart_succeeds() {
        let base = temp_base("quit-wait");
        let uid = paths::current_uid().expect("读取 UID");
        let paths = paths::for_base(&base, "work", uid, true).expect("准备路径");
        let options = SessionOptions {
            show_on_start: false,
            embed_in_gpui: true,
        };
        let mut session = match UnixSession::start_with_paths(
            paths.clone(),
            DesktopSession::Unknown,
            "Alt+Space",
            options,
            Box::new(RecordingUi::new().0),
        )
        .expect("启动逐步会话")
        {
            UnixSessionStart::Forwarded => panic!("新 profile 不应转发"),
            UnixSessionStart::Started(session) => session,
        };
        let (done_tx, done_rx) = std::sync::mpsc::channel();
        let quit_paths = paths.clone();
        let quitter = std::thread::spawn(move || {
            let result = quit_with_paths(&quit_paths, Duration::from_secs(3));
            let _ = done_tx.send(result);
        });

        let deadline = Instant::now() + Duration::from_secs(2);
        loop {
            if session.poll().expect("处理 quit IPC") == UnixSessionPoll::QuitRequested {
                break;
            }
            assert!(Instant::now() < deadline, "未在时限内处理 quit IPC");
            std::thread::sleep(Duration::from_millis(2));
        }
        // 模拟活动插件/持久化清理延迟：会话尚未 shutdown，quit 客户端不得提前返回。
        match done_rx.recv_timeout(Duration::from_millis(80)) {
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
            other => panic!("清理完成前 quit 不应返回：{other:?}"),
        }
        match paths::acquire_session_lock(&paths.lock_path, uid) {
            Err(LockFailure::AlreadyRunning) => {}
            other => panic!("旧会话未清理前锁应仍被持有：{other:?}"),
        }

        session.shutdown().expect("清理旧会话");
        let result = done_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("清理完成后 quit 应返回");
        result.expect("quit 应报告成功");
        quitter.join().expect("quit 客户端线程");

        let mut restarted = match UnixSession::start_with_paths(
            paths.clone(),
            DesktopSession::Unknown,
            "Alt+Space",
            options,
            Box::new(RecordingUi::new().0),
        )
        .expect("quit 后立即重启应成功获取锁")
        {
            UnixSessionStart::Started(session) => session,
            UnixSessionStart::Forwarded => panic!("旧会话已退出不应转发"),
        };
        restarted.shutdown().expect("清理重启后的会话");
        let _ = std::fs::remove_dir_all(base);
    }

    /// 旧实例持有锁并处于退出窗口时，start 在转发失败后有界重试并最终获取锁。
    #[test]
    fn start_retries_lock_after_previous_holder_releases() {
        let base = temp_base("lock-retry");
        let uid = paths::current_uid().expect("读取 UID");
        let paths = paths::for_base(&base, "work", uid, true).expect("准备路径");
        let held = paths::acquire_session_lock(&paths.lock_path, uid).expect("预置旧锁");
        let releaser = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(120));
            drop(held);
        });
        let mut session = match UnixSession::start_with_paths(
            paths.clone(),
            DesktopSession::Unknown,
            "Alt+Space",
            SessionOptions {
                show_on_start: false,
                embed_in_gpui: true,
            },
            Box::new(RecordingUi::new().0),
        )
        .expect("旧锁释放后应成功启动")
        {
            UnixSessionStart::Started(session) => session,
            UnixSessionStart::Forwarded => panic!("没有监听实例时不应转发"),
        };
        releaser.join().expect("释放锁线程");
        session.shutdown().expect("清理会话");
        let _ = std::fs::remove_dir_all(base);
    }

    /// 真实生产阻塞等待必须处理连接后延迟分片写入，并在完整请求后立即回执与退出。
    #[test]
    fn production_wait_handles_delayed_fragmented_ipc_and_quit() {
        let base = temp_base("prod-fragment");
        let uid = paths::current_uid().expect("读取 UID");
        let paths = paths::for_base(&base, "work", uid, true).expect("准备路径");
        let server_paths = paths.clone();
        let server = std::thread::spawn(move || {
            primary_with_paths_options(
                server_paths,
                DesktopSession::Unknown,
                "Alt+Space",
                false,
                RecordingUi::new().0,
            )
        });
        wait_for_socket(&paths.socket_path);

        let mut client = UnixStream::connect(&paths.socket_path).expect("连接延迟客户端");
        // 先让服务端接受连接进入 pending，再延迟分片写入，复现 P23r2 的已连接未写竞态。
        std::thread::sleep(Duration::from_millis(120));
        client.write_all(b"to").expect("写第一片");
        std::thread::sleep(Duration::from_millis(60));
        let final_write = Instant::now();
        client.write_all(b"ggle\n").expect("写第二片");
        let response =
            read_line_with_timeout(&mut client, Duration::from_secs(2)).expect("读取分片请求响应");
        assert_eq!(response.trim(), "ok visible=1");
        assert!(
            final_write.elapsed() < Duration::from_millis(500),
            "生产等待模式未及时响应分片写入：{:?}",
            final_write.elapsed()
        );
        drop(client);

        quit_with_paths(&paths, Duration::from_secs(2)).expect("quit 应等待清理完成");
        server.join().expect("服务端线程").expect("会话正常退出");
        assert!(!paths.socket_path.exists(), "退出后清理套接字");
        let _ = std::fs::remove_dir_all(base);
    }

    /// 真实生产阻塞等待下，半包超时连接会被丢弃，且不阻塞后续请求与退出。
    #[test]
    fn production_wait_times_out_idle_fragmented_client_without_blocking_session() {
        let base = temp_base("prod-timeout");
        let uid = paths::current_uid().expect("读取 UID");
        let paths = paths::for_base(&base, "work", uid, true).expect("准备路径");
        let server_paths = paths.clone();
        let server = std::thread::spawn(move || {
            primary_with_paths_options(
                server_paths,
                DesktopSession::Unknown,
                "Alt+Space",
                false,
                RecordingUi::new().0,
            )
        });
        wait_for_socket(&paths.socket_path);

        let mut idle = UnixStream::connect(&paths.socket_path).expect("连接半包客户端");
        std::thread::sleep(Duration::from_millis(100));
        idle.write_all(b"pi").expect("写不完整请求");
        idle.set_read_timeout(Some(Duration::from_secs(3)))
            .expect("设置读超时");
        let started = Instant::now();
        let mut byte = [0u8; 1];
        let result = idle.read(&mut byte);
        let elapsed = started.elapsed();
        assert!(
            matches!(result, Ok(0)),
            "半包连接应在超时后收到 EOF：{result:?}"
        );
        assert!(
            elapsed >= Duration::from_millis(700) && elapsed < Duration::from_secs(3),
            "半包连接超时时间异常：{elapsed:?}"
        );

        client_with_paths(&paths, "toggle").expect("超时后 toggle 应成功");
        quit_with_paths(&paths, Duration::from_secs(2)).expect("超时后 quit 应等待清理完成");
        server.join().expect("服务端线程").expect("会话正常退出");
        assert!(!paths.socket_path.exists(), "退出后清理套接字");
        let _ = std::fs::remove_dir_all(base);
    }

    /// 改绑/独立键校验失败必须保留旧状态，且回读统一为共享设置规范写法；同时验证 open-file 预留队列。
    #[test]
    fn shortcut_settings_failures_preserve_state_and_support_shared_labels() {
        let base = temp_base("scfg");
        let uid = paths::current_uid().expect("读取 UID");
        let paths = paths::for_base(&base, "work", uid, true).expect("准备路径");
        let mut session = match UnixSession::start_with_paths(
            paths.clone(),
            DesktopSession::Unknown,
            "Alt+Space",
            SessionOptions {
                show_on_start: false,
                embed_in_gpui: true,
            },
            Box::new(RecordingUi::new().0),
        )
        .expect("启动逐步会话")
        {
            UnixSessionStart::Forwarded => panic!("新 profile 不应转发"),
            UnixSessionStart::Started(session) => session,
        };
        let labels = session.shared_shortcut_labels();
        assert_eq!(labels, ("Alt+Space".to_owned(), None));

        let rebind_error = session
            .rebind_shortcut("Ctrl+Alt+Space")
            .expect_err("无原生会话改绑应失败");
        assert!(
            rebind_error.contains("保留原快捷键") && rebind_error.contains("备用入口"),
            "{rebind_error}"
        );
        assert_eq!(session.shared_shortcut_labels(), labels);

        let global_conflict = session
            .set_item_shortcuts(&[("item:a".to_owned(), "Alt+Space".to_owned())])
            .expect_err("与全局键冲突应拒绝");
        assert!(global_conflict.contains("全局唤起键"), "{global_conflict}");
        assert!(session.item_shortcuts().is_empty());
        let duplicate_error = session
            .set_item_shortcuts(&[
                ("item:a".to_owned(), "Ctrl+Alt+Shift+F9".to_owned()),
                ("item:b".to_owned(), "Ctrl+Alt+Shift+F9".to_owned()),
            ])
            .expect_err("重复快捷键应拒绝");
        assert!(duplicate_error.contains("重复绑定"), "{duplicate_error}");
        assert!(session.item_shortcuts().is_empty());
        let invalid_id = session
            .set_item_shortcuts(&[(" item".to_owned(), "Ctrl+Alt+Shift+F9".to_owned())])
            .expect_err("非法 ID 应拒绝");
        assert!(invalid_id.contains("条目 ID 无效"), "{invalid_id}");
        assert!(session.item_shortcuts().is_empty());
        assert!(
            session
                .set_item_shortcuts(&[("item:a".to_owned(), "Ctrl+Alt+Shift+F9".to_owned())])
                .is_err()
        );
        assert!(session.item_shortcuts().is_empty());

        assert!(session.take_item_triggers().is_empty());
        session.queue_open_file(PathBuf::from("/tmp/example.runba"));
        assert_eq!(
            session.take_open_files(),
            vec![PathBuf::from("/tmp/example.runba")]
        );
        assert!(session.take_open_files().is_empty());
        session.shutdown().expect("清理会话");
        let _ = std::fs::remove_dir_all(base);
    }

    /// 在持续 poll 的逐步会话上执行阻塞客户端任务，避免测试挂起未处理 IPC。
    fn poll_session_while<T: Send + 'static>(
        session: &mut UnixSession,
        job: impl FnOnce() -> T + Send + 'static,
    ) -> T {
        let handle = std::thread::spawn(job);
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            let _ = session.poll().expect("处理 IPC");
            if handle.is_finished() {
                return handle.join().expect("客户端线程不应 panic");
            }
            assert!(
                Instant::now() < deadline,
                "逐步 poll 未在时限内完成 IPC 请求"
            );
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    /// Unix IPC 必须接通 status/rebind/open-file，并保留空格中文路径和拒绝失效文件。
    #[test]
    fn ipc_status_rebind_and_open_file_roundtrip() {
        let base = temp_base("op");
        let uid = paths::current_uid().expect("读取 UID");
        let paths = paths::for_base(&base, "work", uid, true).expect("准备路径");
        let mut session = match UnixSession::start_with_paths(
            paths.clone(),
            DesktopSession::Unknown,
            "Alt+Space",
            SessionOptions {
                show_on_start: false,
                embed_in_gpui: true,
            },
            Box::new(RecordingUi::new().0),
        )
        .expect("启动逐步会话")
        {
            UnixSessionStart::Forwarded => panic!("新 profile 不应转发"),
            UnixSessionStart::Started(session) => session,
        };

        let status_paths = paths.clone();
        let status = poll_session_while(&mut session, move || {
            client_status_request_with_paths(&status_paths, "status")
        })
        .expect("status 应返回 JSON 状态");
        assert!(status.running);
        assert_eq!(status.profile, "work");
        assert!(!status.visible);
        assert!(
            status
                .fallback_entries
                .iter()
                .any(|item| item == "runba toggle")
        );

        let rebind_paths = paths.clone();
        let rebind = poll_session_while(&mut session, move || {
            let request = SessionRequest::Rebind("Ctrl+Alt+Space".to_owned()).to_line();
            client_status_request_with_paths(&rebind_paths, &request)
        });
        let rebind_error = rebind.expect_err("无原生会话改绑应返回错误");
        assert!(
            rebind_error.contains("保留原快捷键") && rebind_error.contains("备用入口"),
            "{rebind_error}"
        );

        let package = base.join("插件 包 ipc.runba");
        std::fs::write(&package, b"zip").expect("写入测试包");
        let open_paths = paths.clone();
        let open_package = package.clone();
        poll_session_while(&mut session, move || {
            let request = SessionRequest::OpenFile(open_package).to_line();
            client_status_request_with_paths(&open_paths, &request)
        })
        .expect("open-file 应受理合法包");
        assert_eq!(session.take_open_files(), vec![package.clone()]);
        assert!(session.take_open_files().is_empty());

        let stale_paths = paths.clone();
        let stale = base.join("失效.runba");
        let stale_error = poll_session_while(&mut session, move || {
            let request = SessionRequest::OpenFile(stale).to_line();
            client_status_request_with_paths(&stale_paths, &request)
        })
        .expect_err("失效路径必须拒绝");
        assert!(
            stale_error.contains("失效") || stale_error.contains("不存在"),
            "{stale_error}"
        );
        assert!(session.take_open_files().is_empty());

        let invalid_paths = paths.clone();
        let invalid = base.join("错误后缀.zip");
        std::fs::write(&invalid, b"zip").expect("写入错误后缀文件");
        // 绕过客户端词法校验直接构造合法十六进制行，验证接收端同样拒绝错误后缀。
        let encoded: String = invalid
            .to_string_lossy()
            .as_bytes()
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect();
        let request = format!("open-file {encoded}");
        let invalid_error = poll_session_while(&mut session, move || {
            client_status_request_with_paths(&invalid_paths, &request)
        })
        .expect_err("错误后缀必须拒绝");
        assert!(invalid_error.contains(".runba"), "{invalid_error}");

        assert!(
            SessionRequest::parse_line("rebind Ctrl+Alt+Space\nquit").is_err(),
            "IPC 行注入必须拒绝"
        );
        session.shutdown().expect("清理会话");
        let _ = std::fs::remove_dir_all(base);
    }

    /// 原生打开事件与队列入口必须校验文件、忽略错误后缀并去重同一路径。
    #[test]
    fn native_open_file_event_validates_and_dedupes() {
        let base = temp_base("nf");
        let uid = paths::current_uid().expect("读取 UID");
        let paths = paths::for_base(&base, "work", uid, true).expect("准备路径");
        let mut session = match UnixSession::start_with_paths(
            paths.clone(),
            DesktopSession::Unknown,
            "Alt+Space",
            SessionOptions {
                show_on_start: false,
                embed_in_gpui: true,
            },
            Box::new(RecordingUi::new().0),
        )
        .expect("启动逐步会话")
        {
            UnixSessionStart::Forwarded => panic!("新 profile 不应转发"),
            UnixSessionStart::Started(session) => session,
        };
        let valid = base.join("Finder 打开 包.runba");
        std::fs::write(&valid, b"zip").expect("写入测试包");
        let invalid = base.join("Finder 错误.zip");
        std::fs::write(&invalid, b"zip").expect("写入错误后缀");

        assert!(
            !session
                .session
                .handle_native_event(NativeEvent::OpenFile(invalid))
        );
        assert!(session.take_open_files().is_empty());
        assert!(
            !session
                .session
                .handle_native_event(NativeEvent::OpenFile(valid.clone()))
        );
        assert!(
            !session
                .session
                .handle_native_event(NativeEvent::OpenFile(valid.clone()))
        );
        assert_eq!(session.take_open_files(), vec![valid]);
        session.shutdown().expect("清理会话");
        let _ = std::fs::remove_dir_all(base);
    }
}
