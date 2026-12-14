// @author kongweiguang

//! Runba 基础设施适配器。
//!
//! 所有 Tokio 调度都通过组合根传入的共享 `Handle` 使用，crate 内不创建或关闭
//! 运行时；持久化、SQLite 和正式目录契约属于 P06，本 crate 当前只提供 P04
//! 必需的任务派发、计时和一次性隔离工作目录。

#![forbid(unsafe_code)]

mod executor;
mod timer;
mod workspace;

pub use executor::TokioExecutor;
pub use timer::TokioTimer;
pub use workspace::IsolatedWorkspace;
