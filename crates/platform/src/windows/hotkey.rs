// @author kongweiguang

//! Windows 全局热键注册与虚拟键映射。
//!
//! 把快捷键模型到 Win32 修饰位/虚拟键的转换、注册失败分类和释放集中在这里；
//! 冲突判断依赖系统返回码而不是预判组合，避免把其他程序的占用误当成本地错误。

use windows_sys::Win32::Foundation::{ERROR_HOTKEY_ALREADY_REGISTERED, HWND};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
    MOD_ALT, MOD_CONTROL, MOD_NOREPEAT, MOD_SHIFT, MOD_WIN, RegisterHotKey, UnregisterHotKey,
};

use crate::shortcut::{Shortcut, ShortcutKey};
use crate::windows::win32;

/// 注册失败分类；冲突可引导改键，其他错误（权限、无效组合）单独记录原因。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HotkeyRegisterError {
    Conflict(String),
    Unavailable(String),
}

/// 当前已注册的热键记录；ID 在 1/2 之间轮换，使改键失败时旧热键仍保持生效。
#[derive(Debug, Clone)]
pub struct ActiveHotkey {
    pub id: i32,
    pub text: String,
}

/// 把跨平台快捷键转换成 Win32 修饰位和虚拟键码。
///
/// 只映射本平台支持的稳定键集合；修饰位直接对应 RegisterHotKey 的 fsModifiers，
/// `MOD_NOREPEAT` 在注册时叠加，避免按住快捷键反复触发显示/隐藏抖动。
pub fn to_win32_hotkey(shortcut: &Shortcut) -> (u32, u32) {
    let mut modifiers = 0u32;
    if shortcut.ctrl {
        modifiers |= MOD_CONTROL;
    }
    if shortcut.alt {
        modifiers |= MOD_ALT;
    }
    if shortcut.shift {
        modifiers |= MOD_SHIFT;
    }
    if shortcut.win {
        modifiers |= MOD_WIN;
    }
    let virtual_key = match shortcut.key {
        ShortcutKey::Letter(letter) => (letter as u32) & 0xFF,
        ShortcutKey::Digit(digit) => u32::from(b'0') + u32::from(digit),
        ShortcutKey::Space => 0x20,
        ShortcutKey::Tab => 0x09,
        ShortcutKey::Enter => 0x0D,
        ShortcutKey::Function(number) => 0x70 + u32::from(number.saturating_sub(1)),
    };
    (modifiers, virtual_key)
}

/// 在指定本会话隐藏窗口上注册热键。
///
/// 传入窗口句柄让系统把 WM_HOTKEY 投递到本会话窗口，避免线程级消息被其他循环
/// 抢走；所有注册都在该窗口所属桌面内生效，测试使用私有桌面即可隔离用户环境。
pub fn register_hotkey(
    hwnd: HWND,
    id: i32,
    shortcut: &Shortcut,
) -> Result<(), HotkeyRegisterError> {
    let (modifiers, virtual_key) = to_win32_hotkey(shortcut);
    // 安全：hwnd 来自本会话隐藏窗口，RegisterHotKey 只登记组合键，不涉及内存解引用。
    let ok = unsafe { RegisterHotKey(hwnd, id, modifiers | MOD_NOREPEAT, virtual_key) };
    if ok != 0 {
        return Ok(());
    }
    let code = win32::last_error();
    let reason = win32::error_text(code);
    if code == ERROR_HOTKEY_ALREADY_REGISTERED {
        Err(HotkeyRegisterError::Conflict(format!(
            "快捷键 `{}` 已被其他程序或系统占用（{reason}）",
            shortcut.normalized()
        )))
    } else {
        Err(HotkeyRegisterError::Unavailable(format!(
            "无法注册快捷键 `{}`（{reason}）",
            shortcut.normalized()
        )))
    }
}

/// 释放已注册热键；句柄或 ID 无效时系统返回失败，由调用方记入清理报告。
pub fn unregister_hotkey(hwnd: HWND, id: i32) -> bool {
    // 安全：仅释放登记在本会话窗口上的热键 ID，不操作其他进程注册。
    unsafe { UnregisterHotKey(hwnd, id) != 0 }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 修饰位与虚拟键必须与 Win32 定义一致，尤其是功能键和数字键的偏移。
    #[test]
    fn maps_shortcuts_to_win32_codes() {
        let default = Shortcut::parse("Alt+Space").unwrap();
        assert_eq!(to_win32_hotkey(&default), (MOD_ALT, 0x20));
        let combo = Shortcut::parse("Ctrl+Alt+Shift+Win+F12").unwrap();
        assert_eq!(
            to_win32_hotkey(&combo),
            (MOD_CONTROL | MOD_ALT | MOD_SHIFT | MOD_WIN, 0x70 + 11)
        );
        let digit = Shortcut::parse("Ctrl+9").unwrap();
        assert_eq!(to_win32_hotkey(&digit), (MOD_CONTROL, u32::from(b'9')));
        let letter = Shortcut::parse("Alt+A").unwrap();
        assert_eq!(to_win32_hotkey(&letter), (MOD_ALT, u32::from(b'A')));
    }
}
