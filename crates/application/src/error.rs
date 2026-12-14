// @author kongweiguang

use std::fmt;

use runba_domain::{GenerationError, LifecycleError};

/// 错误分类保持有限且稳定，后续界面/CLI 可据类别给出恢复操作而不解析字符串。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HostErrorKind {
    Lifecycle,
    Port,
    TaskFailed,
    TaskCancelled,
    TaskTimedOut,
    StaleTask,
    Shutdown,
    Verification,
    InvalidRequest,
}

impl HostErrorKind {
    /// 输出 ASCII 稳定码，用于测试断言、结构化报告和诊断；不随中文文案调整而变化。
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Lifecycle => "lifecycle",
            Self::Port => "port",
            Self::TaskFailed => "task-failed",
            Self::TaskCancelled => "task-cancelled",
            Self::TaskTimedOut => "task-timed-out",
            Self::StaleTask => "stale-task",
            Self::Shutdown => "shutdown",
            Self::Verification => "verification",
            Self::InvalidRequest => "invalid-request",
        }
    }
}

/// 应用层统一错误：保留类别、出错组件和可读原因。
///
/// 端口实现只在自己的边界把底层错误转换成这个类型，调用方无需猜测错误来源，
/// 后续 UI 也能直接显示原因、实际状态和恢复操作。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostError {
    kind: HostErrorKind,
    component: &'static str,
    message: String,
}

impl HostError {
    /// 通用构造器；组件名要求静态字符串，避免把用户输入或临时路径带进错误类型。
    pub fn new(kind: HostErrorKind, component: &'static str, message: impl Into<String>) -> Self {
        Self {
            kind,
            component,
            message: message.into(),
        }
    }

    /// 生命周期错误，例如重复启动或在已停止阶段提交任务。
    pub fn lifecycle(component: &'static str, message: impl Into<String>) -> Self {
        Self::new(HostErrorKind::Lifecycle, component, message)
    }

    /// 外部端口错误，保留组件名以区分平台、执行器、计时器、插件运行时或目录。
    pub fn port(component: &'static str, message: impl Into<String>) -> Self {
        Self::new(HostErrorKind::Port, component, message)
    }

    /// 任务自身返回的失败；和端口故障分开，便于界面提示“重试任务”而不是“检查环境”。
    pub fn task_failed(component: &'static str, message: impl Into<String>) -> Self {
        Self::new(HostErrorKind::TaskFailed, component, message)
    }

    /// 任务被取消；保留独立类别，避免把用户取消误报成失败。
    pub fn cancelled(component: &'static str, message: impl Into<String>) -> Self {
        Self::new(HostErrorKind::TaskCancelled, component, message)
    }

    /// 任务超时；与取消区分，便于调用方决定是否延长超时或检查阻塞。
    pub fn timed_out(component: &'static str, message: impl Into<String>) -> Self {
        Self::new(HostErrorKind::TaskTimedOut, component, message)
    }

    /// 过期代次的任务结果已被丢弃；调用方应重新发起当前代次的操作。
    pub fn stale_task(component: &'static str, message: impl Into<String>) -> Self {
        Self::new(HostErrorKind::StaleTask, component, message)
    }

    /// 退出清理失败；即便返回错误，清理流程也应继续执行剩余钩子。
    pub fn shutdown(component: &'static str, message: impl Into<String>) -> Self {
        Self::new(HostErrorKind::Shutdown, component, message)
    }

    /// 自检不变量失败；用于实际运行结果不符合预期时阻止伪造成功报告。
    pub fn verification(component: &'static str, message: impl Into<String>) -> Self {
        Self::new(HostErrorKind::Verification, component, message)
    }

    /// 请求参数非法，例如空任务名或空清理钩子名。
    pub fn invalid_request(component: &'static str, message: impl Into<String>) -> Self {
        Self::new(HostErrorKind::InvalidRequest, component, message)
    }

    /// 返回错误类别供分支处理，不要求调用方比较展示文本。
    pub fn kind(&self) -> HostErrorKind {
        self.kind
    }

    /// 返回出错组件名，便于诊断定位到具体适配器或编排阶段。
    pub fn component(&self) -> &'static str {
        self.component
    }

    /// 返回具体原因；调用方展示时仍应配合当前阶段和恢复建议。
    pub fn message(&self) -> &str {
        &self.message
    }
}

impl fmt::Display for HostError {
    /// 组合稳定码、组件和原因，单行输出便于日志和 stderr，不包含多行正文结构。
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{}（{}）：{}",
            self.kind.as_str(),
            self.component,
            self.message
        )
    }
}

impl std::error::Error for HostError {}

impl From<LifecycleError> for HostError {
    /// 领域生命周期错误统一归入宿主编排组件，保留原转换说明。
    fn from(error: LifecycleError) -> Self {
        Self::lifecycle("host", error.to_string())
    }
}

impl From<GenerationError> for HostError {
    /// 代次溢出属于宿主生命周期错误，不应在应用层静默吞掉或重置代次。
    fn from(error: GenerationError) -> Self {
        Self::lifecycle("host", error.to_string())
    }
}
