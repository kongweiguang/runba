// @author kongweiguang

//! Windows 自动粘贴驱动。
//!
//! 只有存在明确、安全的前台交互目标时才允许发送一次 Ctrl+V；目标必须是其他进程
//! 的可见且可用窗口，不能是 Runba 自身或桌面壳窗口。发送前重新核对前台窗口没有
//! 在检查与输入之间切换，发送失败直接返回错误由 P20h 退回复制回执。本模块不会
//! 修改前台窗口、附加输入线程、提权或模拟除 Ctrl+V 之外的任何输入。

use windows_sys::Win32::Foundation::HWND;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
    INPUT, INPUT_0, INPUT_KEYBOARD, IsWindowEnabled, KEYBDINPUT, KEYEVENTF_KEYUP, MAPVK_VK_TO_VSC,
    MapVirtualKeyW, SendInput, VK_CONTROL, VK_V,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    GetClassNameW, GetForegroundWindow, GetShellWindow, GetWindowThreadProcessId, IsWindow,
    IsWindowVisible,
};

use crate::types::{InteractiveTarget, NativeError};

/// 单次自动粘贴生成的按键事件数量（Ctrl 按下、V 按下、V 抬起、Ctrl 抬起）。
const PASTE_INPUT_EVENTS: usize = 4;

/// 获取当前明确可用的前台交互目标；只做只读窗口检查，不发送输入或改变焦点。
pub fn foreground_interactive_target() -> Option<InteractiveTarget> {
    // SAFETY: GetForegroundWindow 无指针参数，只返回当前前台窗口或空句柄。
    let window = unsafe { GetForegroundWindow() };
    if window.is_null() {
        return None;
    }
    let mut process_id = 0u32;
    // SAFETY: window 为当前有效窗口句柄，process_id 是本栈可写变量。
    let thread_id = unsafe { GetWindowThreadProcessId(window, &mut process_id) };
    let target = InteractiveTarget {
        window: window as isize,
        process_id,
        thread_id,
    };
    validate_interactive_target(target).then_some(target)
}

/// 校验捕获的原前台目标仍是其他进程的可见、启用普通窗口；只读查询窗口属性，
/// 不读取窗口正文、不改变焦点，也不调用 `SetForegroundWindow`。
pub fn validate_interactive_target(target: InteractiveTarget) -> bool {
    if target.window == 0
        || target.process_id == 0
        || target.process_id == std::process::id()
        || target.thread_id == 0
    {
        return false;
    }
    let window = target.window as HWND;
    // SAFETY: IsWindow 只检查句柄是否为当前会话有效窗口，不解引用指针。
    if unsafe { IsWindow(window) } == 0 {
        return false;
    }
    // SAFETY: GetShellWindow 只返回桌面壳窗口句柄，用于排除误粘贴到桌面。
    let shell = unsafe { GetShellWindow() };
    if window == shell {
        return false;
    }
    let mut process_id = 0u32;
    // SAFETY: window 已由 IsWindow 确认有效，process_id 是本栈可写变量。
    let thread_id = unsafe { GetWindowThreadProcessId(window, &mut process_id) };
    if process_id != target.process_id || thread_id != target.thread_id {
        return false;
    }
    // SAFETY: 仅查询窗口可见与启用状态，不修改窗口属性。
    if unsafe { IsWindowVisible(window) } == 0 || unsafe { IsWindowEnabled(window) } == 0 {
        return false;
    }
    !is_non_target_window_class(&window_class_name(window))
}

/// 仅当目标仍是明确的当前前台交互窗口且未在检查期间切换时发送一次 Ctrl+V；
/// 任何不确定状态都返回错误，由 P20h 退回复制而不是向未知窗口投递。
pub fn send_paste_to(target: InteractiveTarget) -> Result<(), NativeError> {
    if !validate_interactive_target(target) {
        return Err(NativeError::unavailable(
            "原自动粘贴目标已失效或不再明确，取消自动粘贴并退回复制",
        ));
    }
    let current = foreground_interactive_target()
        .ok_or_else(|| NativeError::unavailable("当前没有可自动粘贴的前台交互目标"))?;
    if current != target {
        return Err(NativeError::unavailable(
            "前台目标已切换，取消自动粘贴并退回复制",
        ));
    }
    send_ctrl_v()
}

/// 读取窗口类名；查询失败返回空串并按普通窗口保守处理（仍受其他目标条件约束）。
fn window_class_name(window: HWND) -> String {
    let mut buffer = [0u16; 256];
    // SAFETY: buffer 为固定大小缓冲区，调用最多写入其容量长度。
    let length = unsafe { GetClassNameW(window, buffer.as_mut_ptr(), buffer.len() as i32) };
    if length <= 0 {
        return String::new();
    }
    let length = (length as usize).min(buffer.len());
    String::from_utf16_lossy(&buffer[..length])
}

/// 判定桌面壳/锁屏类窗口；这些窗口不是用户可粘贴正文的明确交互目标。
fn is_non_target_window_class(class_name: &str) -> bool {
    matches!(
        class_name.trim().to_ascii_lowercase().as_str(),
        "progman"
            | "workerw"
            | "shell_traywnd"
            | "shell_secondarytraywnd"
            | "applicationmanager_desktopshellwindow"
            | "lockapp"
    )
}

/// 发送标准 Ctrl+V 键盘序列；要求四条事件全部注入成功，否则明确失败。
fn send_ctrl_v() -> Result<(), NativeError> {
    let vk_v = u32::from(VK_V);
    let vk_control = u32::from(VK_CONTROL);
    // SAFETY: MapVirtualKeyW 只做键码映射，不依赖窗口或输入状态。
    let scan_v = unsafe { MapVirtualKeyW(vk_v, MAPVK_VK_TO_VSC) } as u16;
    // SAFETY: 同上，仅映射控制键扫描码。
    let scan_control = unsafe { MapVirtualKeyW(vk_control, MAPVK_VK_TO_VSC) } as u16;
    let inputs = [
        keyboard_input(VK_CONTROL, scan_control, false),
        keyboard_input(VK_V, scan_v, false),
        keyboard_input(VK_V, scan_v, true),
        keyboard_input(VK_CONTROL, scan_control, true),
    ];
    // SAFETY: inputs 指向 4 个连续初始化的 INPUT，长度单位与 Windows API 要求一致。
    let sent = unsafe {
        SendInput(
            PASTE_INPUT_EVENTS as u32,
            inputs.as_ptr(),
            std::mem::size_of::<INPUT>() as i32,
        )
    };
    if sent as usize != PASTE_INPUT_EVENTS {
        return Err(NativeError::unavailable("自动粘贴输入未能完整发送"));
    }
    Ok(())
}

/// 构造单条键盘输入事件；使用虚拟键码与扫描码使常见布局和远程会话都能识别。
fn keyboard_input(vk: u16, scan: u16, key_up: bool) -> INPUT {
    INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: vk,
                wScan: scan,
                dwFlags: if key_up { KEYEVENTF_KEYUP } else { 0 },
                time: 0,
                dwExtraInfo: 0,
            },
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 桌面壳与锁屏窗口必须被排除，普通应用窗口类名保持可用。
    #[test]
    fn desktop_shell_classes_are_not_valid_paste_targets() {
        assert!(is_non_target_window_class("Progman"));
        assert!(is_non_target_window_class(" WorkerW "));
        assert!(is_non_target_window_class("Shell_TrayWnd"));
        assert!(is_non_target_window_class("LockApp"));
        assert!(!is_non_target_window_class("Notepad"));
        assert!(!is_non_target_window_class("Chrome_WidgetWin_1"));
    }
}
