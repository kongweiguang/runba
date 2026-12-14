// @author kongweiguang

//! 宿主引擎与 NDJSON 桥的错误类型。
//!
//! 错误只保留稳定码、单行原因和可选的插件/恢复版本定位信息，不拼接清单正文、
//! 包内脚本或用户敏感数据。P11 `ManagerError` 的稳定码与上下文原样保留，方便
//! CLI/P16 与桌面安装中心按同一分类展示。

use std::fmt;

use runba_plugin_manager::ManagerError;

/// 宿主桥/引擎错误；`code` 与 [`PluginHostError::code`] 使用稳定小写字符串。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PluginHostError {
    code: &'static str,
    message: String,
    retryable: Option<bool>,
    plugin_id: Option<String>,
    restored_version: Option<String>,
}

impl PluginHostError {
    /// 构造单行错误；所有调用方传入的原因都先清洗再保存，避免控制字符进入协议行。
    pub fn new(code: &'static str, message: impl Into<String>) -> Self {
        Self {
            code,
            message: sanitize_message(&message.into()),
            retryable: None,
            plugin_id: None,
            restored_version: None,
        }
    }

    /// 投影 P11 管理器错误：保留稳定码、单行原因、插件 ID 与回滚恢复版本。
    ///
    /// 不在消息里再拼接操作名，因为 README 的宿主桥契约要求 `error.message` 直接
    /// 使用已清洗的管理器 `message()`；操作名仅用于内部诊断，不泄露额外路径内容。
    pub fn from_manager(error: &ManagerError) -> Self {
        Self {
            code: error.code(),
            message: sanitize_message(error.message()),
            retryable: None,
            plugin_id: error.plugin_id().map(str::to_owned),
            restored_version: error.restored_version().map(str::to_owned),
        }
    }

    /// 构造非临时/非法隔离根错误；CLI 使用同名码 `invalid-isolated-root` 提示参数问题。
    pub fn invalid_root(message: impl Into<String>) -> Self {
        Self::new("invalid-isolated-root", message)
    }

    /// 构造同一隔离根已有宿主进程占用时的错误，拒绝跨进程并发写入。
    pub fn root_busy(message: impl Into<String>) -> Self {
        Self::new("isolated-root-busy", message)
    }

    /// 构造同一引擎并发写入被拒绝的错误。
    pub fn concurrent_write(message: impl Into<String>) -> Self {
        Self::new("concurrent-write", message)
    }

    /// 构造协议/参数级错误，供 NDJSON 响应统一返回稳定码。
    pub fn protocol(code: &'static str, message: impl Into<String>) -> Self {
        Self::new(code, message)
    }

    /// 设置是否可重试提示；协议层仅在明确语义时附加该字段。
    pub fn with_retryable(mut self, retryable: bool) -> Self {
        self.retryable = Some(retryable);
        self
    }

    /// 返回稳定错误码。
    pub fn code(&self) -> &'static str {
        self.code
    }

    /// 返回单行原因。
    pub fn message(&self) -> &str {
        &self.message
    }

    /// 返回可选可重试标记。
    pub fn retryable(&self) -> Option<bool> {
        self.retryable
    }

    /// 返回可选关联插件 ID。
    pub fn plugin_id(&self) -> Option<&str> {
        self.plugin_id.as_deref()
    }

    /// 返回可选回滚恢复的旧版本号。
    pub fn restored_version(&self) -> Option<&str> {
        self.restored_version.as_deref()
    }
}

impl fmt::Display for PluginHostError {
    /// 输出 `code: message`，供 stderr 诊断和测试断言直接使用。
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "{}: {}", self.code, self.message)
    }
}

impl std::error::Error for PluginHostError {}

/// 把任意错误原因压成单行并限制长度，避免协议行被换行或超长内容破坏。
pub(crate) fn sanitize_message(text: &str) -> String {
    let compact: String = text
        .chars()
        .map(|ch| if ch.is_control() { ' ' } else { ch })
        .collect();
    let trimmed = compact.split_whitespace().collect::<Vec<_>>().join(" ");
    let trimmed = if trimmed.is_empty() {
        "宿主操作失败".to_owned()
    } else {
        trimmed
    };
    if trimmed.chars().count() > 512 {
        let mut short: String = trimmed.chars().take(512).collect();
        short.push('…');
        short
    } else {
        trimmed
    }
}
