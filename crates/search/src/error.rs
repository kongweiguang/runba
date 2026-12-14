// @author kongweiguang

//! 搜索错误类型。
//!
//! 错误只区分稳定类别，不把用户输入、别名或条目内容拼进错误文本，
//! 便于 UI/P10 直接决定“取消、过期、配置错误”三类处理，也避免日志泄露。

use std::fmt;

/// 搜索引擎的公开错误类别。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SearchError {
    /// 查询令牌已被取消；执行方应停止并丢弃正在计算的结果。
    Cancelled,
    /// 结果所属查询代次不是当前代次，属于迟到结果，必须丢弃。
    StaleGeneration { expected: u64, actual: u64 },
    /// 结果代次匹配但查询文本不同，或当前没有待接收的查询。
    StaleResult,
    /// 别名为空、过长或包含控制字符。
    InvalidAlias,
    /// 命令条目未通过契约 v1 校验或超出搜索索引限制。
    InvalidCommand(&'static str),
}

impl fmt::Display for SearchError {
    /// 生成面向日志/诊断的固定中文说明；不拼接任何用户输入或条目内容。
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Cancelled => formatter.write_str("搜索查询已取消"),
            Self::StaleGeneration { expected, actual } => write!(
                formatter,
                "搜索查询已过期：当前代次 {expected}，结果代次 {actual}"
            ),
            Self::StaleResult => formatter.write_str("搜索结果不属于当前待接收查询，已丢弃"),
            Self::InvalidAlias => formatter.write_str("别名必须为 1 到 128 个字符且不含控制字符"),
            Self::InvalidCommand(reason) => write!(formatter, "命令条目无效：{reason}"),
        }
    }
}

impl std::error::Error for SearchError {}
