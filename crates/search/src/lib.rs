// @author kongweiguang

//! Runba 本地内存搜索引擎（P08）。
//!
//! 本 crate 提供与 UI、磁盘和系统 API 解耦的纯内存搜索：
//! - 消费 P07 `runba-app-index` 的 `AppIndex`/`AppEntry`，生成契约 v1 `ResultItem`；
//! - 接受 P10 注入的插件命令/自定义入口（`CommandItem`）并做契约校验；
//! - 支持 Unicode NFKC 标准化、拼音全拼/首字母、自定义别名、标题/单词前缀、
//!   精确命令与命令参数前缀、nucleo-matcher 模糊匹配；
//! - 返回命中原文的字符范围（拼音命中高亮对应汉字），排序优先级固定；
//! - 别名、全局历史与查询绑定历史都绑定稳定 `ItemId`，历史条目与加权均有上界；
//! - `QuerySession` 提供代次、取消令牌与迟到结果拒绝，供后台搜索接线。
//!
//! 引擎不执行 I/O、不启动进程、不读剪贴板、不联网，也不持久化历史；持久化与
//! 隐私清理策略由 P10/P21 在应用层接线。

#![forbid(unsafe_code)]

mod engine;
mod error;
mod history;
mod matcher;
mod normalize;
mod pinyin;
mod session;

pub use engine::{CommandItem, MatchKind, SearchConfig, SearchEngine, SearchHit, SearchOutcome};
pub use error::SearchError;
pub use session::{CancellationToken, QuerySession, SearchRequest};
