// @author kongweiguang

//! 文本、编码与数值约束。
//!
//! 全部规则集中在这里，是为了让“发布侧写出的唯一形态”和“宿主接受的唯一形态”只有一份实现：
//! Base64 必须规范、注释必须是可打印 ASCII 且首尾无空白、换行只容忍 Git 检出造成的差异、
//! 序号必须在安全整数范围内。分散到各解析器会让容忍边界逐渐不一致。

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;

use crate::error::{Error, ErrorCode};
use crate::{MAX_COMMENT_BYTES, MAX_SEQUENCE};

/// 拒绝 NUL 与 BOM。
///
/// 两类字符都会让“同一份文本”在不同实现里被按不同字节处理：NUL 可能提前截断 C 侧解析，
/// BOM 会被部分解码器静默剥离，导致验证方看到的字节与签名的字节不一致。契约要求显式拒绝，
/// 而不是宽容剥离。
pub(crate) fn reject_nul_and_bom(text: &str, code: ErrorCode) -> Result<(), Error> {
    if text.contains('\0') || text.contains('\u{feff}') {
        return Err(Error::new(code, "文本不得包含 NUL 或 BOM"));
    }
    Ok(())
}

/// 按 LF 切行，只容忍 CRLF 与缺失的最后一个换行。
///
/// 容忍范围来自真实的 Git 检出与编辑器：行尾换行缺失和 CRLF 是常见的字节差异，其余差异
/// （多一行空行、行内 CR、混合换行）都必须失败。如果这里顺手 `trim()` 整段文本，会掩盖
/// 首尾被改动的事实，所以只剥一个结尾换行符。
pub(crate) fn split_lines_strict(text: &str, code: ErrorCode) -> Result<Vec<&str>, Error> {
    let body = text
        .strip_suffix("\r\n")
        .or_else(|| text.strip_suffix('\n'))
        .unwrap_or(text);
    let segments: Vec<&str> = body.split('\n').collect();
    let last_index = segments.len().saturating_sub(1);
    let mut lines = Vec::with_capacity(segments.len());
    for (index, segment) in segments.into_iter().enumerate() {
        // 只有后面确实跟了一个 `\n` 的 `\r` 才算 CRLF 的一部分；文本末尾单独的 `\r`
        // 必须保留下来并被拒绝，否则“CRLF 缺 LF”的样本会被静默修正。
        let line = if index == last_index {
            segment
        } else {
            segment.strip_suffix('\r').unwrap_or(segment)
        };
        if line.contains('\r') {
            return Err(Error::new(code, "只允许 LF 或 CRLF 换行"));
        }
        lines.push(line);
    }
    Ok(lines)
}

/// 严格 Base64 解码：标准字母表、必须补齐、解码后重新编码必须与原串一致。
///
/// 为什么不用宽松解码：宽松解码会忽略非法字符和多余补齐位，同一段字节因此有多种写法，
/// “格式错误”和“签名错误”的边界就随实现变化。重新编码比对可以拦住非零补齐位这类
/// 解码器通常不报错、但跨实现结论不同的输入。
pub(crate) fn decode_base64_strict(
    text: &str,
    code: ErrorCode,
    field: &str,
) -> Result<Vec<u8>, Error> {
    if text.is_empty() {
        return Err(Error::new(code, format!("{field} 缺失")));
    }
    if !text.len().is_multiple_of(4) {
        return Err(Error::new(code, format!("{field} 不是规范 Base64")));
    }
    let bytes = STANDARD
        .decode(text)
        .map_err(|_| Error::new(code, format!("{field} 不是规范 Base64")))?;
    if STANDARD.encode(&bytes) != text {
        return Err(Error::new(code, format!("{field} 含非规范补齐位")));
    }
    Ok(bytes)
}

/// 校验单行注释。
///
/// `trim()` 之后参与 minisign 全局签名的约定意味着首尾空白会让两边消息不同；控制字符会破坏
/// 按行解析；不可打印的 Unicode 会让日志和终端显示错乱。契约统一限制为 1-512 字节可打印
/// ASCII 且首尾无空白，跨实现就不需要再做规范化。
pub(crate) fn assert_comment<'a>(
    value: &'a str,
    code: ErrorCode,
    field: &str,
) -> Result<&'a str, Error> {
    let rule = format!("{field} 只允许 1-{MAX_COMMENT_BYTES} 字节可打印 ASCII 且首尾无空白");
    if value.is_empty() || value.len() > MAX_COMMENT_BYTES {
        return Err(Error::new(code, rule));
    }
    let printable = value.bytes().all(|byte| (0x20..=0x7e).contains(&byte));
    if !printable || value.starts_with(' ') || value.ends_with(' ') {
        return Err(Error::new(code, rule));
    }
    Ok(value)
}

/// 校验序号是否在契约范围内。
///
/// 序号 0 没有意义，负数和非整数会让单调比较失真，超过 2^53-1 会在双精度实现里被静默舍入；
/// 三种情况都会导致“回退检测”失效，因此统一在这里拒绝，并按调用场景返回不同错误码。
pub(crate) fn check_sequence(value: u64, code: ErrorCode, field: &str) -> Result<u64, Error> {
    if !(1..=MAX_SEQUENCE).contains(&value) {
        return Err(Error::new(
            code,
            format!("{field} 必须是 1..={MAX_SEQUENCE} 的安全整数"),
        ));
    }
    Ok(value)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn base64_requires_canonical_text() {
        assert_eq!(
            decode_base64_strict("TWFu", ErrorCode::InvalidInput, "块").expect("规范 Base64"),
            b"Man"
        );
        for text in ["", "TWF", "TWFu\n", "TWF=x", "TWFu====", "TWF="] {
            assert!(
                decode_base64_strict(text, ErrorCode::InvalidInput, "块").is_err(),
                "{text:?} 不应通过规范 Base64 校验"
            );
        }
    }

    #[test]
    fn comments_reject_whitespace_controls_and_unicode() {
        assert_eq!(
            assert_comment("runba-market", ErrorCode::InvalidInput, "注释").expect("合法注释"),
            "runba-market"
        );
        for text in ["", " 前导", "尾随 ", "制表\t", "中文", "\u{7f}"] {
            assert!(
                assert_comment(text, ErrorCode::InvalidInput, "注释").is_err(),
                "{text:?} 不应通过注释校验"
            );
        }
        let long = "a".repeat(MAX_COMMENT_BYTES + 1);
        assert!(assert_comment(&long, ErrorCode::InvalidInput, "注释").is_err());
    }

    #[test]
    fn line_splitting_tolerates_only_checkout_newlines() {
        let lines = split_lines_strict("一\n二\n", ErrorCode::InvalidInput).expect("LF");
        assert_eq!(lines, ["一", "二"]);
        let lines = split_lines_strict("一\r\n二", ErrorCode::InvalidInput).expect("CRLF");
        assert_eq!(lines, ["一", "二"]);
        for text in ["一\r二", "一\r\r\n二", "一\n二\r"] {
            assert!(
                split_lines_strict(text, ErrorCode::InvalidInput).is_err(),
                "{text:?} 不应通过换行校验"
            );
        }
        assert_eq!(
            split_lines_strict("一\n\n二", ErrorCode::InvalidInput)
                .expect("空行仍按行切分")
                .len(),
            3
        );
    }

    #[test]
    fn sequence_range_is_enforced() {
        assert_eq!(
            check_sequence(1, ErrorCode::InvalidInput, "序号").expect("最小值"),
            1
        );
        assert_eq!(
            check_sequence(MAX_SEQUENCE, ErrorCode::InvalidInput, "序号").expect("最大值"),
            MAX_SEQUENCE
        );
        for value in [0, MAX_SEQUENCE + 1] {
            assert!(check_sequence(value, ErrorCode::InvalidInput, "序号").is_err());
        }
    }
}
