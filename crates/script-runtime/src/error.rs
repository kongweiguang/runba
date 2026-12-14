// @author kongweiguang

//! 运行时错误与宿主调用错误类型。
//!
//! 区分“调用方/描述符不合法，无法进入执行”的 [`ScriptRuntimeError`] 与“脚本执行失败”
//! 的 v1 `Response`：后者仍必须带回与请求一致的关联字段，因此由运行时合成合法的
//! `cancelled` 或 `error` 响应，而不是把错误抛成无关联的 Rust 异常。

use std::fmt;

use runba_contracts::ErrorCode;

/// 进入脚本/动作执行前或运行时自身发生的错误。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ScriptRuntimeError {
    /// 配置本身非法（帧上限、源码上限、超时、资源限制等组合不可用）。
    InvalidConfig(String),
    /// P11 描述符与包/入口/权限状态不一致，不能执行。
    InvalidDescriptor(String),
    /// 调用方构造的 v1 请求不合法，或请求与描述符不匹配。
    InvalidRequest(String),
    /// 描述符的授权快照不是 Active 有效状态。
    PluginNotActive(String),
    /// 请求代次落后于当前激活或已被停止/失败回滚撤销。
    StaleGeneration(String),
    /// 当前运行时路径不执行该命令（例如 `nsh` 的 `view` 应交 P13）。
    UnsupportedCommandMode(String),
    /// 找不到或无法启动 `runba-script-worker` 外部进程。
    WorkerUnavailable(String),
    /// 插件或全局常驻工作进程达到上限，且现有槽位均有请求在执行，不能误杀。
    WorkerLimitReached(String),
    /// 内部一致性或协议校验失败。
    Internal(String),
}

impl ScriptRuntimeError {
    /// 返回稳定的小写错误码，供 CLI、日志和测试分类而不解析中文消息。
    pub fn code(&self) -> &'static str {
        match self {
            Self::InvalidConfig(_) => "invalid-config",
            Self::InvalidDescriptor(_) => "invalid-descriptor",
            Self::InvalidRequest(_) => "invalid-request",
            Self::PluginNotActive(_) => "plugin-not-active",
            Self::StaleGeneration(_) => "stale-generation",
            Self::UnsupportedCommandMode(_) => "unsupported-command-mode",
            Self::WorkerUnavailable(_) => "worker-unavailable",
            Self::WorkerLimitReached(_) => "worker-limit-reached",
            Self::Internal(_) => "internal",
        }
    }
}

impl fmt::Display for ScriptRuntimeError {
    /// 直接展示单行原因；构造这些错误的代码已避免传入路径正文、脚本数据或参数。
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidConfig(message)
            | Self::InvalidDescriptor(message)
            | Self::InvalidRequest(message)
            | Self::PluginNotActive(message)
            | Self::StaleGeneration(message)
            | Self::UnsupportedCommandMode(message)
            | Self::WorkerUnavailable(message)
            | Self::WorkerLimitReached(message)
            | Self::Internal(message) => formatter.write_str(message),
        }
    }
}

impl std::error::Error for ScriptRuntimeError {}

/// 宿主方法处理器返回的受控错误，最终写入 v1 `HostCallResult.error`。
///
/// 消息必须是可展示的单行脱敏文本；运行时仍会再次裁剪控制字符与长度，避免坏消息
/// 让回执无法通过契约校验，同时不在日志中回显调用参数。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostCallError {
    pub code: ErrorCode,
    pub message: String,
    pub retryable: Option<bool>,
}

impl HostCallError {
    /// 创建并清理错误消息；空消息替换为稳定兜底文本，长度限制在 v1 的 512 字符内。
    pub fn new(code: ErrorCode, message: impl Into<String>) -> Self {
        Self {
            code,
            message: crate::protocol::sanitize_error_message(&message.into(), "宿主调用失败"),
            retryable: None,
        }
    }

    /// 设置可重试标记，供临时不可用或资源限制类错误提示界面重试。
    pub fn retryable(mut self, retryable: bool) -> Self {
        self.retryable = Some(retryable);
        self
    }

    /// 缺少权限时的稳定错误；调用方不应把未授权方法转发给宿主实现。
    pub fn permission_denied(method: &str) -> Self {
        Self::new(
            ErrorCode::PermissionDenied,
            format!("缺少宿主调用权限：{method}"),
        )
    }

    /// 参数不符合 v1 宿主方法目录时的稳定错误。
    pub fn invalid_argument(message: impl Into<String>) -> Self {
        Self::new(ErrorCode::InvalidRequest, message)
    }

    /// 宿主实现暂时不可用或尚未接入时的错误，默认允许重试。
    pub fn unavailable(message: impl Into<String>) -> Self {
        Self::new(ErrorCode::Unavailable, message).retryable(true)
    }
}
