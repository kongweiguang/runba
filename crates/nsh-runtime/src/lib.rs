// @author kongweiguang
//! Runba P13 NSH 运行时：GPUI/NSH AppView 面板、实例级 HostChannel、权限与错误边界。
//!
//! 公开边界：
//! - [`NshRuntime`]：实例注册、逐次 v1 host.call 校验、控制面动作与实例回收；
//! - [`NshPanel`]：P17 可直接嵌入 GPUI 窗口的真实面板实体与焦点/主题/恢复 API；
//! - [`NshLifecycle`]：P11 `PluginLifecycle` 适配器，撤权/禁用/卸载同步停止实例；
//! - [`NshLaunch`]、[`NshPanelOptions`]、[`NshThemeOptions`]：打开与呈现参数；
//! - [`NshBoundaryError`]、[`NshPanelStatus`]、[`HostLogEntry`]：诊断与验收状态。

#![forbid(unsafe_code)]

mod auth;
mod config;
mod core;
mod error;
mod ids;
mod lifecycle;
mod panel;
mod policy;
mod protocol;
mod services;
mod stop;
mod ui_sets;

pub use auth::{AuthorizationOracle, StaticOracle, effective_grants};
pub use config::{NshRuntimeConfig, NshVmConfig};
pub use core::{
    HostLogEntry, InstanceStatus, InstanceToken, NshRuntime, NshSession, PanelAction,
    PanelActionKind, ReclaimedInstance, StoppedInstance, platform_name,
};
pub use error::error_code_str;
pub use error::{NshBoundaryError, NshError, NshErrorKind, NshPanelStatus};
pub use lifecycle::NshLifecycle;
pub use panel::{NshPanel, NshPanelEvent, NshPanelOptions, NshThemeOptions};
pub use policy::{
    HOST_CALL_NAME, HOST_EVENT_NAME, NshLaunch, SelectedCommand, build_policy, build_request,
    read_bundle_source, read_descriptor_source, select_view_command, validate_activation_static,
};
pub use services::{
    FileReadBytesOutput, FileReadTextOutput, FileWriteOutput, HostServiceContext, HostServiceError,
    HostServiceResult, HostServices, LocalHostServices, NetworkFetchOutput,
};
pub use stop::NshStopReason;
pub use ui_sets::{configured_nsh_ui_sets, ensure_nsh_ui_sets, register_nsh_ui_set};

/// 当前 crate 版本，供验收报告与诊断记录真实构建产物。
pub const CRATE_VERSION: &str = env!("CARGO_PKG_VERSION");
