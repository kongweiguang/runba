// @author kongweiguang

//! 受控 Windows 剪贴板监听器。
//!
//! 只有桌面历史服务在用户单独授权启用后调用 `start` 才会创建专用线程、隐藏顶层
//! 窗口并注册 `AddClipboardFormatListener`；构造和停止阶段不读取剪贴板。隐藏窗口
//! 使用不带可见样式的顶层弹窗，以便同时接收 `WM_CLIPBOARDUPDATE` 与系统广播的
//! `WM_POWERBROADCAST`；消息只在本线程处理，不注入消息泵到 GPUI 主线程。
//! `stop` 投递退出消息后同步 `join`，确保撤权/停用返回时监听已真正停止。

use std::mem::size_of;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::ptr;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};

use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows_sys::Win32::System::DataExchange::{
    AddClipboardFormatListener, RemoveClipboardFormatListener,
};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GWLP_USERDATA, GetMessageW,
    GetWindowThreadProcessId, MSG, PBT_APMRESUMEAUTOMATIC, PBT_APMRESUMESUSPEND, PBT_APMSUSPEND,
    PostMessageW, PostQuitMessage, PostThreadMessageW, RegisterClassExW, SetWindowLongPtrW,
    TranslateMessage, UnregisterClassW, WM_APP, WM_CLIPBOARDUPDATE, WM_DESTROY, WM_POWERBROADCAST,
    WM_QUIT, WNDCLASSEXW, WS_EX_TOOLWINDOW, WS_POPUP,
};

use super::clipboard_reader::capture_clipboard;
use crate::types::{MonitorConfig, MonitorEvent, NativeError, NativePowerEvent};

/// 自定义退出消息；只投递给本模块创建的隐藏窗口，不与系统消息冲突。
const WM_RUNBA_MONITOR_STOP: u32 = WM_APP + 0x51;
/// 窗口类名序号；每个监听线程使用独立类名，避免快速重启时旧类尚未注销。
static MONITOR_CLASS_SEQ: AtomicU64 = AtomicU64::new(1);

/// 监听线程持有的窗口状态；在窗口销毁后由线程回收，WndProc 不释放该内存。
struct WindowState {
    callback: Arc<dyn Fn(MonitorEvent) + Send + Sync>,
    config: MonitorConfig,
    suspended: AtomicBool,
}

/// 正在运行的监听线程句柄；持有关闭所需窗口、线程 ID 与 join 句柄。
struct RunningMonitor {
    window: isize,
    thread_id: u32,
    join: JoinHandle<()>,
}

/// Windows 受控剪贴板监听器；构造无系统 I/O，`start`/`stop` 生命周期串行化。
pub struct ClipboardMonitor {
    config: MonitorConfig,
    state: Mutex<Option<RunningMonitor>>,
}

impl ClipboardMonitor {
    /// 保存采集上限但不注册监听、不创建窗口或线程，也不读取剪贴板。
    pub fn new(config: MonitorConfig) -> Self {
        Self {
            config,
            state: Mutex::new(None),
        }
    }

    /// 启动独立监听线程并等待窗口注册完成；重复启动返回明确错误而不是叠加线程。
    pub fn start(
        &self,
        callback: Arc<dyn Fn(MonitorEvent) + Send + Sync>,
    ) -> Result<(), NativeError> {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if state.is_some() {
            return Err(NativeError::unavailable("剪贴板历史监听已在运行"));
        }
        let (ready_tx, ready_rx) = mpsc::channel::<Result<(isize, u32), NativeError>>();
        let config = self.config;
        let join = thread::Builder::new()
            .name("runba-clipboard-history".to_owned())
            .spawn(move || monitor_thread(callback, config, ready_tx))
            .map_err(|_| NativeError::unavailable("无法创建剪贴板历史监听线程"))?;
        match ready_rx.recv() {
            Ok(Ok((window, thread_id))) => {
                *state = Some(RunningMonitor {
                    window,
                    thread_id,
                    join,
                });
                Ok(())
            }
            Ok(Err(error)) => {
                let _ = join.join();
                Err(error)
            }
            Err(_) => {
                let _ = join.join();
                Err(NativeError::unavailable("剪贴板历史监听线程提前退出"))
            }
        }
    }

    /// 同步停止监听并等待线程清理窗口与监听注册；未启动时幂等成功。
    pub fn stop(&self) -> Result<(), NativeError> {
        let running = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .take();
        let Some(running) = running else {
            return Ok(());
        };
        // SAFETY: window 是本进程隐藏窗口的有效句柄；停止消息只触发本模块的退出分支。
        let posted =
            unsafe { PostMessageW(running.window as HWND, WM_RUNBA_MONITOR_STOP, 0, 0) } != 0;
        if !posted {
            // 窗口可能已销毁但线程尚未退出，再用线程消息兜底投递 WM_QUIT。
            // SAFETY: thread_id 来自监听线程内创建的窗口，WM_QUIT 仅终止其消息循环。
            unsafe {
                PostThreadMessageW(running.thread_id, WM_QUIT, 0, 0);
            }
        }
        running
            .join
            .join()
            .map_err(|_| NativeError::unavailable("剪贴板历史监听线程异常退出"))
    }

    /// 仅反映本对象记录的线程状态，不探查系统剪贴板或窗口权限。
    pub fn is_running(&self) -> bool {
        self.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .is_some()
    }
}

impl Drop for ClipboardMonitor {
    /// 宿主忘记显式停止时兜底回收线程，避免监听器在进程退出前持续占用回调。
    fn drop(&mut self) {
        let _ = self.stop();
    }
}

/// 监听线程主函数：创建隐藏顶层窗口、注册监听并运行专属消息循环。
fn monitor_thread(
    callback: Arc<dyn Fn(MonitorEvent) + Send + Sync>,
    config: MonitorConfig,
    ready: mpsc::Sender<Result<(isize, u32), NativeError>>,
) {
    // SAFETY: 获取当前模块实例句柄用于窗口类注册，不增加引用计数且无需释放。
    let instance = unsafe { GetModuleHandleW(ptr::null()) };
    if instance.is_null() {
        let _ = ready.send(Err(NativeError::unavailable("无法获取窗口实例句柄")));
        return;
    }
    let sequence = MONITOR_CLASS_SEQ.fetch_add(1, Ordering::Relaxed);
    let class_name = wide_string(&format!(
        "RunbaClipboardHistoryMonitor_{}_{}",
        std::process::id(),
        sequence
    ));
    let window_title = wide_string("Runba Clipboard History Monitor");
    let window_class = WNDCLASSEXW {
        cbSize: size_of::<WNDCLASSEXW>() as u32,
        style: 0,
        lpfnWndProc: Some(window_proc),
        cbClsExtra: 0,
        cbWndExtra: 0,
        hInstance: instance,
        hIcon: ptr::null_mut(),
        hCursor: ptr::null_mut(),
        hbrBackground: ptr::null_mut(),
        lpszMenuName: ptr::null(),
        lpszClassName: class_name.as_ptr(),
        hIconSm: ptr::null_mut(),
    };
    // SAFETY: 窗口类结构字段完整，类名缓冲区在本线程整个生命周期内保持有效。
    let atom = unsafe { RegisterClassExW(&window_class) };
    if atom == 0 {
        let _ = ready.send(Err(NativeError::unavailable("无法注册剪贴板监听窗口类")));
        return;
    }

    // 隐藏顶层弹窗而非 HWND_MESSAGE：消息专用窗口不接收系统广播，
    // 而电源挂起/唤醒通过 WM_POWERBROADCAST 广播到顶层窗口。
    // SAFETY: 不显示窗口；父窗口与菜单为空，创建后只在本线程消息循环使用。
    let window = unsafe {
        CreateWindowExW(
            WS_EX_TOOLWINDOW,
            class_name.as_ptr(),
            window_title.as_ptr(),
            WS_POPUP,
            0,
            0,
            0,
            0,
            ptr::null_mut(),
            ptr::null_mut(),
            instance,
            ptr::null(),
        )
    };
    if window.is_null() {
        // SAFETY: 类由本线程刚注册且窗口创建失败，必须注销类。
        unsafe {
            UnregisterClassW(class_name.as_ptr(), instance);
        }
        let _ = ready.send(Err(NativeError::unavailable("无法创建剪贴板监听窗口")));
        return;
    }

    let state = Box::new(WindowState {
        callback,
        config,
        suspended: AtomicBool::new(false),
    });
    let state_pointer = (&*state as *const WindowState) as isize;
    // SAFETY: 状态 Box 在 DestroyWindow 返回后才释放，生命周期覆盖所有窗口消息。
    unsafe {
        SetWindowLongPtrW(window, GWLP_USERDATA, state_pointer);
    }
    // SAFETY: window 为本线程刚创建的隐藏窗口，监听器在窗口销毁前同步注销。
    if unsafe { AddClipboardFormatListener(window) } == 0 {
        // SAFETY: 清理由本线程创建的窗口与窗口类，状态 Box 随后安全释放。
        unsafe {
            DestroyWindow(window);
            UnregisterClassW(class_name.as_ptr(), instance);
        }
        let _ = ready.send(Err(NativeError::unavailable("无法注册系统剪贴板监听")));
        return;
    }

    let mut process_id = 0u32;
    // SAFETY: window 有效，GetWindowThreadProcessId 同步返回所属线程与进程 ID。
    let thread_id = unsafe { GetWindowThreadProcessId(window, &mut process_id) };
    let _ = ready.send(Ok((window as isize, thread_id)));

    let mut message = MSG::default();
    loop {
        // SAFETY: message 为本栈有效 MSG，线程消息循环必须消费到 WM_QUIT。
        let result = unsafe { GetMessageW(&mut message, ptr::null_mut(), 0, 0) };
        if result <= 0 {
            break;
        }
        // SAFETY: MSG 来自 GetMessageW 且窗口过程属当前 UI 线程。
        unsafe {
            TranslateMessage(&message);
            DispatchMessageW(&message);
        }
    }

    // SAFETY: 先移除剪贴板监听再销毁窗口，最后注销本线程注册的窗口类。
    unsafe {
        RemoveClipboardFormatListener(window);
        DestroyWindow(window);
        UnregisterClassW(class_name.as_ptr(), instance);
    }
    drop(state);
}

/// 隐藏窗口的消息过程：只处理剪贴板、电源与退出消息，其余交回系统默认处理。
unsafe extern "system" fn window_proc(
    window: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if message == WM_CLIPBOARDUPDATE
        || message == WM_POWERBROADCAST
        || message == WM_RUNBA_MONITOR_STOP
    {
        let pointer = unsafe {
            windows_sys::Win32::UI::WindowsAndMessaging::GetWindowLongPtrW(window, GWLP_USERDATA)
        };
        if pointer != 0 {
            let state = unsafe { &*(pointer as *const WindowState) };
            match message {
                WM_CLIPBOARDUPDATE => {
                    if !state.suspended.load(Ordering::SeqCst)
                        && let Some(event) = capture_clipboard(window, &state.config)
                    {
                        invoke_callback(&state.callback, MonitorEvent::Clipboard(event));
                    }
                    return 0;
                }
                WM_POWERBROADCAST => {
                    match wparam as u32 {
                        PBT_APMSUSPEND => {
                            state.suspended.store(true, Ordering::SeqCst);
                            invoke_callback(
                                &state.callback,
                                MonitorEvent::Power(NativePowerEvent::Suspend),
                            );
                        }
                        PBT_APMRESUMESUSPEND | PBT_APMRESUMEAUTOMATIC => {
                            state.suspended.store(false, Ordering::SeqCst);
                            invoke_callback(
                                &state.callback,
                                MonitorEvent::Power(NativePowerEvent::Resume),
                            );
                        }
                        _ => {}
                    }
                    return 1;
                }
                WM_RUNBA_MONITOR_STOP => {
                    // SAFETY: 退出消息只投递给本模块隐藏窗口，投递后结束消息循环。
                    unsafe {
                        PostQuitMessage(0);
                    }
                    return 0;
                }
                _ => {}
            }
        }
    }
    if message == WM_DESTROY {
        // SAFETY: 窗口销毁时退出线程消息循环，与停止消息一致保持幂等。
        unsafe {
            PostQuitMessage(0);
        }
        return 0;
    }
    // SAFETY: 其余消息交回系统默认窗口过程，指针参数由系统保证有效。
    unsafe { DefWindowProcW(window, message, wparam, lparam) }
}

/// 在窗口过程边界隔离回调 panic，避免一次上层异常破坏系统消息分发。
fn invoke_callback(callback: &Arc<dyn Fn(MonitorEvent) + Send + Sync>, event: MonitorEvent) {
    let _ = catch_unwind(AssertUnwindSafe(|| callback(event)));
}

/// 把 Rust 字符串转为以 NUL 结尾的 UTF-16 缓冲区，供 Win32 窗口类/标题 API 使用。
fn wide_string(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(std::iter::once(0)).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 构造监听器只保存配置，不创建窗口或线程；未启动时停止保持幂等。
    #[test]
    fn constructor_is_inert_and_stop_is_idempotent() {
        let monitor = ClipboardMonitor::new(MonitorConfig::default());
        assert!(!monitor.is_running());
        monitor.stop().expect("未启动停止应成功");
        assert!(!monitor.is_running());
    }
}
