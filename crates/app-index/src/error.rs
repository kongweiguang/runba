// @author kongweiguang

use std::fmt;

use runba_application::HostError;

/// 应用索引的稳定错误分类；界面和调用方按类别决定重试、重扫或提示恢复，
/// 不解析展示文本，避免文案变化影响分支判断。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum IndexErrorKind {
    InvalidInput,
    PermissionDenied,
    Io,
    TargetUnavailable,
    LaunchFailed,
    RevealUnsupported,
}

impl IndexErrorKind {
    /// 输出 ASCII 稳定码，便于诊断和测试断言不依赖中文文案。
    pub fn as_str(self) -> &'static str {
        match self {
            Self::InvalidInput => "invalid-input",
            Self::PermissionDenied => "permission-denied",
            Self::Io => "io",
            Self::TargetUnavailable => "target-unavailable",
            Self::LaunchFailed => "launch-failed",
            Self::RevealUnsupported => "reveal-unsupported",
        }
    }
}

/// 应用索引错误。只携带固定操作名与通用说明，绝不把用户文件名、应用标题、
/// 启动参数或完整路径写进错误文本，避免进入日志或诊断时泄露桌面数据。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IndexError {
    kind: IndexErrorKind,
    operation: &'static str,
    message: String,
}

impl IndexError {
    /// 构造可安全展示的错误；`operation` 使用固定短标签，`message` 只写原因
    /// 与可执行的恢复方向，不拼接来自用户目录的原始字符串。
    pub fn new(kind: IndexErrorKind, operation: &'static str, message: impl Into<String>) -> Self {
        Self {
            kind,
            operation,
            message: message.into(),
        }
    }

    /// 把文件系统错误收敛为不含路径的类别；权限问题单独分类，其余统一为 Io，
    /// 因为 std::io::Error 的 Display 在部分平台会带出路径。
    pub fn from_io(operation: &'static str, error: &std::io::Error) -> Self {
        let kind = if error.kind() == std::io::ErrorKind::PermissionDenied {
            IndexErrorKind::PermissionDenied
        } else {
            IndexErrorKind::Io
        };
        let message = if kind == IndexErrorKind::PermissionDenied {
            "没有访问应用索引目录或来源的权限，请检查目录权限或使用可见恢复入口"
        } else {
            "应用索引读写失败，请检查存储目录空间与状态后重试"
        };
        Self::new(kind, operation, message)
    }

    /// 输入参数非法时统一返回可修正提示，避免把原始参数写进错误消息。
    pub fn invalid_input(operation: &'static str, message: impl Into<String>) -> Self {
        Self::new(IndexErrorKind::InvalidInput, operation, message)
    }

    pub fn kind(&self) -> IndexErrorKind {
        self.kind
    }

    pub fn operation(&self) -> &'static str {
        self.operation
    }

    pub fn message(&self) -> &str {
        &self.message
    }

    /// 投影为应用层统一端口错误，供桌面组合根交给现有错误呈现；
    /// 组件名固定为 `app-index`，不泄露内部模块或用户路径。
    pub fn to_host_error(&self) -> HostError {
        HostError::port(
            "app-index",
            format!("{}（{}）", self.message, self.operation),
        )
    }
}

impl fmt::Display for IndexError {
    /// 单行展示稳定类别、操作和原因，便于 CLI 与诊断输出保持一致。
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            formatter,
            "{}（{}）：{}",
            self.kind.as_str(),
            self.operation,
            self.message
        )
    }
}

impl std::error::Error for IndexError {}
