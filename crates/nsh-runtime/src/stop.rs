// @author kongweiguang

//! 运行时公开的停用原因；与 P11 `StopReason` 语义对齐，补充隐藏回收与安全模式。
//!
//! 实例一旦因禁用、更新、卸载、撤权、失败或回收停止，就立即关闭 HostChannel
//! 处理器并清空订阅；之后迟到的回调只得到拒绝结果，不会进入新实例或后端服务。

use runba_plugin_manager::StopReason;
use serde::{Deserialize, Serialize};

/// 实例停止原因；写入状态与验收报告，不参与权限判断。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum NshStopReason {
    Disabled,
    Updated,
    Uninstalled,
    PermissionRevoked,
    Repair,
    ActivationFailed,
    HostShutdown,
    Manual,
    AuthorizationChanged,
    HiddenReclaimed,
    SafeMode,
}

impl NshStopReason {
    /// 输出稳定原因字符串，供报告和宿主诊断使用。
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Disabled => "disabled",
            Self::Updated => "updated",
            Self::Uninstalled => "uninstalled",
            Self::PermissionRevoked => "permission-revoked",
            Self::Repair => "repair",
            Self::ActivationFailed => "activation-failed",
            Self::HostShutdown => "host-shutdown",
            Self::Manual => "manual",
            Self::AuthorizationChanged => "authorization-changed",
            Self::HiddenReclaimed => "hidden-reclaimed",
            Self::SafeMode => "safe-mode",
        }
    }
}

impl From<StopReason> for NshStopReason {
    /// 把 P11 生命周期停止原因原样映射，保留撤权/失败/退出等区分。
    fn from(reason: StopReason) -> Self {
        match reason {
            StopReason::Disabled => Self::Disabled,
            StopReason::Updated => Self::Updated,
            StopReason::Uninstalled => Self::Uninstalled,
            StopReason::PermissionRevoked => Self::PermissionRevoked,
            StopReason::Repair => Self::Repair,
            StopReason::ActivationFailed => Self::ActivationFailed,
            StopReason::HostShutdown => Self::HostShutdown,
            StopReason::Manual => Self::Manual,
        }
    }
}
