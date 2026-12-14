// @author kongweiguang

use std::fmt;

/// 宿主生命周期阶段。只表达顺序状态，不在这里执行资源操作或等待异步任务。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HostPhase {
    Starting,
    Running,
    Stopping,
    Stopped,
}

impl HostPhase {
    /// 提供稳定的 ASCII 标识，便于结构化诊断和跨平台日志对照。
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Starting => "starting",
            Self::Running => "running",
            Self::Stopping => "stopping",
            Self::Stopped => "stopped",
        }
    }
}

impl fmt::Display for HostPhase {
    /// 面向错误说明输出阶段名，和 `as_str` 保持一致。
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// 非法生命周期转换的显式错误；保留来源和目标阶段，方便定位重复启动或复活调用。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LifecycleError {
    InvalidTransition { from: HostPhase, to: HostPhase },
}

impl fmt::Display for LifecycleError {
    /// 说明被拒绝的转换，避免只报“状态错误”而丢失上下文。
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidTransition { from, to } => {
                write!(f, "不允许从 {from} 阶段转换到 {to} 阶段")
            }
        }
    }
}

impl std::error::Error for LifecycleError {}

/// 校验并返回目标阶段。
///
/// 只允许启动到运行、启动/运行到停止、停止到已停止：跳过停止会跳过清理，
/// 从已停止复活又会破坏“重复退出不重新执行清理”的保证，所以都由纯规则拒绝。
pub fn transition(from: HostPhase, to: HostPhase) -> Result<HostPhase, LifecycleError> {
    match (from, to) {
        (HostPhase::Starting, HostPhase::Running)
        | (HostPhase::Starting, HostPhase::Stopping)
        | (HostPhase::Running, HostPhase::Stopping)
        | (HostPhase::Stopping, HostPhase::Stopped) => Ok(to),
        _ => Err(LifecycleError::InvalidTransition { from, to }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 验证正常启动、失败启动和正常退出的全部合法路径。
    #[test]
    fn valid_transitions_succeed() {
        assert_eq!(
            transition(HostPhase::Starting, HostPhase::Running),
            Ok(HostPhase::Running)
        );
        assert_eq!(
            transition(HostPhase::Starting, HostPhase::Stopping),
            Ok(HostPhase::Stopping)
        );
        assert_eq!(
            transition(HostPhase::Running, HostPhase::Stopping),
            Ok(HostPhase::Stopping)
        );
        assert_eq!(
            transition(HostPhase::Stopping, HostPhase::Stopped),
            Ok(HostPhase::Stopped)
        );
    }

    /// 验证不能跳过停止、不能从已停止复活、也不能在运行中重复启动。
    #[test]
    fn invalid_transitions_are_rejected() {
        for (from, to) in [
            (HostPhase::Starting, HostPhase::Stopped),
            (HostPhase::Running, HostPhase::Stopped),
            (HostPhase::Running, HostPhase::Starting),
            (HostPhase::Stopped, HostPhase::Running),
            (HostPhase::Stopped, HostPhase::Stopping),
            (HostPhase::Stopping, HostPhase::Running),
        ] {
            assert!(matches!(
                transition(from, to),
                Err(LifecycleError::InvalidTransition { .. })
            ));
        }
    }
}
