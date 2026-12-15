// @author kongweiguang

//! 剪贴板历史平台隔离层。
//!
//! 桌面主 crate 带有 `#![forbid(unsafe_code)]`，因此所有 Win32 裸指针、窗口句柄、
//! X11 选择事件和 macOS Pasteboard/AppKit 调用集中在本独立辅助 crate 内。这里只
//! 暴露惰性平台驱动与受限的数据类型：构造不会创建窗口、线程或读取剪贴板；只有
//! 显式调用 `start` 才注册系统监听，`stop` 同步移除监听并等待线程退出。Linux X11
//! 使用 XFixes 选择变更事件，macOS 在授权后以 `changeCount` 受控观察；Wayland、
//! 无显示服务或缺少扩展的环境明确返回 `unsupported`，不用假成功掩盖平台缺口。
//!
//! P20h 的服务层仍是唯一权限与授权决策者；本 crate 不保存插件 ID、历史正文或
//! 日志，也不自行决定授权，只负责在服务层已确认启用后采集快照并上报。

#![deny(unsafe_op_in_unsafe_fn)]

#[cfg(any(target_os = "linux", target_os = "macos", test))]
mod common;
#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "macos")]
mod macos;
mod types;

pub use types::{
    CapturedContent, CapturedFile, InteractiveTarget, MonitorConfig, MonitorEvent,
    NativeClipboardEvent, NativeError, NativeErrorKind, NativePowerEvent,
};

#[cfg(windows)]
mod windows;

#[cfg(windows)]
pub use windows::{
    ClipboardMonitor, foreground_interactive_target, send_paste_to, validate_interactive_target,
};

#[cfg(target_os = "linux")]
pub use linux::{
    ClipboardMonitor, foreground_interactive_target, send_paste_to, validate_interactive_target,
};

#[cfg(target_os = "macos")]
pub use macos::{
    ClipboardMonitor, foreground_interactive_target, send_paste_to, validate_interactive_target,
};

#[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
mod fallback;

#[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
pub use fallback::{
    ClipboardMonitor, foreground_interactive_target, send_paste_to, validate_interactive_target,
};
