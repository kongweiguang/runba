// @author kongweiguang

//! Win32 基础调用封装。
//!
//! 所有 `unsafe` 都集中在本模块的小函数中，并逐处说明指针、句柄生命周期和线程约束；
//! 上层运行时只处理安全 Rust 数据结构，避免 UI/协议逻辑散落裸指针。

use std::mem::{size_of, zeroed};
use std::ptr;

use windows_sys::Win32::Foundation::{
    CloseHandle, ERROR_FILE_NOT_FOUND, GetLastError, HWND, POINT, RECT, WAIT_FAILED, WAIT_OBJECT_0,
    WAIT_TIMEOUT,
};
use windows_sys::Win32::Graphics::Gdi::{
    GetMonitorInfoW, MONITOR_DEFAULTTONEAREST, MONITOR_DEFAULTTOPRIMARY, MONITORINFO,
    MonitorFromPoint,
};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::System::StationsAndDesktops::{
    CloseDesktop, GetThreadDesktop, OpenInputDesktop,
};
use windows_sys::Win32::System::Threading::{
    AttachThreadInput, GetCurrentThreadId, OpenProcess, PROCESS_SYNCHRONIZE, WaitForSingleObject,
};
use windows_sys::Win32::UI::HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::SetFocus;
use windows_sys::Win32::UI::WindowsAndMessaging::{
    BringWindowToTop, DispatchMessageW, GetCursorPos, GetForegroundWindow, GetWindowRect,
    GetWindowThreadProcessId, IsWindow, IsWindowVisible, MSG, MWMO_INPUTAVAILABLE,
    MsgWaitForMultipleObjectsEx, PM_REMOVE, PeekMessageW, QS_ALLINPUT, SW_HIDE, SW_SHOWNOACTIVATE,
    SW_SHOWNORMAL, SWP_NOACTIVATE, SWP_NOZORDER, SetForegroundWindow, SetWindowPos, ShowWindow,
    TranslateMessage,
};

use crate::placement::{DisplayInfo, Rect, WindowPlacement, compute_placement};

/// 把 Rust 文本转换成以 NUL 结尾的 UTF-16 缓冲区。
///
/// Win32 宽字符 API 不接受 Rust 的 UTF-8 字符串，统一通过此函数转换可避免各调用点
/// 对长度或结尾 NUL 处理不一致。
pub fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(std::iter::once(0)).collect()
}

/// 把文本复制到 Win32 固定长度宽字符数组并保证 NUL 结尾，超长部分截断。
///
/// 托盘提示、通知信息都是定长内联数组，直接复制可避免悬空指针，并保证任何长度下
/// 字符串都以 NUL 结束。
pub fn copy_wide<const N: usize>(destination: &mut [u16; N], text: &str) {
    let encoded: Vec<u16> = text
        .encode_utf16()
        .filter(|ch| *ch != 0)
        .take(N.saturating_sub(1))
        .collect();
    destination.fill(0);
    destination[..encoded.len()].copy_from_slice(&encoded);
}

/// 读取当前线程的 Win32 最后错误码。
pub fn last_error() -> u32 {
    // GetLastError 只读取线程局部状态，必须紧跟失败 API 调用。
    unsafe { GetLastError() }
}

/// 把 Win32 错误码格式化为带系统描述的原因文本，便于用户和测试定位失败。
pub fn error_text(code: u32) -> String {
    let system = std::io::Error::from_raw_os_error(code as i32);
    format!("Win32 错误 {code}: {system}")
}

/// 获取当前进程模块句柄，用于注册窗口类与创建窗口。
pub fn module_handle() -> isize {
    // GetModuleHandleW(NULL) 返回当前可执行模块句柄，不增加引用计数，无需释放。
    unsafe { GetModuleHandleW(ptr::null()) as isize }
}

/// 读取全局鼠标位置；只查询不移动，测试和服务都不会改变用户鼠标。
pub fn cursor_position() -> Result<POINT, String> {
    let mut point = POINT { x: 0, y: 0 };
    // GetCursorPos 写回调用方栈上结构，所有权由 Rust 侧保证。
    let ok = unsafe { GetCursorPos(&mut point) };
    if ok == 0 {
        Err(format!("读取鼠标位置失败：{}", error_text(last_error())))
    } else {
        Ok(point)
    }
}

/// 把 Win32 RECT 转换为平台矩形类型，避免上层直接依赖 windows-sys 布局。
fn rect_from_win(rect: RECT) -> Rect {
    Rect::new(
        rect.left,
        rect.top,
        rect.right.saturating_sub(rect.left),
        rect.bottom.saturating_sub(rect.top),
    )
}

/// 查询指定显示器句柄的矩形、工作区与有效 DPI。
///
/// 使用 `MONITOR_DEFAULTTONEAREST` 保证即使坐标落在屏幕缝隙也会返回最近显示器；
/// DPI 查询失败时回退 96，保证定位窗口仍能完成而不是让启动器完全打不开。
fn display_from_monitor(monitor: isize) -> Result<DisplayInfo, String> {
    let mut info: MONITORINFO = unsafe {
        // MONITORINFO 是 C 结构，必须零初始化后填写 cbSize；所有指针都由本函数持有。
        zeroed()
    };
    info.cbSize = size_of::<MONITORINFO>() as u32;
    // GetMonitorInfoW 只在有效 HMONITOR 上写入调用方提供的 MONITORINFO。
    let ok = unsafe { GetMonitorInfoW(monitor as _, &mut info) };
    if ok == 0 {
        return Err(format!(
            "读取显示器工作区失败：{}",
            error_text(last_error())
        ));
    }
    let mut dpi_x: u32 = 96;
    let mut dpi_y: u32 = 96;
    // GetDpiForMonitor 是只读查询；无显式 DPI 的旧环境失败时保留 96 兜底。
    let hr = unsafe { GetDpiForMonitor(monitor as _, MDT_EFFECTIVE_DPI, &mut dpi_x, &mut dpi_y) };
    let dpi = if hr >= 0 && dpi_x > 0 { dpi_x } else { 96 };
    Ok(DisplayInfo {
        monitor: rect_from_win(info.rcMonitor),
        work_area: rect_from_win(info.rcWork),
        dpi,
    })
}

/// 查询包含指定屏幕坐标的显示器信息；只读调用，不修改系统显示配置。
pub fn display_for_point(point: POINT) -> Result<DisplayInfo, String> {
    // MonitorFromPoint 按点查找最近显示器，返回句柄由系统管理无需释放。
    let monitor = unsafe { MonitorFromPoint(point, MONITOR_DEFAULTTONEAREST) };
    if monitor.is_null() {
        return Err(format!("无法定位显示器：{}", error_text(last_error())));
    }
    display_from_monitor(monitor as isize)
}

/// 查询主显示器信息；用于光标查询在非输入桌面/受限会话中失败时的兜底。
///
/// 仍只调只读显示器查询，不切换桌面或改变光标位置，保证启动器在私有桌面测试和
/// 无输入桌面的自动化环境中也能得到稳定可用的工作区与 DPI。
pub fn display_for_primary() -> Result<DisplayInfo, String> {
    // MONITOR_DEFAULTTOPRIMARY 确保即使原点不在主屏也返回主显示器。
    let monitor = unsafe { MonitorFromPoint(POINT { x: 0, y: 0 }, MONITOR_DEFAULTTOPRIMARY) };
    if monitor.is_null() {
        return Err(format!("无法定位主显示器：{}", error_text(last_error())));
    }
    display_from_monitor(monitor as isize)
}

/// 计算当前鼠标所在显示器的启动器放置，供首次显示、托盘/快捷键唤出和 P09 复用。
///
/// 正常桌面按光标所在屏；非输入桌面（如私有测试桌面）禁止 GetCursorPos 时回退主屏，
/// 避免为了定位窗口而切桌面或伪造鼠标。
pub fn placement_for_cursor(
    logical_width: f64,
    logical_height: f64,
) -> Result<WindowPlacement, String> {
    match cursor_position() {
        Ok(point) => placement_for_point(point.x, point.y, logical_width, logical_height),
        Err(_) => {
            let display = display_for_primary()?;
            Ok(compute_placement(
                display.monitor,
                display.work_area,
                display.dpi,
                logical_width,
                logical_height,
            ))
        }
    }
}

/// 按指定屏幕坐标计算启动器放置；测试可传入合成坐标验证多屏而不移动真实鼠标。
pub fn placement_for_point(
    x: i32,
    y: i32,
    logical_width: f64,
    logical_height: f64,
) -> Result<WindowPlacement, String> {
    let display = display_for_point(POINT { x, y })?;
    Ok(compute_placement(
        display.monitor,
        display.work_area,
        display.dpi,
        logical_width,
        logical_height,
    ))
}

/// 读取当前前台窗口句柄；0 表示系统当前没有前台窗口。
pub fn foreground_window() -> isize {
    // GetForegroundWindow 只读查询当前桌面状态，不改变焦点。
    unsafe { GetForegroundWindow() as isize }
}

/// 判断窗口句柄是否仍指向有效窗口。
pub fn is_window(hwnd: isize) -> bool {
    if hwnd == 0 {
        return false;
    }
    // IsWindow 对任意句柄只做有效性查询，不会向窗口发送消息。
    unsafe { IsWindow(hwnd as _) != 0 }
}

/// 判断窗口是否可见；焦点恢复前确保目标窗口确实可激活。
pub fn is_window_visible(hwnd: isize) -> bool {
    if hwnd == 0 {
        return false;
    }
    // IsWindowVisible 只读查询 WS_VISIBLE 状态。
    unsafe { IsWindowVisible(hwnd as _) != 0 }
}

/// 判断窗口是否与当前线程位于同一桌面；跨桌面窗口绝不参与焦点附加或恢复。
///
/// 私有测试桌面中 GetForegroundWindow 可能返回真实用户桌面窗口，若直接对其
/// AttachThreadInput 或 SetForegroundWindow 会影响用户输入环境；该检查保证
/// 平台只在当前桌面内操作本会话捕获的窗口。
pub fn is_window_on_current_desktop(hwnd: isize) -> bool {
    if hwnd == 0 {
        return false;
    }
    let mut pid = 0u32;
    // 安全：GetWindowThreadProcessId 只读查询窗口所属线程并填充调用方 PID。
    let window_thread = unsafe { GetWindowThreadProcessId(hwnd as _, &mut pid) };
    if window_thread == 0 {
        return false;
    }
    // 安全：GetThreadDesktop 返回线程所属桌面句柄，无需释放，只做相等比较。
    let current_desktop = unsafe { GetThreadDesktop(GetCurrentThreadId()) };
    let window_desktop = unsafe { GetThreadDesktop(window_thread) };
    !current_desktop.is_null() && !window_desktop.is_null() && current_desktop == window_desktop
}

/// 把先前捕获的前台窗口恢复为前台窗口。
///
/// 先直接请求，失败时临时附加当前线程与当前前台线程输入队列再重试，解决从后台
/// 进程（热键/托盘回调）唤起后 Windows 前台锁阻止直接切换的常见情况。所有操作
/// 只涉及本会话捕获的窗口句柄，不安装全局钩子，也不遍历其他进程。
pub fn restore_foreground(hwnd: isize) -> Result<(), String> {
    if hwnd == 0 {
        return Err("先前没有可恢复的前台窗口".to_owned());
    }
    if !is_window(hwnd) {
        return Err("先前的前台窗口已关闭".to_owned());
    }
    if !is_window_visible(hwnd) {
        return Err("先前的前台窗口不可见".to_owned());
    }
    if !is_window_on_current_desktop(hwnd) {
        return Err("先前的前台窗口不在当前桌面，已跳过恢复".to_owned());
    }
    if foreground_window() == hwnd {
        return Ok(());
    }
    // 安全：SetForegroundWindow 仅接收已校验句柄，不持有或解引用 Rust 指针。
    let direct = unsafe { SetForegroundWindow(hwnd as _) };
    if direct != 0 && foreground_window() == hwnd {
        return Ok(());
    }
    let current_thread = unsafe {
        // GetCurrentThreadId 只返回线程 ID，没有指针/生命周期风险。
        GetCurrentThreadId()
    };
    let foreground = foreground_window();
    let foreground_thread = if foreground != 0 && is_window_on_current_desktop(foreground) {
        let mut pid = 0u32;
        // GetWindowThreadProcessId 只填充调用方提供的进程 PID，不长期持有窗口。
        unsafe { GetWindowThreadProcessId(foreground as _, &mut pid) }
    } else {
        0
    };
    let attached = if foreground_thread != 0 && foreground_thread != current_thread {
        // AttachThreadInput 只连接同一桌面上的输入队列，调用后必须成对分离。
        unsafe { AttachThreadInput(current_thread, foreground_thread, 1) != 0 }
    } else {
        false
    };
    // 安全：BringWindowToTop/SetForegroundWindow 仅作用在有效窗口句柄上。
    let brought = unsafe { BringWindowToTop(hwnd as _) != 0 };
    let retried = unsafe { SetForegroundWindow(hwnd as _) != 0 };
    if attached {
        // 解除附加；即使前面调用失败也必须恢复原输入队列关系。
        unsafe {
            AttachThreadInput(current_thread, foreground_thread, 0);
        }
    }
    if (brought || retried) && foreground_window() == hwnd {
        Ok(())
    } else {
        Err(format!(
            "恢复先前前台窗口失败：{}",
            error_text(last_error())
        ))
    }
}

/// 判断当前线程是否位于系统当前输入桌面。
///
/// 真实用户桌面为 true；私有测试桌面返回 false，平台据此只以不激活方式显示窗口，
/// 避免在非输入桌面上强行激活引发跨桌面焦点副作用或销毁同步等待。
pub fn current_thread_on_input_desktop() -> bool {
    // 安全：GetThreadDesktop 返回线程桌面句柄，无需释放，只用于句柄比较。
    let current = unsafe { GetThreadDesktop(GetCurrentThreadId()) };
    if current.is_null() {
        return false;
    }
    // DESKTOP_READOBJECTS 只读打开当前输入桌面，不切换也不修改桌面状态。
    const DESKTOP_READOBJECTS: u32 = 0x0001;
    // 安全：OpenInputDesktop 返回本函数拥有的句柄，比较后必须 CloseDesktop。
    let input = unsafe { OpenInputDesktop(0, 0, DESKTOP_READOBJECTS) };
    if input.is_null() {
        return false;
    }
    let same = current == input;
    // 安全：只关闭本函数从 OpenInputDesktop 获得的句柄。
    unsafe {
        CloseDesktop(input);
    }
    same
}

/// 显示并激活一个顶层窗口；返回系统实际是否把它设为前台。
///
/// 仅在输入桌面上执行激活，遵循系统前台锁并尝试输入队列附加兜底；非输入桌面上
/// 使用不激活显示，既保证窗口真实可见/可测量，又不影响真实用户桌面的焦点。
pub fn show_and_activate_window(hwnd: HWND) -> bool {
    if !current_thread_on_input_desktop() {
        // 安全：只显示本会话窗口且不改变焦点/Z 顺序，私有桌面测试据此验证可见性。
        unsafe {
            ShowWindow(hwnd, SW_SHOWNOACTIVATE);
        }
        return false;
    }
    // 安全：调用方传入本会话窗口句柄；ShowWindow/SetForegroundWindow 不持有指针。
    unsafe {
        ShowWindow(hwnd, SW_SHOWNORMAL);
    }
    let direct = unsafe { SetForegroundWindow(hwnd) != 0 };
    let _ = unsafe { SetFocus(hwnd) };
    if direct && foreground_window() == hwnd as isize {
        return true;
    }
    let current_thread = unsafe { GetCurrentThreadId() };
    let foreground = foreground_window();
    let foreground_thread = if foreground != 0 && is_window_on_current_desktop(foreground) {
        let mut pid = 0u32;
        unsafe { GetWindowThreadProcessId(foreground as _, &mut pid) }
    } else {
        0
    };
    let attached = if foreground_thread != 0 && foreground_thread != current_thread {
        unsafe { AttachThreadInput(current_thread, foreground_thread, 1) != 0 }
    } else {
        false
    };
    let ok = unsafe {
        BringWindowToTop(hwnd);
        SetForegroundWindow(hwnd) != 0
    };
    if attached {
        unsafe {
            AttachThreadInput(current_thread, foreground_thread, 0);
        }
    }
    ok && foreground_window() == hwnd as isize
}

/// 读取窗口当前物理矩形；失败返回 None，由调用方决定是否视为错误。
pub fn window_rect(hwnd: HWND) -> Option<Rect> {
    let mut rect: RECT = unsafe {
        // GetWindowRect 只写入该 RECT；窗口有效性检查在调用前完成。
        zeroed()
    };
    // 安全：hwnd 来自本会话窗口，rect 是有效栈内存。
    let ok = unsafe { GetWindowRect(hwnd, &mut rect) };
    if ok == 0 {
        None
    } else {
        Some(rect_from_win(rect))
    }
}

/// 隐藏窗口但不销毁，保留句柄供再次显示。
pub fn hide_window(hwnd: HWND) {
    // 安全：只对调用方持有的窗口句柄调用 ShowWindow。
    unsafe {
        ShowWindow(hwnd, SW_HIDE);
    }
}

/// 只移动/缩放窗口而不改变 Z 顺序和焦点，用于屏幕布局变化后的重新定位。
pub fn relocate_window(hwnd: HWND, x: i32, y: i32, width: i32, height: i32) -> Result<(), String> {
    // 安全：SetWindowPos 只使用本会话窗口句柄和显式坐标，不操作其他窗口。
    let ok = unsafe {
        SetWindowPos(
            hwnd,
            ptr::null_mut(),
            x,
            y,
            width,
            height,
            SWP_NOZORDER | SWP_NOACTIVATE,
        )
    };
    if ok == 0 {
        Err(format!("移动窗口失败：{}", error_text(last_error())))
    } else {
        Ok(())
    }
}

/// 显示窗口并设置位置尺寸，用于首次展示外壳窗口。
pub fn show_window_at(hwnd: HWND, placement: &WindowPlacement) -> Result<(), String> {
    // 安全：只对当前进程创建的窗口设置位置和显示状态。
    let ok = unsafe {
        SetWindowPos(
            hwnd,
            ptr::null_mut(),
            placement.rect.x,
            placement.rect.y,
            placement.rect.width,
            placement.rect.height,
            SWP_NOZORDER | SWP_NOACTIVATE,
        )
    };
    if ok == 0 {
        return Err(format!("设置窗口位置失败：{}", error_text(last_error())));
    }
    // 显示后按桌面能力激活；私有/非输入桌面以不激活方式显示，避免影响用户焦点。
    let _ = show_and_activate_window(hwnd);
    Ok(())
}

/// 从消息队列中取出一条消息；空指针表示当前线程所有窗口。
pub fn peek_message() -> Option<MSG> {
    let mut msg: MSG = unsafe {
        // MSG 是纯 C 输出结构，PeekMessageW 只在返回非零时填充。
        zeroed()
    };
    // 安全：msg 为有效栈内存，hwnd 为 NULL 表示当前线程所有窗口。
    let has = unsafe { PeekMessageW(&mut msg, ptr::null_mut(), 0, 0, PM_REMOVE) };
    if has == 0 { None } else { Some(msg) }
}

/// 阻塞等待当前线程出现输入消息或超时，不消耗消息；返回后由调用方 PeekMessage 消费。
pub fn wait_for_input(timeout_ms: u32) {
    // nCount=0 时等待线程消息队列；MWMO_INPUTAVAILABLE 避免已窥视消息被忽略。
    unsafe {
        MsgWaitForMultipleObjectsEx(0, ptr::null(), timeout_ms, QS_ALLINPUT, MWMO_INPUTAVAILABLE);
    }
}

/// 翻译并分发一条线程消息；只由独立会话循环调用，P09 共享 GPUI 循环时应使用 poll。
pub fn dispatch_message(msg: &MSG) {
    // TranslateMessage/DispatchMessageW 只处理当前线程队列中的消息。
    unsafe {
        TranslateMessage(msg);
        DispatchMessageW(msg);
    }
}

/// 等待目标进程退出；用于 `runba quit` 确认实例已完成清理后返回。
///
/// 只打开状态同步权限，不终止、不调试、不读取其他进程内存；打不开通常表示进程
/// 已经退出，此时按成功处理。
pub fn wait_for_process_exit(pid: u32, timeout_ms: u32) -> Result<(), String> {
    if pid == 0 {
        return Err("进程 ID 无效".to_owned());
    }
    // 安全：OpenProcess 仅请求 SYNCHRONIZE，句柄在函数末尾关闭。
    let handle = unsafe { OpenProcess(PROCESS_SYNCHRONIZE, 0, pid) };
    if handle.is_null() {
        let code = last_error();
        if code == 87 || code == ERROR_FILE_NOT_FOUND || code == 1168 {
            return Ok(());
        }
        return Err(format!("等待进程退出时打开进程失败：{}", error_text(code)));
    }
    // 安全：WaitForSingleObject 等待有效内核句柄，超时后照常关闭句柄。
    let result = unsafe { WaitForSingleObject(handle, timeout_ms) };
    // 安全：句柄由本函数独占，等待完成后关闭一次。
    unsafe {
        CloseHandle(handle);
    }
    match result {
        WAIT_OBJECT_0 => Ok(()),
        WAIT_TIMEOUT => Err(format!("等待进程 {pid} 退出超时")),
        WAIT_FAILED => Err(format!("等待进程退出失败：{}", error_text(last_error()))),
        other => Err(format!("等待进程退出返回未知状态 {other}")),
    }
}
