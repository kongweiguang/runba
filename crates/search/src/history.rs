// @author kongweiguang

//! 有界历史与频率学习。
//!
//! 历史只按稳定 `ItemId` 记录，不保存展示名或路径；因此应用/命令改名或
//! 重新同步索引后，同一稳定 ID 的学习结果仍然有效。全局历史、查询绑定历史
//! 都有条目上限，新增后按 `last_seq` 淘汰最久未使用的记录；历史只产生
//! 有上限的加分，排序仍以匹配优先级（别名/精确命令/前缀/拼音/模糊）为先，
//! 防止高频旧条目跨档压过更精确的匹配。

use std::collections::BTreeMap;

use crate::normalize::normalized_query_key;

/// 单条历史记录：累计选择次数与最近一次选择序号（单调时钟，不读系统时间）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct UseRecord {
    uses: u32,
    last_seq: u64,
}

/// 有界历史状态，由 `SearchEngine` 独占持有并在查询时只读访问。
#[derive(Debug, Clone)]
pub(crate) struct SearchHistory {
    history_capacity: usize,
    query_history_capacity: usize,
    clock: u64,
    global: BTreeMap<String, UseRecord>,
    query: BTreeMap<String, BTreeMap<String, UseRecord>>,
    query_entries: usize,
}

/// 历史加分的上限与分项上限；分项取整后整体再截断，保证“有上限的加权”。
const MAX_HISTORY_BONUS: i64 = 900;
const MAX_FREQUENCY_BONUS: i64 = 250;
const MAX_QUERY_BONUS: i64 = 400;
const MAX_RECENCY_BONUS: i64 = 220;

impl SearchHistory {
    /// 构造有界历史；容量由调用方配置，查询侧在 `SearchConfig` 中已限制上界。
    pub fn new(history_capacity: usize, query_history_capacity: usize) -> Self {
        Self {
            history_capacity,
            query_history_capacity,
            clock: 0,
            global: BTreeMap::new(),
            query: BTreeMap::new(),
            query_entries: 0,
        }
    }

    /// 全局历史条数，供测试与诊断确认容量上限生效。
    pub fn len(&self) -> usize {
        self.global.len()
    }

    /// 查询绑定历史的总条目数（按查询×条目计）。
    pub fn query_len(&self) -> usize {
        self.query_entries
    }

    /// 记录一次与具体输入绑定的选择：同时更新全局频率/最近时间与
    /// “相同输入选中过哪个条目”的查询亲和度。历史关闭时不写入任何内容。
    pub fn record_selection(&mut self, item_id: &str, query: &str) {
        if self.history_capacity == 0 && self.query_history_capacity == 0 {
            return;
        }
        self.advance_clock();
        if self.history_capacity > 0 {
            self.record_global(item_id);
            self.trim_global();
        }
        if self.query_history_capacity > 0 {
            let key = normalized_query_key(query);
            if !key.is_empty() {
                self.record_query(&key, item_id);
                self.trim_query();
            }
        }
    }

    /// 记录一次未绑定输入的使用（例如首页直接回车启动）；只更新全局历史。
    pub fn record_use(&mut self, item_id: &str) {
        if self.history_capacity == 0 {
            return;
        }
        self.advance_clock();
        self.record_global(item_id);
        self.trim_global();
    }

    /// 清空全部历史并重置单调序号，供设置页隐私清理与测试使用。
    pub fn clear(&mut self) {
        self.clock = 0;
        self.global.clear();
        self.query.clear();
        self.query_entries = 0;
    }

    /// 计算某条目的历史总加分，严格限制在 `MAX_HISTORY_BONUS` 内。
    /// 全局频率/最近时间与查询亲和度分项计算后相加，再整体截断；
    /// 历史为空或查询无记录时返回 0，不影响纯匹配排序。
    pub fn bonus(&self, item_id: &str, query_key: &str) -> i64 {
        let mut total = 0_i64;
        if let Some(record) = self.global.get(item_id) {
            total += frequency_bonus(record.uses, MAX_FREQUENCY_BONUS);
            total += recency_bonus(self.clock.saturating_sub(record.last_seq));
        }
        if !query_key.is_empty()
            && let Some(records) = self.query.get(query_key)
            && let Some(record) = records.get(item_id)
        {
            let query_frequency = frequency_bonus(record.uses, MAX_QUERY_BONUS - 100);
            let query_recency = if self.clock.saturating_sub(record.last_seq) <= 4 {
                100
            } else {
                0
            };
            total += (query_frequency + query_recency).min(MAX_QUERY_BONUS);
        }
        total.clamp(0, MAX_HISTORY_BONUS)
    }

    /// 单调序号只增不减；回绕到 0 时跳过 0，保持最近时间比较有效。
    fn advance_clock(&mut self) {
        self.clock = self.clock.wrapping_add(1);
        if self.clock == 0 {
            self.clock = 1;
        }
    }

    /// 写入或更新全局使用记录；次数饱和避免溢出后再被错误视为低频。
    fn record_global(&mut self, item_id: &str) {
        let record = self.global.entry(item_id.to_owned()).or_insert(UseRecord {
            uses: 0,
            last_seq: 0,
        });
        record.uses = record.uses.saturating_add(1);
        record.last_seq = self.clock;
    }

    /// 写入或更新查询绑定记录，并维护查询历史总条目计数。
    fn record_query(&mut self, query_key: &str, item_id: &str) {
        let records = self.query.entry(query_key.to_owned()).or_default();
        match records.get_mut(item_id) {
            Some(record) => {
                record.uses = record.uses.saturating_add(1);
                record.last_seq = self.clock;
            }
            None => {
                records.insert(
                    item_id.to_owned(),
                    UseRecord {
                        uses: 1,
                        last_seq: self.clock,
                    },
                );
                self.query_entries = self.query_entries.saturating_add(1);
            }
        }
    }

    /// 全局历史超过容量时淘汰最久未使用的记录；同序号按稳定 ID 打破平局，
    /// 保证测试与重复运行结果确定。
    fn trim_global(&mut self) {
        while self.global.len() > self.history_capacity {
            let Some(oldest) = self
                .global
                .iter()
                .min_by(|(left_id, left), (right_id, right)| {
                    left.last_seq
                        .cmp(&right.last_seq)
                        .then_with(|| left_id.cmp(right_id))
                })
                .map(|(id, _)| id.clone())
            else {
                break;
            };
            self.global.remove(&oldest);
        }
    }

    /// 查询绑定历史总条目超过容量时淘汰全局最旧的一条；删除空查询分组，
    /// 避免长期运行后残留大量空键。
    fn trim_query(&mut self) {
        while self.query_entries > self.query_history_capacity {
            let Some((query_key, item_id)) = self
                .query
                .iter()
                .flat_map(|(query_key, records)| {
                    records
                        .iter()
                        .map(move |(item_id, record)| (query_key, item_id, record.last_seq))
                })
                .min_by(|left, right| {
                    left.2
                        .cmp(&right.2)
                        .then_with(|| left.0.cmp(right.0))
                        .then_with(|| left.1.cmp(right.1))
                })
                .map(|(query_key, item_id, _)| (query_key.clone(), item_id.clone()))
            else {
                break;
            };
            if let Some(records) = self.query.get_mut(&query_key) {
                if records.remove(&item_id).is_some() {
                    self.query_entries = self.query_entries.saturating_sub(1);
                }
                if records.is_empty() {
                    self.query.remove(&query_key);
                }
            } else {
                break;
            }
        }
    }
}

/// 频率加分按 log2(次数 + 1) 增长并在上限处截断，避免极高频条目无限放大。
fn frequency_bonus(uses: u32, cap: i64) -> i64 {
    if uses == 0 {
        return 0;
    }
    (((uses as f64) + 1.0).log2() * 80.0)
        .min(cap as f64)
        .max(0.0) as i64
}

/// 最近时间加分按“距离最近一次使用经过了多少次记录”线性衰减，
/// 只影响同一匹配档内的排序，且始终不超过 `MAX_RECENCY_BONUS`。
fn recency_bonus(age: u64) -> i64 {
    let decayed = (age.min(1000) as i64).saturating_mul(20);
    (MAX_RECENCY_BONUS - decayed).max(0)
}
