// @author kongweiguang

//! Windows 平台实现入口；不安全 FFI 仅存在于本模块及子模块中。

mod clipboard_reader;
mod dib;
mod monitor;
mod paste;

pub use monitor::ClipboardMonitor;
pub use paste::{foreground_interactive_target, send_paste_to, validate_interactive_target};
