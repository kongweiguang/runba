// @author kongweiguang

//! 基于 Windows 命名管道的单实例 IPC 服务与客户端。
//!
//! 每个 profile 使用由稳定哈希派生的互斥量和管道名，实现同 profile 单实例、
//! `runba toggle/quit/status/rebind` 请求；服务线程只做收发，把业务请求交给
//! 创建窗口的会话线程处理，所有 UI 调用仍发生在同一线程。

use std::ptr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, Sender, SyncSender};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use windows_sys::Win32::Foundation::{
    CloseHandle, ERROR_FILE_NOT_FOUND, ERROR_PIPE_BUSY, ERROR_PIPE_CONNECTED, GENERIC_READ,
    GENERIC_WRITE, GetLastError, HANDLE, HWND, INVALID_HANDLE_VALUE,
};
use windows_sys::Win32::Storage::FileSystem::{
    CreateFileW, FILE_ATTRIBUTE_NORMAL, FlushFileBuffers, OPEN_EXISTING, PIPE_ACCESS_DUPLEX,
    ReadFile, WriteFile,
};
use windows_sys::Win32::System::Pipes::{
    ConnectNamedPipe, CreateNamedPipeW, DisconnectNamedPipe, PIPE_READMODE_BYTE, PIPE_TYPE_BYTE,
    PIPE_UNLIMITED_INSTANCES, PIPE_WAIT, WaitNamedPipeW,
};
use windows_sys::Win32::UI::WindowsAndMessaging::PostMessageW;

use crate::session::{
    RequestError, SessionRequest, SessionResponse, SessionStatus, profile_key, validate_profile,
};
use crate::windows::tray::WM_APP_IPC;
use crate::windows::win32;

const MAX_LINE_BYTES: usize = crate::open_file::MAX_SESSION_REQUEST_BYTES;
const CLIENT_READ_LIMIT: usize = 64 * 1024;

/// IPC 线程与平台会话共享的唤醒槽；发送请求后直接 Notify 主循环，
/// 不再只依赖 WM_APP_IPC 消息（消息失败或 300 秒兜底期间也不会卡住请求）。
type WakeNotifier = Arc<dyn Fn() + Send + Sync>;
type WakeSlot = Arc<Mutex<Option<WakeNotifier>>>;

/// 传给会话线程的 IPC 业务请求及单次响应通道；连接线程等待会话线程处理完再回写客户端。
pub struct IpcEnvelope {
    pub request: SessionRequest,
    pub reply: SyncSender<String>,
}

/// 拥有唯一服务管道句柄的 RAII 包装；仅在管道线程内构造，避免句柄跨线程随意复制。
struct OwnedPipe(HANDLE);

impl Drop for OwnedPipe {
    /// 管道线程退出或错误路径必须关闭监听句柄，防止命名管道实例残留阻止同 profile 重启。
    fn drop(&mut self) {
        // 安全：句柄由 OwnedPipe 独占，Drop 只关闭一次。
        unsafe {
            CloseHandle(self.0);
        }
    }
}

/// 服务端命名管道对象；`stop` 通过一次唤醒连接解开阻塞的 ConnectNamedPipe 并等待线程退出。
pub struct IpcServer {
    pipe_name: String,
    stop: Arc<AtomicBool>,
    join: Option<JoinHandle<()>>,
}

impl IpcServer {
    /// 创建首个命名管道实例并启动后台服务线程。
    ///
    /// 先在调用线程创建管道，确保名称冲突/权限错误立即返回给启动流程；线程只接管
    /// 已创建的句柄并循环接收连接，所有请求通过通道送回窗口线程。
    pub fn start(
        profile: &str,
        hwnd: HWND,
        wake: WakeSlot,
    ) -> Result<(Self, Receiver<IpcEnvelope>), String> {
        let pipe_name = pipe_name(profile);
        let wide_name = win32::wide(&pipe_name);
        // 安全：名称缓冲区以 NUL 结尾；默认安全属性属于当前用户，管道路由在同会话内。
        let raw_handle = unsafe {
            CreateNamedPipeW(
                wide_name.as_ptr(),
                PIPE_ACCESS_DUPLEX,
                PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT,
                PIPE_UNLIMITED_INSTANCES,
                MAX_LINE_BYTES as u32,
                MAX_LINE_BYTES as u32,
                0,
                ptr::null(),
            )
        };
        if raw_handle == INVALID_HANDLE_VALUE {
            return Err(format!(
                "创建命名管道 {pipe_name} 失败：{}",
                win32::error_text(win32::last_error())
            ));
        }
        let (envelope_tx, envelope_rx) = mpsc::channel();
        let stop = Arc::new(AtomicBool::new(false));
        let thread_stop = stop.clone();
        let thread_name = pipe_name.clone();
        let hwnd_raw = hwnd as isize;
        let raw_handle_addr = raw_handle as isize;
        let join = thread::Builder::new()
            .name("runba-ipc".to_owned())
            .spawn(move || {
                // 安全：裸句柄来自刚创建的命名管道，所有权随线程移动且只在线程内使用。
                let pipe = OwnedPipe(raw_handle_addr as HANDLE);
                server_loop(
                    pipe,
                    &thread_name,
                    hwnd_raw,
                    &thread_stop,
                    envelope_tx,
                    wake,
                );
            })
            .map_err(|error| {
                // 安全：线程创建失败时关闭尚未移交的管道句柄，避免泄漏实例。
                unsafe {
                    CloseHandle(raw_handle);
                }
                format!("启动 IPC 服务线程失败：{error}")
            })?;
        Ok((
            Self {
                pipe_name,
                stop,
                join: Some(join),
            },
            envelope_rx,
        ))
    }

    /// 停止服务线程并等待退出。
    ///
    /// 先设置停止标志，再用客户端连接一次唤醒阻塞的 ConnectNamedPipe；若线程正处于
    /// 断开/重连间隙则重试短时间，最后等待线程完全退出后才允许销毁窗口和释放互斥量。
    pub fn stop(&mut self) -> bool {
        let Some(join) = self.join.take() else {
            return true;
        };
        self.stop.store(true, Ordering::SeqCst);
        let wide_name = win32::wide(&self.pipe_name);
        for _ in 0..120 {
            let handle = create_pipe_client(&wide_name);
            if handle != INVALID_HANDLE_VALUE {
                // 安全：唤醒连接只用于解除阻塞，立即关闭客户端句柄。
                unsafe {
                    CloseHandle(handle);
                }
                break;
            }
            if join.is_finished() {
                break;
            }
            thread::sleep(Duration::from_millis(5));
        }
        join.join().is_ok()
    }
}

/// 服务线程主循环：接受连接、读一行请求、交给会话线程处理并写回一行 JSON。
fn server_loop(
    pipe: OwnedPipe,
    _pipe_name: &str,
    hwnd_raw: isize,
    stop: &AtomicBool,
    request_tx: Sender<IpcEnvelope>,
    wake: WakeSlot,
) {
    loop {
        if stop.load(Ordering::SeqCst) {
            break;
        }
        // 安全：pipe 句柄在线程内独占，空 OVERLAPPED 表示同步等待连接。
        let connected = unsafe { ConnectNamedPipe(pipe.0, ptr::null_mut()) };
        if connected == 0 {
            let code = win32::last_error();
            if code == ERROR_PIPE_CONNECTED {
                // 客户端在 ConnectNamedPipe 调用前已连接，视为已连接继续处理。
            } else if stop.load(Ordering::SeqCst)
                || code == windows_sys::Win32::Foundation::ERROR_NO_DATA
                || code == windows_sys::Win32::Foundation::ERROR_BROKEN_PIPE
            {
                if stop.load(Ordering::SeqCst) {
                    break;
                }
                let _ = unsafe { DisconnectNamedPipe(pipe.0) };
                continue;
            } else {
                break;
            }
        }
        if stop.load(Ordering::SeqCst) {
            let _ = unsafe { DisconnectNamedPipe(pipe.0) };
            break;
        }
        let response_line = match read_line(&pipe.0, MAX_LINE_BYTES) {
            Ok(line) => match SessionRequest::parse_line(&line) {
                Ok(request) => dispatch_to_session(&request_tx, request, hwnd_raw, &wake),
                Err(error) => error_response_line(&error),
            },
            Err(error) => error_response_line(&format!("读取 IPC 请求失败：{error}")),
        };
        let mut payload = response_line.into_bytes();
        payload.push(b'\n');
        let _ = write_all(&pipe.0, &payload);
        // 安全：同步写完后刷新缓冲并断开当前客户端，释放管道实例给下一次请求。
        unsafe {
            FlushFileBuffers(pipe.0);
            DisconnectNamedPipe(pipe.0);
        }
    }
}

/// 把请求送入会话线程并等待有界响应；会话线程已退出时返回明确错误而不是挂起客户端。
fn dispatch_to_session(
    request_tx: &Sender<IpcEnvelope>,
    request: SessionRequest,
    hwnd_raw: isize,
    wake: &WakeSlot,
) -> String {
    let (reply_tx, reply_rx) = mpsc::sync_channel(1);
    if request_tx
        .send(IpcEnvelope {
            request,
            reply: reply_tx,
        })
        .is_err()
    {
        return error_response_line("Runba 会话已停止");
    }
    // 先投递 WM_APP_IPC 保持独立消息泵语义，再直接 Notify 主循环兜底；
    // PostMessage 失败或消息泵繁忙时仍由 Notify 立刻触发 poll 消费信封。
    let _ = unsafe { PostMessageW(hwnd_raw as HWND, WM_APP_IPC, 0, 0) };
    if let Ok(guard) = wake.lock()
        && let Some(notifier) = guard.clone()
    {
        notifier();
    }
    match reply_rx.recv_timeout(Duration::from_secs(2)) {
        Ok(line) => line,
        Err(_) => error_response_line("Runba 会话未在时限内处理请求"),
    }
}

/// 构造失败响应单行 JSON；序列化纯数据不会失败，因此简化错误分支。
fn error_response_line(message: &str) -> String {
    SessionResponse::error(message)
        .to_json_line()
        .unwrap_or_else(|_| r#"{"ok":false,"error":"响应序列化失败"}"#.to_owned())
}

/// 从同步管道读取直到换行的一行 UTF-8 文本；超过上限立即拒绝，防止恶意客户端占用内存。
fn read_line(handle: &HANDLE, limit: usize) -> Result<String, String> {
    let mut bytes = Vec::new();
    let mut chunk = [0u8; 512];
    loop {
        let mut read = 0u32;
        // 安全：chunk 为有效栈缓冲，handle 来自本函数所属连接，同步读取最多 512 字节。
        let ok = unsafe {
            ReadFile(
                *handle,
                chunk.as_mut_ptr(),
                chunk.len() as u32,
                &mut read,
                ptr::null_mut(),
            )
        };
        if ok == 0 {
            let code = win32::last_error();
            return Err(win32::error_text(code));
        }
        if read == 0 {
            break;
        }
        bytes.extend_from_slice(&chunk[..read as usize]);
        if bytes.len() > limit {
            return Err(format!("请求超过 {limit} 字节上限"));
        }
        if bytes.contains(&b'\n') {
            break;
        }
    }
    if bytes.is_empty() {
        return Err("客户端未发送请求".to_owned());
    }
    let line = String::from_utf8(bytes).map_err(|_| "请求不是有效 UTF-8".to_owned())?;
    Ok(line.trim_end_matches(['\r', '\n']).to_owned())
}

/// 循环写完全部字节；管道可能分片写入，不能假设一次 WriteFile 写完。
fn write_all(handle: &HANDLE, payload: &[u8]) -> Result<(), String> {
    let mut written_total = 0usize;
    while written_total < payload.len() {
        let mut written = 0u32;
        let remaining = &payload[written_total..];
        // 安全：payload 与 handle 在调用期间有效，写入长度由 Rust 切片保证不越界。
        let ok = unsafe {
            WriteFile(
                *handle,
                remaining.as_ptr(),
                remaining.len() as u32,
                &mut written,
                ptr::null_mut(),
            )
        };
        if ok == 0 || written == 0 {
            return Err(win32::error_text(win32::last_error()));
        }
        written_total += written as usize;
    }
    Ok(())
}

/// 构造当前 profile 的命名管道完整路径；哈希避免非法字符并隔离实例。
pub fn pipe_name(profile: &str) -> String {
    format!(r"\\.\pipe\runba-session-{}", profile_key(profile))
}

/// 构造当前 profile 的本地互斥量名称；仅在当前登录会话命名空间内可见。
pub fn mutex_name(profile: &str) -> String {
    format!(r"Local\Runba.Session.{}", profile_key(profile))
}

/// 直接创建一次管道客户端连接；失败返回空句柄，调用方结合错误码决定是否重试。
fn create_pipe_client(wide_name: &[u16]) -> HANDLE {
    // 安全：名称以 NUL 结尾，客户端只读写单行文本协议，使用同步阻塞模式。
    unsafe {
        CreateFileW(
            wide_name.as_ptr(),
            GENERIC_READ | GENERIC_WRITE,
            0,
            ptr::null(),
            OPEN_EXISTING,
            FILE_ATTRIBUTE_NORMAL,
            ptr::null_mut(),
        )
    }
}

/// 在超时内连接指定 profile 的 IPC 管道，把“没有实例”和“管道忙/其他错误”区分开。
fn connect_pipe(profile: &str, timeout: Duration) -> Result<HANDLE, RequestError> {
    validate_profile(profile).map_err(RequestError::InvalidArgument)?;
    let name = pipe_name(profile);
    let wide_name = win32::wide(&name);
    let deadline = Instant::now() + timeout;
    let mut last_code: u32;
    loop {
        let handle = create_pipe_client(&wide_name);
        if handle != INVALID_HANDLE_VALUE {
            return Ok(handle);
        }
        // 安全：紧接 CreateFileW 失败读取线程错误码。
        last_code = unsafe { GetLastError() };
        let now = Instant::now();
        if now >= deadline {
            break;
        }
        if last_code == ERROR_PIPE_BUSY {
            let remaining = deadline
                .saturating_duration_since(now)
                .as_millis()
                .clamp(1, 100) as u32;
            // 安全：仅在错误码为管道忙时等待现有管道实例释放，超时有界。
            unsafe {
                WaitNamedPipeW(wide_name.as_ptr(), remaining);
            }
        } else if last_code == ERROR_FILE_NOT_FOUND {
            thread::sleep(Duration::from_millis(15));
        } else {
            break;
        }
    }
    if last_code == ERROR_FILE_NOT_FOUND {
        Err(RequestError::NotRunning)
    } else if last_code == ERROR_PIPE_BUSY {
        Err(RequestError::Transport(
            "命名管道持续忙，无法连接实例".to_owned(),
        ))
    } else {
        Err(RequestError::Transport(format!(
            "连接命名管道失败：{}",
            win32::error_text(last_code)
        )))
    }
}

/// 发送单条请求并读取响应，超时适用于连接、写入和读取的整个客户端路径。
pub fn request_with_timeout(
    profile: &str,
    request: SessionRequest,
    timeout: Duration,
) -> Result<SessionStatus, RequestError> {
    let handle = connect_pipe(profile, timeout.min(Duration::from_millis(1200)))?;
    // 客户端句柄用局部守卫保证所有返回路径关闭。
    let handle = OwnedPipe(handle);
    let mut payload = request.to_line().into_bytes();
    payload.push(b'\n');
    write_all(&handle.0, &payload).map_err(RequestError::Transport)?;
    // 安全：同步刷新客户端写入缓冲，使服务线程立即读到请求。
    unsafe {
        FlushFileBuffers(handle.0);
    }
    let line = read_client_line(&handle.0, timeout).map_err(RequestError::Transport)?;
    let response = SessionResponse::from_json_line(&line).map_err(RequestError::Protocol)?;
    if !response.ok {
        return Err(RequestError::Rejected(
            response
                .error
                .unwrap_or_else(|| "实例未说明拒绝原因".to_owned()),
        ));
    }
    response
        .status
        .ok_or_else(|| RequestError::Protocol("成功响应缺少状态字段".to_owned()))
}

/// 读取服务端一行响应，直到换行或对端关闭；限制最大体积避免异常服务端拖垮客户端。
fn read_client_line(handle: &HANDLE, timeout: Duration) -> Result<String, String> {
    let deadline = Instant::now() + timeout;
    let mut bytes = Vec::new();
    let mut chunk = [0u8; 1024];
    loop {
        let mut read = 0u32;
        // 安全：chunk 为有效栈缓冲，handle 由局部 OwnedPipe 独占。
        let ok = unsafe {
            ReadFile(
                *handle,
                chunk.as_mut_ptr(),
                chunk.len() as u32,
                &mut read,
                ptr::null_mut(),
            )
        };
        if ok == 0 {
            return Err(win32::error_text(win32::last_error()));
        }
        if read == 0 {
            break;
        }
        bytes.extend_from_slice(&chunk[..read as usize]);
        if bytes.len() > CLIENT_READ_LIMIT {
            return Err("响应超过大小上限".to_owned());
        }
        if bytes.contains(&b'\n') {
            break;
        }
        if Instant::now() >= deadline {
            return Err("等待 IPC 响应超时".to_owned());
        }
    }
    if bytes.is_empty() {
        return Err("服务端关闭连接且没有响应".to_owned());
    }
    String::from_utf8(bytes).map_err(|_| "响应不是有效 UTF-8".to_owned())
}

/// 以默认超时发送请求；用于 CLI 状态/切换/改键和二次启动转发。
pub fn request(profile: &str, request: SessionRequest) -> Result<SessionStatus, RequestError> {
    request_with_timeout(profile, request, Duration::from_millis(1200))
}

/// 二次启动转发显示请求时给刚启动的主实例更宽裕的管道就绪时间。
pub fn forward_show(profile: &str) -> Result<SessionStatus, RequestError> {
    request_with_timeout(profile, SessionRequest::Show, Duration::from_millis(1800))
}

/// 请求实例退出并等待其进程真正结束，确保互斥量和管道清理后再返回。
///
/// 没有运行实例时返回 `Ok(None)` 以保持 quit 幂等；等待超时作为传输错误上报，
/// 不把收到确认误当清理完成。
pub fn quit_instance(profile: &str) -> Result<Option<SessionStatus>, RequestError> {
    validate_profile(profile).map_err(RequestError::InvalidArgument)?;
    match request_with_timeout(profile, SessionRequest::Quit, Duration::from_millis(1200)) {
        Ok(status) => {
            if status.pid != std::process::id() {
                win32::wait_for_process_exit(status.pid, 5000).map_err(RequestError::Transport)?;
            }
            Ok(Some(status))
        }
        Err(RequestError::NotRunning) => Ok(None),
        Err(error) => Err(error),
    }
}
