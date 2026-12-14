// @author kongweiguang

//! nucleo-matcher 模糊匹配适配。
//!
//! 索引侧已经把文本规范化为 NFKC 小写，并把每个字符映射回原始字符范围；
//! 这里关闭 nucleo 的 `unicode-segmentation` 特性，让 `Utf32Str` 按 Unicode
//! 标量值计数而不是按扩展字素计数，返回的下标就能与我们的规范化字符一一对应，
//! 再映射成契约的原文 `MatchRange`。Matcher 每次搜索复用一个实例，避免为每个
//! 条目重复分配内部矩阵。

use std::ops::Range;

use nucleo_matcher::{Config, Matcher, Utf32Str};

use crate::normalize::{CollectRanges, NormalizedText};
use crate::pinyin::MappedStream;
use runba_contracts::MatchRange;

/// 一次搜索内可复用的匹配缓冲区，避免为每个候选条目反复分配字符数组。
pub(crate) struct FuzzyBuffers {
    haystack: Vec<char>,
    needle: Vec<char>,
    indices: Vec<u32>,
}

impl FuzzyBuffers {
    /// 搜索开始时创建空缓冲；Matcher 与缓冲区都只属于当前查询调用。
    pub fn new() -> Self {
        Self {
            haystack: Vec::new(),
            needle: Vec::new(),
            indices: Vec::new(),
        }
    }
}

/// 构造 nucleo 入口；已关闭字素分段特性，非 ASCII 文本按字符逐一展开，
/// 保证返回的下标与 `NormalizedText::chars` / `MappedStream::ranges` 对齐。
fn utf32<'a>(text: &'a str, buffer: &'a mut Vec<char>) -> Utf32Str<'a> {
    if text.is_ascii() {
        Utf32Str::Ascii(text.as_bytes())
    } else {
        buffer.clear();
        buffer.extend(text.chars());
        Utf32Str::Unicode(buffer)
    }
}

/// 调用 nucleo 做模糊匹配并取回命中下标；分数保持 nucleo 原始 u16，
/// 上层只在同一模糊档内比较并按需映射到有界基础分。
fn run_fuzzy(
    haystack: &str,
    needle: &str,
    matcher: &mut Matcher,
    buffers: &mut FuzzyBuffers,
) -> Option<(u16, Vec<u32>)> {
    let FuzzyBuffers {
        haystack: haystack_buffer,
        needle: needle_buffer,
        indices,
    } = buffers;
    let haystack_utf32 = utf32(haystack, haystack_buffer);
    let needle_utf32 = utf32(needle, needle_buffer);
    indices.clear();
    matcher
        .fuzzy_indices(haystack_utf32, needle_utf32, indices)
        .map(|score| (score, indices.clone()))
}

/// 对规范化文本做模糊匹配，返回 nucleo 分数与映射后的原文范围。
///
/// 仅当上层的前缀/拼音/命令规则都没有命中时才调用，避免高优先级路径重复
/// 计算模糊分数；空查询或空文本直接返回 `None`。
pub(crate) fn fuzzy_match_normalized(
    haystack: &NormalizedText,
    needle: &NormalizedText,
    matcher: &mut Matcher,
    buffers: &mut FuzzyBuffers,
) -> Option<(u16, Vec<MatchRange>)> {
    if haystack.norm_len() == 0 || needle.norm_len() == 0 {
        return None;
    }
    let (score, indices) = run_fuzzy(&haystack.text, &needle.text, matcher, buffers)?;
    let mapped: Vec<(usize, usize)> = indices
        .iter()
        .filter_map(|index| haystack.chars.get(*index as usize))
        .map(|mapped| (mapped.start, mapped.end))
        .collect();
    let ranges = mapped.into_iter().collect_ranges(8);
    (!ranges.is_empty()).then_some((score, ranges))
}

/// 对拼音/首字母紧凑流做模糊匹配，用于容忍 `weixn`、`wixin` 这类轻微拼写
/// 缺漏；原始下标通过流自身的原文范围列表映射回标题字符。
pub(crate) fn fuzzy_match_stream(
    haystack: &MappedStream,
    needle: &str,
    matcher: &mut Matcher,
    buffers: &mut FuzzyBuffers,
) -> Option<(u16, Vec<MatchRange>)> {
    if haystack.text.is_empty() || needle.is_empty() {
        return None;
    }
    let (score, indices) = run_fuzzy(&haystack.text, needle, matcher, buffers)?;
    let ranges = indices
        .iter()
        .filter_map(|index| haystack.ranges.get(*index as usize))
        .map(|range: &Range<usize>| (range.start, range.end))
        .collect::<Vec<_>>()
        .into_iter()
        .collect_ranges(8);
    (!ranges.is_empty()).then_some((score, ranges))
}

/// 创建当前查询使用的 matcher；默认配置开启大小写忽略与拉丁字符归一，
/// 与索引侧的 NFKC 小写化兼容，同时保留词边界加分来改善模糊排序。
pub(crate) fn new_matcher() -> Matcher {
    Matcher::new(Config::DEFAULT)
}
