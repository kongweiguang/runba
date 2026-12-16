// @author kongweiguang

//! 拼音与首字母索引。
//!
//! 对每个规范化字符构建两条紧凑字符流：完整拼音流（汉字取无声调全拼，
//! 拉丁/数字保留自身）和首字母流（汉字取拼音首字母，拉丁按原词首字母，
//! 数字按词首保留）。每个流字符都记录原始标题字符区间，因此 `wx` 命中
//! 「微信」时能直接高亮两个汉字，`vsc` 命中「Visual Studio Code」时能标出
//! V/S/C 三个原字符。索引只在条目变更时构建一次，搜索阶段先查前缀，再查
//! 从音节/词首开始的连续子串，既支持「企业微信」中的连续首字母 `wx`，也
//! 避免 `w` 与 `x` 分散在长标题两端时产生无关稀疏命中。

use std::ops::Range;

use pinyin::ToPinyin;

use crate::normalize::NormalizedText;

/// 拼音流的匹配种类，用于区分完整拼音与首字母并用不同权重排序。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PinyinMatchKind {
    Full,
    Initials,
}

/// 一条压缩字符流及其原文范围映射；`boundaries` 标记哪些位置可以作为
/// 连续子串匹配的起点（汉字音节首、拉丁词首），防止从音节中间截取造成误命中。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct MappedStream {
    pub text: String,
    pub ranges: Vec<Range<usize>>,
    pub boundaries: Vec<bool>,
}

impl MappedStream {
    /// 字符数量；与 `ranges`、`boundaries` 一一对应，用于前缀长度计算。
    pub fn len(&self) -> usize {
        self.ranges.len()
    }

    /// 取前 `count` 个字符的原文区间；调用方已确认前缀存在。
    pub fn prefix_ranges(&self, count: usize) -> Vec<Range<usize>> {
        self.ranges.iter().take(count).cloned().collect()
    }

    /// 取从 `start` 起连续 `count` 个流字符对应的原文区间，供连续子串命中
    /// 映射回原字符；调用方已确认范围有效。
    fn slice_ranges(&self, start: usize, count: usize) -> Vec<Range<usize>> {
        let end = start.saturating_add(count).min(self.ranges.len());
        self.ranges
            .get(start..end)
            .map(<[_]>::to_vec)
            .unwrap_or_default()
    }
}

/// 一次拼音匹配结果：区分前缀/连续子串和完整拼音/首字母，并携带流上的
/// 起点与消费长度，供上层计算分值与生成原文高亮范围。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct PinyinMatch {
    pub kind: PinyinMatchKind,
    pub exact: bool,
    pub prefix: bool,
    pub start: usize,
    pub consumed: usize,
}

/// 条目的拼音与首字母紧凑索引。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct PinyinIndex {
    pub full: MappedStream,
    pub initials: MappedStream,
}

impl PinyinIndex {
    /// 从已标准化的标题构建两条流。
    ///
    /// 对汉字使用 `pinyin` 的无声调全拼与首字母；对非汉字的字母数字，完整流
    /// 保留每个字符以便支持 `vsc` 匹配带空格的 `VS Code`（压缩后 `vscode`
    /// 前缀），首字母流只在标题词边界保留词首，支持 `vsc` 匹配
    /// `Visual Studio Code`。标点与空白不进入紧凑流，避免输入空格影响结果。
    pub fn build(title: &NormalizedText) -> Self {
        let mut full_text = String::new();
        let mut full_ranges = Vec::new();
        let mut full_boundaries = Vec::new();
        let mut initials_text = String::new();
        let mut initials_ranges = Vec::new();
        let mut initials_boundaries = Vec::new();
        for (index, mapped) in title.chars.iter().enumerate() {
            let range = mapped.start..mapped.end;
            if let Some(pinyin) = mapped.ch.to_pinyin() {
                let plain = pinyin.plain();
                let mut first = true;
                for ch in plain.chars() {
                    full_text.push(ch);
                    full_ranges.push(range.clone());
                    full_boundaries.push(first);
                    first = false;
                }
                for ch in pinyin.first_letter().chars() {
                    initials_text.push(ch);
                    initials_ranges.push(range.clone());
                    initials_boundaries.push(true);
                }
                continue;
            }
            if !mapped.ch.is_alphanumeric() {
                continue;
            }
            let word_start = title.word_starts.binary_search(&index).is_ok();
            full_text.push(mapped.ch);
            full_ranges.push(range.clone());
            full_boundaries.push(word_start);
            if word_start {
                initials_text.push(mapped.ch);
                initials_ranges.push(range);
                initials_boundaries.push(true);
            }
        }
        Self {
            full: MappedStream {
                text: full_text,
                ranges: full_ranges,
                boundaries: full_boundaries,
            },
            initials: MappedStream {
                text: initials_text,
                ranges: initials_ranges,
                boundaries: initials_boundaries,
            },
        }
    }

    /// 在完整拼音流与首字母流中查找最佳匹配：优先返回完整相等/前缀，
    /// 没有前缀时再找从音节或词首开始的连续子串。只对 ASCII 字母数字查询
    /// 尝试，避免把汉字查询误当作拼音；相同条件下完整拼音优先于首字母。
    pub fn best_match(&self, query: &str) -> Option<PinyinMatch> {
        if query.is_empty() || !query.chars().all(|ch| ch.is_ascii_alphanumeric()) {
            return None;
        }
        let consumed = query.chars().count();
        let mut prefix_best: Option<PinyinMatch> = None;
        for (kind, stream) in [
            (PinyinMatchKind::Full, &self.full),
            (PinyinMatchKind::Initials, &self.initials),
        ] {
            if stream.text.starts_with(query) {
                let candidate = PinyinMatch {
                    kind,
                    exact: stream.text == query,
                    prefix: true,
                    start: 0,
                    consumed,
                };
                let replace = match &prefix_best {
                    None => true,
                    Some(best) => candidate.exact && !best.exact,
                };
                if replace {
                    prefix_best = Some(candidate);
                }
            }
        }
        if let Some(best) = prefix_best {
            return Some(best);
        }
        let mut substring_best: Option<(PinyinMatch, i64)> = None;
        for (kind, stream) in [
            (PinyinMatchKind::Full, &self.full),
            (PinyinMatchKind::Initials, &self.initials),
        ] {
            let found = stream.text.match_indices(query).find_map(|(byte_pos, _)| {
                let start = stream.text[..byte_pos].chars().count();
                stream
                    .boundaries
                    .get(start)
                    .copied()
                    .unwrap_or(false)
                    .then_some(start)
            });
            let Some(start) = found else {
                continue;
            };
            let base = match kind {
                PinyinMatchKind::Full => 6_700,
                PinyinMatchKind::Initials => 6_300,
            };
            let score = base - (start as i64 * 30).min(300);
            let candidate = PinyinMatch {
                kind,
                exact: false,
                prefix: false,
                start,
                consumed,
            };
            let replace = match &substring_best {
                None => true,
                Some((_, best_score)) => score > *best_score,
            };
            if replace {
                substring_best = Some((candidate, score));
            }
        }
        substring_best.map(|(matched, _)| matched)
    }

    /// 返回匹配覆盖的原文区间，调用方负责合并为契约 `MatchRange`；
    /// 前缀与连续子串共用同一映射，拼音高亮始终回指原汉字或拉丁字符。
    pub fn ranges_for_match(&self, matched: &PinyinMatch) -> Vec<Range<usize>> {
        let stream = match matched.kind {
            PinyinMatchKind::Full => &self.full,
            PinyinMatchKind::Initials => &self.initials,
        };
        if matched.prefix {
            stream.prefix_ranges(matched.consumed)
        } else {
            stream.slice_ranges(matched.start, matched.consumed)
        }
    }
}
