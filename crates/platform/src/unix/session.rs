// @author kongweiguang

//! 会话主循环：单实例、IPC 请求处理、可见状态、菜单更新与焦点恢复编排。

use std::collections::BTreeSet;
use std::io::ErrorKind;
use std::os::unix::net::{UnixListener, UnixStream};
use std::time::Duration;

use super::desktop::{
    self, DEFAULT_WINDOW_HEIGHT, DEFAULT_WINDOW_WIDTH, DesktopSession, FocusTarget, WindowPlacement,
};
use super::ipc;
use super::menu;
use super::native::{HotkeyReport, NativeEvent, NativeReport, NativeRuntime, TrayReport};
use super::paths::{self, LockFailure, RuntimePaths};
use super::shortcut::{self, ShortcutStatus};

/// 会话启动可选项；默认启动即显示窗口，与共享 `SessionConfig::show_on_start` 一致。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SessionOptions {
    pub show_on_start: bool,
    /// 是否由同线程 GPUI 主循环托管 AppKit 事件；macOS 嵌入时跳过 `MacNative`
    /// 自己的 AppKit 事件泵，避免从 GPUI/winit 事件队列抢走鼠标键盘事件。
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
    /// 已有同 profile 实例，已转发 `show`；调用方正常退出即可。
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
        paths::validate_profile(profile)?;
        let mode = desktop::detect_session();
        let paths = paths::prepare(profile, mode)?;
        Self::start_with_paths(paths, mode, shortcut, options, ui)
    }

    /// 使用已准备路径启动主实例；供 CLI/GPUI 与隔离测试复用同一初始化与清理路径。
    pub(crate) fn start_with_paths(
        paths: RuntimePaths,
        mode: DesktopSession,
        shortcut: &str,
        options: SessionOptions,
        ui: Box<dyn SessionUi>,
    ) -> Result<UnixSessionStart, String> {
        let spec = shortcut::parse_spec(shortcut, mode)?;
        let status = shortcut::status_from_spec(&spec, mode);
        let lock = match paths::acquire_session_lock(&paths.lock_path, paths.uid) {
            Ok(lock) => lock,
            Err(LockFailure::AlreadyRunning) => {
                let mut last_error = String::new();
                for attempt in 0..4 {
                    match client_with_paths(&paths, "show") {
                        Ok(()) => return Ok(UnixSessionStart::Forwarded),
                        Err(error) => {
                            last_error = error;
                            if attempt < 3 {
                                std::thread::sleep(Duration::from_millis(60));
                            }
                        }
                    }
                }
                return Err(format!(
                    "已有运行中的 Runba 实例（profile={}），但转发显示请求失败：{last_error}",
                    paths.profile_label
                ));
            }
            Err(LockFailure::Error(error)) => return Err(error),
        };
        let (listener, mut socket_guard) = ipc::bind_listener(&paths.socket_path, paths.uid)?;
        let initial_menu = menu::menu_entries(false, &status);
        let (native, native_report) = NativeRuntime::start(
            mode,
            &spec,
            &paths.profile_label,
            &initial_menu,
            options.embed_in_gpui,
        );
        let mut session = Session {
            ui,
            status,
            mode,
            visible: false,
            focus_target: None,
            notices: BTreeSet::new(),
            native,
            quit_requested: false,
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
        Ok(UnixSessionStart::Started(Box::new(Self {
            listener: Some(listener),
            socket_guard: Some(socket_guard),
            lock: Some(lock),
            session,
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
        result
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

    /// 阻塞轮询循环；仅供 `run_session_with_ui_options` 与旧测试使用。
    pub(crate) fn run_blocking(&mut self) -> Result<(), String> {
        while !self.session.quit_requested {
            let _ = self.poll()?;
            if self.session.quit_requested {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        Ok(())
    }

    /// 显式退出清理：隐藏/恢复焦点、通知 UI/原生资源、删除套接字并释放单实例锁。
    pub fn shutdown(&mut self) -> Result<(), String> {
        if self.shutdown_done {
            return Ok(());
        }
        self.shutdown_done = true;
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
    /// 异常路径兜底隐藏窗口/通知 UI 并清理套接字，避免遗留焦点或假在线端点。
    fn drop(&mut self) {
        if !self.shutdown_done {
            self.shutdown_done = true;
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
        "quit" => client(profile, "quit", true),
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
    visible: bool,
    focus_target: Option<FocusTarget>,
    notices: BTreeSet<String>,
    native: NativeRuntime,
    quit_requested: bool,
}

impl<U: SessionUi> Session<U> {
    /// 处理一轮原生事件与最多 32 条待处理 IPC 连接；不睡眠，由调用方决定节奏。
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
        if let Some(listener) = listener {
            for _ in 0..32 {
                match listener.accept() {
                    Ok((mut stream, _)) => {
                        processed = true;
                        let _ = stream.set_read_timeout(Some(Duration::from_millis(250)));
                        let _ = stream.set_write_timeout(Some(Duration::from_millis(1000)));
                        if self.handle_client_stream(&mut stream) {
                            self.quit_requested = true;
                            return Ok(UnixSessionPoll::QuitRequested);
                        }
                    }
                    Err(error) if error.kind() == ErrorKind::WouldBlock => break,
                    Err(error) if error.kind() == ErrorKind::Interrupted => continue,
                    Err(error) => return Err(format!("会话套接字监听失败：{error}")),
                }
            }
        }
        if self.quit_requested {
            Ok(UnixSessionPoll::QuitRequested)
        } else if processed {
            Ok(UnixSessionPoll::Changed)
        } else {
            Ok(UnixSessionPoll::Idle)
        }
    }

    /// 解析并执行一条 IPC 请求，返回是否收到退出请求。
    fn handle_client_stream(&mut self, stream: &mut UnixStream) -> bool {
        match ipc::read_request(stream, ipc::MAX_REQUEST_BYTES) {
            Ok(request) => match request.as_str() {
                "toggle" => write_visibility(stream, self.toggle()),
                "show" => write_visibility(stream, self.show_window()),
                "hide" => write_visibility(stream, self.hide_window()),
                "ping" => {
                    let _ = ipc::write_line(stream, "ok\n");
                }
                "quit" => {
                    let _ = ipc::write_line(stream, "ok\n");
                    return true;
                }
                other => {
                    let error = format!("未知请求：{other}");
                    let _ = ipc::write_line(stream, &ipc::error_line(&error));
                }
            },
            Err(error) => {
                let _ = ipc::write_line(stream, &ipc::error_line(&error));
            }
        }
        false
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

    /// 处理单条原生事件；返回 true 表示会话应退出。独立方法便于测试事件到 SessionUi 的映射。
    fn handle_native_event(&mut self, event: NativeEvent) -> bool {
        match event {
            NativeEvent::Toggle => {
                if let Err(error) = self.toggle() {
                    self.notice(format!("原生唤起失败：{error}"));
                }
                false
            }
            NativeEvent::Quit => true,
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

/// 把显隐操作结果编码为 IPC 回执行；成功时返回最新可见状态。
fn write_visibility(stream: &mut UnixStream, result: Result<bool, String>) {
    match result {
        Ok(visible) => {
            let line = format!("ok visible={}\n", if visible { "1" } else { "0" });
            let _ = ipc::write_line(stream, &line);
        }
        Err(error) => {
            let _ = ipc::write_line(stream, &ipc::error_line(&error));
        }
    }
}

#[cfg(test)]
mod tests {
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
        let (native, _) = NativeRuntime::start(DesktopSession::Unknown, &spec, "test", &[], false);
        let mut session = Session {
            ui,
            status,
            mode: DesktopSession::Unknown,
            visible: false,
            focus_target: None,
            notices: BTreeSet::new(),
            native,
            quit_requested: false,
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
}
