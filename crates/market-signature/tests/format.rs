// @author kongweiguang

//! 公钥与签名文件的文本格式：只接受发布侧会写出的唯一形态，容忍 Git 检出的换行差异。

mod support;

use runba_market_signature::{
    ALGORITHM, ErrorCode, MAX_COMMENT_BYTES, MAX_PUBLIC_KEY_TEXT_BYTES, MAX_SEQUENCE,
    MAX_SIGNATURE_FILE_BYTES, PUBLIC_KEY_BLOB_BYTES, PublicKey, SIGNATURE_BLOB_BYTES,
    SIGNATURE_FILE_NAME, SignatureFile, TRUSTED_COMMENT_PREFIX, UNTRUSTED_COMMENT_PREFIX,
    derive_key_id, format_key_id,
};
use support::{line, vectors, with_line};

#[test]
fn documented_public_key_parses_and_derives_key_id() {
    let key = PublicKey::parse(vectors::KEY_A_PUBLIC).expect("文档公钥必须可解析");
    assert_eq!(key.key_id_hex(), vectors::DOCUMENTED_KEY_ID_HEX);
    assert_eq!(key.key_id_hex(), "4C476354A75A4756");
    // key id 必须由公钥派生，而不是读公钥块里的声明值。
    assert_eq!(derive_key_id(key.bytes()), key.key_id());
    assert_eq!(format_key_id(&key.key_id()), key.key_id_hex());
    assert_eq!(
        support::hex_decode(vectors::DOCUMENTED_KEY_ID_BYTES_HEX),
        key.key_id().to_vec()
    );
}

#[test]
fn bare_base64_public_key_parses_to_the_same_key() {
    let two_line = PublicKey::parse(vectors::KEY_A_PUBLIC).expect("两行 .pub");
    let bare = PublicKey::parse(vectors::KEY_A_PUBLIC_BARE).expect("单行裸 Base64");
    assert_eq!(bare, two_line);
}

#[test]
fn public_key_rejects_malformed_text() {
    let cases = [
        (String::new(), "空文本"),
        (format!("\u{feff}{}", vectors::KEY_A_PUBLIC), "BOM"),
        (format!("{}\0", vectors::KEY_A_PUBLIC), "NUL"),
        (vectors::KEY_A_PUBLIC_ED_TAG.to_owned(), "预哈希算法标签"),
        (
            vectors::KEY_A_PUBLIC_BAD_KEY_ID.to_owned(),
            "key id 与派生值不符",
        ),
        // 74 字节签名块冒充 42 字节公钥块：长度校验先失败。
        (line(vectors::SIG_A7, 1).to_owned(), "公钥块长度错误"),
        (
            format!(
                "Runba market key {}\n{}",
                vectors::DOCUMENTED_KEY_ID_HEX,
                line(vectors::KEY_A_PUBLIC, 1)
            ),
            "两行但首行缺前缀",
        ),
        (
            format!(
                "{}\n{}\n{}",
                vectors::KEY_A_PUBLIC_BARE,
                vectors::KEY_A_PUBLIC_BARE,
                vectors::KEY_A_PUBLIC_BARE
            ),
            "三行",
        ),
        ("R".repeat(MAX_PUBLIC_KEY_TEXT_BYTES + 1), "超过文本上限"),
        (
            format!("{}\n", vectors::KEY_A_PUBLIC_BARE.replacen('R', "!", 1)),
            "非法 Base64 字符",
        ),
    ];
    for (text, note) in cases {
        let error = PublicKey::parse(&text).expect_err(note);
        assert_eq!(error.code(), ErrorCode::InvalidPublicKey, "{note}");
    }
}

#[test]
fn documented_signature_file_parses_with_documented_layout() {
    let file = SignatureFile::parse(vectors::SIG_A7).expect("文档签名必须可解析");
    assert_eq!(file.key_id_hex(), vectors::DOCUMENTED_KEY_ID_HEX);
    assert_eq!(file.trusted_comment, "runba-market catalog sequence=7");
    assert_eq!(file.untrusted_comment, "Runba market catalog signature");
    assert_eq!(file.signature.len(), 64);
    assert_eq!(file.global_signature.len(), 64);
    // 文档第 4.2 节：固定四行，序号 1 位时共 289 字节。
    assert_eq!(vectors::SIG_A7.len(), 289);
    assert_eq!(line(vectors::SIG_A7, 1).len(), 100);
    assert_eq!(line(vectors::SIG_A7, 3).len(), 88);
    assert_eq!(
        line(vectors::KEY_A_PUBLIC, 1).len(),
        PUBLIC_KEY_BLOB_BYTES * 4 / 3
    );
    assert_eq!(SIGNATURE_BLOB_BYTES, 74);
}

#[test]
fn signature_text_tolerates_checkout_newlines_only() {
    let canonical = SignatureFile::parse(vectors::SIG_A7).expect("LF");
    let crlf = SignatureFile::parse(vectors::SIG_A7_CRLF).expect("CRLF");
    let no_final_newline =
        SignatureFile::parse(vectors::SIG_A7_NO_FINAL_NEWLINE).expect("缺尾换行");
    assert_eq!(canonical, crlf);
    assert_eq!(canonical, no_final_newline);
}

#[test]
fn signature_text_rejects_line_count_violations() {
    let cases = [
        (String::new(), "空文本"),
        (format!("{}\n", vectors::SIG_A7), "多余空行"),
        (format!("{}extra line\n", vectors::SIG_A7), "第五行"),
        (
            format!(
                "{}\n{}\n",
                line(vectors::SIG_A7, 0),
                line(vectors::SIG_A7, 1)
            ),
            "只有两行",
        ),
        (
            format!("{}\n", vectors::SIG_A7.replacen('\n', "\r", 1)),
            "行内 CR",
        ),
        (format!("\u{feff}{}", vectors::SIG_A7), "BOM"),
        (format!("{}\0", vectors::SIG_A7), "NUL"),
        (
            "untrusted comment: x\n".repeat(MAX_SIGNATURE_FILE_BYTES),
            "超过文件上限",
        ),
    ];
    for (text, note) in cases {
        let error = SignatureFile::parse(&text).expect_err(note);
        assert_eq!(error.code(), ErrorCode::InvalidSignatureFile, "{note}");
    }
}

#[test]
fn signature_text_rejects_prefix_and_comment_violations() {
    let first = line(vectors::SIG_A7, 0);
    let trusted = line(vectors::SIG_A7, 2);
    let cases = [
        (
            with_line(vectors::SIG_A7, 0, &first.replace("comment: ", "comment ")),
            "首行缺前缀",
        ),
        (
            with_line(
                vectors::SIG_A7,
                2,
                &trusted.replace("comment: ", "comment "),
            ),
            "第三行缺前缀",
        ),
        (
            with_line(vectors::SIG_A7, 0, &format!("{first} ")),
            "注释尾随空格",
        ),
        (
            with_line(
                vectors::SIG_A7,
                0,
                &first.replace("comment: ", "comment:  "),
            ),
            "注释前导空格",
        ),
        (
            with_line(vectors::SIG_A7, 2, &format!("{trusted}\t")),
            "注释含控制字符",
        ),
        (
            with_line(
                vectors::SIG_A7,
                0,
                &format!("{first}{}", "a".repeat(MAX_COMMENT_BYTES)),
            ),
            "注释超长",
        ),
    ];
    for (text, note) in cases {
        let error = SignatureFile::parse(&text).expect_err(note);
        assert_eq!(error.code(), ErrorCode::InvalidSignatureFile, "{note}");
    }
    // 前缀常量必须与文档一致，避免测试只是复述实现。
    assert_eq!(UNTRUSTED_COMMENT_PREFIX, "untrusted comment: ");
    assert_eq!(TRUSTED_COMMENT_PREFIX, "trusted comment: ");
}

#[test]
fn signature_text_requires_canonical_base64_and_block_sizes() {
    let block = line(vectors::SIG_A7, 1);
    let global = line(vectors::SIG_A7, 3);
    let cases = [
        (vectors::SIG_A7_NONCANONICAL_BASE64.to_owned(), "补齐位非零"),
        (
            with_line(vectors::SIG_A7, 1, &block[..block.len() - 1]),
            "截断到非法长度",
        ),
        (
            with_line(vectors::SIG_A7, 1, &block.replacen('R', "!", 1)),
            "非法字符",
        ),
        (
            with_line(vectors::SIG_A7, 1, line(vectors::KEY_A_PUBLIC, 1)),
            "签名块只有 42 字节",
        ),
        (with_line(vectors::SIG_A7, 1, global), "签名块只有 64 字节"),
        (
            with_line(vectors::SIG_A7, 3, line(vectors::KEY_A_PUBLIC, 1)),
            "全局签名只有 42 字节",
        ),
    ];
    for (text, note) in cases {
        let error = SignatureFile::parse(&text).expect_err(note);
        assert_eq!(error.code(), ErrorCode::InvalidSignatureFile, "{note}");
    }
}

#[test]
fn signature_text_rejects_prehashed_algorithm() {
    let error = SignatureFile::parse(vectors::SIG_A7_ED_TAG).expect_err("ED 标签必须拒绝");
    assert_eq!(error.code(), ErrorCode::UnsupportedAlgorithm);
    assert!(error.message().contains(ALGORITHM));
}

#[test]
fn constants_match_the_frozen_contract() {
    assert_eq!(SIGNATURE_FILE_NAME, "catalog.json.minisig");
    assert_eq!(ALGORITHM, "Ed");
    assert_eq!(MAX_SEQUENCE, 9_007_199_254_740_991);
    assert_eq!(MAX_COMMENT_BYTES, 512);
    assert_eq!(SIGNATURE_BLOB_BYTES, 74);
    assert_eq!(PUBLIC_KEY_BLOB_BYTES, 42);
}
