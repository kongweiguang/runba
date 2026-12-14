// @author kongweiguang

//! P05 原生占位外壳窗口。
//!
//! P09 之前平台会话需要一个真实可显示/隐藏/定位的顶层窗口来验证托盘、热键、焦点
//! 和屏幕定位；本模块只创建空窗口并实现 `LauncherUi`，不负责界面绘制。P09 会用
//! GPUI 适配器替换它，平台协调逻辑保持不变。

use std::cell::RefCell;
use std::mem::{size_of, zeroed};
use std::ptr;

use windows_sys::Win32::Foundation::{ERROR_CLASS_ALREADY_EXISTS, HWND};
use windows_sys::Win32::Graphics::Gdi::{COLOR_WINDOW, HBRUSH};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, IDC_ARROW, IsWindowVisible, LoadCursorW,
    RegisterClassExW, WNDCLASSEXW, WS_EX_TOOLWINDOW, WS_POPUP,
};

use crate::placement::{Rect, WindowPlacement};
use crate::session::LauncherUi;
use crate::windows::win32;

const SHELL_CLASS: &str = "RunbaShellWindow";

/// 仅由平台测试与 P05 独立会话使用的原生窗口适配器。
///
/// 窗口在第一次 show 时惰性创建，必须创建并操作在平台泵消息的同一线程；所有方法
/// 通过 `RefCell` 维护唯一句柄，退出和 Drop 都会销毁窗口避免句柄泄漏。
pub struct NativeShellUi {
    hwnd: RefCell<Option<isize>>,
}

impl NativeShellUi {
    /// 创建空外壳适配器；此时尚未创建任何 Win32 窗口，可在会话初始化失败时安全丢弃。
    pub fn new() -> Self {
        Self {
            hwnd: RefCell::new(None),
        }
    }

    /// 注册窗口类并创建隐藏顶层窗口；重复测试中类已注册时忽略 ERROR_CLASS_ALREADY_EXISTS。
    fn ensure_window(&self) -> Result<HWND, String> {
        if let Some(raw) = *self.hwnd.borrow() {
            return Ok(raw as HWND);
        }
        let class_wide = win32::wide(SHELL_CLASS);
        let title_wide = win32::wide("Runba");
        let hinstance = win32::module_handle();
        let mut class_info: WNDCLASSEXW = unsafe {
            // WNDCLASSEXW 为 C 结构，先零初始化再填写 cbSize 和回调。
            zeroed()
        };
        class_info.cbSize = size_of::<WNDCLASSEXW>() as u32;
        class_info.lpfnWndProc = Some(DefWindowProcW);
        class_info.hInstance = hinstance as _;
        class_info.hCursor = unsafe {
            // IDC_ARROW 是系统共享光标资源，不要求释放。
            LoadCursorW(ptr::null_mut(), IDC_ARROW)
        };
        class_info.hbrBackground = (COLOR_WINDOW + 1) as HBRUSH;
        class_info.lpszClassName = class_wide.as_ptr();
        // 安全：class_info 与宽字符串在调用期间有效；只注册本进程窗口类。
        let atom = unsafe { RegisterClassExW(&class_info) };
        if atom == 0 {
            let code = win32::last_error();
            if code != ERROR_CLASS_ALREADY_EXISTS {
                return Err(format!(
                    "注册 Runba 窗口类失败：{}",
                    win32::error_text(code)
                ));
            }
        }
        // 安全：类名和标题均以 NUL 结尾，窗口初始不显示，等待 show 设置位置。
        let hwnd = unsafe {
            CreateWindowExW(
                WS_EX_TOOLWINDOW,
                class_wide.as_ptr(),
                title_wide.as_ptr(),
                WS_POPUP,
                0,
                0,
                800,
                560,
                ptr::null_mut(),
                ptr::null_mut(),
                hinstance as _,
                ptr::null(),
            )
        };
        if hwnd.is_null() {
            return Err(format!(
                "创建 Runba 窗口失败：{}",
                win32::error_text(win32::last_error())
            ));
        }
        *self.hwnd.borrow_mut() = Some(hwnd as isize);
        Ok(hwnd)
    }
}

impl Default for NativeShellUi {
    /// 默认空外壳便于测试和平台默认配置直接构造。
    fn default() -> Self {
        Self::new()
    }
}

impl LauncherUi for NativeShellUi {
    /// 首次显示创建窗口并应用平台计算的物理矩形；已存在时重新定位并再次激活。
    fn show(&self, placement: &WindowPlacement) -> Result<(), String> {
        let hwnd = self.ensure_window()?;
        win32::show_window_at(hwnd, placement)
    }

    /// 隐藏原生窗口但保留窗口类/句柄，便于下一次快速显示。
    fn hide(&self) -> Result<(), String> {
        if let Some(raw) = *self.hwnd.borrow() {
            win32::hide_window(raw as HWND);
        }
        Ok(())
    }

    /// 只调整窗口位置和尺寸，不抢焦点；窗口尚未创建时无需保存，首次 show 会重新放置。
    fn relocate(&self, placement: &WindowPlacement) -> Result<(), String> {
        if let Some(raw) = *self.hwnd.borrow() {
            win32::relocate_window(
                raw as HWND,
                placement.rect.x,
                placement.rect.y,
                placement.rect.width,
                placement.rect.height,
            )?;
        }
        Ok(())
    }

    /// 以真实 Win32 可见性回答，避免平台侧状态与窗口实际状态不一致。
    fn is_visible(&self) -> bool {
        match *self.hwnd.borrow() {
            Some(raw) => unsafe {
                // 安全：只查询本适配器创建且尚未销毁的窗口句柄。
                IsWindowVisible(raw as HWND) != 0
            },
            None => false,
        }
    }

    /// 返回可见窗口实际矩形，用于状态报告和测试核对放置结果。
    fn visible_rect(&self) -> Option<Rect> {
        if !self.is_visible() {
            return None;
        }
        let raw = *self.hwnd.borrow();
        raw.and_then(|handle| win32::window_rect(handle as HWND))
    }

    /// 销毁外壳窗口；可重复调用，句柄置空后不会再次 DestroyWindow。
    fn close(&self) {
        if let Some(raw) = self.hwnd.borrow_mut().take() {
            // 安全：窗口句柄由本适配器独占且仍然有效，销毁后不再使用。
            unsafe {
                DestroyWindow(raw as HWND);
            }
        }
    }
}

impl Drop for NativeShellUi {
    /// 防止启动失败或测试提前返回时遗留顶层窗口；正常路径已经在 shutdown 中关闭。
    fn drop(&mut self) {
        self.close();
    }
}
