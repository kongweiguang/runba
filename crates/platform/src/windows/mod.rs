// @author kongweiguang

//! Windows 平台能力导出：单实例、托盘、热键、屏幕定位、IPC 与平台协调接口。
//!
//! 统一入口 `run_session` 与 Unix 约定保持相同签名；`PlatformRuntime` 为 P09 GPUI
//! 提供同线程非阻塞轮询、显示/隐藏、改键和退出协调。测试必须使用私有桌面或不可见
//! 测试窗口，不注册到真实用户桌面。

mod hotkey;
mod ipc;
mod runtime;
mod shell;
mod tray;
mod win32;

pub use runtime::{
    HOST_WINDOW_CLASS, PlatformRuntime, PumpOutcome, TimerResolutionGuard, cursor_display_info,
    display_info_for_point, host_window_title, placement_for_cursor, placement_for_point,
    quit_instance, request, request_with_timeout, run_session, start_with_config,
};
pub use shell::NativeShellUi;
pub use tray::{
    MENU_QUIT, MENU_REBIND, MENU_TOGGLE, TRAY_ICON_ID, TrayMenuCommand, TrayMenuModel, WM_APP_IPC,
    WM_APP_TRAY,
};
