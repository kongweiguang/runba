// @author kongweiguang

//! minisign 兼容的公钥文本与签名文件文本。
//!
//! 只做字节布局和格式校验，不做信任判断：公钥是否可信由调用方传入的密钥环决定，签名文件的
//! untrusted comment 只用于展示。本模块解析出的内容在验签通过前都不应参与业务判断。

use crate::crypto::{KEY_ID_BYTES, KeyId, PUBLIC_KEY_BYTES, SIGNATURE_BYTES, derive_key_id};
use crate::error::{Error, ErrorCode};
use crate::text::{
    assert_comment, check_sequence, decode_base64_strict, reject_nul_and_bom, split_lines_strict,
};
use crate::{
    ALGORITHM, MAX_PUBLIC_KEY_TEXT_BYTES, MAX_SIGNATURE_FILE_BYTES, TRUSTED_COMMENT_PREFIX,
    TRUSTED_COMMENT_SEQUENCE_PREFIX, UNTRUSTED_COMMENT_PREFIX,
};

/// 公钥块字节数：算法(2) + key id(8) + 公钥(32)。
pub const PUBLIC_KEY_BLOB_BYTES: usize = 2 + KEY_ID_BYTES + PUBLIC_KEY_BYTES;

/// 签名块字节数：算法(2) + key id(8) + 签名(64)。
pub const SIGNATURE_BLOB_BYTES: usize = 2 + KEY_ID_BYTES + SIGNATURE_BYTES;

/// 宿主预信任的 Ed25519 公钥。
///
/// 只保存 32 字节公钥和派生出的 key id，不保存 untrusted comment：注释不受保护，任何信任
/// 判断都不能读它。`Eq` 让密钥环可以直接比较重复项。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct PublicKey {
    bytes: [u8; PUBLIC_KEY_BYTES],
    key_id: KeyId,
}

impl PublicKey {
    /// 从 32 字节公钥材料构造，key id 一律按契约派生。
    ///
    /// 不在此处校验曲线点是否合法：格式校验与密码学校验分开，畸形公钥会在验签时得到
    /// `INVALID_SIGNATURE`，与 Node 实现的行为一致；真正的配置错误（长度、标签、key id）
    /// 仍会在解析阶段以 `INVALID_PUBLIC_KEY` 暴露。
    pub fn from_bytes(bytes: [u8; PUBLIC_KEY_BYTES]) -> Self {
        Self {
            key_id: derive_key_id(&bytes),
            bytes,
        }
    }

    /// 解析两行 `.pub` 文本或单行裸 Base64 公钥块。
    ///
    /// 为什么要求公钥块里的 key id 等于派生值：契约规定 id 由公钥派生，读取时再核对一次可以
    /// 在宿主启动阶段暴露复制粘贴造成的错配，而不是等到验签失败才发现。发布侧的所有产物都
    /// 满足该等式，因此收紧不会拒绝合法公钥。
    pub fn parse(text: &str) -> Result<Self, Error> {
        if text.is_empty() || text.len() > MAX_PUBLIC_KEY_TEXT_BYTES {
            return Err(Error::new(
                ErrorCode::InvalidPublicKey,
                format!("公钥文本必须为 1-{MAX_PUBLIC_KEY_TEXT_BYTES} 字节"),
            ));
        }
        reject_nul_and_bom(text, ErrorCode::InvalidPublicKey)?;
        let lines = split_lines_strict(text, ErrorCode::InvalidPublicKey)?;
        let encoded = match lines.as_slice() {
            [encoded] => *encoded,
            [comment, encoded] => {
                let comment = comment
                    .strip_prefix(UNTRUSTED_COMMENT_PREFIX)
                    .ok_or_else(|| {
                        Error::new(
                            ErrorCode::InvalidPublicKey,
                            "公钥首行缺少 untrusted comment 前缀",
                        )
                    })?;
                assert_comment(comment, ErrorCode::InvalidPublicKey, "untrustedComment")?;
                *encoded
            }
            _ => {
                return Err(Error::new(
                    ErrorCode::InvalidPublicKey,
                    "公钥文本必须是单行 Base64 或两行 .pub 文本",
                ));
            }
        };
        let blob = decode_base64_strict(encoded, ErrorCode::InvalidPublicKey, "公钥")?;
        if blob.len() != PUBLIC_KEY_BLOB_BYTES {
            return Err(Error::new(
                ErrorCode::InvalidPublicKey,
                format!(
                    "公钥块必须是 {PUBLIC_KEY_BLOB_BYTES} 字节，实际 {} 字节",
                    blob.len()
                ),
            ));
        }
        if !blob.starts_with(ALGORITHM.as_bytes()) {
            return Err(Error::new(
                ErrorCode::InvalidPublicKey,
                format!("公钥算法标签必须是 {ALGORITHM}"),
            ));
        }
        let declared: KeyId = blob[2..2 + KEY_ID_BYTES]
            .try_into()
            .expect("切片长度由 PUBLIC_KEY_BLOB_BYTES 保证");
        let mut bytes = [0u8; PUBLIC_KEY_BYTES];
        bytes.copy_from_slice(&blob[2 + KEY_ID_BYTES..PUBLIC_KEY_BLOB_BYTES]);
        let key_id = derive_key_id(&bytes);
        if declared != key_id {
            return Err(Error::new(
                ErrorCode::InvalidPublicKey,
                format!(
                    "公钥块 key id {} 与派生值 {} 不一致",
                    format_key_id(&declared),
                    format_key_id(&key_id)
                ),
            ));
        }
        Ok(Self { bytes, key_id })
    }

    /// 32 字节 Ed25519 公钥材料。
    pub fn bytes(&self) -> &[u8; PUBLIC_KEY_BYTES] {
        &self.bytes
    }

    /// 8 字节 key id，磁盘序。
    pub fn key_id(&self) -> KeyId {
        self.key_id
    }

    /// 展示序 key id，与 minisign / rsign 的输出一致，便于人工对照。
    pub fn key_id_hex(&self) -> String {
        format_key_id(&self.key_id)
    }
}

/// 已解析、但尚未验证的签名文件内容。
///
/// 字段公开是为了让宿主记录诊断信息；`trusted_comment` 和 `key_id` 在验签前都不可信，
/// 不要用它们判断快照是否更新。
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SignatureFile {
    /// 签名块中的 key id，必须与所用公钥的派生 key id 一致。
    pub key_id: KeyId,
    /// 覆盖目录原始字节的 Ed25519 签名。
    pub signature: [u8; SIGNATURE_BYTES],
    /// 受全局签名保护的注释，契约固定为 `runba-market catalog sequence=<n>`。
    pub trusted_comment: String,
    /// 覆盖 `signature || trusted comment` 的全局签名。
    pub global_signature: [u8; SIGNATURE_BYTES],
    /// 首行的展示用注释，不受签名保护。
    pub untrusted_comment: String,
}

impl SignatureFile {
    /// 严格解析四行签名文件。
    ///
    /// 宿主面对的是网络数据，多出来的空行、非规范 Base64、控制字符都可能是构造样本。这里
    /// 只接受“发布侧会写出的唯一形态”，容忍范围仅为 LF/CRLF 与缺失的最后一个换行，
    /// 使“格式错误”和“签名错误”的判定边界在 Node 与 Rust 实现之间保持一致。
    pub fn parse(text: &str) -> Result<Self, Error> {
        if text.is_empty() {
            return Err(Error::new(ErrorCode::InvalidSignatureFile, "签名文件为空"));
        }
        if text.len() > MAX_SIGNATURE_FILE_BYTES {
            return Err(Error::new(
                ErrorCode::InvalidSignatureFile,
                format!("签名文件超过 {MAX_SIGNATURE_FILE_BYTES} 字节上限"),
            ));
        }
        reject_nul_and_bom(text, ErrorCode::InvalidSignatureFile)?;
        let lines = split_lines_strict(text, ErrorCode::InvalidSignatureFile)?;
        if lines.len() != 4 {
            return Err(Error::new(
                ErrorCode::InvalidSignatureFile,
                format!("签名文件必须恰好四行，实际 {} 行", lines.len()),
            ));
        }
        let untrusted_comment =
            lines[0]
                .strip_prefix(UNTRUSTED_COMMENT_PREFIX)
                .ok_or_else(|| {
                    Error::new(
                        ErrorCode::InvalidSignatureFile,
                        "首行缺少 untrusted comment 前缀",
                    )
                })?;
        let untrusted_comment = assert_comment(
            untrusted_comment,
            ErrorCode::InvalidSignatureFile,
            "untrustedComment",
        )?
        .to_owned();
        let blob = decode_base64_strict(lines[1], ErrorCode::InvalidSignatureFile, "签名块")?;
        if blob.len() != SIGNATURE_BLOB_BYTES {
            return Err(Error::new(
                ErrorCode::InvalidSignatureFile,
                format!(
                    "签名块必须是 {SIGNATURE_BLOB_BYTES} 字节，实际 {} 字节",
                    blob.len()
                ),
            ));
        }
        if !blob.starts_with(ALGORITHM.as_bytes()) {
            return Err(Error::new(
                ErrorCode::UnsupportedAlgorithm,
                format!("只接受 {ALGORITHM} 算法标签"),
            ));
        }
        let mut key_id = [0u8; KEY_ID_BYTES];
        key_id.copy_from_slice(&blob[2..2 + KEY_ID_BYTES]);
        let mut signature = [0u8; SIGNATURE_BYTES];
        signature.copy_from_slice(&blob[2 + KEY_ID_BYTES..SIGNATURE_BLOB_BYTES]);
        let trusted_comment = lines[2]
            .strip_prefix(TRUSTED_COMMENT_PREFIX)
            .ok_or_else(|| {
                Error::new(
                    ErrorCode::InvalidSignatureFile,
                    "第三行缺少 trusted comment 前缀",
                )
            })?;
        let trusted_comment = assert_comment(
            trusted_comment,
            ErrorCode::InvalidSignatureFile,
            "trustedComment",
        )?
        .to_owned();
        let global_signature_bytes =
            decode_base64_strict(lines[3], ErrorCode::InvalidSignatureFile, "全局签名")?;
        let global_signature: [u8; SIGNATURE_BYTES] =
            global_signature_bytes.as_slice().try_into().map_err(|_| {
                Error::new(
                    ErrorCode::InvalidSignatureFile,
                    format!("全局签名必须是 {SIGNATURE_BYTES} 字节"),
                )
            })?;
        Ok(Self {
            key_id,
            signature,
            trusted_comment,
            global_signature,
            untrusted_comment,
        })
    }

    /// 展示序 key id，用于日志与错误消息。
    pub fn key_id_hex(&self) -> String {
        format_key_id(&self.key_id)
    }

    /// 从 trusted comment 读取序号。
    ///
    /// 只在文件签名与全局签名都通过后调用（由 `snapshot` 模块保证）：未通过认证的注释文本
    /// 若参与单调性判断，攻击者就可以只改一行注释让宿主判定“已回退”或“序号前进”。
    /// 因此该函数不公开，避免调用方在解析完就读取它。
    pub(crate) fn trusted_sequence(&self) -> Result<u64, Error> {
        let text = self
            .trusted_comment
            .strip_prefix(TRUSTED_COMMENT_SEQUENCE_PREFIX)
            .ok_or_else(|| {
                Error::new(
                    ErrorCode::InvalidTrustedComment,
                    "trusted comment 缺少 Runba 序号前缀",
                )
            })?;
        let canonical = !text.is_empty()
            && text.len() <= 16
            && !text.starts_with('0')
            && text.bytes().all(|byte| byte.is_ascii_digit());
        if !canonical {
            return Err(Error::new(
                ErrorCode::InvalidTrustedComment,
                "trusted comment 序号必须是规范十进制",
            ));
        }
        let sequence: u64 = text.parse().map_err(|_| {
            Error::new(
                ErrorCode::InvalidTrustedComment,
                "trusted comment 序号超出 u64 范围",
            )
        })?;
        check_sequence(sequence, ErrorCode::InvalidTrustedComment, "序号")
    }
}

/// 构造 Runba trusted comment。
///
/// 只放序号一条稳定信息：它必须能被目录原始字节核对，放时间戳或文件名会让同一份目录在不同
/// 机器上生成不同签名，破坏“用公开种子复现文档向量”的能力。
///
/// 参数是已校验的 `u64`，输出永远是规范十进制；本函数不接受浮点、字符串或前导零写法。
/// 发布侧必须在签名前确认目录里的 `sequence` 字面量与之一致（见 `tests/fixtures/generate.mjs`
/// 的断言），不能用“签名函数能签”代替“发布口径允许”。
pub fn build_trusted_comment(sequence: u64) -> Result<String, Error> {
    let sequence = check_sequence(sequence, ErrorCode::InvalidInput, "sequence")?;
    Ok(format!("{TRUSTED_COMMENT_SEQUENCE_PREFIX}{sequence}"))
}

/// key id 的展示形式。
///
/// 复用 minisign 的约定（8 字节按小端解释为 u64，再输出 16 位大写十六进制），使
/// `minisign`/`rsign` 报错里的字符串与宿主日志可以直接对照；磁盘与签名块内仍是摘要字节序，
/// 两种形态不要混用。
pub fn format_key_id(key_id: &KeyId) -> String {
    format!("{:016X}", u64::from_le_bytes(*key_id))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::MAX_SEQUENCE;

    fn trusted_comment(comment: &str) -> SignatureFile {
        SignatureFile {
            key_id: [0u8; KEY_ID_BYTES],
            signature: [0u8; SIGNATURE_BYTES],
            trusted_comment: comment.to_owned(),
            global_signature: [0u8; SIGNATURE_BYTES],
            untrusted_comment: String::new(),
        }
    }

    #[test]
    fn trusted_sequence_requires_canonical_decimal() {
        assert_eq!(
            trusted_comment("runba-market catalog sequence=7")
                .trusted_sequence()
                .expect("规范序号"),
            7
        );
        for comment in [
            "runba-market catalog sequence=0",
            "runba-market catalog sequence=007",
            "runba-market catalog sequence=+7",
            "runba-market catalog sequence=7.0",
            "runba-market catalog sequence=1e3",
            "runba-market catalog sequence=",
            "runba-market catalog sequence=9007199254740992",
            "runba-market catalog sequence=99999999999999999",
            "runba-market sequence=7",
            "sequence=7",
        ] {
            let error = trusted_comment(comment)
                .trusted_sequence()
                .expect_err("非规范序号必须被拒绝");
            assert_eq!(error.code(), ErrorCode::InvalidTrustedComment, "{comment}");
        }
    }

    #[test]
    fn trusted_comment_builder_matches_parser() {
        assert_eq!(
            build_trusted_comment(7).expect("合法序号"),
            "runba-market catalog sequence=7"
        );
        assert_eq!(
            build_trusted_comment(MAX_SEQUENCE)
                .expect("最大安全整数")
                .chars()
                .count(),
            TRUSTED_COMMENT_SEQUENCE_PREFIX.len() + 16
        );
        for sequence in [0, MAX_SEQUENCE + 1] {
            let error = build_trusted_comment(sequence).expect_err("越界序号必须被拒绝");
            assert_eq!(error.code(), ErrorCode::InvalidInput);
        }
    }

    #[test]
    fn key_id_display_uses_little_endian() {
        let mut key_id = [0u8; KEY_ID_BYTES];
        key_id.copy_from_slice(&[0x56, 0x47, 0x5a, 0xa7, 0x54, 0x63, 0x47, 0x4c]);
        assert_eq!(format_key_id(&key_id), "4C476354A75A4756");
    }
}
