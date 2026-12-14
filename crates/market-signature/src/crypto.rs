// @author kongweiguang

//! 密码学原语封装。
//!
//! 本模块不实现曲线运算、哈希算法或编码，只调用 `ed25519-dalek` 与 `sha2`，并固定长度约束。
//! 之所以单独成模块：key id 派生、目录摘要和签名校验必须在所有路径上使用同一套实现，
//! 否则“验签用一个摘要、落库用另一个摘要”这类偏差无法通过集成测试发现。

use ed25519_dalek::{Signature, VerifyingKey};
use sha2::{Digest, Sha256};

/// key id 字节数。key id 只用于在密钥环里选键，不承担认证强度。
pub const KEY_ID_BYTES: usize = 8;

/// Ed25519 公钥字节数。
pub const PUBLIC_KEY_BYTES: usize = 32;

/// Ed25519 签名字节数。
pub const SIGNATURE_BYTES: usize = 64;

/// SHA-256 摘要字节数。
const DIGEST_BYTES: usize = 32;

/// 8 字节密钥标识，磁盘序：`key_id[0]` 是 SHA-256 摘要的第 1 个字节。
pub type KeyId = [u8; KEY_ID_BYTES];

/// 目录 SHA-256 摘要，用于“同序同内容”判断和落库。
pub type CatalogDigest = [u8; DIGEST_BYTES];

/// 从 32 字节公钥派生 key id：SHA-256 的前 8 字节。
///
/// 为什么让 id 由公钥派生而不是随机生成：确定性派生使“id 与公钥”不可能错配，宿主内置
/// 密钥环和撤销清单一经发布就能被独立重算核对。截断到 8 字节只影响选键冲突概率，认证
/// 强度仍由完整公钥和签名决定。
pub fn derive_key_id(public_key: &[u8; PUBLIC_KEY_BYTES]) -> KeyId {
    let digest: [u8; DIGEST_BYTES] = Sha256::digest(public_key).into();
    let mut key_id = [0u8; KEY_ID_BYTES];
    key_id.copy_from_slice(&digest[..KEY_ID_BYTES]);
    key_id
}

/// 目录字节的 SHA-256，和签名覆盖的字节完全相同。
pub(crate) fn digest_catalog(bytes: &[u8]) -> CatalogDigest {
    Sha256::digest(bytes).into()
}

/// 小写十六进制摘要，与宿主持久化字段 `lastDigest` 的契约一致。
pub(crate) fn format_digest(digest: &CatalogDigest) -> String {
    use std::fmt::Write as _;

    let mut text = String::with_capacity(DIGEST_BYTES * 2);
    for byte in *digest {
        let _ = write!(text, "{byte:02x}");
    }
    text
}

/// 解析宿主持久化的摘要。
///
/// 只接受 64 位小写十六进制：大小写混用会让“同内容不同摘要”出现两种写法，破坏幂等比较；
/// 长度不符或含其他字符一律返回 `None`，由调用方映射成 `INVALID_STATE`，不能当成首次安装。
pub(crate) fn parse_digest_hex(text: &str) -> Option<CatalogDigest> {
    if text.len() != DIGEST_BYTES * 2 {
        return None;
    }
    let mut digest = [0u8; DIGEST_BYTES];
    for (index, pair) in text.as_bytes().as_chunks::<2>().0.iter().enumerate() {
        let high = lowercase_hex_value(pair[0])?;
        let low = lowercase_hex_value(pair[1])?;
        digest[index] = (high << 4) | low;
    }
    Some(digest)
}

/// 单个小写十六进制字符的取值；大写和其他字符都视为非契约写法。
fn lowercase_hex_value(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        _ => None,
    }
}

/// 校验一条 Ed25519 分离签名。
///
/// 为什么用 `verify_strict`：它在常规校验之外还拒绝非规范编码和小阶公钥，可以拦住
/// “同一段字节有多个公钥都能验证”的边界情况。发布侧由标准的 Node/OpenSSL 实现签名，
/// 产物总是规范编码，因此收紧不会误拒合法快照，只会让畸形输入更早失败。
pub(crate) fn verify_ed25519(
    public_key: &[u8; PUBLIC_KEY_BYTES],
    message: &[u8],
    signature: &[u8; SIGNATURE_BYTES],
) -> bool {
    let Ok(verifying_key) = VerifyingKey::from_bytes(public_key) else {
        return false;
    };
    verifying_key
        .verify_strict(message, &Signature::from_bytes(signature))
        .is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn key_id_is_the_first_eight_sha256_bytes() {
        let public_key = [7u8; PUBLIC_KEY_BYTES];
        let expected: [u8; DIGEST_BYTES] = Sha256::digest(public_key).into();
        assert_eq!(&derive_key_id(&public_key)[..], &expected[..KEY_ID_BYTES]);
    }

    #[test]
    fn digest_hex_round_trips_and_rejects_noncanonical_text() {
        let digest = [0xabu8; DIGEST_BYTES];
        let text = format_digest(&digest);
        assert_eq!(text.len(), 64);
        assert_eq!(parse_digest_hex(&text), Some(digest));

        assert_eq!(parse_digest_hex(&text.to_uppercase()), None);
        assert_eq!(parse_digest_hex(&text[..63]), None);
        assert_eq!(parse_digest_hex(&format!("{text}0")), None);
        assert_eq!(parse_digest_hex(&text.replace('a', "g")), None);
    }
}
