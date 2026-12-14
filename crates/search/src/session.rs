// @author kongweiguang

//! 查询代次、协作取消与迟到结果拒绝。
//!
//! UI 可能在后台线程执行搜索，用户继续输入会提交新查询。每次 `submit`
//! 推进单调代次并取消旧令牌；后台搜索在候选循环中周期性检查令牌，取消后
//! 返回 `SearchError::Cancelled`。即使旧结果在取消前已经算完，回到 UI 时
//! `accept` 仍会因代次/查询不匹配而丢弃，避免迟到结果覆盖新查询或重新排序。

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use crate::engine::{SearchEngine, SearchOutcome};
use crate::error::SearchError;

/// 可跨线程共享的协作取消令牌；克隆共享同一原子标志。
#[derive(Debug, Clone, Default)]
pub struct CancellationToken {
    cancelled: Arc<AtomicBool>,
}

impl CancellationToken {
    /// 创建未取消的新令牌；每个新查询各持有一个。
    pub fn new() -> Self {
        Self::default()
    }

    /// 标记取消；重复调用无副作用，后台搜索据此尽快停止。
    pub fn cancel(&self) {
        self.cancelled.store(true, Ordering::SeqCst);
    }

    /// 查询是否已取消；搜索循环在开始、每批候选以及排序前检查。
    pub fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::SeqCst)
    }
}

/// 一次已提交查询的请求票据：包含代次、规范化前的修剪查询文本和取消令牌。
/// 字段私有，调用方只能通过会话创建，后台线程拿着它执行并回传带代次的结果。
#[derive(Debug, Clone)]
pub struct SearchRequest {
    generation: u64,
    query: String,
    cancel: CancellationToken,
}

impl SearchRequest {
    /// 当前查询代次；结果必须原样携带该代次供会话核验。
    pub fn generation(&self) -> u64 {
        self.generation
    }

    /// 已去除首尾空白的查询文本；与 `SearchOutcome::query` 保持一致。
    pub fn query(&self) -> &str {
        &self.query
    }

    /// 返回取消令牌的克隆，便于宿主在 shutdown 或用户清空输入时主动取消。
    pub fn cancellation(&self) -> CancellationToken {
        self.cancel.clone()
    }

    /// 主动取消本次查询，作为 `cancellation().cancel()` 的便捷入口。
    pub fn cancel(&self) {
        self.cancel.cancel();
    }
}

/// 会话内当前待接收查询的状态；取消后仍保留，直到新查询替换或结果被接收，
/// 这样取消后迟到的结果不会被误收。
#[derive(Debug)]
struct ActiveQuery {
    generation: u64,
    query: String,
    cancel: CancellationToken,
}

/// 查询会话：每次输入推进代次，管理取消令牌并只接收当前查询的结果。
#[derive(Debug, Default)]
pub struct QuerySession {
    next_generation: u64,
    active: Option<ActiveQuery>,
}

impl QuerySession {
    /// 创建空会话；代次从 0 开始，首次提交得到代次 1。
    pub fn new() -> Self {
        Self::default()
    }

    /// 提交新查询：取消并替换上一个待接收查询，推进代次后返回请求票据。
    /// 查询文本去除首尾空白，空白查询也会获得代次并返回空结果票据。
    pub fn submit(&mut self, query: impl Into<String>) -> SearchRequest {
        if let Some(active) = &self.active {
            active.cancel.cancel();
        }
        let next = self.next_generation.wrapping_add(1);
        self.next_generation = if next == 0 { 1 } else { next };
        let trimmed = query.into().trim().to_owned();
        let cancel = CancellationToken::new();
        self.active = Some(ActiveQuery {
            generation: self.next_generation,
            query: trimmed.clone(),
            cancel: cancel.clone(),
        });
        SearchRequest {
            generation: self.next_generation,
            query: trimmed,
            cancel,
        }
    }

    /// 取消当前查询但保留其代次与待接收状态；迟到结果回来时按 Cancelled 丢弃。
    /// 返回本次调用是否真正把未取消的活动查询置为取消，重复调用返回 false。
    pub fn cancel_current(&mut self) -> bool {
        let Some(active) = &self.active else {
            return false;
        };
        if active.cancel.is_cancelled() {
            return false;
        }
        active.cancel.cancel();
        true
    }

    /// 当前已分配的最大代次；用于诊断与测试核对。
    pub fn current_generation(&self) -> u64 {
        self.next_generation
    }

    /// 当前仍可被接收的查询文本；结果接收后清空，便于 UI 判断 pending 状态。
    pub fn pending_query(&self) -> Option<&str> {
        self.active.as_ref().map(|active| active.query.as_str())
    }

    /// 在当前会话中执行请求：若票据已被新查询取代或已取消，先于搜索拒绝；
    /// 否则交给引擎计算并保留代次，返回结果仍需 `accept` 核验。
    pub fn run(
        &self,
        engine: &SearchEngine,
        request: &SearchRequest,
    ) -> Result<SearchOutcome, SearchError> {
        let expected = self.next_generation;
        let current = self
            .active
            .as_ref()
            .filter(|active| active.generation == request.generation)
            .is_some_and(|active| active.query == request.query && !active.cancel.is_cancelled());
        if !current {
            if request.cancel.is_cancelled() {
                return Err(SearchError::Cancelled);
            }
            return Err(SearchError::StaleGeneration {
                expected,
                actual: request.generation,
            });
        }
        engine.search_request(request)
    }

    /// 接收后台返回的结果：只接受当前代次、当前查询且未取消的结果；
    /// 接收成功后清空活动状态，重复或更晚到达的旧结果均返回过期错误。
    pub fn accept(&mut self, outcome: SearchOutcome) -> Result<SearchOutcome, SearchError> {
        let Some(active) = &self.active else {
            return Err(SearchError::StaleResult);
        };
        if outcome.generation != active.generation {
            return Err(SearchError::StaleGeneration {
                expected: active.generation,
                actual: outcome.generation,
            });
        }
        if outcome.query != active.query {
            return Err(SearchError::StaleResult);
        }
        if active.cancel.is_cancelled() {
            return Err(SearchError::Cancelled);
        }
        self.active = None;
        Ok(outcome)
    }
}
