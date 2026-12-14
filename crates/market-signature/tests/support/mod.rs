// @author kongweiguang

//! 测试共用工具：还原生成器输出、统一断言错误码、构造被改动的签名文本。
//!
//! 每个集成测试目标都会单独编译本模块，只用到其中一部分函数，因此允许未使用项。
#![allow(dead_code)]

// 生成文件保持生成器输出的原始形态，避免重新生成时因 rustfmt 版本差异产生无意义 diff；
// 向量内容本身没有需要人读的缩进逻辑，格式化收益低于复现成本。
#[rustfmt::skip]
pub mod vectors;

use runba_market_signature::{
    AcceptRequest, AcceptedCatalog, CatalogState, Error, ErrorCode, KeyRing, PublicKey,
    VerifiedCatalog, accept_catalog_snapshot, verify_catalog_signature,
};

/// 还原向量里的目录原始字节。
pub fn catalog_bytes(vector: &vectors::Vector) -> Vec<u8> {
    hex_decode(vector.catalog_hex)
}

/// 测试用十六进制解码。
///
/// 生成器用十六进制保存目录字节，因为其中可能含 BOM 和非法 UTF-8，直接写 Rust 字面量既不可读
/// 也容易在编辑时被“修正”。这里只做测试工具，不进入库的实现路径。
pub fn hex_decode(text: &str) -> Vec<u8> {
    assert!(text.len().is_multiple_of(2), "十六进制长度必须为偶数");
    text.as_bytes()
        .as_chunks::<2>()
        .0
        .iter()
        .map(|pair| (hex_value(pair[0]) << 4) | hex_value(pair[1]))
        .collect()
}

/// 单个十六进制字符的取值，出现其他字符直接让测试失败。
fn hex_value(byte: u8) -> u8 {
    match byte {
        b'0'..=b'9' => byte - b'0',
        b'a'..=b'f' => byte - b'a' + 10,
        other => panic!("测试向量含非十六进制字符 {:?}", other as char),
    }
}

/// 断言失败错误码，并在结果不符时打印实际值，便于定位跨实现差异。
pub fn assert_code<T: std::fmt::Debug>(result: Result<T, Error>, expected: ErrorCode) {
    match result {
        Ok(value) => panic!("期望 {expected}，实际成功：{value:?}"),
        Err(error) => assert_eq!(error.code(), expected, "错误码不符：{error}"),
    }
}

/// 公钥 A，轮换前的主键。
pub fn key_a() -> PublicKey {
    PublicKey::parse(vectors::KEY_A_PUBLIC).expect("公钥 A 必须可解析")
}

/// 公钥 B，轮换后的新键。
pub fn key_b() -> PublicKey {
    PublicKey::parse(vectors::KEY_B_PUBLIC).expect("公钥 B 必须可解析")
}

/// 公钥 C，已撤销的键。
pub fn key_c() -> PublicKey {
    PublicKey::parse(vectors::KEY_C_PUBLIC).expect("公钥 C 必须可解析")
}

/// 用单键验证一个向量。
pub fn verify(vector: &vectors::Vector, public_key: &PublicKey) -> Result<VerifiedCatalog, Error> {
    verify_catalog_signature(&catalog_bytes(vector), vector.signature, public_key)
}

/// 用密钥环接受一个向量。
pub fn accept<'a>(
    vector: &vectors::Vector,
    key_ring: &'a KeyRing,
    state: Option<&'a CatalogState>,
) -> Result<AcceptedCatalog, Error> {
    accept_catalog_snapshot(AcceptRequest {
        catalog_bytes: &catalog_bytes(vector),
        signature_text: vector.signature,
        key_ring,
        state,
    })
}

/// 取签名文本的第 `index` 行（0 起），用于构造被改动的样本。
pub fn line(text: &str, index: usize) -> &str {
    signature_lines(text)
        .nth(index)
        .unwrap_or_else(|| panic!("签名文本缺少第 {index} 行"))
}

/// 替换签名文本的第 `index` 行，其余行保持逐字节不变。
///
/// 用真实签名的副本做单点改动，比从零拼一份“看起来像”的文件更能证明解析器拒绝的是哪一处：
/// 除被改的行外，输入仍是发布侧会写出的形态。
pub fn with_line(text: &str, index: usize, value: &str) -> String {
    let mut lines: Vec<&str> = text
        .strip_suffix('\n')
        .unwrap_or(text)
        .split('\n')
        .collect();
    lines[index] = value;
    format!("{}\n", lines.join("\n"))
}

/// 按 LF 切出签名文本的各行，忽略最后一个换行。
fn signature_lines(text: &str) -> impl Iterator<Item = &str> {
    text.strip_suffix('\n').unwrap_or(text).split('\n')
}
