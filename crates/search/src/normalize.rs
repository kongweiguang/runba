// @author kongweiguang

//! Unicode 标准化与原文位置映射。
//!
//! 搜索必须同时满足两点：不同输入法/兼容字符形态应等价匹配；命中结果又要
//! 能回指原始标题的字符范围供界面高亮。因此这里按“基字符 + 组合附加符”分段
//! 做 NFKC 与小写化，并让每个规范化字符携带其原始字符区间。组合附加符与
//! 基字符落在同一段，分解形式的 `e` + `◌́` 会先组合成 `é` 再映射回两个原文
//! 字符；兼容字符展开（如 `ﬁ` -> `fi`）则让多个规范化字符共享同一原文区间。

use std::ops::Range;

use runba_contracts::MatchRange;
use unicode_normalization::UnicodeNormalization;
use unicode_normalization::char::is_combining_mark;

/// 规范化后的单个字符及其对应的原文字符区间（按字符计，而非字节）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct MappedChar {
    pub ch: char,
    pub start: usize,
    pub end: usize,
}

/// 一段标准化文本及反向映射。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct NormalizedText {
    pub text: String,
    pub chars: Vec<MappedChar>,
    pub original_char_len: usize,
    /// 以规范化字符下标记的单词起始位置，供“名称/单词前缀”匹配使用。
    pub word_starts: Vec<usize>,
}

impl NormalizedText {
    /// 规范化字符数量；范围映射与切片都以该长度为单位。
    pub fn norm_len(&self) -> usize {
        self.chars.len()
    }

    /// 判断规范化后的文本是否以查询开头。
    pub fn starts_with(&self, query: &NormalizedText) -> bool {
        self.matches_at(0, query)
    }

    /// 判断从 `start` 起是否与查询规范化字符逐一相等；用于标题单词前缀与
    /// 命令触发词前缀，不比较字符携带的原文映射。
    pub fn matches_at(&self, start: usize, query: &NormalizedText) -> bool {
        let Some(end) = start.checked_add(query.norm_len()) else {
            return false;
        };
        if end > self.norm_len() {
            return false;
        }
        self.chars[start..end]
            .iter()
            .zip(query.chars.iter())
            .all(|(left, right)| left.ch == right.ch)
    }

    /// 把规范化字符区间转换为原文的排序、合并且互不重叠的 `MatchRange`。
    ///
    /// 契约最多接受 8 个范围；超过时截断，保证结果能直接通过 v1 校验。
    /// 合并相邻区间可以把同一汉字拼音的多个字母或连续原文命中折叠成一个高亮。
    pub fn match_ranges(&self, normalized: Range<usize>) -> Vec<MatchRange> {
        let end = normalized.end.min(self.chars.len());
        let start = normalized.start.min(end);
        self.chars[start..end]
            .iter()
            .map(|mapped| (mapped.start, mapped.end))
            .collect::<Vec<_>>()
            .into_iter()
            .collect_ranges(8)
    }
}

/// 把任意有序原文区间合并成最多 `max_ranges` 个不重叠范围。
///
/// 排序、相邻合并与截断集中在这里，避免前缀、拼音、模糊三条路径分别处理
/// 契约排序约束而出现漏合并或超出 8 个范围。
pub(crate) trait CollectRanges {
    fn collect_ranges(self, max_ranges: usize) -> Vec<MatchRange>;
}

impl<I> CollectRanges for I
where
    I: IntoIterator<Item = (usize, usize)>,
{
    /// 过滤空区间并合并重叠/相邻段，最后转换为契约范围并截断到上限。
    fn collect_ranges(self, max_ranges: usize) -> Vec<MatchRange> {
        let mut ranges: Vec<(usize, usize)> = self
            .into_iter()
            .filter(|(start, end)| end > start)
            .collect();
        ranges.sort_unstable();
        let mut merged: Vec<(usize, usize)> = Vec::new();
        for (start, end) in ranges {
            if let Some(last) = merged.last_mut()
                && start <= last.1
            {
                last.1 = last.1.max(end);
                continue;
            }
            merged.push((start, end));
        }
        merged.truncate(max_ranges);
        merged
            .into_iter()
            .filter_map(|(start, end)| {
                Some(MatchRange {
                    start: u32::try_from(start).ok()?,
                    end: u32::try_from(end).ok()?,
                })
            })
            .collect()
    }
}

/// 一段连续原文输入在标准化前的原始片段。
struct RawSegment {
    raw: String,
    start: usize,
    end: usize,
    first_char: char,
    last_char: char,
}

/// 对标题/别名/关键词做 NFKC + 小写化并保留原文映射。
///
/// 标题不折叠空白（保留原始字符位置与词边界）；查询使用折叠模式，把连续
/// 空白折叠成单个 ASCII 空格并去掉首尾空白，避免 IME/粘贴带入多余空白时
/// 影响前缀和命令参数解析。
pub(crate) fn normalize_text(input: &str, collapse_whitespace: bool) -> NormalizedText {
    let original_char_len = input.chars().count();
    let mut segments: Vec<RawSegment> = Vec::new();
    for (index, ch) in input.chars().enumerate() {
        if is_combining_mark(ch)
            && let Some(last) = segments.last_mut()
        {
            last.raw.push(ch);
            last.end = index + 1;
            last.last_char = ch;
            continue;
        }
        segments.push(RawSegment {
            raw: ch.to_string(),
            start: index,
            end: index + 1,
            first_char: ch,
            last_char: ch,
        });
    }

    let mut chars: Vec<MappedChar> = Vec::new();
    let mut word_starts: Vec<usize> = Vec::new();
    let mut previous_original: Option<char> = None;
    for segment in segments {
        let normalized: String = segment.raw.nfkc().collect::<String>().to_lowercase();
        if normalized.is_empty() {
            previous_original = Some(segment.last_char);
            continue;
        }
        let boundary = match previous_original {
            None => true,
            Some(previous) => {
                let current = segment.first_char;
                let after_separator = !previous.is_alphanumeric() && current.is_alphanumeric();
                let camel =
                    current.is_uppercase() && (previous.is_lowercase() || previous.is_numeric());
                after_separator || camel
            }
        };
        let first_index = chars.len();
        for ch in normalized.chars() {
            let ch = if ch.is_whitespace() { ' ' } else { ch };
            chars.push(MappedChar {
                ch,
                start: segment.start,
                end: segment.end,
            });
        }
        if boundary
            && let Some(first) = chars.get(first_index)
            && first.ch.is_alphanumeric()
        {
            word_starts.push(first_index);
        }
        previous_original = Some(segment.last_char);
    }

    if collapse_whitespace {
        let old_word_starts = word_starts;
        let mut old_to_new = vec![None; chars.len()];
        let mut collapsed: Vec<MappedChar> = Vec::with_capacity(chars.len());
        for (old_index, mapped) in chars.into_iter().enumerate() {
            if mapped.ch == ' '
                && (collapsed.is_empty() || collapsed.last().is_some_and(|last| last.ch == ' '))
            {
                continue;
            }
            old_to_new[old_index] = Some(collapsed.len());
            collapsed.push(mapped);
        }
        while collapsed.last().is_some_and(|last| last.ch == ' ') {
            collapsed.pop();
        }
        // 折叠空白会移动字符下标，按旧下标到新下标的映射保留词边界；别名
        // 也走折叠路径，保留词边界才能为多词别名的首字母流取到每个词首。
        word_starts = old_word_starts
            .into_iter()
            .filter_map(|index| old_to_new.get(index).copied().flatten())
            .collect();
        if word_starts.is_empty() && !collapsed.is_empty() {
            word_starts.push(0);
        }
        chars = collapsed;
    }

    let text: String = chars.iter().map(|mapped| mapped.ch).collect();
    NormalizedText {
        text,
        chars,
        original_char_len,
        word_starts,
    }
}

/// 把规范化查询中已消费的前缀之后剩余的原文字符提取出来，用于 `gh rust`
/// 这类“命令前缀 + 参数”的自定义搜索。原始输入与规范化字符都按字符计数，
/// 通过 `origins` 找回参数在原始查询中的起点，保留用户输入的大小写与空格。
pub(crate) fn extract_command_argument(
    original_query: &str,
    normalized_query: &NormalizedText,
    consumed_normalized: usize,
) -> Option<String> {
    let mut index = consumed_normalized;
    while index < normalized_query.chars.len() && normalized_query.chars[index].ch == ' ' {
        index += 1;
    }
    let first = normalized_query.chars.get(index)?;
    let original: Vec<char> = original_query.chars().collect();
    let tail: String = original.get(first.start..)?.iter().collect();
    let tail = tail.trim();
    (!tail.is_empty()).then(|| tail.to_owned())
}

/// 生成有界长度的规范化查询键，历史记录只保存规范化文本，避免同一输入因
/// 大小写、全角/半角或多余空白被拆成多条历史。
pub(crate) fn normalized_query_key(query: &str) -> String {
    let trimmed = query.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    let normalized = normalize_text(trimmed, true);
    normalized.text.chars().take(128).collect()
}
