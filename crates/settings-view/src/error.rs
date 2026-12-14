// @author kongweiguang

//! 设置服务的稳定错误模型。
//!
//! 错误只暴露类别、操作、单行原因和可执行恢复信息，不携带 SQLite 原始值、
//! 导入全文或插件包内容；界面按类别展示就地操作，测试按 `code()` 断言。
//! 内部用 `Box` 保存字段，避免 `Result<T, SettingsError>` 的 Err 变体过大而
//! 抬高所有服务调用的栈占用（与 P11 `ManagerError` 的体积取舍一致）。

use std::fmt;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::model::ShortcutConflict;

/// 设置操作失败类别；稳定码供界面、诊断和自动化断言共享。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum SettingsErrorKind {
    InvalidInput,
    StateCorrupt,
    Storage,
    Port,
    ApplyMismatch,
    ShortcutConflict,
    ImportInvalid,
    ExportFailed,
    BackupFailed,
    Plugin,
    RollbackFailed,
}

impl SettingsErrorKind {
    /// 输出小写稳定码，避免测试和诊断依赖中文提示文案。
    pub fn as_str(self) -> &'static str {
        match self {
            Self::InvalidInput => "invalid-input",
            Self::StateCorrupt => "state-corrupt",
            Self::Storage => "storage",
            Self::Port => "port",
            Self::ApplyMismatch => "apply-mismatch",
            Self::ShortcutConflict => "shortcut-conflict",
            Self::ImportInvalid => "import-invalid",
            Self::ExportFailed => "export-failed",
            Self::BackupFailed => "backup-failed",
            Self::Plugin => "plugin",
            Self::RollbackFailed => "rollback-failed",
        }
    }
}

/// 失败后的回滚结果；调用方据此决定是直接重试还是提示使用备份恢复。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(tag = "kind", rename_all = "kebab-case")]
pub enum RollbackStatus {
    /// 失败发生在任何持久化或宿主应用之前，无需回滚。
    #[default]
    NotNeeded,
    /// 原设置与宿主状态均已回读确认恢复。
    Restored,
    /// 回滚本身失败，消息中给出可定位的恢复提示。
    Failed { message: String },
}

impl RollbackStatus {
    /// 判断失败后是否已确认恢复原状态，供 UI 决定是否提示备份恢复。
    pub fn is_restored(&self) -> bool {
        matches!(self, Self::Restored)
    }

    /// 输出诊断用稳定状态文本。
    pub fn code(&self) -> &'static str {
        match self {
            Self::NotNeeded => "not-needed",
            Self::Restored => "restored",
            Self::Failed { .. } => "failed",
        }
    }
}

/// 错误内部字段；Box 包装让对外错误句柄保持小体积并保留完整可恢复信息。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct SettingsErrorInner {
    kind: SettingsErrorKind,
    operation: String,
    message: String,
    field: Option<String>,
    suggestions: Vec<String>,
    conflict: Option<ShortcutConflict>,
    rollback: RollbackStatus,
}

/// 设置服务错误；字段私有通过 getter 读取，避免调用方构造不一致的组合。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct SettingsError {
    inner: Box<SettingsErrorInner>,
}

impl SettingsError {
    /// 构造基础错误；原因统一压缩为单行，避免换行或控制字符污染界面与诊断。
    pub fn new(
        kind: SettingsErrorKind,
        operation: impl Into<String>,
        message: impl Into<String>,
    ) -> Self {
        Self {
            inner: Box::new(SettingsErrorInner {
                kind,
                operation: operation.into(),
                message: sanitize_single_line(&message.into()),
                field: None,
                suggestions: Vec::new(),
                conflict: None,
                rollback: RollbackStatus::NotNeeded,
            }),
        }
    }

    /// 构造字段级输入错误，让界面知道应聚焦/提示哪个字段。
    pub fn invalid(field: &str, message: impl Into<String>) -> Self {
        let mut error = Self::new(SettingsErrorKind::InvalidInput, "validate", message);
        error.inner.field = Some(field.to_owned());
        error
    }

    /// 构造快捷键冲突错误，携带候选供界面直接展示与点击重试。
    pub fn shortcut_conflict(operation: &str, conflict: ShortcutConflict) -> Self {
        let message = format!(
            "快捷键 {} 被占用，当前仍使用 {}；请选择候选或输入其他组合",
            conflict.requested, conflict.active
        );
        let mut error = Self::new(SettingsErrorKind::ShortcutConflict, operation, message);
        error.inner.suggestions = conflict.suggestions.clone();
        error.inner.conflict = Some(conflict);
        error
    }

    /// 追加字段名，链式构造保持调用点简洁。
    pub fn with_field(mut self, field: &str) -> Self {
        self.inner.field = Some(field.to_owned());
        self
    }

    /// 追加回滚结果；仅在失败已实际执行或尝试回滚后设置。
    pub fn with_rollback(mut self, rollback: RollbackStatus) -> Self {
        let failed = matches!(rollback, RollbackStatus::Failed { .. });
        self.inner.rollback = rollback;
        if failed && self.inner.kind != SettingsErrorKind::RollbackFailed {
            self.inner.kind = SettingsErrorKind::RollbackFailed;
        }
        self
    }

    /// 错误类别。
    pub fn kind(&self) -> SettingsErrorKind {
        self.inner.kind
    }

    /// 稳定错误码，直接投影错误类别。
    pub fn code(&self) -> &'static str {
        self.inner.kind.as_str()
    }

    /// 出错的操作标签，不包含用户输入内容。
    pub fn operation(&self) -> &str {
        &self.inner.operation
    }

    /// 单行可读原因。
    pub fn message(&self) -> &str {
        &self.inner.message
    }

    /// 关联字段名（如有）。
    pub fn field(&self) -> Option<&str> {
        self.inner.field.as_deref()
    }

    /// 快捷键冲突的候选列表。
    pub fn suggestions(&self) -> &[String] {
        &self.inner.suggestions
    }

    /// 快捷键冲突详情。
    pub fn conflict(&self) -> Option<&ShortcutConflict> {
        self.inner.conflict.as_ref()
    }

    /// 回滚状态。
    pub fn rollback(&self) -> &RollbackStatus {
        &self.inner.rollback
    }
}

impl fmt::Display for SettingsError {
    /// 输出单行原因，便于日志与测试失败信息直接阅读。
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "{} ({})", self.message(), self.inner.operation)
    }
}

impl std::error::Error for SettingsError {}

/// 把任意文本清洗成单行并限制长度，防止错误消息包含换行或过长内容。
pub fn sanitize_single_line(message: &str) -> String {
    let mut cleaned = String::with_capacity(message.len().min(240));
    let mut last_space = false;
    for ch in message.chars() {
        let ch = if ch.is_control() { ' ' } else { ch };
        if ch == ' ' {
            if last_space {
                continue;
            }
            last_space = true;
        } else {
            last_space = false;
        }
        cleaned.push(ch);
        if cleaned.chars().count() >= 240 {
            break;
        }
    }
    cleaned.trim().to_owned()
}

/// 把 P06 存储错误映射为设置错误；保留底层稳定类别与恢复提示，不回显设置值。
pub fn storage_error(operation: &str, error: runba_infrastructure::StorageError) -> SettingsError {
    SettingsError::new(
        SettingsErrorKind::Storage,
        operation,
        format!(
            "{}（{}；建议：{}）",
            error,
            error.kind().as_str(),
            error.recovery().instruction()
        ),
    )
}

/// 构造回滚失败错误，附带原错误与备份路径，提醒调用方停止重试并走恢复流程。
pub fn rollback_failed(
    operation: &str,
    original: &SettingsError,
    detail: impl Into<String>,
    backup: Option<&PathBuf>,
) -> SettingsError {
    let backup_hint = backup
        .map(|path| format!("；可用于恢复的备份：{}", path.display()))
        .unwrap_or_default();
    let mut error = SettingsError::new(
        SettingsErrorKind::RollbackFailed,
        operation,
        format!(
            "应用失败后的回滚未完成：{}{}（原错误：{}）",
            sanitize_single_line(&detail.into()),
            backup_hint,
            original.message()
        ),
    );
    error.inner.field = original.inner.field.clone();
    error.inner.suggestions = original.inner.suggestions.clone();
    error.inner.conflict = original.inner.conflict.clone();
    error.inner.rollback = RollbackStatus::Failed {
        message: original.message().to_owned(),
    };
    error
}
