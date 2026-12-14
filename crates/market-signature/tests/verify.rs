// @author kongweiguang

//! 单键验签路径：文档公开向量、Node 生成向量、篡改与目录解析边界。

mod support;

use runba_market_signature::{ErrorCode, MAX_CATALOG_BYTES, verify_catalog_signature};
use support::{assert_code, catalog_bytes, key_a, key_b, key_c, vectors, verify};

#[test]
fn documented_vector_verifies_with_exact_bytes_and_digest() {
    let verified = verify(&vectors::A7, &key_a()).expect("文档公开向量必须通过");
    assert_eq!(verified.sequence(), 7);
    assert_eq!(verified.digest_hex(), vectors::DOCUMENTED_DIGEST_HEX);
    assert_eq!(verified.key_id_hex(), vectors::DOCUMENTED_KEY_ID_HEX);
    assert_eq!(
        verified.trusted_comment(),
        "runba-market catalog sequence=7"
    );
    assert_eq!(
        verified
            .catalog()
            .get("schemaVersion")
            .and_then(|v| v.as_u64()),
        Some(1)
    );
    // 文档第 10 节：目录 59 字节、签名文件 289 字节。
    assert_eq!(catalog_bytes(&vectors::A7).len(), 59);
    assert_eq!(vectors::SIG_A7.len(), 289);
}

#[test]
fn node_generated_vectors_verify() {
    let cases = [
        (&vectors::A8_LF, key_a()),
        (&vectors::A9_CRLF, key_a()),
        (&vectors::B3, key_b()),
        (&vectors::B20, key_b()),
        (&vectors::C40, key_c()),
    ];
    for (vector, key) in cases {
        let verified = verify(vector, &key)
            .unwrap_or_else(|error| panic!("序号 {} 的向量验签失败：{error}", vector.sequence));
        assert_eq!(verified.sequence(), vector.sequence);
        assert_eq!(verified.digest_hex(), vector.digest_hex);
        assert_eq!(verified.key_id_hex(), vector.key_id_hex);
    }
}

#[test]
fn tampered_catalog_bytes_are_rejected() {
    for (index, vector) in [(0usize, &vectors::A7), (33, &vectors::A8_LF)] {
        let mut bytes = catalog_bytes(vector);
        bytes[index] ^= 0x01;
        assert_code(
            verify_catalog_signature(&bytes, vector.signature, &key_a()),
            ErrorCode::InvalidSignature,
        );
    }
}

#[test]
fn newline_bytes_belong_to_the_signed_content() {
    let lf = catalog_bytes(&vectors::A8_LF);
    let crlf: Vec<u8> = String::from_utf8(lf.clone())
        .expect("测试向量是 UTF-8")
        .replace('\n', "\r\n")
        .into_bytes();
    // LF 签名不能验证 CRLF 字节。
    assert_code(
        verify_catalog_signature(&crlf, vectors::A8_LF.signature, &key_a()),
        ErrorCode::InvalidSignature,
    );
    // 反向同理：CRLF 向量签的是自己的字节，LF 版本不成立。
    let crlf_vector = catalog_bytes(&vectors::A9_CRLF);
    let lf_version: Vec<u8> = String::from_utf8(crlf_vector)
        .expect("测试向量是 UTF-8")
        .replace("\r\n", "\n")
        .into_bytes();
    assert_code(
        verify_catalog_signature(&lf_version, vectors::A9_CRLF.signature, &key_a()),
        ErrorCode::InvalidSignature,
    );
    // 各自验证自己的字节则通过，说明差异来自字节本身而不是解析器。
    assert_eq!(
        verify(&vectors::A9_CRLF, &key_a())
            .expect("CRLF 向量")
            .sequence(),
        9
    );
}

#[test]
fn forged_trusted_comment_breaks_the_global_signature() {
    let forged = support::with_line(
        vectors::SIG_A7,
        2,
        "trusted comment: runba-market catalog sequence=8",
    );
    assert_code(
        verify_catalog_signature(&catalog_bytes(&vectors::A7), &forged, &key_a()),
        ErrorCode::InvalidGlobalSignature,
    );
    // 序号是伪造目标：改了注释却没有对应全局签名，必须在读取序号前拒绝。
    assert_code(
        verify_catalog_signature(
            &catalog_bytes(&vectors::A7),
            vectors::SIG_A7_ZERO_GLOBAL,
            &key_a(),
        ),
        ErrorCode::InvalidGlobalSignature,
    );
}

#[test]
fn wrong_public_key_is_reported_as_key_id_mismatch() {
    assert_code(verify(&vectors::A8_LF, &key_b()), ErrorCode::KeyIdMismatch);
    assert_code(verify(&vectors::B20, &key_a()), ErrorCode::KeyIdMismatch);
}

#[test]
fn digest_is_over_signed_bytes_not_canonical_json() {
    let first = verify(&vectors::B20, &key_b()).expect("B20");
    let second = verify(&vectors::B20_ALT, &key_b()).expect("B20_ALT");
    assert_eq!(first.sequence(), second.sequence());
    assert_ne!(first.digest(), second.digest());
    assert_ne!(first.digest_hex(), second.digest_hex());
}

#[test]
fn catalog_input_limits_fail_before_format_checks() {
    assert_code(
        verify_catalog_signature(&[], vectors::SIG_A7, &key_a()),
        ErrorCode::InvalidInput,
    );
    let oversized = vec![b' '; MAX_CATALOG_BYTES + 1];
    assert_code(
        verify_catalog_signature(&oversized, vectors::SIG_A7, &key_a()),
        ErrorCode::InvalidInput,
    );
    // 目录字节合法但签名文本格式错误时，报的是签名文件错误。
    assert_code(
        verify_catalog_signature(&catalog_bytes(&vectors::A7), "not a signature", &key_a()),
        ErrorCode::InvalidSignatureFile,
    );
}
