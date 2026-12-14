// @author kongweiguang

//! 与 minisign 生态的交叉验证。
//!
//! 这里不依赖本 crate 的解析结果，而是把同一份文本交给 `minisign-verify` 独立解码和验签：
//! 证明签名文件不是“只有我们自己的实现能读”的私有格式，而是 minisign 纯 Ed25519（legacy）布局。

mod support;

use minisign_verify::{Error as MinisignError, PublicKey, Signature};
use support::{catalog_bytes, vectors};

#[test]
fn minisign_accepts_documented_vector_only_as_legacy_ed() {
    let key = PublicKey::decode(vectors::KEY_A_PUBLIC).expect("minisign 公钥文本");
    let signature = Signature::decode(vectors::SIG_A7).expect("minisign 签名文件");
    assert_eq!(
        signature.trusted_comment(),
        "runba-market catalog sequence=7"
    );
    let bytes = catalog_bytes(&vectors::A7);
    key.verify(&bytes, &signature, true)
        .expect("允许 legacy 时必须通过");

    // 纯 Ed 在 minisign 语义里属于 legacy；严格模式拒绝，说明我们没有误用预哈希模式。
    match key.verify(&bytes, &signature, false) {
        Err(MinisignError::UnexpectedAlgorithm) => {}
        other => panic!("严格模式必须拒绝纯 Ed，实际结果：{other:?}"),
    }
}

#[test]
fn minisign_accepts_node_generated_vectors() {
    let cases = [
        (&vectors::KEY_A_PUBLIC, &vectors::A8_LF),
        (&vectors::KEY_A_PUBLIC, &vectors::A9_CRLF),
        (&vectors::KEY_B_PUBLIC, &vectors::B20),
        (&vectors::KEY_C_PUBLIC, &vectors::C40),
    ];
    for (key_text, vector) in cases {
        let key = PublicKey::decode(key_text).expect("minisign 公钥文本");
        let signature = Signature::decode(vector.signature).expect("minisign 签名文件");
        key.verify(&catalog_bytes(vector), &signature, true)
            .unwrap_or_else(|error| {
                panic!(
                    "序号 {} 的 Node 向量被 minisign 拒绝：{error}",
                    vector.sequence
                )
            });
    }
}

#[test]
fn minisign_rejects_tampered_bytes() {
    let key = PublicKey::decode(vectors::KEY_A_PUBLIC).expect("minisign 公钥文本");
    let signature = Signature::decode(vectors::SIG_A7).expect("minisign 签名文件");
    let mut bytes = catalog_bytes(&vectors::A7);
    bytes[0] ^= 0x01;
    match key.verify(&bytes, &signature, true) {
        Err(MinisignError::InvalidSignature) => {}
        other => panic!("篡改字节必须被拒绝，实际结果：{other:?}"),
    }
}
