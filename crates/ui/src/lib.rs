// @author kongweiguang

//! Runba 界面呈现边界。
//!
//! P04 只提供不依赖 GPUI 的状态文案投影，供 CLI 错误输出和后续 P09 窗口复用；
//! P09 接入 GPUI 时沿用工作区锁定的 `gpui-kit 0.13.0`，不在此处另建 GPUI 版本。

#![forbid(unsafe_code)]

use runba_application::{HostError, HostErrorKind, HostPhase};

/// 面向用户的错误说明，拆成原因、实际状态和恢复操作三部分。
///
/// 三个字段都要求非空，防止界面只展示错误码或静默失败；P09 可把它们映射到
/// 错误面板，无需解析底层错误字符串。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ErrorPresentation {
    pub reason: String,
    pub state: String,
    pub recovery: String,
}

/// 把内部阶段名投影为简体中文状态文本，保持 CLI 与后续窗口一致。
pub fn phase_label(phase: HostPhase) -> &'static str {
    match phase {
        HostPhase::Starting => "启动中",
        HostPhase::Running => "运行中",
        HostPhase::Stopping => "停止中",
        HostPhase::Stopped => "已停止",
    }
}

/// 根据不同错误类别给出可执行的恢复建议。
///
/// 建议只描述用户或宿主可以做的下一步，不把内部协议码直接抛给用户；
/// 这样 P05/P06 增加端口实现时也不必改动界面层分支结构。
fn recovery_for(kind: HostErrorKind) -> &'static str {
    match kind {
        HostErrorKind::Lifecycle => "请重新启动 Runba；若仍失败，再查看诊断信息定位触发阶段。",
        HostErrorKind::Port => "请检查运行环境与相关组件后重试启动或操作。",
        HostErrorKind::TaskFailed => "请重试当前操作；若持续失败，检查输入与任务依赖。",
        HostErrorKind::TaskCancelled => "操作已取消；如需继续，请重新发起该操作。",
        HostErrorKind::TaskTimedOut => "请检查任务是否阻塞，或适当延长超时后重试。",
        HostErrorKind::StaleTask => "旧结果已丢弃；请基于当前状态重新发起操作。",
        HostErrorKind::Shutdown => "请检查占用、权限或残留资源后重新启动 Runba。",
        HostErrorKind::Verification => "自检未通过；请保留诊断信息并修复对应组件后重试。",
        HostErrorKind::InvalidRequest => "请检查调用参数后重新操作。",
    }
}

/// 生成完整错误呈现：原因包含组件与消息，状态使用真实阶段，恢复操作按类别给出。
pub fn present_error(error: &HostError, phase: HostPhase) -> ErrorPresentation {
    ErrorPresentation {
        reason: format!(
            "{}（组件 {}）：{}",
            error.kind().as_str(),
            error.component(),
            error.message()
        ),
        state: format!("宿主当前阶段：{}（{}）", phase_label(phase), phase.as_str()),
        recovery: recovery_for(error.kind()).to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 验证全部错误类别都能生成三项非空说明，且原因保留组件和原始消息。
    #[test]
    fn every_error_kind_has_reason_state_and_recovery() {
        let kinds = [
            HostErrorKind::Lifecycle,
            HostErrorKind::Port,
            HostErrorKind::TaskFailed,
            HostErrorKind::TaskCancelled,
            HostErrorKind::TaskTimedOut,
            HostErrorKind::StaleTask,
            HostErrorKind::Shutdown,
            HostErrorKind::Verification,
            HostErrorKind::InvalidRequest,
        ];
        for kind in kinds {
            let error = HostError::new(kind, "test-component", "具体原因");
            let presentation = present_error(&error, HostPhase::Stopped);
            assert!(presentation.reason.contains(kind.as_str()));
            assert!(presentation.reason.contains("test-component"));
            assert!(presentation.reason.contains("具体原因"));
            assert!(presentation.state.contains("已停止"));
            assert!(presentation.state.contains("stopped"));
            assert!(!presentation.recovery.is_empty());
        }
    }
}
