// @author kongweiguang

//! Windows 托盘图标、右键菜单和冲突通知。
//!
//! 托盘不是启动的必要条件：私有桌面或 Explorer 异常时记录不可用原因并继续依赖
//! 热键与 IPC 备用入口；真正的图标添加、删除和气泡通知都走 Shell_NotifyIconW。

use std::mem::size_of;
use std::ptr;

use windows_sys::Win32::Foundation::{HINSTANCE, HMODULE, HWND, POINT};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::UI::Shell::{
    NIF_ICON, NIF_INFO, NIF_MESSAGE, NIF_TIP, NIIF_INFO, NIIF_WARNING, NIM_ADD, NIM_DELETE,
    NIM_MODIFY, NOTIFYICONDATAW, Shell_NotifyIconW,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CreatePopupMenu, DestroyIcon, DestroyMenu, GetSystemMetrics, HICON,
    IDI_APPLICATION, IMAGE_ICON, LR_DEFAULTCOLOR, LoadIconW, LoadImageW, MF_STRING, PostMessageW,
    SM_CXSMICON, SM_CYSMICON, SetForegroundWindow, TPM_RETURNCMD, TPM_RIGHTBUTTON, TrackPopupMenu,
    WM_APP, WM_LBUTTONUP, WM_NULL, WM_RBUTTONUP,
};

use crate::windows::win32;

/// 托盘回调消息（WM_APP + 1）；窗口过程据此识别托盘鼠标事件。
pub const WM_APP_TRAY: u32 = WM_APP + 1;
/// IPC 线程唤醒消息（WM_APP + 2）；只用于唤醒主消息泵，不携带业务数据。
pub const WM_APP_IPC: u32 = WM_APP + 2;
/// 托盘图标 ID；每个进程一个会话图标。
pub const TRAY_ICON_ID: u32 = 1;

pub const MENU_TOGGLE: u32 = 1;
pub const MENU_REBIND: u32 = 2;
pub const MENU_QUIT: u32 = 3;

/// 托盘菜单动作；与 Win32 菜单 ID 解耦，便于不创建真实菜单也能验证命令映射。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrayMenuCommand {
    Toggle,
    RebindSuggested,
    Quit,
}

/// 托盘菜单展示模型；纯数据便于验证冲突时确实出现改键入口。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrayMenuModel {
    pub toggle_label: String,
    pub rebind_label: Option<String>,
    pub quit_label: String,
}

/// 根据可见性和冲突候选生成菜单文案；冲突项只在有候选时展示，避免空操作菜单。
pub fn menu_model(visible: bool, conflict_suggestion: Option<&str>) -> TrayMenuModel {
    TrayMenuModel {
        toggle_label: if visible {
            "隐藏 Runba".to_owned()
        } else {
            "显示 Runba".to_owned()
        },
        rebind_label: conflict_suggestion
            .map(|suggestion| format!("改用 {suggestion}（解决快捷键冲突）")),
        quit_label: "退出 Runba".to_owned(),
    }
}

/// 把菜单 ID 映射为会话动作；未知 ID 返回 None，防止误触其他系统命令。
pub fn map_menu_command(id: u32) -> Option<TrayMenuCommand> {
    match id {
        MENU_TOGGLE => Some(TrayMenuCommand::Toggle),
        MENU_REBIND => Some(TrayMenuCommand::RebindSuggested),
        MENU_QUIT => Some(TrayMenuCommand::Quit),
        _ => None,
    }
}

/// 托盘图标句柄；区分独占加载与系统共享图标，只在独占时调用 `DestroyIcon` 释放。
struct TrayIconHandle {
    handle: HICON,
    owned: bool,
}

impl TrayIconHandle {
    /// 优先加载当前可执行文件资源中的 Runba 应用图标，尺寸跟随系统小图标设置。
    ///
    /// `runba.rc` 以 `1 ICON "runba.ico"` 嵌入资源；测试二进制没有该资源时
    /// `LoadImageW` 返回空，回退到系统共享 `IDI_APPLICATION`，避免托盘缺失或误释放共享句柄。
    fn load() -> Self {
        // 安全：GetSystemMetrics 只读取当前桌面度量，不涉及指针参数。
        let cx = unsafe { GetSystemMetrics(SM_CXSMICON) };
        let cy = unsafe { GetSystemMetrics(SM_CYSMICON) };
        // 安全：GetModuleHandleW(NULL) 返回当前进程模块句柄，不增加引用计数。
        let module = unsafe { GetModuleHandleW(ptr::null()) };
        Self::load_for_module(module, cx.max(16), cy.max(16))
    }

    /// 从指定模块按资源 ID 1 加载图标；模块或资源不可用时回退系统共享图标。
    ///
    /// `1 as *const u16` 是 Win32 约定的整数资源指针 `MAKEINTRESOURCEW(1)`；
    /// 返回的独占句柄由本结构统一释放，系统共享回退句柄绝不调用 `DestroyIcon`。
    #[allow(clippy::manual_dangling_ptr)]
    fn load_for_module(module: HMODULE, cx: i32, cy: i32) -> Self {
        if !module.is_null() {
            // 安全：module 为当前模块句柄，资源 ID 1 为嵌入的 runba.ico。
            // 这里必须保留 MAKEINTRESOURCEW(1) 的数值 1；ptr::dangling 只保证对齐，值会变成 2。
            let icon = unsafe {
                LoadImageW(
                    module as HINSTANCE,
                    1 as *const u16,
                    IMAGE_ICON,
                    cx,
                    cy,
                    LR_DEFAULTCOLOR,
                )
            };
            if !icon.is_null() {
                return Self {
                    handle: icon as HICON,
                    owned: true,
                };
            }
        }
        // 安全：LoadIconW 返回系统共享图标句柄，不要求释放；IDI_APPLICATION 为空模块标准图标。
        let fallback = unsafe { LoadIconW(ptr::null_mut(), IDI_APPLICATION) };
        Self {
            handle: fallback,
            owned: false,
        }
    }

    /// 返回裸图标句柄供 `NOTIFYICONDATAW` 使用。
    fn raw(&self) -> HICON {
        self.handle
    }

    /// 释放独占图标句柄；可重复调用，且对共享系统图标保持无操作。
    fn release(&mut self) {
        if self.owned && !self.handle.is_null() {
            // 安全：句柄由 LoadImageW 独占加载，只应由本结构销毁一次。
            unsafe {
                DestroyIcon(self.handle);
            }
            self.handle = ptr::null_mut();
            self.owned = false;
        }
    }
}

impl Drop for TrayIconHandle {
    /// 析构时兜底释放独占图标，避免更新/重建托盘或异常路径泄漏 GDI 句柄。
    fn drop(&mut self) {
        self.release();
    }
}

/// 已添加的托盘图标；Drop 之外由运行时显式调用 remove 并把结果写入清理报告。
pub struct TrayIcon {
    hwnd: HWND,
    icon: TrayIconHandle,
    added: bool,
}

impl TrayIcon {
    /// 在指定本会话窗口上添加托盘图标；失败时返回系统错误文本，调用方转入备用入口。
    pub fn add(hwnd: HWND, tooltip: &str) -> Result<Self, String> {
        let icon = TrayIconHandle::load();
        if icon.raw().is_null() {
            return Err("无法加载托盘图标".to_owned());
        }
        let mut data = Self::base_data(hwnd, icon.raw(), tooltip);
        data.uFlags = NIF_MESSAGE | NIF_ICON | NIF_TIP;
        data.uCallbackMessage = WM_APP_TRAY;
        // 安全：NOTIFYICONDATAW 已按当前结构大小初始化并含 NUL 结尾提示文本。
        let ok = unsafe { Shell_NotifyIconW(NIM_ADD, &data) };
        if ok == 0 {
            // 添加失败时 icon 随作用域结束自动释放独占句柄。
            return Err(format!(
                "无法添加托盘图标：{}",
                win32::error_text(win32::last_error())
            ));
        }
        Ok(Self {
            hwnd,
            icon,
            added: true,
        })
    }

    /// 生成零初始化并填写公共字段的通知数据结构，所有调用共享同一布局。
    fn base_data(hwnd: HWND, icon: HICON, tooltip: &str) -> NOTIFYICONDATAW {
        let mut data: NOTIFYICONDATAW = unsafe {
            // NOTIFYICONDATAW 为 C 结构，先零初始化再填写 cbSize 和固定数组。
            std::mem::zeroed()
        };
        data.cbSize = size_of::<NOTIFYICONDATAW>() as u32;
        data.hWnd = hwnd;
        data.uID = TRAY_ICON_ID;
        data.hIcon = icon;
        win32::copy_wide(&mut data.szTip, tooltip);
        data
    }

    /// 更新托盘提示文本；失败忽略，因为提示只是辅助信息，不影响主流程。
    pub fn update_tooltip(&self, tooltip: &str) {
        if !self.added {
            return;
        }
        let mut data = Self::base_data(self.hwnd, self.icon.raw(), tooltip);
        data.uFlags = NIF_TIP;
        // 安全：仅修改本进程已添加图标对应的通知数据。
        unsafe {
            Shell_NotifyIconW(NIM_MODIFY, &data);
        }
    }

    /// 弹出托盘气泡通知；用于快捷键冲突提示和改键结果反馈。
    pub fn notify(&self, title: &str, message: &str) {
        if !self.added {
            return;
        }
        let mut data = Self::base_data(self.hwnd, self.icon.raw(), "Runba");
        data.uFlags = NIF_INFO;
        win32::copy_wide(&mut data.szInfoTitle, title);
        win32::copy_wide(&mut data.szInfo, message);
        data.dwInfoFlags = NIIF_INFO;
        // 安全：只更新本进程托盘图标的气泡信息字段。
        unsafe {
            Shell_NotifyIconW(NIM_MODIFY, &data);
        }
    }

    /// 以警告级别展示冲突提示，区别于普通信息反馈。
    pub fn notify_warning(&self, title: &str, message: &str) {
        if !self.added {
            return;
        }
        let mut data = Self::base_data(self.hwnd, self.icon.raw(), "Runba");
        data.uFlags = NIF_INFO;
        win32::copy_wide(&mut data.szInfoTitle, title);
        win32::copy_wide(&mut data.szInfo, message);
        data.dwInfoFlags = NIIF_WARNING;
        // 安全：只更新本进程托盘图标的气泡信息字段。
        unsafe {
            Shell_NotifyIconW(NIM_MODIFY, &data);
        }
    }

    /// 删除托盘图标并释放独占图标句柄；返回系统调用是否成功，重复调用安全。
    pub fn remove(&mut self) -> bool {
        let mut ok = true;
        if self.added {
            let mut data = Self::base_data(self.hwnd, self.icon.raw(), "Runba");
            data.uFlags = 0;
            // 安全：删除本进程添加的图标；即使删除失败也把 added 置否避免重复请求。
            ok = unsafe { Shell_NotifyIconW(NIM_DELETE, &data) } != 0;
            self.added = false;
        }
        self.icon.release();
        ok
    }
}

impl Drop for TrayIcon {
    /// 异常路径兜底移除托盘图标并释放独占句柄，避免残影或图标资源泄漏。
    fn drop(&mut self) {
        let _ = self.remove();
    }
}

/// 在鼠标当前位置弹出托盘菜单并返回用户选择的动作。
///
/// 只在托盘图标确实添加成功且收到右键事件时调用；测试私有桌面不会走真实交互菜单，
/// 避免自动化测试阻塞在等待鼠标选择上。
pub fn show_context_menu(hwnd: HWND, model: &TrayMenuModel) -> Option<TrayMenuCommand> {
    // 安全：CreatePopupMenu 返回本函数拥有的菜单句柄，退出前统一 DestroyMenu。
    let menu = unsafe { CreatePopupMenu() };
    if menu.is_null() {
        return None;
    }
    let toggle = win32::wide(&model.toggle_label);
    // 安全：菜单句柄有效，文本缓冲区在调用期间存活。
    let mut built =
        unsafe { AppendMenuW(menu, MF_STRING, MENU_TOGGLE as usize, toggle.as_ptr()) } != 0;
    if let Some(label) = &model.rebind_label {
        let rebind = win32::wide(label);
        built &=
            unsafe { AppendMenuW(menu, MF_STRING, MENU_REBIND as usize, rebind.as_ptr()) } != 0;
    }
    let quit = win32::wide(&model.quit_label);
    built &= unsafe { AppendMenuW(menu, MF_STRING, MENU_QUIT as usize, quit.as_ptr()) } != 0;

    let mut point = POINT { x: 0, y: 0 };
    let _ = win32::cursor_position().map(|cursor| point = cursor);
    if !built {
        // 安全：菜单由本函数创建，失败路径同样需要销毁。
        unsafe {
            DestroyMenu(menu);
        }
        return None;
    }
    // 弹出菜单前先把宿主窗口设为前台，菜单关闭后投递 WM_NULL 修正前台状态。
    let _ = unsafe { SetForegroundWindow(hwnd) };
    // 安全：菜单句柄和窗口句柄均有效；TPM_RETURNCMD 直接返回选中 ID，不发送 WM_COMMAND。
    let command = unsafe {
        TrackPopupMenu(
            menu,
            TPM_RIGHTBUTTON | TPM_RETURNCMD,
            point.x,
            point.y,
            0,
            hwnd,
            ptr::null(),
        )
    };
    // 弹出菜单后投递 WM_NULL 修正前台状态，并销毁本函数创建的菜单句柄。
    unsafe {
        let _ = PostMessageW(hwnd, WM_NULL, 0, 0);
        DestroyMenu(menu);
    }
    if command == 0 {
        None
    } else {
        map_menu_command(command as u32)
    }
}

/// 判断托盘鼠标回调消息是否为左键单击/右键单击；经典回调 lParam 低字为鼠标消息。
pub fn tray_mouse_event(lparam: usize) -> Option<u32> {
    let message = (lparam as u32) & 0xFFFF;
    if message == WM_LBUTTONUP || message == WM_RBUTTONUP {
        Some(message)
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 菜单文案随可见性变化，冲突时有候选才出现改键入口。
    #[test]
    fn menu_model_reflects_state_and_conflict() {
        let hidden = menu_model(false, None);
        assert_eq!(hidden.toggle_label, "显示 Runba");
        assert!(hidden.rebind_label.is_none());
        let visible_conflict = menu_model(true, Some("Ctrl+Alt+Space"));
        assert_eq!(visible_conflict.toggle_label, "隐藏 Runba");
        assert!(
            visible_conflict
                .rebind_label
                .as_deref()
                .is_some_and(|label| label.contains("Ctrl+Alt+Space"))
        );
        assert_eq!(map_menu_command(MENU_QUIT), Some(TrayMenuCommand::Quit));
        assert_eq!(map_menu_command(999), None);
        assert_eq!(tray_mouse_event(WM_LBUTTONUP as usize), Some(WM_LBUTTONUP));
        assert_eq!(tray_mouse_event(WM_RBUTTONUP as usize), Some(WM_RBUTTONUP));
        assert_eq!(tray_mouse_event(0x1234), None);
    }

    /// 托盘图标加载应返回有效句柄，且只释放 LoadImageW 独占句柄；
    /// 共享系统图标回退在释放后必须保持原句柄，防止误销毁系统资源。
    #[test]
    fn tray_icon_handle_releases_only_owned_handles() {
        use windows_sys::Win32::UI::WindowsAndMessaging::CopyIcon;

        let mut shared = TrayIconHandle::load_for_module(ptr::null_mut(), 16, 16);
        assert!(!shared.raw().is_null(), "回退系统图标应可用");
        assert!(!shared.owned, "系统回退图标不应标记为独占");
        let shared_handle = shared.raw();
        shared.release();
        assert_eq!(shared.raw(), shared_handle, "共享图标不得被销毁");
        drop(shared);

        // 安全：CopyIcon 从系统图标复制一份调用方独占句柄，验证 DestroyIcon 释放分支。
        let shared_system = unsafe { LoadIconW(ptr::null_mut(), IDI_APPLICATION) };
        let owned = unsafe { CopyIcon(shared_system) };
        assert!(!owned.is_null(), "应能复制系统图标作为独占句柄");
        let mut handle = TrayIconHandle {
            handle: owned as HICON,
            owned: true,
        };
        handle.release();
        assert!(handle.raw().is_null(), "独占句柄释放后应清空");
        assert!(!handle.owned, "释放后不应重复 DestroyIcon");
        handle.release();

        let loaded = TrayIconHandle::load();
        assert!(!loaded.raw().is_null(), "当前进程应能加载托盘图标");
    }
}
