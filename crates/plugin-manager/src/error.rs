// @author kongweiguang

//! 插件管理器的稳定错误类型。
//!
//! 错误只保存类别、操作名和可脱敏的单行原因；包内容、清单正文、用户路径等
//! 不进入错误文本，供 P12/P13/P14/P16 直接映射到界面与 CLI 退出码。

use std::fmt;

use runba_application::HostError;

/// 插件管理器错误类别；稳定字符串码一经发布只追加不改名。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ManagerErrorKind {
    InvalidInput,
    Io,
    StateCorrupt,
    PreflightNotFound,
    PreflightStale,
    PackageInvalid,
    PackageTooLarge,
    PackageLimitExceeded,
    PackagePathInvalid,
    PackageEntryConflict,
    PackageEntryType,
    PackageLayout,
    ManifestInvalid,
    EntryMissing,
    PlatformUnsupported,
    HostIncompatible,
    CatalogInvalid,
    CatalogMismatch,
    PackageDigestMismatch,
    VersionYanked,
    OfficialIdTakeover,
    PermissionsNotApproved,
    PermissionNotDeclared,
    InvalidPermission,
    NotInstalled,
    NotActive,
    PluginDisabled,
    PluginActive,
    ActivationFailed,
    StopFailed,
    TransactionPending,
    RollbackPending,
    Cancelled,
}

impl ManagerErrorKind {
    /// 输出稳定 ASCII 码，便于测试、CLI 和诊断在不解析中文文案的前提下分支。
    pub fn as_str(self) -> &'static str {
        match self {
            Self::InvalidInput => "invalid-input",
            Self::Io => "io",
            Self::StateCorrupt => "state-corrupt",
            Self::PreflightNotFound => "preflight-not-found",
            Self::PreflightStale => "preflight-stale",
            Self::PackageInvalid => "package-invalid",
            Self::PackageTooLarge => "package-too-large",
            Self::PackageLimitExceeded => "package-limit-exceeded",
            Self::PackagePathInvalid => "package-path-invalid",
            Self::PackageEntryConflict => "package-entry-conflict",
            Self::PackageEntryType => "package-entry-type",
            Self::PackageLayout => "package-layout",
            Self::ManifestInvalid => "manifest-invalid",
            Self::EntryMissing => "entry-missing",
            Self::PlatformUnsupported => "platform-unsupported",
            Self::HostIncompatible => "host-incompatible",
            Self::CatalogInvalid => "catalog-invalid",
            Self::CatalogMismatch => "catalog-mismatch",
            Self::PackageDigestMismatch => "package-digest-mismatch",
            Self::VersionYanked => "version-yanked",
            Self::OfficialIdTakeover => "official-id-takeover",
            Self::PermissionsNotApproved => "permissions-not-approved",
            Self::PermissionNotDeclared => "permission-not-declared",
            Self::InvalidPermission => "invalid-permission",
            Self::NotInstalled => "not-installed",
            Self::NotActive => "not-active",
            Self::PluginDisabled => "plugin-disabled",
            Self::PluginActive => "plugin-active",
            Self::ActivationFailed => "activation-failed",
            Self::StopFailed => "stop-failed",
            Self::TransactionPending => "transaction-pending",
            Self::RollbackPending => "rollback-pending",
            Self::Cancelled => "cancelled",
        }
    }
}

impl fmt::Display for ManagerErrorKind {
    /// 与 as_str 保持一致，避免日志与断言出现两套类别名。
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.as_str())
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct ManagerErrorInner {
    kind: ManagerErrorKind,
    operation: &'static str,
    message: String,
    plugin_id: Option<String>,
    restored_version: Option<String>,
}

/// 插件管理器错误：用 Box 包装保持 Result 体积小，并附带可定位的插件与版本上下文。
///
/// 失败后回滚会恢复到旧版本时，restored_version 明确告知调用方当前权威状态；
/// 全新安装失败则保持 None，由插件记录的 Failed 状态和修复入口表达。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ManagerError {
    inner: Box<ManagerErrorInner>,
}

impl ManagerError {
    /// 构造基础错误；message 由内部固定文案与已校验字段组成，不拼接包内容。
    pub fn new(
        kind: ManagerErrorKind,
        operation: &'static str,
        message: impl Into<String>,
    ) -> Self {
        Self {
            inner: Box::new(ManagerErrorInner {
                kind,
                operation,
                message: sanitize_single_line(&message.into()),
                plugin_id: None,
                restored_version: None,
            }),
        }
    }

    /// 附带插件 ID，方便 P16 在列表中定位失败项而不解析文本。
    pub fn with_plugin(mut self, plugin_id: impl Into<String>) -> Self {
        self.inner.plugin_id = Some(plugin_id.into());
        self
    }

    /// 附带回滚后实际生效的旧版本号，只有确认已恢复时才由调用方设置。
    pub fn with_restored_version(mut self, version: impl Into<String>) -> Self {
        self.inner.restored_version = Some(version.into());
        self
    }

    /// 返回错误类别，调用方据此决定展示与重试策略。
    pub fn kind(&self) -> ManagerErrorKind {
        self.inner.kind
    }

    /// 返回稳定 ASCII 错误码，等价于类别字符串。
    pub fn code(&self) -> &'static str {
        self.inner.kind.as_str()
    }

    /// 返回出错操作名，用于诊断而非展示用户内容。
    pub fn operation(&self) -> &'static str {
        self.inner.operation
    }

    /// 返回单行原因，保证可安全写入日志。
    pub fn message(&self) -> &str {
        &self.inner.message
    }

    /// 返回关联插件 ID（若有）。
    pub fn plugin_id(&self) -> Option<&str> {
        self.inner.plugin_id.as_deref()
    }

    /// 返回回滚后恢复的旧版本号（若有）。
    pub fn restored_version(&self) -> Option<&str> {
        self.inner.restored_version.as_deref()
    }

    /// 投影为应用层统一错误，供宿主与 UI 走同一套错误呈现。
    ///
    /// 生命周期/事务类失败归入 verification，其余归入 port；细节仍保留稳定码。
    pub fn to_host_error(&self) -> HostError {
        let message = format!(
            "{}（{}）：{}",
            self.code(),
            self.operation(),
            self.message()
        );
        match self.kind() {
            ManagerErrorKind::ActivationFailed
            | ManagerErrorKind::RollbackPending
            | ManagerErrorKind::PermissionsNotApproved
            | ManagerErrorKind::OfficialIdTakeover => {
                HostError::verification("plugin-manager", message)
            }
            _ => HostError::port("plugin-manager", message),
        }
    }
}

impl fmt::Display for ManagerError {
    /// 输出单行可读文本，包含稳定码、操作名、原因与可选恢复版本。
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            formatter,
            "{}（{}）：{}",
            self.code(),
            self.operation(),
            self.message()
        )?;
        if let Some(plugin_id) = &self.inner.plugin_id {
            write!(formatter, " [plugin={plugin_id}]")?;
        }
        if let Some(version) = &self.inner.restored_version {
            write!(formatter, " [restored={version}]")?;
        }
        Ok(())
    }
}

impl std::error::Error for ManagerError {}

/// 把任意原因压成单行，避免诊断换行注入或把多行清单内容带进日志。
pub(crate) fn sanitize_single_line(text: &str) -> String {
    let compact: String = text
        .chars()
        .map(|ch| if ch.is_control() { ' ' } else { ch })
        .collect();
    let trimmed = compact.split_whitespace().collect::<Vec<_>>().join(" ");
    if trimmed.chars().count() > 512 {
        let mut short: String = trimmed.chars().take(512).collect();
        short.push('…');
        short
    } else {
        trimmed
    }
}

/// 持久化的可重试诊断；只保存稳定码、操作和单行原因。
///
/// 为什么保存到插件记录：更新失败回滚后仍要让用户看到上次失败原因并重试，
/// 进程重启也不能丢；字段白名单避免任何清单/设置内容被写入诊断。
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct FailureInfo {
    pub code: String,
    pub message: String,
    pub operation: String,
    pub retryable: bool,
    pub at_unix_ms: u64,
}

impl FailureInfo {
    /// 由错误类别和原因构造诊断；原因统一清洗为单行。
    pub fn new(
        kind: ManagerErrorKind,
        operation: impl Into<String>,
        message: impl Into<String>,
        retryable: bool,
        at_unix_ms: u64,
    ) -> Self {
        Self {
            code: kind.as_str().to_owned(),
            message: sanitize_single_line(&message.into()),
            operation: sanitize_single_line(&operation.into()),
            retryable,
            at_unix_ms,
        }
    }

    /// 由完整错误构造诊断，保留错误类别与操作名。
    pub fn from_error(error: &ManagerError, retryable: bool, at_unix_ms: u64) -> Self {
        Self::new(
            error.kind(),
            error.operation(),
            error.message(),
            retryable,
            at_unix_ms,
        )
    }
}
