// @author kongweiguang

use std::fmt;
use std::path::{Path, PathBuf};

use runba_application::HostError;
use rusqlite::ErrorCode;

/// 存储错误类别保持有限且稳定，调用方据此决定恢复入口和是否允许重试。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StorageErrorKind {
    InvalidLayout,
    InvalidInput,
    PathUnavailable,
    PermissionDenied,
    ReadOnly,
    Io,
    Sqlite,
    Busy,
    Corrupt,
    NewerSchema,
    MigrationFailed,
    MigrationInterrupted,
    BackupInvalid,
    BackupNotFound,
    RecoveryNotNeeded,
    RecoveryPending,
}

impl StorageErrorKind {
    /// 输出 ASCII 稳定码，供测试、CLI 和诊断报告引用而不依赖中文提示文案。
    pub fn as_str(self) -> &'static str {
        match self {
            Self::InvalidLayout => "invalid-layout",
            Self::InvalidInput => "invalid-input",
            Self::PathUnavailable => "path-unavailable",
            Self::PermissionDenied => "permission-denied",
            Self::ReadOnly => "read-only",
            Self::Io => "io",
            Self::Sqlite => "sqlite",
            Self::Busy => "busy",
            Self::Corrupt => "corrupt",
            Self::NewerSchema => "newer-schema",
            Self::MigrationFailed => "migration-failed",
            Self::MigrationInterrupted => "migration-interrupted",
            Self::BackupInvalid => "backup-invalid",
            Self::BackupNotFound => "backup-not-found",
            Self::RecoveryNotNeeded => "recovery-not-needed",
            Self::RecoveryPending => "recovery-pending",
        }
    }
}

/// 可直接执行的恢复动作。
///
/// 恢复动作只描述操作目标和入口，不包含用户数据内容或凭据，UI 可据此展示
/// 原因与下一步按钮；所有涉及替换数据库的动作都要求显式调用恢复 API，
/// 打开失败本身绝不删除或覆盖原件。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RecoveryAction {
    Retry,
    ReviewStorageLayout,
    CorrectInput {
        field: &'static str,
    },
    SetEnvironmentVariable {
        variable: &'static str,
    },
    FixPermissions {
        path: PathBuf,
    },
    FreeDiskSpace {
        path: PathBuf,
    },
    UpgradeApplication {
        found_schema: u32,
        supported_schema: u32,
    },
    RestoreLatestBackup {
        backup_dir: PathBuf,
    },
    ResetAfterPreserving {
        original_path: PathBuf,
    },
    RetryMigration {
        marker_path: PathBuf,
        backup_path: Option<PathBuf>,
    },
    RetryRecovery {
        journal_path: PathBuf,
    },
    ChooseAnotherBackup {
        backup_dir: PathBuf,
    },
    ReviewPreservedCopy {
        preserved_path: PathBuf,
    },
}

impl RecoveryAction {
    /// 返回稳定的恢复动作码，便于桌面端映射按钮和自动化断言。
    pub fn code(&self) -> &'static str {
        match self {
            Self::Retry => "retry",
            Self::ReviewStorageLayout => "review-storage-layout",
            Self::CorrectInput { .. } => "correct-input",
            Self::SetEnvironmentVariable { .. } => "set-environment-variable",
            Self::FixPermissions { .. } => "fix-permissions",
            Self::FreeDiskSpace { .. } => "free-disk-space",
            Self::UpgradeApplication { .. } => "upgrade-application",
            Self::RestoreLatestBackup { .. } => "restore-latest-backup",
            Self::ResetAfterPreserving { .. } => "reset-after-preserving",
            Self::RetryMigration { .. } => "retry-migration",
            Self::RetryRecovery { .. } => "retry-recovery",
            Self::ChooseAnotherBackup { .. } => "choose-another-backup",
            Self::ReviewPreservedCopy { .. } => "review-preserved-copy",
        }
    }

    /// 生成面向操作者的中文可执行说明，明确列出路径与应调用的恢复方式。
    ///
    /// 说明只引用路径和接口名，不回显数据库内容或设置值，避免诊断泄露敏感信息。
    pub fn instruction(&self) -> String {
        match self {
            Self::Retry => "直接重试当前操作；原数据未被修改。".to_owned(),
            Self::ReviewStorageLayout => {
                "检查存储目录配置，为当前环境选择互不重叠且可写的绝对目录后重试。".to_owned()
            }
            Self::CorrectInput { field } => {
                format!("修正输入字段 `{field}` 后重试；原数据未被修改。")
            }
            Self::SetEnvironmentVariable { variable } => {
                format!("设置环境变量 `{variable}` 指向绝对目录后重试。")
            }
            Self::FixPermissions { path } => format!(
                "授予 `{}` 及其父目录读写权限后重试；原数据未被修改。",
                path.display()
            ),
            Self::FreeDiskSpace { path } => {
                format!("为 `{}` 所在磁盘释放空间后重试。", path.display())
            }
            Self::UpgradeApplication {
                found_schema,
                supported_schema,
            } => format!(
                "数据版本为 {found_schema}，当前程序最高支持 {supported_schema}；请升级 Runba 后重试，原件已保留。若必须降级，可显式调用 SqliteStore::recover_with_backup 保留较新原件并恢复兼容备份。"
            ),
            Self::RestoreLatestBackup { backup_dir } => format!(
                "调用 SqliteStore::recover_with_backup 从 `{}` 中选择最新有效备份；损坏原件会先移入隔离区保留。",
                backup_dir.display()
            ),
            Self::ResetAfterPreserving { original_path } => format!(
                "调用 SqliteStore::reset_after_preserving 或 restore_backup 前，先保留 `{}` 到隔离区再创建新库；不要手工删除原件。",
                original_path.display()
            ),
            Self::RetryMigration {
                marker_path,
                backup_path,
            } => {
                let backup = backup_path
                    .as_ref()
                    .map(|path| format!("；升级前备份位于 `{}`", path.display()))
                    .unwrap_or_default();
                format!(
                    "重新打开存储以幂等重试迁移（待恢复标记 `{}`）{backup}；原件未被删除。",
                    marker_path.display()
                )
            }
            Self::RetryRecovery { journal_path } => format!(
                "检测到未完成恢复记录 `{}`；重新打开存储或调用恢复入口以回滚/收尾，完成前不会创建空库或覆盖原件。",
                journal_path.display()
            ),
            Self::ChooseAnotherBackup { backup_dir } => format!(
                "备份无效或不兼容，请检查 `{}` 中的其他备份后调用 SqliteStore::restore_backup。",
                backup_dir.display()
            ),
            Self::ReviewPreservedCopy { preserved_path } => format!(
                "原数据已保留在 `{}`；确认恢复结果后再决定保留或清理该副本。",
                preserved_path.display()
            ),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct StorageErrorInner {
    kind: StorageErrorKind,
    operation: &'static str,
    message: String,
    path: Option<PathBuf>,
    recovery: RecoveryAction,
}

/// 基础设施存储错误：用 Box 包装保持 `Result` 体积小，避免 clippy 大类错误警告。
///
/// 错误只包含稳定类别、操作名、脱敏原因、相关路径与恢复动作；调用方不得把
/// 设置值、剪贴板内容或输入正文写入 message。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StorageError {
    inner: Box<StorageErrorInner>,
}

impl StorageError {
    /// 构造带恢复动作的存储错误；message 必须由调用方保证不含敏感数据。
    pub fn new(
        kind: StorageErrorKind,
        operation: &'static str,
        message: impl Into<String>,
        recovery: RecoveryAction,
    ) -> Self {
        Self {
            inner: Box::new(StorageErrorInner {
                kind,
                operation,
                message: sanitize_single_line(&message.into()),
                path: None,
                recovery,
            }),
        }
    }

    /// 附加相关文件或目录路径，供 UI 精确展示与定位权限问题。
    pub fn with_path(mut self, path: impl Into<PathBuf>) -> Self {
        self.inner.path = Some(path.into());
        self
    }

    /// 替换恢复动作；用于在更了解上下文后给出具体备份目录或原件路径。
    pub fn with_recovery(mut self, recovery: RecoveryAction) -> Self {
        self.inner.recovery = recovery;
        self
    }

    /// 返回稳定错误类别。
    pub fn kind(&self) -> StorageErrorKind {
        self.inner.kind
    }

    /// 返回出错操作名，例如 open、migration、settings-set 或 backup。
    pub fn operation(&self) -> &'static str {
        self.inner.operation
    }

    /// 返回不含敏感内容的单行原因。
    pub fn message(&self) -> &str {
        &self.inner.message
    }

    /// 返回相关路径（如有）。
    pub fn path(&self) -> Option<&Path> {
        self.inner.path.as_deref()
    }

    /// 返回可执行恢复动作。
    pub fn recovery(&self) -> &RecoveryAction {
        &self.inner.recovery
    }

    /// 投影到应用层统一错误；恢复说明保留在消息中，组件名固定为 storage。
    pub fn to_host_error(&self) -> HostError {
        HostError::port("storage", self.to_string())
    }
}

impl fmt::Display for StorageError {
    /// 输出错误码、操作、路径、原因和恢复建议，全部字段均应为可展示的非敏感信息。
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{}（{}）：{}",
            self.inner.kind.as_str(),
            self.inner.operation,
            self.inner.message
        )?;
        if let Some(path) = &self.inner.path {
            write!(f, "；路径：{}", path.display())?;
        }
        write!(f, "；恢复：{}", self.inner.recovery.instruction())
    }
}

impl std::error::Error for StorageError {}

/// 把消息压成单行并限制长度，防止日志换行注入或异常巨大的第三方错误文本。
fn sanitize_single_line(input: &str) -> String {
    let mut output = String::with_capacity(input.len().min(512));
    for ch in input.chars() {
        if output.chars().count() >= 512 {
            output.push_str("…[截断]");
            break;
        }
        if ch.is_control() {
            output.push(' ');
        } else {
            output.push(ch);
        }
    }
    output
}

/// 把文件系统错误映射成带权限修复建议的存储错误。
pub(crate) fn from_io_error(
    operation: &'static str,
    path: &Path,
    error: std::io::Error,
) -> StorageError {
    match error.kind() {
        std::io::ErrorKind::PermissionDenied => StorageError::new(
            StorageErrorKind::PermissionDenied,
            operation,
            format!("文件系统拒绝访问：{error}"),
            RecoveryAction::FixPermissions {
                path: path.to_path_buf(),
            },
        )
        .with_path(path),
        std::io::ErrorKind::AlreadyExists => StorageError::new(
            StorageErrorKind::InvalidLayout,
            operation,
            format!("目标路径已被其他文件或目录占用：{error}"),
            RecoveryAction::ReviewStorageLayout,
        )
        .with_path(path),
        _ => StorageError::new(
            StorageErrorKind::Io,
            operation,
            format!("文件系统操作失败：{error}"),
            RecoveryAction::Retry,
        )
        .with_path(path),
    }
}

/// 把 rusqlite 错误映射为稳定类别和恢复动作，不把任何绑定参数写进错误文本。
pub(crate) fn from_sqlite_error(
    operation: &'static str,
    path: &Path,
    error: rusqlite::Error,
) -> StorageError {
    let detail = sanitize_single_line(&error.to_string());
    match &error {
        rusqlite::Error::SqliteFailure(code, _message) => match code.code {
            ErrorCode::DatabaseCorrupt | ErrorCode::NotADatabase => StorageError::new(
                StorageErrorKind::Corrupt,
                operation,
                format!("SQLite 数据损坏或不是数据库文件：{detail}"),
                RecoveryAction::ReviewStorageLayout,
            )
            .with_path(path),
            ErrorCode::DatabaseBusy | ErrorCode::DatabaseLocked => StorageError::new(
                StorageErrorKind::Busy,
                operation,
                format!("SQLite 被其他连接占用或锁定：{detail}"),
                RecoveryAction::Retry,
            )
            .with_path(path),
            ErrorCode::ReadOnly => StorageError::new(
                StorageErrorKind::ReadOnly,
                operation,
                format!("数据库或所在目录只读，无法完成写入：{detail}"),
                RecoveryAction::FixPermissions {
                    path: path.to_path_buf(),
                },
            )
            .with_path(path),
            ErrorCode::PermissionDenied => StorageError::new(
                StorageErrorKind::PermissionDenied,
                operation,
                format!("SQLite 权限不足：{detail}"),
                RecoveryAction::FixPermissions {
                    path: path.to_path_buf(),
                },
            )
            .with_path(path),
            ErrorCode::CannotOpen => {
                let lower = detail.to_ascii_lowercase();
                let kind = if lower.contains("readonly") || lower.contains("read-only") {
                    StorageErrorKind::ReadOnly
                } else {
                    StorageErrorKind::PermissionDenied
                };
                StorageError::new(
                    kind,
                    operation,
                    format!("无法打开 SQLite 数据库：{detail}"),
                    RecoveryAction::FixPermissions {
                        path: path.to_path_buf(),
                    },
                )
                .with_path(path)
            }
            ErrorCode::DiskFull => StorageError::new(
                StorageErrorKind::Io,
                operation,
                format!("磁盘空间不足：{detail}"),
                RecoveryAction::FreeDiskSpace {
                    path: path.to_path_buf(),
                },
            )
            .with_path(path),
            ErrorCode::SystemIoFailure => StorageError::new(
                StorageErrorKind::Io,
                operation,
                format!("SQLite 文件读写失败：{detail}"),
                RecoveryAction::Retry,
            )
            .with_path(path),
            _ => StorageError::new(
                StorageErrorKind::Sqlite,
                operation,
                format!("SQLite 操作失败：{detail}"),
                RecoveryAction::Retry,
            )
            .with_path(path),
        },
        _ => StorageError::new(
            StorageErrorKind::Sqlite,
            operation,
            format!("SQLite 操作失败：{detail}"),
            RecoveryAction::Retry,
        )
        .with_path(path),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 验证文件系统权限不足与路径占用映射为不同恢复动作，避免调用方误重试。
    #[test]
    fn io_errors_map_permission_and_layout_recovery() {
        let path = Path::new("/isolated/runba.sqlite3");
        let denied = from_io_error(
            "open-database",
            path,
            std::io::Error::new(std::io::ErrorKind::PermissionDenied, "denied"),
        );
        assert_eq!(denied.kind(), StorageErrorKind::PermissionDenied);
        assert_eq!(
            denied.recovery(),
            &RecoveryAction::FixPermissions {
                path: path.to_path_buf()
            }
        );
        assert!(denied.to_string().contains("恢复"));

        let occupied = from_io_error(
            "create-directory",
            path,
            std::io::Error::new(std::io::ErrorKind::AlreadyExists, "occupied"),
        );
        assert_eq!(occupied.kind(), StorageErrorKind::InvalidLayout);
        assert_eq!(occupied.recovery(), &RecoveryAction::ReviewStorageLayout);
    }

    /// 验证 SQLite 只读、锁占用、磁盘满与损坏错误码映射稳定且不泄露绑定参数。
    #[test]
    fn sqlite_error_codes_map_to_stable_kinds_and_recovery() {
        let path = Path::new("/isolated/runba.sqlite3");
        let cases = [
            (8, StorageErrorKind::ReadOnly),
            (5, StorageErrorKind::Busy),
            (13, StorageErrorKind::Io),
            (26, StorageErrorKind::Corrupt),
        ];
        for (code, expected_kind) in cases {
            let error = rusqlite::Error::SqliteFailure(
                rusqlite::ffi::Error::new(code),
                Some("raw sqlite detail".to_owned()),
            );
            let mapped = from_sqlite_error("test", path, error);
            assert_eq!(mapped.kind(), expected_kind, "code {code}");
            assert!(
                matches!(mapped.recovery(), RecoveryAction::Retry)
                    || matches!(mapped.recovery(), RecoveryAction::FixPermissions { .. })
                    || matches!(mapped.recovery(), RecoveryAction::FreeDiskSpace { .. })
                    || matches!(mapped.recovery(), RecoveryAction::ReviewStorageLayout)
            );
        }
    }
}
