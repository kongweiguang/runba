// @author kongweiguang

//! P12 受限脚本运行时（`runba-script-runtime`）。
//!
//! 对外提供：
//! - [`ScriptRuntime`]：消费 P11 的 `RuntimeDescriptor`，执行 `action` 声明式动作、
//!   `script` 入口以及 `nsh` 的 `instantEntry`，并作为 [`runba_plugin_manager::PluginLifecycle`]
//!   接入 P11 的健康检查与停止回调；
//! - [`HostCallHandler`] / [`HostCallError`]：宿主受控方法端口的实现边界；
//! - [`ScriptRuntimeConfig`]：工作进程路径、IPC 帧、源码大小、内存/栈与超时配置。
//!
//! 脚本 ABI、宿主接线方式与边界见 `docs/P12.md`。运行时只启动同包构建的
//! `runba-script-worker` 外部进程执行 QuickJS 源码，不依赖 Node，也不提供任意系统、
//! 文件或网络 API；真实剪贴板与密钥能力不在本 crate 内实现或触发。

#![forbid(unsafe_code)]

mod error;
mod protocol;
mod runtime;

pub use error::{HostCallError, ScriptRuntimeError};
pub use runtime::{
    CommandOutcome, DenyHostCalls, HostCallContext, HostCallHandler, ScriptRuntime,
    ScriptRuntimeConfig,
};

/// 测试和调用方常见导入：从 contracts 再导出请求/响应与运行时描述符入口，减少接线样板。
pub use runba_contracts::{
    Action, ErrorBody, ErrorCode, HostCall, HostCallResult, Request, Response,
};
pub use runba_plugin_manager::{RuntimeDescriptor, StopReason};
