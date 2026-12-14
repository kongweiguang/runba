// @author kongweiguang

//! 剪贴板历史平台隔离层。
//!
//! 桌面主 crate 带有 `#![forbid(unsafe_code)]`，因此所有 Win32 裸指针、窗口句柄和
//! 剪贴板内存映射集中在本独立辅助 crate 内。这里只暴露无状态的平台驱动与受限的
//! 数据类型：构造不会创建窗口、线程或读取剪贴板；只有显式调用 `start` 才注册系统
//! 监听，`stop` 同步移除监听并等待线程退出。非 Windows 平台提供明确拒绝/不可用
//! 回退，避免桌面层用假的成功掩盖平台缺口。
//!
//! P20h 的服务层仍是唯一权限与授权决策者；本 crate 不保存插件 ID、历史正文或
//! 日志，也不自行决定授权，只负责在服务层已确认启用后采集快照并上报。

#![deny(unsafe_op_in_unsafe_fn)]

mod types;

pub use types::{
    CapturedContent, CapturedFile, InteractiveTarget, MonitorConfig, MonitorEvent,
    NativeClipboardEvent, NativeError, NativeErrorKind, NativePowerEvent,
};

#[cfg(windows)]
mod windows;

#[cfg(windows)]
pub use windows::{ClipboardMonitor, foreground_interactive_target, send_paste_to};

#[cfg(not(windows))]
mod fallback;

#[cfg(not(windows))]
pub use fallback::{ClipboardMonitor, foreground_interactive_target, send_paste_to};
