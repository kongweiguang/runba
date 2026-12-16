// @author kongweiguang

//! Windows 平台会话协调器：单实例、隐藏宿主窗口、托盘、热键、IPC、定位与焦点恢复。
//!
//! `PlatformRuntime` 必须在创建 Win32 窗口的线程上创建和轮询；独立 P05 外壳由
//! `run_loop` 驱动消息分发，P09 与 GPUI 共享主线程消息循环时改用 `poll` 只消费
//! 本会话事件，避免抢走 GPUI 窗口消息。所有显示/隐藏都通过 `LauncherUi` 回调。

use std::collections::VecDeque;
use std::mem::{size_of, zeroed};
use std::ptr;
use std::sync::mpsc::Receiver;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use windows_sys::Win32::Foundation::{
    CloseHandle, ERROR_ALREADY_EXISTS, ERROR_CLASS_ALREADY_EXISTS, GetLastError, HANDLE, HWND,
    LPARAM, LRESULT, WPARAM,
};
use windows_sys::Win32::Media::{timeBeginPeriod, timeEndPeriod};
use windows_sys::Win32::System::Threading::CreateMutexW;
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, GWLP_USERDATA, GetWindowLongPtrW,
    RegisterClassExW, SetWindowLongPtrW, WM_CLOSE, WM_COMMAND, WM_DISPLAYCHANGE, WM_DPICHANGED,
    WM_ENDSESSION, WM_HOTKEY, WM_LBUTTONUP, WM_QUERYENDSESSION, WM_RBUTTONUP, WNDCLASSEXW,
    WS_EX_TOOLWINDOW, WS_POPUP,
};

use crate::open_file::{MAX_PENDING_OPEN_FILES, validate_open_file_path};
use crate::placement::{WindowPlacement, align_placement_to_visible_rect};
use crate::session::{
    CleanupReport, FocusRestoreRecord, HotkeyState, HotkeyStatus, LauncherUi, RequestError,
    SessionConfig, SessionNotice, SessionRequest, SessionResponse, SessionStatus, StartOutcome,
    TrayStatus, profile_key, validate_profile,
};
use crate::shortcut::{Shortcut, conflict_suggestions};
use crate::windows::hotkey::{
    ActiveHotkey, HotkeyRegisterError, register_hotkey, unregister_hotkey,
};
use crate::windows::ipc::{self, IpcEnvelope, IpcServer};
use crate::windows::shell::NativeShellUi;
use crate::windows::tray::{self, TrayIcon, TrayMenuCommand, WM_APP_IPC, WM_APP_TRAY};
use crate::windows::win32;

/// 隐藏宿主窗口类名；供本模块及测试定位本任务窗口，不用于跟踪其他程序。
pub const HOST_WINDOW_CLASS: &str = "RunbaPlatformHost";

/// 独立条目快捷键的注册记录；使用 100 以上的热键 ID，避免与全局唤起键的 1/2 轮换冲突。
#[derive(Debug, Clone)]
struct ItemHotkeyBinding {
    id: i32,
    item_id: String,
    shortcut: String,
}

/// 会话事件泵结果；`quit_requested` 表示收到退出请求但清理尚未执行。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PumpOutcome {
    pub quit_requested: bool,
    pub processed: usize,
}

/// 隐藏宿主窗口过程收到的原始事件；窗口过程只入队，实际 UI 调用统一在会话线程处理。
#[derive(Debug, Clone, Copy)]
enum RawEvent {
    Hotkey(usize),
    TrayMouse(usize),
    MenuCommand(u32),
    DisplayChanged,
    QuitRequested,
}

/// 平台事件唤醒回调类型：热键/IPC/托盘等到会话线程队列时通知主循环，避免空转轮询。
pub type WakeNotifier = Arc<dyn Fn() + Send + Sync>;

/// 可见窗口期间的 1ms 定时器精度守卫。
///
/// GPUI Fast 在私有桌面/合成器无有效 VSync 时回退 `std::thread::sleep(16.7ms)`；
/// 系统默认 15.6ms 粒度会把它放大到约 31ms，影响输入至首帧。仅在启动器窗口
/// 可见时请求精度，隐藏立即恢复，避免常驻隐藏态影响系统定时器与功耗。
pub struct TimerResolutionGuard;

impl TimerResolutionGuard {
    /// 请求 1ms 定时器精度；对称 Drop 中恢复。
    pub fn acquire() -> Self {
        // SAFETY: timeBeginPeriod 为进程级计时器精度请求，不修改持久系统配置。
        unsafe {
            timeBeginPeriod(1);
        }
        Self
    }
}

impl Drop for TimerResolutionGuard {
    /// 恢复进程默认定时器精度；重复调用配对保证不漏恢复。
    fn drop(&mut self) {
        // SAFETY: 与 acquire 配对，仅在未提升时减少一次计数。
        unsafe {
            timeEndPeriod(1);
        }
    }
}

/// 窗口过程、IPC 线程与运行时共享的事件队列/唤醒槽；独立 Mutex 避免重入。
struct WindowSignals {
    events: Mutex<VecDeque<RawEvent>>,
    wake: Arc<Mutex<Option<WakeNotifier>>>,
}

impl WindowSignals {
    /// 入队一个低层事件；锁中毒时忽略而不 panic，避免窗口过程破坏消息循环。
    fn push(&self, event: RawEvent) {
        if let Ok(mut queue) = self.events.lock() {
            queue.push_back(event);
        }
        self.wake();
    }

    /// 通知主循环有新平台工作；在队外锁读取避免回调反向重入队列锁。
    fn wake(&self) {
        let notifier = self.wake.lock().ok().and_then(|guard| guard.clone());
        if let Some(notifier) = notifier {
            notifier();
        }
    }

    /// 安装唤醒回调；晚安装也覆盖后续所有平台事件。
    fn set_wake(&self, notifier: WakeNotifier) {
        if let Ok(mut guard) = self.wake.lock() {
            *guard = Some(notifier);
        }
    }

    /// 暴露与 IPC 线程共享的唤醒槽；IPC 直到唤醒槽安装后才收到请求也立即可见。
    fn wake_slot(&self) -> Arc<Mutex<Option<WakeNotifier>>> {
        Arc::clone(&self.wake)
    }

    /// 取出全部待处理事件并清空队列，按到达顺序在会话线程执行。
    fn take(&self) -> Vec<RawEvent> {
        self.events
            .lock()
            .map(|mut queue| queue.drain(..).collect())
            .unwrap_or_default()
    }
}

impl Default for WindowSignals {
    /// 空事件队列是隐藏窗口的初始状态。
    fn default() -> Self {
        Self {
            events: Mutex::new(VecDeque::new()),
            wake: Arc::new(Mutex::new(None)),
        }
    }
}

/// 从窗口扩展数据读取信号指针；指针只在本会话隐藏窗口存活期间指向有效 Box。
unsafe fn signals_for(hwnd: HWND) -> Option<&'static WindowSignals> {
    // 安全：GWLP_USERDATA 仅由本模块在创建窗口后写入，清理时先置零再销毁窗口。
    let raw = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) };
    if raw == 0 {
        None
    } else {
        // 安全：指针指向 PlatformRuntime 持有的 Box<WindowSignals>，窗口销毁前不释放。
        Some(unsafe { &*(raw as *const WindowSignals) })
    }
}

/// 宿主隐藏窗口过程：把热键、托盘、菜单和显示变化转成队列事件，不直接调用 UI。
///
/// 该过程运行在创建窗口的会话线程；只锁短临界区入队并返回，避免重入时访问运行时状态。
unsafe extern "system" fn host_window_proc(
    hwnd: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if message == WM_QUERYENDSESSION {
        return 1;
    }
    let event = match message {
        WM_HOTKEY => Some(RawEvent::Hotkey(wparam)),
        WM_APP_TRAY => Some(RawEvent::TrayMouse(lparam as usize)),
        WM_COMMAND => Some(RawEvent::MenuCommand((wparam & 0xFFFF) as u32)),
        WM_DISPLAYCHANGE | WM_DPICHANGED => Some(RawEvent::DisplayChanged),
        WM_CLOSE => Some(RawEvent::QuitRequested),
        WM_ENDSESSION if wparam != 0 => Some(RawEvent::QuitRequested),
        _ => None,
    };
    if let Some(event) = event {
        if let Some(signals) = unsafe {
            // 安全：窗口过程在有效窗口上调用，signals_for 只在窗口存活期间解引用。
            signals_for(hwnd)
        } {
            signals.push(event);
        }
        if message == WM_ENDSESSION {
            return 0;
        }
        if message == WM_CLOSE {
            return 0;
        }
        if matches!(
            message,
            WM_HOTKEY | WM_APP_TRAY | WM_COMMAND | WM_DISPLAYCHANGE | WM_DPICHANGED
        ) {
            return 0;
        }
    }
    if message == WM_APP_IPC {
        // IPC 线程只投递 WM_APP_IPC 唤醒消息，业务请求在通道中；这里只需唤醒主循环。
        if let Some(signals) = unsafe {
            // 安全：窗口过程在有效窗口上调用，signals_for 只在窗口存活期间解引用。
            signals_for(hwnd)
        } {
            signals.wake();
        }
        return 0;
    }
    // 安全：未处理消息交回系统默认窗口过程，参数原样传递。
    unsafe { DefWindowProcW(hwnd, message, wparam, lparam) }
}

/// 单实例互斥量句柄包装；进程退出或 Drop 时关闭句柄以释放 profile 所有权。
pub(crate) struct InstanceLock {
    handle: Option<HANDLE>,
}

impl InstanceLock {
    /// 显式关闭互斥量句柄并返回系统结果；清理报告据此填写 `mutex_released`。
    pub(crate) fn release(&mut self) -> bool {
        match self.handle.take() {
            Some(handle) => {
                // 安全：句柄由 InstanceLock 独占，仅关闭一次。
                unsafe { CloseHandle(handle) != 0 }
            }
            None => true,
        }
    }
}

impl Drop for InstanceLock {
    /// 错误路径或测试提前返回时兜底关闭互斥量，避免留下同 profile 无法启动的假实例。
    fn drop(&mut self) {
        let _ = self.release();
    }
}

/// 尝试获取 profile 的单实例互斥量。
///
/// 返回 Ok(None) 表示已存在实例（不是错误），由调用方转发显示请求；只有创建互斥量
/// 本身失败才返回 Err。使用 `Local\` 命名空间，不触碰系统级共享配置。
pub(crate) fn try_acquire_instance_lock(profile: &str) -> Result<Option<InstanceLock>, String> {
    validate_profile(profile)?;
    let name = ipc::mutex_name(profile);
    let wide_name = win32::wide(&name);
    // 安全：名称以 NUL 结尾，bInitialOwner=FALSE 不需要 ReleaseMutex，只用作存在标记。
    let handle = unsafe { CreateMutexW(ptr::null(), 0, wide_name.as_ptr()) };
    if handle.is_null() {
        return Err(format!(
            "创建单实例互斥量失败：{}",
            win32::error_text(win32::last_error())
        ));
    }
    // 安全：紧接 CreateMutexW 读取线程错误码，判断是否返回已有对象。
    let code = unsafe { GetLastError() };
    if code == ERROR_ALREADY_EXISTS {
        // 安全：已有实例时关闭本次打开的冗余句柄。
        unsafe {
            CloseHandle(handle);
        }
        return Ok(None);
    }
    Ok(Some(InstanceLock {
        handle: Some(handle),
    }))
}

/// 隐藏宿主窗口标题；profile 哈希稳定且无敏感字符，便于测试按本任务窗口定位。
pub fn host_window_title(profile: &str) -> String {
    format!("RunbaHost-{}", profile_key(profile))
}

/// 创建本会话隐藏顶层窗口并绑定事件信号指针。
///
/// 使用不可见顶层窗口而不是 message-only 窗口，使托盘菜单/热键回调在真实桌面上
/// 仍能获得正确的窗口宿主；窗口不显示、不加入任务栏，也不干扰用户桌面。
fn create_host_window(profile: &str, signals: &WindowSignals) -> Result<HWND, String> {
    let class_name = win32::wide(HOST_WINDOW_CLASS);
    let title = win32::wide(&host_window_title(profile));
    let hinstance = win32::module_handle();
    let mut class_info: WNDCLASSEXW = unsafe {
        // WNDCLASSEXW 是 C 结构，先零初始化再填写回调与名称。
        zeroed()
    };
    class_info.cbSize = size_of::<WNDCLASSEXW>() as u32;
    class_info.lpfnWndProc = Some(host_window_proc);
    class_info.hInstance = hinstance as _;
    class_info.lpszClassName = class_name.as_ptr();
    // 安全：只注册本进程窗口类；同名类已存在说明其他会话已注册，可复用同一过程。
    let atom = unsafe { RegisterClassExW(&class_info) };
    if atom == 0 {
        let code = unsafe { GetLastError() };
        if code != ERROR_CLASS_ALREADY_EXISTS {
            return Err(format!(
                "注册平台宿主窗口类失败：{}",
                win32::error_text(code)
            ));
        }
    }
    // 安全：窗口类名/标题均以 NUL 结尾；初始不显示、无父窗口、无菜单。
    let hwnd = unsafe {
        CreateWindowExW(
            WS_EX_TOOLWINDOW,
            class_name.as_ptr(),
            title.as_ptr(),
            WS_POPUP,
            0,
            0,
            0,
            0,
            ptr::null_mut(),
            ptr::null_mut(),
            hinstance as _,
            ptr::null(),
        )
    };
    if hwnd.is_null() {
        return Err(format!(
            "创建平台宿主窗口失败：{}",
            win32::error_text(unsafe { GetLastError() })
        ));
    }
    let signals_ptr = signals as *const WindowSignals as isize;
    // 安全：signals 由运行时 Box 持有，直到窗口销毁后才释放；同一线程立即绑定。
    unsafe {
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, signals_ptr);
    }
    Ok(hwnd)
}

/// 前台窗口查询与恢复的最小平台操作接口；抽出来后可用假实现验证焦点状态机，
/// 而无需在真实用户桌面上切换焦点。
#[cfg_attr(test, allow(dead_code))]
trait ForegroundOps {
    fn foreground_window(&self) -> isize;
    fn is_on_current_desktop(&self, hwnd: isize) -> bool;
    fn restore(&self, hwnd: isize) -> Result<(), String>;
}

/// 生产环境使用真实 Win32 查询/恢复实现，所有调用都受当前桌面约束保护。
struct Win32ForegroundOps;

impl ForegroundOps for Win32ForegroundOps {
    /// 读取当前前台窗口句柄，仅只读查询。
    fn foreground_window(&self) -> isize {
        win32::foreground_window()
    }

    /// 检查窗口是否与当前线程同桌面，避免触碰用户其他桌面窗口。
    fn is_on_current_desktop(&self, hwnd: isize) -> bool {
        win32::is_window_on_current_desktop(hwnd)
    }

    /// 调用 Win32 恢复先前前台窗口，失败原因原样返回。
    fn restore(&self, hwnd: isize) -> Result<(), String> {
        win32::restore_foreground(hwnd)
    }
}

/// 焦点捕获/恢复状态机；保存显示前的前台句柄并在隐藏时消费一次。
#[derive(Default)]
struct FocusTracker {
    previous: isize,
    last: Option<FocusRestoreRecord>,
}

impl FocusTracker {
    /// 显示前捕获当前桌面内的前台窗口；跨桌面或空句柄记录为 0，不触碰用户桌面。
    fn capture(&mut self, ops: &dyn ForegroundOps) {
        let candidate = ops.foreground_window();
        self.previous = if candidate != 0 && ops.is_on_current_desktop(candidate) {
            candidate
        } else {
            0
        };
    }

    /// 显示失败时清除已捕获句柄，避免错误分支把未成功的显示当成需要恢复。
    fn clear_previous(&mut self) {
        self.previous = 0;
    }

    /// 是否存在尚未恢复的先前前台窗口。
    fn has_previous(&self) -> bool {
        self.previous != 0
    }

    /// 启动目标应用成功后放弃恢复先前窗口，避免把焦点从新应用抢回旧窗口。
    ///
    /// 仍记录真实原因供状态/诊断核对，但不调用任何 SetForegroundWindow。
    fn skip_for_launch(&mut self) {
        self.previous = 0;
        self.last = Some(FocusRestoreRecord {
            attempted: false,
            restored: false,
            reason: Some("启动成功后交由目标应用保持焦点".to_owned()),
        });
    }

    /// 隐藏或退出时尝试恢复一次先前窗口，并记录真实尝试/结果与失败原因。
    fn restore(&mut self, ops: &dyn ForegroundOps) {
        let previous = std::mem::replace(&mut self.previous, 0);
        if previous == 0 {
            if self.last.is_none() {
                self.last = Some(FocusRestoreRecord {
                    attempted: false,
                    restored: false,
                    reason: Some("先前没有可恢复的前台窗口".to_owned()),
                });
            }
            return;
        }
        let result = ops.restore(previous);
        self.last = Some(FocusRestoreRecord {
            attempted: true,
            restored: result.is_ok(),
            reason: result.err(),
        });
    }

    /// 返回最近一次焦点恢复记录供状态报告和清理报告复用。
    fn last_record(&self) -> Option<FocusRestoreRecord> {
        self.last.clone()
    }
}

/// Windows 平台会话运行时；P09 在主线程创建后按自身事件循环调用 `poll`/`rebind_shortcut`。
pub struct PlatformRuntime {
    config: SessionConfig,
    ui: Box<dyn LauncherUi>,
    host_hwnd: HWND,
    signals: Box<WindowSignals>,
    mutex: Option<InstanceLock>,
    ipc: Option<IpcServer>,
    ipc_rx: Option<Receiver<IpcEnvelope>>,
    tray: Option<TrayIcon>,
    tray_status: TrayStatus,
    hotkey_status: HotkeyStatus,
    active_hotkey: Option<ActiveHotkey>,
    fallback_entries: Vec<String>,
    last_placement: Option<WindowPlacement>,
    focus: FocusTracker,
    item_hotkeys: Vec<ItemHotkeyBinding>,
    next_item_hotkey_id: i32,
    triggered_items: VecDeque<String>,
    pending_open_files: VecDeque<std::path::PathBuf>,
    quit_requested: bool,
    shutdown_report: Option<CleanupReport>,
}

impl PlatformRuntime {
    /// 安装平台事件唤醒回调，使桌面主循环无需固定高频轮询即可响应热键与 IPC。
    pub fn set_wake_notifier(&self, notifier: WakeNotifier) {
        self.signals.set_wake(notifier);
    }

    /// 供 P09 在自有 GPUI 主循环中启动平台会话。
    ///
    /// 必须在与 GPUI 窗口相同的线程调用，且同 profile 已有实例时返回明确错误；
    /// 需要转发已有实例的独立 CLI 使用 `start_with_config` 路径。
    pub fn start(config: SessionConfig, ui: Box<dyn LauncherUi>) -> Result<Self, String> {
        Self::start_with_open_file(config, ui, None)
    }

    /// 启动平台会话并可附带一个已校验的本地 `.runba` 路径，供首次启动直接进入预检。
    ///
    /// 路径在获取单实例锁前复核，失效或错误后缀不会创建半启动会话；已运行实例的
    /// 文件打开请求由 IPC 队列转交，本入口不会直接安装或修改插件注册表。
    pub fn start_with_open_file(
        config: SessionConfig,
        ui: Box<dyn LauncherUi>,
        initial_open_file: Option<std::path::PathBuf>,
    ) -> Result<Self, String> {
        config.validate()?;
        let initial_open_file = initial_open_file
            .map(|path| validate_open_file_path(&path))
            .transpose()?;
        match try_acquire_instance_lock(&config.profile)? {
            Some(lock) => Self::start_with_lock_and_open_file(config, ui, lock, initial_open_file),
            None => Err(format!(
                "已有运行中的 Runba 实例（profile={}）",
                config.profile
            )),
        }
    }

    /// 在已获取单实例锁后创建窗口、IPC 服务并完成托盘/热键初始化。
    ///
    /// 初始化失败会立刻关闭 UI、宿主窗口、IPC 和互斥量，返回错误前不留下半启动资源。
    pub(crate) fn start_with_lock(
        config: SessionConfig,
        ui: Box<dyn LauncherUi>,
        lock: InstanceLock,
    ) -> Result<Self, String> {
        Self::start_with_lock_and_open_file(config, ui, lock, None)
    }

    /// 在已取得单实例锁后创建窗口、IPC 服务并预置首个打开插件包请求。
    fn start_with_lock_and_open_file(
        config: SessionConfig,
        ui: Box<dyn LauncherUi>,
        lock: InstanceLock,
        initial_open_file: Option<std::path::PathBuf>,
    ) -> Result<Self, String> {
        let signals = Box::new(WindowSignals::default());
        let host_hwnd = create_host_window(&config.profile, &signals)?;
        let requested = Shortcut::parse(&config.shortcut)?;
        let mut runtime = Self {
            config,
            ui,
            host_hwnd,
            signals,
            mutex: Some(lock),
            ipc: None,
            ipc_rx: None,
            tray: None,
            tray_status: TrayStatus::unavailable("托盘尚未初始化"),
            hotkey_status: HotkeyStatus::inactive(requested.normalized()),
            active_hotkey: None,
            fallback_entries: SessionStatus::fallback_entries(),
            last_placement: None,
            focus: FocusTracker::default(),
            item_hotkeys: Vec::new(),
            next_item_hotkey_id: 100,
            triggered_items: VecDeque::new(),
            pending_open_files: initial_open_file.into_iter().collect(),
            quit_requested: false,
            shutdown_report: None,
        };
        if let Err(error) = runtime.initialize(&requested) {
            runtime.shutdown();
            return Err(error);
        }
        Ok(runtime)
    }

    /// 启动 IPC、托盘、热键并执行初始显示；任何致命错误上抛给 start_with_lock 回滚。
    fn initialize(&mut self, requested: &Shortcut) -> Result<(), String> {
        let (server, receiver) = IpcServer::start(
            &self.config.profile,
            self.host_hwnd,
            self.signals.wake_slot(),
        )?;
        self.ipc = Some(server);
        self.ipc_rx = Some(receiver);
        self.add_tray();
        self.register_initial_hotkey(requested);
        self.refresh_tray_tooltip();
        if self.config.show_on_start {
            self.do_show()?;
        }
        Ok(())
    }

    /// 添加托盘图标；私有桌面或 Explorer 不可用时记录原因并通知上层，但不会阻断启动。
    fn add_tray(&mut self) {
        match TrayIcon::add(self.host_hwnd, "Runba") {
            Ok(tray) => {
                self.tray = Some(tray);
                self.tray_status = TrayStatus {
                    available: true,
                    reason: None,
                };
            }
            Err(reason) => {
                self.tray = None;
                self.tray_status = TrayStatus::unavailable(reason.clone());
                self.ui
                    .on_notice(&SessionNotice::TrayUnavailable { reason });
            }
        }
    }

    /// 注册启动配置指定的热键；失败只记录冲突/不可用状态并保留备用入口。
    fn register_initial_hotkey(&mut self, shortcut: &Shortcut) {
        match register_hotkey(self.host_hwnd, 1, shortcut) {
            Ok(()) => {
                let text = shortcut.normalized();
                self.active_hotkey = Some(ActiveHotkey {
                    id: 1,
                    text: text.clone(),
                });
                self.hotkey_status = HotkeyStatus::active(text.clone());
                self.ui
                    .on_notice(&SessionNotice::HotkeyActive { shortcut: text });
            }
            Err(failure) => self.record_hotkey_failure(shortcut, failure),
        }
    }

    /// 记录热键失败状态、建议候选和备用入口，并在托盘可用时显示气泡提示。
    fn record_hotkey_failure(&mut self, shortcut: &Shortcut, failure: HotkeyRegisterError) {
        let requested = shortcut.normalized();
        let suggestions = conflict_suggestions(shortcut);
        let (state, reason) = match failure {
            HotkeyRegisterError::Conflict(reason) => (HotkeyState::Conflict, reason),
            HotkeyRegisterError::Unavailable(reason) => (HotkeyState::Unavailable, reason),
        };
        self.hotkey_status = HotkeyStatus {
            requested: requested.clone(),
            active: None,
            state,
            reason: Some(reason.clone()),
            suggestions: suggestions.clone(),
        };
        let notice = if state == HotkeyState::Conflict {
            SessionNotice::HotkeyConflict {
                requested: requested.clone(),
                reason: reason.clone(),
                suggestions: suggestions.clone(),
                fallback_entries: self.fallback_entries.clone(),
            }
        } else {
            SessionNotice::HotkeyUnavailable {
                requested: requested.clone(),
                reason: reason.clone(),
                fallback_entries: self.fallback_entries.clone(),
            }
        };
        self.ui.on_notice(&notice);
        if let Some(tray) = &self.tray {
            let suggestions_text = if suggestions.is_empty() {
                String::new()
            } else {
                format!("可改用 {}。", suggestions.join("、"))
            };
            let message = format!(
                "{reason}。{suggestions_text}已保留托盘菜单和 `runba toggle` 作为备用入口。"
            );
            let title = if state == HotkeyState::Conflict {
                "Runba 快捷键冲突"
            } else {
                "Runba 快捷键不可用"
            };
            tray.notify_warning(title, &message);
        }
        self.refresh_tray_tooltip();
    }

    /// 更新托盘提示文本，反映当前可见状态/快捷键冲突，便于用户无需打开窗口即可识别。
    fn refresh_tray_tooltip(&mut self) {
        let Some(tray) = &self.tray else {
            return;
        };
        let text = match (&self.active_hotkey, self.hotkey_status.state) {
            (Some(active), _) => format!("Runba - {}", active.text),
            (None, HotkeyState::Conflict) => format!(
                "Runba - 快捷键 {} 冲突，可用 runba toggle",
                self.hotkey_status.requested
            ),
            (None, HotkeyState::Unavailable) => format!(
                "Runba - 快捷键 {} 不可用，可用 runba toggle",
                self.hotkey_status.requested
            ),
            _ => "Runba".to_owned(),
        };
        tray.update_tooltip(&text);
    }

    /// 把先前捕获的前台窗口还给系统，并记录真实成功/失败用于状态与清理报告。
    fn restore_previous_foreground(&mut self) {
        self.focus.restore(&Win32ForegroundOps);
    }

    /// 计算光标所在屏幕的放置并显示聚焦窗口；重复 show 已可见窗口时也会重新核对位置。
    fn do_show(&mut self) -> Result<(), String> {
        let placement =
            win32::placement_for_cursor(self.config.logical_width, self.config.logical_height)?;
        let was_visible = self.ui.is_visible();
        if !was_visible {
            // 仅捕获当前桌面内的前台窗口，避免私有桌面会话记录或触碰真实用户桌面窗口。
            self.focus.capture(&Win32ForegroundOps);
        }
        self.ui.show(&placement)?;
        if !self.ui.is_visible() {
            if !was_visible {
                self.focus.clear_previous();
            }
            return Err("界面适配器已接受 show 但窗口仍不可见".to_owned());
        }
        self.last_placement = Some(placement);
        self.refresh_tray_tooltip();
        Ok(())
    }

    /// 隐藏窗口并恢复先前前台窗口；恢复失败记录原因但不反向把隐藏操作判失败。
    fn do_hide(&mut self) -> Result<(), String> {
        if !self.ui.is_visible() {
            return Ok(());
        }
        self.ui.hide()?;
        if self.ui.is_visible() {
            return Err("界面适配器已接受 hide 但窗口仍可见".to_owned());
        }
        self.restore_previous_foreground();
        self.refresh_tray_tooltip();
        Ok(())
    }

    /// 启动应用成功后隐藏启动器并放弃恢复先前前台窗口，让目标应用保留焦点。
    fn do_hide_for_launch(&mut self) -> Result<(), String> {
        if !self.ui.is_visible() {
            self.focus.skip_for_launch();
            return Ok(());
        }
        self.ui.hide()?;
        if self.ui.is_visible() {
            return Err("界面适配器已接受 hide 但窗口仍可见".to_owned());
        }
        self.focus.skip_for_launch();
        self.refresh_tray_tooltip();
        Ok(())
    }

    /// 根据真实窗口可见性切换显示/隐藏，确保托盘与 IPC 的结果一致。
    fn do_toggle(&mut self) -> Result<(), String> {
        if self.ui.is_visible() {
            self.do_hide()
        } else {
            self.do_show()
        }
    }

    /// 事务式切换全局快捷键：先注册新键，成功后再释放旧键，失败时旧键保持生效。
    ///
    /// 先抢占新 ID（1/2 轮换）可在不释放旧键的情况下验证新组合是否冲突，避免改键
    /// 失败导致用户连原快捷键也失去；没有旧键时失败会更新冲突状态与建议。
    fn do_rebind(&mut self, shortcut_text: &str) -> Result<(), String> {
        let shortcut = Shortcut::parse(shortcut_text)?;
        if shortcut.is_reserved() {
            return Err(format!(
                "快捷键 `{}` 被系统保留，请改用其他组合",
                shortcut.normalized()
            ));
        }
        let normalized = shortcut.normalized();
        let candidate_id = match &self.active_hotkey {
            Some(active) if active.id == 1 => 2,
            _ => 1,
        };
        match register_hotkey(self.host_hwnd, candidate_id, &shortcut) {
            Ok(()) => {}
            Err(failure) => {
                let suggestions = conflict_suggestions(&shortcut);
                if let Some(active) = &self.active_hotkey {
                    let reason = match &failure {
                        HotkeyRegisterError::Conflict(reason)
                        | HotkeyRegisterError::Unavailable(reason) => reason.clone(),
                    };
                    return Err(format!(
                        "{reason}；继续保留快捷键 `{}`，可尝试 {}",
                        active.text,
                        suggestions.join("、")
                    ));
                }
                // 初始快捷键已处于冲突/不可用且无活动键时，失败改绑必须保留原请求键
                // 与冲突原因，避免多次改绑失败把 CLI/配置指定的快捷键覆盖丢失。
                if matches!(
                    self.hotkey_status.state,
                    HotkeyState::Conflict | HotkeyState::Unavailable
                ) {
                    let reason = match &failure {
                        HotkeyRegisterError::Conflict(reason)
                        | HotkeyRegisterError::Unavailable(reason) => reason.clone(),
                    };
                    return Err(format!(
                        "无法改用快捷键 `{normalized}`：{reason}；继续保留原快捷键 `{}` 的冲突状态；备用入口：{}；可尝试 {}",
                        self.hotkey_status.requested,
                        self.fallback_entries.join("、"),
                        suggestions.join("、")
                    ));
                }
                self.record_hotkey_failure(&shortcut, failure);
                let reason = self
                    .hotkey_status
                    .reason
                    .clone()
                    .unwrap_or_else(|| "未知错误".to_owned());
                return Err(format!(
                    "无法改用快捷键 `{normalized}`：{reason}；备用入口：{}；可尝试 {}",
                    self.fallback_entries.join("、"),
                    suggestions.join("、")
                ));
            }
        }
        if let Some(old) = self.active_hotkey.take()
            && !unregister_hotkey(self.host_hwnd, old.id)
        {
            // 新键已注册但旧键未能释放，回滚新键并恢复旧键，避免留下两套热键。
            let _ = unregister_hotkey(self.host_hwnd, candidate_id);
            self.active_hotkey = Some(old);
            return Err("无法释放旧快捷键注册，已保留原快捷键".to_owned());
        }
        self.active_hotkey = Some(ActiveHotkey {
            id: candidate_id,
            text: normalized.clone(),
        });
        self.hotkey_status = HotkeyStatus::active(normalized.clone());
        self.ui.on_notice(&SessionNotice::HotkeyActive {
            shortcut: normalized.clone(),
        });
        self.refresh_tray_tooltip();
        if let Some(tray) = &self.tray {
            tray.notify(
                "Runba 快捷键已更新",
                &format!("全局快捷键已设为 {normalized}"),
            );
        }
        Ok(())
    }

    /// 处理托盘菜单动作；菜单选择与测试投递 WM_COMMAND 共用同一执行路径。
    fn apply_tray_command(&mut self, command: TrayMenuCommand) -> Result<(), String> {
        match command {
            TrayMenuCommand::Toggle => self.do_toggle(),
            TrayMenuCommand::RebindSuggested => {
                if let Some(suggestion) = self.hotkey_status.suggestions.first().cloned()
                    && let Err(error) = self.do_rebind(&suggestion)
                    && let Some(tray) = &self.tray
                {
                    tray.notify_warning("Runba 改键失败", &error);
                }
                Ok(())
            }
            TrayMenuCommand::Quit => {
                self.quit_requested = true;
                Ok(())
            }
        }
    }

    /// 分配下一个独立条目热键 ID；系统热键 ID 范围为 0x0000..=0xBFFF，跳过全局键 1/2。
    fn alloc_item_hotkey_id(&mut self) -> Result<i32, String> {
        let id = self.next_item_hotkey_id;
        if id >= 0xBFFF {
            return Err("独立快捷键数量超过系统上限".to_owned());
        }
        self.next_item_hotkey_id += 1;
        Ok(id)
    }

    /// 事务式替换全部独立条目快捷键：先注册新组合再释放旧组合，任何冲突/失败保持旧绑定。
    ///
    /// 独立快捷键只在用户显式保存设置或启动应用设置时调用；测试可通过私有桌面或
    /// 注入平台假实现验证，不触碰用户真实桌面。
    pub fn set_item_shortcuts(&mut self, bindings: &[(String, String)]) -> Result<(), String> {
        let mut parsed = Vec::with_capacity(bindings.len());
        let mut seen = std::collections::BTreeSet::new();
        let global_active = self
            .active_hotkey
            .as_ref()
            .map(|active| active.text.clone());
        for (item_id, text) in bindings {
            if item_id.trim().is_empty() || item_id.len() > 256 {
                return Err("独立快捷键条目 ID 无效".to_owned());
            }
            let shortcut =
                Shortcut::parse(text).map_err(|reason| format!("快捷键无效：{reason}"))?;
            if shortcut.is_reserved() {
                return Err(format!(
                    "快捷键 `{}` 属于系统保留组合",
                    shortcut.normalized()
                ));
            }
            let normalized = shortcut.normalized();
            if global_active.as_deref() == Some(normalized.as_str())
                || (global_active.is_none() && normalized == self.hotkey_status.requested)
            {
                return Err(format!("快捷键 {normalized} 已被全局唤起键占用"));
            }
            if !seen.insert(normalized.to_ascii_lowercase()) {
                return Err(format!("独立快捷键 {normalized} 重复绑定"));
            }
            parsed.push((item_id.clone(), normalized, shortcut));
        }
        let mut registered: Vec<ItemHotkeyBinding> = Vec::with_capacity(parsed.len());
        for (item_id, normalized, shortcut) in parsed {
            let id = match self.alloc_item_hotkey_id() {
                Ok(id) => id,
                Err(reason) => {
                    for binding in &registered {
                        let _ = unregister_hotkey(self.host_hwnd, binding.id);
                    }
                    return Err(reason);
                }
            };
            if let Err(failure) = register_hotkey(self.host_hwnd, id, &shortcut) {
                for binding in &registered {
                    let _ = unregister_hotkey(self.host_hwnd, binding.id);
                }
                let reason = match failure {
                    HotkeyRegisterError::Conflict(reason)
                    | HotkeyRegisterError::Unavailable(reason) => reason,
                };
                return Err(format!("无法注册独立快捷键 `{normalized}`：{reason}"));
            }
            registered.push(ItemHotkeyBinding {
                id,
                item_id,
                shortcut: normalized,
            });
        }
        let old = std::mem::take(&mut self.item_hotkeys);
        let mut failed_old = Vec::new();
        for binding in &old {
            if !unregister_hotkey(self.host_hwnd, binding.id) {
                failed_old.push(binding.clone());
            }
        }
        if !failed_old.is_empty() {
            // 旧键释放失败极罕见；回滚新键并尝试恢复旧键，避免留下未报告的重复热键。
            for binding in &registered {
                let _ = unregister_hotkey(self.host_hwnd, binding.id);
            }
            for binding in failed_old {
                if let Ok(shortcut) = Shortcut::parse(&binding.shortcut) {
                    let _ = register_hotkey(self.host_hwnd, binding.id, &shortcut);
                }
            }
            self.item_hotkeys = old;
            return Err("无法释放旧独立快捷键，已保留原绑定".to_owned());
        }
        self.item_hotkeys = registered;
        Ok(())
    }

    /// 当前已注册的独立快捷键快照；供状态核对与设置回读使用。
    pub fn item_shortcuts(&self) -> Vec<(String, String)> {
        self.item_hotkeys
            .iter()
            .map(|binding| (binding.item_id.clone(), binding.shortcut.clone()))
            .collect()
    }

    /// 取出独立快捷键触发的条目 ID；由桌面主线程在下一 tick 执行对应条目。
    pub fn take_item_triggers(&mut self) -> Vec<String> {
        self.triggered_items.drain(..).collect()
    }

    /// 取出已受理的本地插件包打开请求，交由桌面运行时进入预检/确认流程。
    pub fn take_open_files(&mut self) -> Vec<std::path::PathBuf> {
        self.pending_open_files.drain(..).collect()
    }

    /// 处理隐藏宿主窗口过程入队的低层事件。
    fn handle_raw_event(&mut self, event: RawEvent) -> Result<(), String> {
        match event {
            RawEvent::Hotkey(id) => {
                if let Some(active) = &self.active_hotkey
                    && active.id == id as i32
                {
                    return self.do_toggle();
                }
                if let Some(binding) = self
                    .item_hotkeys
                    .iter()
                    .find(|binding| binding.id == id as i32)
                {
                    self.triggered_items.push_back(binding.item_id.clone());
                }
                Ok(())
            }
            RawEvent::TrayMouse(lparam) => {
                let Some(mouse) = tray::tray_mouse_event(lparam) else {
                    return Ok(());
                };
                if mouse == WM_LBUTTONUP {
                    return self.do_toggle();
                }
                if mouse == WM_RBUTTONUP && self.tray.is_some() {
                    let model = tray::menu_model(
                        self.ui.is_visible(),
                        self.hotkey_status.suggestions.first().map(String::as_str),
                    );
                    if let Some(command) = tray::show_context_menu(self.host_hwnd, &model) {
                        return self.apply_tray_command(command);
                    }
                }
                Ok(())
            }
            RawEvent::MenuCommand(id) => {
                if let Some(command) = tray::map_menu_command(id) {
                    return self.apply_tray_command(command);
                }
                Ok(())
            }
            RawEvent::DisplayChanged => {
                if self.ui.is_visible() {
                    let placement = win32::placement_for_cursor(
                        self.config.logical_width,
                        self.config.logical_height,
                    )?;
                    self.ui.relocate(&placement)?;
                    self.last_placement = Some(placement);
                }
                Ok(())
            }
            RawEvent::QuitRequested => {
                self.quit_requested = true;
                Ok(())
            }
        }
    }

    /// 处理一条 IPC 请求并回写单行 JSON，返回是否请求退出。
    fn handle_ipc_envelope(&mut self, envelope: IpcEnvelope) -> bool {
        let result = match envelope.request {
            SessionRequest::Ping | SessionRequest::Status => Ok(self.status()),
            SessionRequest::Show => self.do_show().map(|()| self.status()),
            SessionRequest::Hide => self.do_hide().map(|()| self.status()),
            SessionRequest::Toggle => self.do_toggle().map(|()| self.status()),
            SessionRequest::Rebind(shortcut) => self.do_rebind(&shortcut).map(|()| self.status()),
            SessionRequest::OpenFile(path) => validate_open_file_path(&path).and_then(|path| {
                if self.pending_open_files.len() >= MAX_PENDING_OPEN_FILES {
                    return Err(format!(
                        "待处理的插件包过多（上限 {MAX_PENDING_OPEN_FILES} 个），请先完成当前操作"
                    ));
                }
                self.pending_open_files.push_back(path);
                Ok(self.status())
            }),
            SessionRequest::Quit => {
                // 先回复确认再退出循环；客户端会等待本进程真正结束，避免假清理。
                self.quit_requested = true;
                Ok(self.status())
            }
        };
        let response = match result {
            Ok(status) => SessionResponse::ok(status),
            Err(error) => SessionResponse::error(error),
        };
        let line = response
            .to_json_line()
            .unwrap_or_else(|_| r#"{"ok":false,"error":"响应序列化失败"}"#.to_owned());
        let _ = envelope.reply.send(line);
        self.quit_requested
    }

    /// 取出并处理窗口事件与 IPC 队列；不调用 PeekMessage/Dispatch，供 P09 共享主循环。
    fn drain_non_message_events(&mut self) -> Result<usize, String> {
        let mut processed = 0usize;
        for event in self.signals.take() {
            self.handle_raw_event(event)?;
            processed += 1;
        }
        let envelopes: Vec<IpcEnvelope> = match &self.ipc_rx {
            Some(receiver) => {
                let mut drained = Vec::new();
                while let Ok(envelope) = receiver.try_recv() {
                    drained.push(envelope);
                }
                drained
            }
            None => Vec::new(),
        };
        for envelope in envelopes {
            let _ = self.handle_ipc_envelope(envelope);
            processed += 1;
        }
        Ok(processed)
    }

    /// 非阻塞轮询：只消费本会话事件队列（窗口过程入队和 IPC 通道），不分发线程消息。
    ///
    /// P09 与 GPUI 共享主线程消息循环时必须使用此入口，避免把 GPUI 窗口消息从队列
    /// 中提前消费掉；独立外壳用 `pump_events`/`run_loop`。
    pub fn poll(&mut self) -> Result<PumpOutcome, String> {
        if self.shutdown_report.is_some() {
            return Ok(PumpOutcome {
                quit_requested: true,
                processed: 0,
            });
        }
        let processed = self.drain_non_message_events()?;
        Ok(PumpOutcome {
            quit_requested: self.quit_requested,
            processed,
        })
    }

    /// 调度当前线程消息并可带超时等待，然后消费本会话事件；仅独立外壳循环调用。
    pub fn pump_events(&mut self, wait: Option<Duration>) -> Result<PumpOutcome, String> {
        if self.shutdown_report.is_some() {
            return Ok(PumpOutcome {
                quit_requested: true,
                processed: 0,
            });
        }
        let mut processed = 0usize;
        while let Some(message) = win32::peek_message() {
            win32::dispatch_message(&message);
            processed += 1;
        }
        if processed == 0
            && let Some(duration) = wait
        {
            let millis = duration.as_millis().min(u128::from(u32::MAX)) as u32;
            if millis > 0 {
                win32::wait_for_input(millis);
                while let Some(message) = win32::peek_message() {
                    win32::dispatch_message(&message);
                    processed += 1;
                }
            }
        }
        processed += self.drain_non_message_events()?;
        Ok(PumpOutcome {
            quit_requested: self.quit_requested,
            processed,
        })
    }

    /// 独立会话阻塞循环：泵消息直到收到退出请求；P09 不调用此方法以免抢占 GPUI 消息。
    pub fn run_loop(&mut self) -> Result<(), String> {
        while !self.quit_requested {
            let outcome = self.pump_events(Some(Duration::from_millis(50)))?;
            if outcome.quit_requested {
                break;
            }
        }
        Ok(())
    }

    /// 请求退出主循环；实际资源回收由调用方随后执行 `shutdown`。
    pub fn request_quit(&mut self) {
        self.quit_requested = true;
    }

    /// 当前会话状态快照；由真实 UI 可见性、热键状态和清理报告计算，不预置成功字段。
    pub fn status(&self) -> SessionStatus {
        let visible = self.ui.is_visible();
        let visible_rect = if visible {
            self.ui.visible_rect()
        } else {
            None
        };
        SessionStatus {
            running: self.shutdown_report.is_none(),
            pid: std::process::id(),
            profile: self.config.profile.clone(),
            version: self.config.product_version.clone(),
            visible,
            shortcut: self.hotkey_status.clone(),
            tray: self.tray_status.clone(),
            fallback_entries: self.fallback_entries.clone(),
            last_placement: align_placement_to_visible_rect(self.last_placement, visible_rect),
            visible_rect,
            last_focus_restore: self.focus.last_record(),
        }
    }

    /// 编程式显示，供 P09/测试直接调用并返回最新状态。
    pub fn show(&mut self) -> Result<SessionStatus, String> {
        self.do_show()?;
        Ok(self.status())
    }

    /// 编程式隐藏并恢复先前前台窗口，返回最新状态。
    pub fn hide(&mut self) -> Result<SessionStatus, String> {
        self.do_hide()?;
        Ok(self.status())
    }

    /// 应用程序成功启动后隐藏启动器：不恢复旧前台窗口，把焦点留给刚启动的目标应用。
    ///
    /// P05 的普通 hide 会归还先前窗口焦点；启动成功路径若沿用该行为，会抢走
    /// 新进程刚获得的焦点，因此单独提供不改焦点的隐藏入口。
    pub fn hide_for_launch(&mut self) -> Result<SessionStatus, String> {
        self.do_hide_for_launch()?;
        Ok(self.status())
    }

    /// 编程式切换显示/隐藏，供 P09 快捷键或按钮复用平台状态机。
    pub fn toggle(&mut self) -> Result<SessionStatus, String> {
        self.do_toggle()?;
        Ok(self.status())
    }

    /// 事务式改键入口；P09 冲突提示确认后调用，成功后更新状态/通知并返回最新快照。
    pub fn rebind_shortcut(&mut self, shortcut: &str) -> Result<SessionStatus, String> {
        self.do_rebind(shortcut)?;
        Ok(self.status())
    }

    /// 本会话隐藏宿主窗口原始句柄；供集成测试投递 WM_HOTKEY/WM_COMMAND 和诊断。
    pub fn host_window_raw(&self) -> isize {
        self.host_hwnd as isize
    }

    /// 本会话 profile，便于测试和上层核对实例隔离。
    pub fn profile(&self) -> &str {
        &self.config.profile
    }

    /// 幂等退出清理：隐藏/关闭 UI、恢复焦点、移除托盘、注销热键、停止 IPC、销毁宿主窗口、释放互斥量。
    ///
    /// 每项回收结果都依据真实 Win32 返回值写入报告；重复调用直接返回首次报告，不重复操作。
    pub fn shutdown(&mut self) -> CleanupReport {
        if let Some(report) = &self.shutdown_report {
            return report.clone();
        }
        let mut report = CleanupReport {
            hotkey_unregistered: true,
            tray_removed: true,
            ..CleanupReport::default()
        };
        if self.ui.is_visible() {
            let _ = self.ui.hide();
        }
        if self.focus.has_previous() {
            self.restore_previous_foreground();
        }
        self.ui.close();
        report.ui_closed = true;
        if let Some(mut tray) = self.tray.take() {
            report.tray_removed = tray.remove();
        }
        if let Some(active) = self.active_hotkey.take() {
            report.hotkey_unregistered = unregister_hotkey(self.host_hwnd, active.id);
        }
        for binding in self.item_hotkeys.drain(..) {
            if !unregister_hotkey(self.host_hwnd, binding.id) {
                report.hotkey_unregistered = false;
            }
        }
        self.triggered_items.clear();
        let requested = self.hotkey_status.requested.clone();
        self.hotkey_status = HotkeyStatus::inactive(requested);
        self.tray_status = TrayStatus::unavailable("会话已停止");
        if let Some(mut server) = self.ipc.take() {
            report.ipc_stopped = server.stop();
        } else {
            report.ipc_stopped = true;
        }
        self.ipc_rx = None;
        if !self.host_hwnd.is_null() {
            let destroyed = unsafe {
                // 安全：先断开窗口过程的信号指针，再销毁本会话隐藏窗口。
                SetWindowLongPtrW(self.host_hwnd, GWLP_USERDATA, 0);
                DestroyWindow(self.host_hwnd) != 0
            };
            report.host_window_destroyed = destroyed;
            self.host_hwnd = ptr::null_mut();
        } else {
            report.host_window_destroyed = true;
        }
        if let Some(mut lock) = self.mutex.take() {
            report.mutex_released = lock.release();
        } else {
            report.mutex_released = true;
        }
        report.focus_restored = self.focus.last_record();
        self.shutdown_report = Some(report.clone());
        report
    }
}

impl Drop for PlatformRuntime {
    /// 兜底清理：正常路径由调用方显式 shutdown，错误或测试提前返回时仍回收系统资源。
    fn drop(&mut self) {
        let _ = self.shutdown();
    }
}

/// 启动独立 P05 会话（等价 `runba start` 的本地路径）。
///
/// 若同 profile 已存在运行实例，尝试向其转发 show 请求并返回 Forwarded；只有真正
/// 取得互斥量才创建运行时、运行消息循环并等待退出，返回真实状态与清理报告。
pub fn start_with_config(config: SessionConfig) -> Result<StartOutcome, String> {
    config.validate()?;
    for attempt in 0..4 {
        match try_acquire_instance_lock(&config.profile)? {
            Some(lock) => {
                let ui = Box::new(NativeShellUi::new());
                let mut runtime = PlatformRuntime::start_with_lock(config, ui, lock)?;
                let loop_result = runtime.run_loop();
                let cleanup = runtime.shutdown();
                let status = runtime.status();
                loop_result?;
                return Ok(StartOutcome::Ran { status, cleanup });
            }
            None => match ipc::forward_show(&config.profile) {
                Ok(status) => return Ok(StartOutcome::Forwarded { status }),
                Err(RequestError::NotRunning) if attempt < 3 => {
                    // 旧实例可能正在退出并释放互斥量/管道，短暂等待后重新尝试获取所有权。
                    std::thread::sleep(Duration::from_millis(80));
                }
                Err(error) => {
                    return Err(format!(
                        "profile `{}` 已有实例，但转发显示请求失败：{error}",
                        config.profile
                    ));
                }
            },
        }
    }
    Err(format!(
        "profile `{}` 实例状态在退出与启动之间不断变化，未能建立会话",
        config.profile
    ))
}

/// 统一平台会话入口（与 Unix 接口约定一致）。
///
/// `command` 支持 start/toggle/quit；start 在已有同 profile 实例时转发 show 并成功
/// 返回，toggle 需要已有实例（没有实例时返回可恢复错误），quit 在没有实例时幂等成功。
pub fn run_session(command: &str, profile: &str, shortcut: &str) -> Result<(), String> {
    validate_profile(profile)?;
    match command {
        "start" => {
            let _ = start_with_config(SessionConfig::new(profile, shortcut))?;
            Ok(())
        }
        "toggle" => {
            ipc::request(profile, SessionRequest::Toggle).map_err(|error| error.to_string())?;
            Ok(())
        }
        "quit" => {
            ipc::quit_instance(profile).map_err(|error| error.to_string())?;
            Ok(())
        }
        other => Err(format!(
            "不支持的会话命令 `{other}`；可用命令为 start / toggle / quit"
        )),
    }
}

/// 向运行中的实例发送任意受支持请求；桌面 CLI 状态/改键/切换复用同一客户端。
pub fn request(profile: &str, request: SessionRequest) -> Result<SessionStatus, RequestError> {
    ipc::request(profile, request)
}

/// 带自定义超时的 IPC 请求；启动前零超时探测避免新实例为不存在的管道等待 1.2 秒。
pub fn request_with_timeout(
    profile: &str,
    request: SessionRequest,
    timeout: Duration,
) -> Result<SessionStatus, RequestError> {
    ipc::request_with_timeout(profile, request, timeout)
}

/// 请求实例退出并等待其进程退出；返回 None 表示当时没有运行实例。
pub fn quit_instance(profile: &str) -> Result<Option<SessionStatus>, RequestError> {
    ipc::quit_instance(profile)
}

/// 当前鼠标所在显示器的信息；非输入桌面无法读取光标位置时回退主显示器。
pub fn cursor_display_info() -> Result<crate::placement::DisplayInfo, String> {
    match win32::cursor_position() {
        Ok(point) => win32::display_for_point(point),
        Err(_) => win32::display_for_primary(),
    }
}

/// 指定屏幕坐标所属显示器信息；只读查询，不移动鼠标。
pub fn display_info_for_point(x: i32, y: i32) -> Result<crate::placement::DisplayInfo, String> {
    win32::display_for_point(windows_sys::Win32::Foundation::POINT { x, y })
}

/// 计算当前鼠标所在显示器的窗口放置，P09 可直接应用返回物理矩形。
pub fn placement_for_cursor(
    logical_width: f64,
    logical_height: f64,
) -> Result<WindowPlacement, String> {
    win32::placement_for_cursor(logical_width, logical_height)
}

/// 按指定屏幕坐标计算窗口放置，供多屏测试和 P09 预览复用同一几何规则。
pub fn placement_for_point(
    x: i32,
    y: i32,
    logical_width: f64,
    logical_height: f64,
) -> Result<WindowPlacement, String> {
    win32::placement_for_point(x, y, logical_width, logical_height)
}

/// 脚本化前台操作测试替身：验证捕获/恢复状态机不触碰真实桌面。
#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    /// 可注入前台窗口句柄、同桌面判断和恢复结果的假实现。
    struct FakeForegroundOps {
        foreground: isize,
        same_desktop: bool,
        restore_result: Result<(), String>,
        restore_calls: Cell<usize>,
    }

    impl ForegroundOps for FakeForegroundOps {
        /// 返回预设前台句柄。
        fn foreground_window(&self) -> isize {
            self.foreground
        }

        /// 返回预设同桌面判断。
        fn is_on_current_desktop(&self, _hwnd: isize) -> bool {
            self.same_desktop
        }

        /// 记录恢复调用次数并返回预设结果。
        fn restore(&self, _hwnd: isize) -> Result<(), String> {
            self.restore_calls.set(self.restore_calls.get() + 1);
            self.restore_result.clone()
        }
    }

    /// 同桌面前台窗口应被捕获并在隐藏时恢复一次，记录 attempted/restored 真值。
    #[test]
    fn tracker_captures_and_restores_once() {
        let ops = FakeForegroundOps {
            foreground: 4242,
            same_desktop: true,
            restore_result: Ok(()),
            restore_calls: Cell::new(0),
        };
        let mut tracker = FocusTracker::default();
        tracker.capture(&ops);
        assert!(tracker.has_previous());
        tracker.restore(&ops);
        assert_eq!(ops.restore_calls.get(), 1);
        let record = tracker.last_record().expect("应记录恢复结果");
        assert!(record.attempted && record.restored);
        assert!(record.reason.is_none());
        assert!(!tracker.has_previous());
        // 再次恢复不得重复调用平台恢复接口或覆盖上次记录。
        tracker.restore(&ops);
        assert_eq!(ops.restore_calls.get(), 1);
        assert!(tracker.last_record().expect("记录应保留").restored);
    }

    /// 跨桌面前台窗口不得捕获；恢复时如实记录未尝试和原因。
    #[test]
    fn tracker_skips_foreground_on_other_desktop() {
        let ops = FakeForegroundOps {
            foreground: 99,
            same_desktop: false,
            restore_result: Ok(()),
            restore_calls: Cell::new(0),
        };
        let mut tracker = FocusTracker::default();
        tracker.capture(&ops);
        assert!(!tracker.has_previous());
        tracker.restore(&ops);
        assert_eq!(ops.restore_calls.get(), 0);
        let record = tracker.last_record().expect("应记录未尝试");
        assert!(!record.attempted && !record.restored);
        assert!(record.reason.is_some());
    }

    /// 启动目标应用成功后隐藏时不恢复先前窗口，避免抢走新应用焦点。
    #[test]
    fn tracker_skips_restore_after_launch_success() {
        let ops = FakeForegroundOps {
            foreground: 88,
            same_desktop: true,
            restore_result: Ok(()),
            restore_calls: Cell::new(0),
        };
        let mut tracker = FocusTracker::default();
        tracker.capture(&ops);
        assert!(tracker.has_previous());
        tracker.skip_for_launch();
        assert!(!tracker.has_previous());
        assert_eq!(ops.restore_calls.get(), 0, "启动成功不应调用前台恢复");
        let record = tracker.last_record().expect("应记录跳过原因");
        assert!(!record.attempted && !record.restored);
        assert!(
            record
                .reason
                .as_deref()
                .is_some_and(|reason| reason.contains("目标应用"))
        );
        tracker.restore(&ops);
        assert_eq!(ops.restore_calls.get(), 0);
    }

    /// 恢复失败必须保留系统原因并标记 attempted=true、restored=false。
    #[test]
    fn tracker_records_restore_failure() {
        let ops = FakeForegroundOps {
            foreground: 7,
            same_desktop: true,
            restore_result: Err("前台锁拒绝".to_owned()),
            restore_calls: Cell::new(0),
        };
        let mut tracker = FocusTracker::default();
        tracker.capture(&ops);
        tracker.restore(&ops);
        let record = tracker.last_record().expect("应记录失败");
        assert!(record.attempted && !record.restored);
        assert_eq!(record.reason.as_deref(), Some("前台锁拒绝"));
        // 显示失败时 clear 后不再恢复。
        tracker.capture(&ops);
        tracker.clear_previous();
        assert!(!tracker.has_previous());
    }
}
