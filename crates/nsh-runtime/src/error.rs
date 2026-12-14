// @author kongweiguang

//! P13 运行时错误、错误边界与面板状态类型。
//!
//! 所有对外错误都带稳定分类与清洗后的单行说明；错误边界状态单独保留 NSH 引擎
//! 上报的原始分类与致命标记，便于 P17 面板和验收报告区分“可继续”的 JS 异常与
//! 需要停止/回退的加载或 VM 停止错误。

use std::fmt;

use runba_contracts::ErrorCode;
use serde::{Deserialize, Serialize};

/// NSH 运行时错误分类；用于稳定诊断与测试断言，不把引擎内部文案当分类。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum NshErrorKind {
    InvalidConfig,
    InvalidDescriptor,
    InvalidRequest,
    BundleIo,
    BundleUnsafe,
    InvalidHostCall,
    PermissionDenied,
    InstanceStopped,
    SafeMode,
    Lifecycle,
    HostService,
}

impl NshErrorKind {
    /// 返回稳定小写错误码，供日志、报告与 P14/P17 判断。
    pub fn as_str(self) -> &'static str {
        match self {
            Self::InvalidConfig => "invalid-config",
            Self::InvalidDescriptor => "invalid-descriptor",
            Self::InvalidRequest => "invalid-request",
            Self::BundleIo => "bundle-io",
            Self::BundleUnsafe => "bundle-unsafe",
            Self::InvalidHostCall => "invalid-host-call",
            Self::PermissionDenied => "permission-denied",
            Self::InstanceStopped => "instance-stopped",
            Self::SafeMode => "safe-mode",
            Self::Lifecycle => "lifecycle",
            Self::HostService => "host-service",
        }
    }
}

/// 运行时错误；说明已清洗为单行，避免把 JS 堆栈或插件数据带进宿主日志。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NshError {
    kind: NshErrorKind,
    message: String,
}

impl NshError {
    /// 构造错误并立即清洗说明，保证所有上层错误出口保持单行。
    pub fn new(kind: NshErrorKind, message: impl Into<String>) -> Self {
        Self {
            kind,
            message: sanitize_message(&message.into()),
        }
    }

    /// 返回稳定错误分类。
    pub fn kind(&self) -> NshErrorKind {
        self.kind
    }

    /// 返回稳定错误码。
    pub fn code(&self) -> &'static str {
        self.kind.as_str()
    }

    /// 返回单行说明。
    pub fn message(&self) -> &str {
        &self.message
    }
}

impl fmt::Display for NshError {
    /// 直接输出分类与说明，方便测试和诊断定位。
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "{}: {}", self.kind.as_str(), self.message)
    }
}

impl std::error::Error for NshError {}

/// 把任意文本折成单行并限制长度；错误上报与日志都不应被换行注入污染。
pub fn sanitize_message(message: &str) -> String {
    let mut cleaned = String::with_capacity(message.len().min(512));
    for ch in message.chars() {
        if cleaned.len() >= 512 {
            break;
        }
        let ch = if ch == '\n' || ch == '\r' || ch == '\t' || ch.is_control() {
            ' '
        } else {
            ch
        };
        cleaned.push(ch);
    }
    let trimmed = cleaned.trim();
    if trimmed.is_empty() {
        "unknown error".to_owned()
    } else {
        trimmed.to_owned()
    }
}

/// 契约错误码转回稳定字符串；HostCallResult 错误体使用该封闭集合。
pub fn error_code_str(code: ErrorCode) -> &'static str {
    code.as_str()
}

/// 单个错误边界记录：来自 NSH `AppError` 或运行时读取坏包的合成错误。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NshBoundaryError {
    /// `Load`、`Uncaught`、`Stopped`、`Asset`、`HotUpdate` 或运行时 `bundle-io`。
    pub kind: String,
    /// 清洗并截断后的原因。
    pub message: String,
    /// 该错误是否让当前 VM 无法继续（加载失败或 VM 停止）。
    pub fatal: bool,
    /// 连续致命失败次数；达到阈值进入安全模式。
    pub failures: u32,
    /// 是否由最后一次常规加载失败触发回退。
    pub fallback_used: bool,
    /// 记录时间（Unix 毫秒），仅用于报告，不参与权限判断。
    pub at_unix_ms: u64,
}

impl NshBoundaryError {
    /// 生成错误边界记录；只保留清洗后的单行原因，避免堆栈中的敏感数据外泄。
    pub fn new(
        kind: impl Into<String>,
        message: impl Into<String>,
        fatal: bool,
        failures: u32,
        fallback_used: bool,
        at_unix_ms: u64,
    ) -> Self {
        Self {
            kind: sanitize_message(&kind.into()),
            message: sanitize_message(&message.into()),
            fatal,
            failures,
            fallback_used,
            at_unix_ms,
        }
    }
}

/// 面板对外状态；`Loading`/`Ready` 在隐藏时由有效状态回报为 `Hidden`。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum NshPanelStatus {
    Loading,
    Ready,
    Hidden,
    Failed,
    SafeMode,
    Reclaimed,
    Stopped,
}

impl NshPanelStatus {
    /// 返回稳定状态名，供报告与宿主状态栏使用。
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Loading => "loading",
            Self::Ready => "ready",
            Self::Hidden => "hidden",
            Self::Failed => "failed",
            Self::SafeMode => "safe-mode",
            Self::Reclaimed => "reclaimed",
            Self::Stopped => "stopped",
        }
    }

    /// 是否仍可继续显示或恢复。
    pub fn is_usable(self) -> bool {
        matches!(self, Self::Loading | Self::Ready | Self::Hidden)
    }
}
