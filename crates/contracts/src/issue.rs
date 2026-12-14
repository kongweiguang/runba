// @author kongweiguang

//! 稳定的校验错误码与错误容器。
//!
//! 错误码是协议的一部分，市场、CLI 和宿主用它区分可恢复的输入错误与内部故障；
//! 因此新增码只能追加，不能改名。路径统一使用 `$`、`.field`、`[index]`。

use std::fmt;

/// 校验问题分类。
///
/// 结构类错误由 schema 解释器产生，语义类错误由手写规则产生。两者分开是为了让
/// 调用方既能定位“字段不该长这样”，也能识别“单个字段合法但组合非法”。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum IssueCode {
    InvalidJson,
    InvalidType,
    MissingField,
    UnknownField,
    InvalidEnum,
    InvalidConst,
    InvalidRange,
    InvalidFormat,
    DuplicateValue,
    InvalidSchema,
    InvalidId,
    DuplicateId,
    InvalidVersion,
    InvalidOrder,
    InvalidPath,
    InvalidPermission,
    DangerousPermission,
    InvalidUrl,
    InvalidCombination,
    InvalidContext,
    InvalidAction,
    InvalidResource,
    InvalidCorrelation,
    UnknownMethod,
    PermissionDenied,
    InvalidArgument,
    InvalidResult,
    InvalidContent,
}

impl IssueCode {
    /// 返回写进日志、测试和对接文档的稳定字符串。
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::InvalidJson => "invalid-json",
            Self::InvalidType => "invalid-type",
            Self::MissingField => "missing-field",
            Self::UnknownField => "unknown-field",
            Self::InvalidEnum => "invalid-enum",
            Self::InvalidConst => "invalid-const",
            Self::InvalidRange => "invalid-range",
            Self::InvalidFormat => "invalid-format",
            Self::DuplicateValue => "duplicate-value",
            Self::InvalidSchema => "invalid-schema",
            Self::InvalidId => "invalid-id",
            Self::DuplicateId => "duplicate-id",
            Self::InvalidVersion => "invalid-version",
            Self::InvalidOrder => "invalid-order",
            Self::InvalidPath => "invalid-path",
            Self::InvalidPermission => "invalid-permission",
            Self::DangerousPermission => "dangerous-permission",
            Self::InvalidUrl => "invalid-url",
            Self::InvalidCombination => "invalid-combination",
            Self::InvalidContext => "invalid-context",
            Self::InvalidAction => "invalid-action",
            Self::InvalidResource => "invalid-resource",
            Self::InvalidCorrelation => "invalid-correlation",
            Self::UnknownMethod => "unknown-method",
            Self::PermissionDenied => "permission-denied",
            Self::InvalidArgument => "invalid-argument",
            Self::InvalidResult => "invalid-result",
            Self::InvalidContent => "invalid-content",
        }
    }
}

impl fmt::Display for IssueCode {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.as_str())
    }
}

/// 单个校验问题。`path` 指向输入 JSON 的位置，便于宿主直接展示或定位。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Issue {
    pub code: IssueCode,
    pub path: String,
    pub message: String,
}

impl Issue {
    /// 构造问题；调用方只传相对定位和说明，避免各校验器自行拼格式。
    pub fn new(code: IssueCode, path: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            code,
            path: path.into(),
            message: message.into(),
        }
    }
}

/// 一次文档校验的全部问题。保留文档名和问题列表，调用方可按码筛选。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ValidationError {
    document: String,
    issues: Vec<Issue>,
}

impl ValidationError {
    /// 由文档名和问题列表构造；空列表不应传进来，调用方应先判断。
    pub fn new(document: impl Into<String>, issues: Vec<Issue>) -> Self {
        Self {
            document: document.into(),
            issues,
        }
    }

    /// 单问题快捷构造，供解码失败等只有一条原因的路径使用。
    pub fn single(
        document: impl Into<String>,
        code: IssueCode,
        path: impl Into<String>,
        message: impl Into<String>,
    ) -> Self {
        Self::new(document, vec![Issue::new(code, path, message)])
    }

    pub fn document(&self) -> &str {
        &self.document
    }

    pub fn issues(&self) -> &[Issue] {
        &self.issues
    }

    /// 返回问题码集合，便于测试与调用方做稳定判断而不用解析文案。
    pub fn codes(&self) -> Vec<IssueCode> {
        self.issues.iter().map(|issue| issue.code).collect()
    }
}

impl fmt::Display for ValidationError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        if let Some(first) = self.issues.first() {
            write!(
                formatter,
                "{} is invalid: {} at {} ({} problem(s))",
                self.document,
                first.message,
                first.path,
                self.issues.len()
            )
        } else {
            write!(formatter, "{} is invalid", self.document)
        }
    }
}

impl std::error::Error for ValidationError {}

/// crate 内统一结果类型，减少每个校验函数的样板。
pub type Result<T> = std::result::Result<T, ValidationError>;

/// 问题收集器：限制总条数，防止恶意深嵌套输入放大诊断成本。
pub(crate) struct Issues {
    items: Vec<Issue>,
    truncated: bool,
}

impl Issues {
    pub(crate) fn new() -> Self {
        Self {
            items: Vec::new(),
            truncated: false,
        }
    }

    pub(crate) fn push(
        &mut self,
        code: IssueCode,
        path: impl Into<String>,
        message: impl Into<String>,
    ) {
        const LIMIT: usize = 128;
        if self.items.len() >= LIMIT {
            self.truncated = true;
            return;
        }
        self.items.push(Issue::new(code, path, message));
    }

    pub(crate) fn finish(self, document: impl Into<String>) -> Result<()> {
        if self.items.is_empty() {
            Ok(())
        } else {
            let mut items = self.items;
            if self.truncated {
                items.push(Issue::new(
                    IssueCode::InvalidSchema,
                    "$",
                    "diagnostics truncated after 128 issues",
                ));
            }
            Err(ValidationError::new(document, items))
        }
    }
}
