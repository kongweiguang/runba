// @author kongweiguang

//! Runba 桌面产品唯一组合根。
//!
//! 只有本 crate 创建并关闭共享 Tokio 运行时，也只有本 crate 把平台、基础设施、
//! 插件运行时和界面边界实际装配到应用层。P04 阶段不创建可见窗口；后续 P05/P09
//! 在此接入平台事件循环与 GPUI 窗口，不改变领域层和应用层端口边界。

#![forbid(unsafe_code)]

pub mod cli;
mod host;
pub mod launcher;
mod smoke;

pub use host::{BootOptions, DesktopHost};
pub use smoke::{SmokeReport, run_smoke};

#[cfg(test)]
mod tests;
