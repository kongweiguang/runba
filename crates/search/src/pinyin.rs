// @author kongweiguang

//! 拼音与首字母索引。
//!
//! 对每个规范化字符构建两条紧凑字符流：完整拼音流（汉字取无声调全拼，
//! 拉丁/数字保留自身）和首字母流（汉字取拼音首字母，拉丁按原词首字母，
//! 数字按词首保留）。每个流字符都记录原始标题字符区间，因此 `wx` 命中
//! 「微信」时能直接高亮两个汉字，`vsc` 命中「Visual Studio Code」时能标出
//! V/S/C 三个原字符。索引只在条目变更时构建一次，搜索阶段只做前缀比较。

use std::ops::Range;

use pinyin::ToPinyin;

use crate::normalize::NormalizedText;

/// 拼音流的匹配种类，用于区分完整拼音与首字母并用不同权重排序。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PinyinMatchKind {
    Full,
    Initials,
}

/// 一条压缩字符流及其原文范围映射。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct MappedStream {
    pub text: String,
    pub ranges: Vec<Range<usize>>,
}

impl MappedStream {
    /// 字符数量；与 `ranges` 一一对应，用于前缀长度计算。
    pub fn len(&self) -> usize {
        self.ranges.len()
    }

    /// 取前 `count` 个字符的原文区间并合并为契约范围；调用方已确认前缀存在。
    pub fn prefix_ranges(&self, count: usize) -> Vec<Range<usize>> {
        self.ranges.iter().take(count).cloned().collect()
    }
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
        let mut initials_text = String::new();
        let mut initials_ranges = Vec::new();
        for (index, mapped) in title.chars.iter().enumerate() {
            let range = mapped.start..mapped.end;
            if let Some(pinyin) = mapped.ch.to_pinyin() {
                for ch in pinyin.plain().chars() {
                    full_text.push(ch);
                    full_ranges.push(range.clone());
                }
                for ch in pinyin.first_letter().chars() {
                    initials_text.push(ch);
                    initials_ranges.push(range.clone());
                }
                continue;
            }
            if !mapped.ch.is_alphanumeric() {
                continue;
            }
            full_text.push(mapped.ch);
            full_ranges.push(range.clone());
            if title.word_starts.binary_search(&index).is_ok() {
                initials_text.push(mapped.ch);
                initials_ranges.push(range);
            }
        }
        Self {
            full: MappedStream {
                text: full_text,
                ranges: full_ranges,
            },
            initials: MappedStream {
                text: initials_text,
                ranges: initials_ranges,
            },
        }
    }

    /// 在完整拼音流与首字母流中寻找前缀匹配，返回种类、是否完整相等和
    /// 已消费字符数。`query` 是去掉空白/标点后的规范化紧凑查询；只对
    /// ASCII 字母数字查询尝试，避免把汉字查询误当拼音。
    pub fn prefix_match(&self, query: &str) -> Option<(PinyinMatchKind, bool, usize)> {
        if query.is_empty() || !query.chars().all(|ch| ch.is_ascii_alphanumeric()) {
            return None;
        }
        let mut best: Option<(PinyinMatchKind, bool, usize)> = None;
        for (kind, stream) in [
            (PinyinMatchKind::Full, &self.full),
            (PinyinMatchKind::Initials, &self.initials),
        ] {
            if stream.text.starts_with(query) {
                let exact = stream.text == query;
                let consumed = query.chars().count();
                let replace = match best {
                    None => true,
                    Some((_, best_exact, _)) => exact && !best_exact,
                };
                if replace {
                    best = Some((kind, exact, consumed));
                }
            }
        }
        best
    }

    /// 返回指定流的前缀原文区间，调用方负责合并为 `MatchRange`。
    pub fn ranges_for(&self, kind: PinyinMatchKind, consumed: usize) -> Vec<Range<usize>> {
        match kind {
            PinyinMatchKind::Full => self.full.prefix_ranges(consumed),
            PinyinMatchKind::Initials => self.initials.prefix_ranges(consumed),
        }
    }
}
