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

/// 限制多字符模糊命中的跨度：每个查询字符最多容忍少量缺字或夹字，避免
/// `wx` 在「Windows PowerShell (x86)」「iCloudPasswordsExtensionHelper」这类
/// 长标题里各取一个字母形成无关稀疏命中。单字符查询保持任意位置命中；两字符
/// 查询要求相邻命中的连续子串（避免 `fs` 命中 Microsoft Store 的 `f…s`），
/// 3 字符以上允许缺字夹位，仍能覆盖 `weixn`、`wixin` 等拼写缺漏。
fn indices_are_coherent(indices: &[u32], needle_len: usize) -> bool {
    if indices.is_empty() {
        return false;
    }
    if needle_len <= 1 {
        return true;
    }
    let Some((&first, rest)) = indices.split_first() else {
        return false;
    };
    let mut min = first;
    let mut max = first;
    for index in rest {
        min = min.min(*index);
        max = max.max(*index);
    }
    let span = (max as usize)
        .saturating_sub(min as usize)
        .saturating_add(1);
    let extra = span.saturating_sub(needle_len);
    let max_extra = if needle_len == 2 {
        0
    } else {
        needle_len.saturating_sub(1).min(3)
    };
    extra <= max_extra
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
    if !indices_are_coherent(&indices, needle.norm_len()) {
        return None;
    }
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
    if !indices_are_coherent(&indices, needle.chars().count()) {
        return None;
    }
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

#[cfg(test)]
mod tests {
    use super::*;

    /// 模糊跨度规则必须拒绝分散在两个长词里的字母，同时保留缺字拼写与
    /// 单字符查询；测试直接核对 nucleo 返回下标，避免只从结果标题猜测。
    #[test]
    fn fuzzy_indices_reject_sparse_and_keep_typos() {
        let mut matcher = new_matcher();
        let mut buffers = FuzzyBuffers::new();
        let (_, sparse) =
            run_fuzzy("microsoft store", "fs", &mut matcher, &mut buffers).expect("nucleo 能匹配");
        assert!(!indices_are_coherent(&sparse, 2));
        let (_, compressed) =
            run_fuzzy("microsoftstore", "fs", &mut matcher, &mut buffers).expect("压缩流能匹配");
        assert!(!indices_are_coherent(&compressed, 2));
        let (_, typo) = run_fuzzy("weixin", "weixn", &mut matcher, &mut buffers).expect("缺字拼写");
        assert!(indices_are_coherent(&typo, 5));
        let (_, single) =
            run_fuzzy("cockpit tools", "k", &mut matcher, &mut buffers).expect("单字符");
        assert!(indices_are_coherent(&single, 1));
    }
}
