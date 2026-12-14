// @author kongweiguang

//! Runba 领域层：只包含不依赖 I/O、UI、Tokio 或存储的纯逻辑规则。
//!
//! 生命周期阶段和代次判断放在这里，保证应用层、插件运行时和后续平台模块
//! 对“何时允许状态转换”和“何时丢弃过期结果”只有一份定义。

#![forbid(unsafe_code)]

mod generation;
mod lifecycle;

pub use generation::{Generation, GenerationError, GenerationTracker};
pub use lifecycle::{HostPhase, LifecycleError, transition};
