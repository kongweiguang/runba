// @author kongweiguang

//! 验签、信任判定与序号单调性。
//!
//! 这里实现契约第 5 节的完整顺序。顺序不是实现细节：序号只在两种签名都通过后才读取，
//! 未认证的文本不参与回退判断，也不写入“目录已更新”之类的结论。函数注释标出每一步对应
//! 的错误码，改动顺序时必须同步契约文档。

use serde_json::Value;

use crate::MAX_CATALOG_BYTES;
use crate::crypto::{
    CatalogDigest, KeyId, PUBLIC_KEY_BYTES, digest_catalog, format_digest, parse_digest_hex,
    verify_ed25519,
};
use crate::error::{Error, ErrorCode};
use crate::format::{PublicKey, SignatureFile, format_key_id};
use crate::keyring::KeyRing;
use crate::text::check_sequence;

/// 宿主保存的“最后有效目录”状态。
///
/// 字段私有是为了保证任何实例都已经通过序号范围与小写十六进制校验；宿主从数据库读出的
/// 损坏状态必须经 `from_hex` 失败后进入恢复流程，不能当成“首次安装”而放行回退目录。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct CatalogState {
    last_sequence: u64,
    last_digest: CatalogDigest,
}

impl CatalogState {
    /// 用已算好的序号与摘要构造状态。
    pub fn new(last_sequence: u64, last_digest: CatalogDigest) -> Result<Self, Error> {
        check_sequence(last_sequence, ErrorCode::InvalidState, "state.lastSequence")?;
        Ok(Self {
            last_sequence,
            last_digest,
        })
    }

    /// 从宿主持久化的两个字段还原状态。
    ///
    /// 只要求 `lastSequence` 与 `lastDigest` 两个字段，其他诊断字段由宿主自行保存：契约把它
    /// 定义为“比较只看这两个字段”，在这里加字段会锁死宿主扩展诊断的能力。
    pub fn from_hex(last_sequence: u64, last_digest_hex: &str) -> Result<Self, Error> {
        check_sequence(last_sequence, ErrorCode::InvalidState, "state.lastSequence")?;
        let last_digest = parse_digest_hex(last_digest_hex).ok_or_else(|| {
            Error::new(
                ErrorCode::InvalidState,
                "state.lastDigest 必须是 64 位小写 SHA-256 十六进制",
            )
        })?;
        Ok(Self {
            last_sequence,
            last_digest,
        })
    }

    /// 已保存的目录序号。
    pub fn last_sequence(&self) -> u64 {
        self.last_sequence
    }

    /// 已保存目录字节的摘要。
    pub fn last_digest(&self) -> CatalogDigest {
        self.last_digest
    }

    /// 摘要的小写十六进制形式，用于落库。
    pub fn last_digest_hex(&self) -> String {
        format_digest(&self.last_digest)
    }
}

/// 已通过签名、全局签名、序号与目录一致性检查的目录快照。
#[derive(Clone, Debug, PartialEq)]
pub struct VerifiedCatalog {
    catalog: Value,
    sequence: u64,
    digest: CatalogDigest,
    key_id: KeyId,
    trusted_comment: String,
}

impl VerifiedCatalog {
    /// 解析后的目录 JSON。
    ///
    /// 只保证是 JSON 对象且 `sequence` 合法；其余字段的结构由 `runba-contracts` 校验，
    /// 本 crate 不复制目录 schema。
    pub fn catalog(&self) -> &Value {
        &self.catalog
    }

    /// 已交叉核对过的目录序号。
    pub fn sequence(&self) -> u64 {
        self.sequence
    }

    /// 签名实际覆盖的目录字节摘要。
    pub fn digest(&self) -> CatalogDigest {
        self.digest
    }

    /// 摘要的小写十六进制形式。
    pub fn digest_hex(&self) -> String {
        format_digest(&self.digest)
    }

    /// 签发该快照的 key id，磁盘序。
    pub fn key_id(&self) -> KeyId {
        self.key_id
    }

    /// 签发该快照的 key id，展示序。
    pub fn key_id_hex(&self) -> String {
        format_key_id(&self.key_id)
    }

    /// 受全局签名保护的注释原文，便于宿主记录“序号来自哪里”。
    pub fn trusted_comment(&self) -> &str {
        &self.trusted_comment
    }

    /// 取出目录 JSON，避免调用方为了长期持有再复制一份。
    pub fn into_catalog(self) -> Value {
        self.catalog
    }
}

/// `accept_catalog_snapshot` 的输入。
///
/// 用结构体而不是五个位置参数：字段名把“哪个是字节、哪个是文本、哪个是宿主状态”写清楚，
/// 后续增加诊断参数也不会让调用点静默错位。
pub struct AcceptRequest<'a> {
    /// `catalog.json` 的原始字节，签名覆盖的就是这些字节。
    pub catalog_bytes: &'a [u8],
    /// `catalog.json.minisig` 的文本。
    pub signature_text: &'a str,
    /// 宿主内置的预信任密钥环。
    pub key_ring: &'a KeyRing,
    /// 已保存的最后有效状态；首次使用传 `None`。
    pub state: Option<&'a CatalogState>,
}

/// 接受一份目录快照后的结果。
#[derive(Clone, Debug, PartialEq)]
pub struct AcceptedCatalog {
    /// 已验证的快照。
    pub snapshot: VerifiedCatalog,
    /// 是否为“同序同字节”的重复接受；此时宿主无需写状态。
    pub idempotent: bool,
    /// 应落库的状态；幂等时等于传入状态。
    pub next_state: CatalogState,
}

/// 用单把已知公钥验证目录快照，不做单调性判断。
///
/// 对应契约第 5 节的第 1-5、7-8 步，供发布侧回读和只关心“这份快照是否由该键签发”的
/// 调用方使用。信任判断和回退判断需要宿主密钥环与持久状态，由 `accept_catalog_snapshot`
/// 负责；调用方不要用本函数绕过密钥状态检查。
pub fn verify_catalog_signature(
    catalog_bytes: &[u8],
    signature_text: &str,
    public_key: &PublicKey,
) -> Result<VerifiedCatalog, Error> {
    // 第 0 步：字节本身是否可用。空输入永远无法形成目录，上限只防止无界内存。
    check_catalog_bytes(catalog_bytes)?;
    // 第 1 步：格式。任何字段问题都在此暴露，不进入密码学计算。
    let file = SignatureFile::parse(signature_text)?;
    // 第 2 步（单键等价物）：签名块 key id 必须等于公钥派生值。
    if file.key_id != public_key.key_id() {
        return Err(Error::new(
            ErrorCode::KeyIdMismatch,
            format!(
                "签名文件 key id {} 与公钥 key id {} 不一致",
                file.key_id_hex(),
                public_key.key_id_hex()
            ),
        ));
    }
    // 第 3-4 步：文件签名与全局签名分开报错，恢复动作不同。
    verify_signed_messages(catalog_bytes, &file, public_key.bytes())?;
    // 第 5 步：两种签名都通过后，序号文本才可信。
    let sequence = file.trusted_sequence()?;
    // 第 7-8 步：解析目录并核对两个序号来源。
    let (catalog, catalog_sequence) = parse_catalog(catalog_bytes)?;
    ensure_sequence_agrees(sequence, catalog_sequence)?;
    Ok(VerifiedCatalog {
        catalog,
        sequence,
        digest: digest_catalog(catalog_bytes),
        key_id: file.key_id,
        trusted_comment: file.trusted_comment,
    })
}

/// 接受一份目录快照：验签、查信任、读序号、与已保存状态比较。
///
/// 为什么把 `idempotent` 单独返回：条件 GET、断网重试和重复回读都会遇到“同序同字节”，
/// 这属于成功而不是“目录未变”的错误，宿主只需刷新展示、不写新状态。同序不同字节则必然是
/// 发布事故或替换攻击，必须拒绝并保留旧快照。状态损坏时调用方应在 `from_hex` 处失败，
/// 而不是传 `None` 让回退目录通过。
pub fn accept_catalog_snapshot(request: AcceptRequest<'_>) -> Result<AcceptedCatalog, Error> {
    check_catalog_bytes(request.catalog_bytes)?;
    let file = SignatureFile::parse(request.signature_text)?;
    // 第 2 步：先用 key id 选键，未知/撤销键都能尽早失败，不必为其执行椭圆曲线验签。
    let entry = request.key_ring.find(&file.key_id)?;
    // 第 3-4 步：文件签名与全局签名。
    verify_signed_messages(request.catalog_bytes, &file, entry.public_key().bytes())?;
    // 第 5 步：两种签名都通过后读取序号。
    let sequence = file.trusted_sequence()?;
    // 第 6 步：按密钥状态判定可用性，早于目录解析，撤销键不消耗 JSON 解析。
    entry.assert_usable(sequence)?;
    // 第 7-8 步：目录结构与序号一致性。
    let (catalog, catalog_sequence) = parse_catalog(request.catalog_bytes)?;
    ensure_sequence_agrees(sequence, catalog_sequence)?;
    let digest = digest_catalog(request.catalog_bytes);
    let snapshot = VerifiedCatalog {
        catalog,
        sequence,
        digest,
        key_id: file.key_id,
        trusted_comment: file.trusted_comment,
    };
    // 第 9 步：单调性。回退与替换是两类事故，分别报告，便于宿主决定是否告警。
    if let Some(previous) = request.state {
        if sequence < previous.last_sequence() {
            return Err(Error::new(
                ErrorCode::SequenceRollback,
                format!(
                    "目录序号 {sequence} 低于已保存序号 {}",
                    previous.last_sequence()
                ),
            ));
        }
        if sequence == previous.last_sequence() {
            if digest != previous.last_digest() {
                return Err(Error::new(
                    ErrorCode::SequenceConflict,
                    format!("同序号 {sequence} 出现不同目录字节"),
                ));
            }
            return Ok(AcceptedCatalog {
                snapshot,
                idempotent: true,
                next_state: *previous,
            });
        }
    }
    Ok(AcceptedCatalog {
        snapshot,
        idempotent: false,
        next_state: CatalogState {
            last_sequence: sequence,
            last_digest: digest,
        },
    })
}

/// 校验目录字节是否可进入验证流程。
fn check_catalog_bytes(catalog_bytes: &[u8]) -> Result<(), Error> {
    if catalog_bytes.is_empty() {
        return Err(Error::new(ErrorCode::InvalidInput, "catalogBytes 为空"));
    }
    if catalog_bytes.len() > MAX_CATALOG_BYTES {
        return Err(Error::new(
            ErrorCode::InvalidInput,
            format!("catalogBytes 超过 {MAX_CATALOG_BYTES} 字节上限"),
        ));
    }
    Ok(())
}

/// 依次校验文件签名与全局签名，返回对应的稳定错误码。
///
/// 全局签名消息是“文件签名 64 字节 || trusted comment 文本”，不含算法标签、key id、行前缀
/// 和结尾换行。把两段校验放在一处，可以保证任何调用路径都同时验证两者，不会只验文件签名
/// 就把注释里的序号当真。
fn verify_signed_messages(
    catalog_bytes: &[u8],
    file: &SignatureFile,
    public_key: &[u8; PUBLIC_KEY_BYTES],
) -> Result<(), Error> {
    if !verify_ed25519(public_key, catalog_bytes, &file.signature) {
        return Err(Error::new(
            ErrorCode::InvalidSignature,
            "目录字节与签名不匹配",
        ));
    }
    let mut global_message = Vec::with_capacity(file.signature.len() + file.trusted_comment.len());
    global_message.extend_from_slice(&file.signature);
    global_message.extend_from_slice(file.trusted_comment.as_bytes());
    if !verify_ed25519(public_key, &global_message, &file.global_signature) {
        return Err(Error::new(
            ErrorCode::InvalidGlobalSignature,
            "trusted comment 与全局签名不匹配",
        ));
    }
    Ok(())
}

/// 解析已验签的目录字节，只读取 `sequence`。
///
/// 使用 `serde_json` 而不是为目录写第二套结构体：目录 schema 的唯一来源是
/// `runba-contracts`，这里多定义一个字段就可能与它漂移。严格 UTF-8、无 BOM、顶层对象和
/// 安全整数四项检查是契约要求，其余结构留给后续 schema 校验。
///
/// 序号只接受 JSON 十进制正整数字面量：`serde_json` 把 `8.0`、`8e0` 解析成浮点，`as_u64`
/// 返回 `None`，因此与发布侧“只签规范序号”的口径一致；这里不做四舍五入或字符串转换。
fn parse_catalog(catalog_bytes: &[u8]) -> Result<(Value, u64), Error> {
    if catalog_bytes.starts_with(&[0xef, 0xbb, 0xbf]) {
        return Err(Error::new(ErrorCode::InvalidCatalog, "目录不得包含 BOM"));
    }
    let text = std::str::from_utf8(catalog_bytes)
        .map_err(|_| Error::new(ErrorCode::InvalidCatalog, "目录不是合法 UTF-8"))?;
    let catalog: Value = serde_json::from_str(text).map_err(|error| {
        Error::new(
            ErrorCode::InvalidCatalog,
            format!("目录不是合法 JSON：{error}"),
        )
    })?;
    let Value::Object(object) = catalog else {
        return Err(Error::new(
            ErrorCode::InvalidCatalog,
            "目录顶层必须是 JSON 对象",
        ));
    };
    let Some(sequence_value) = object.get("sequence") else {
        return Err(Error::new(ErrorCode::InvalidSequence, "目录缺少 sequence"));
    };
    let Some(sequence) = sequence_value.as_u64() else {
        return Err(Error::new(
            ErrorCode::InvalidSequence,
            "catalog.sequence 必须是整数",
        ));
    };
    let sequence = check_sequence(sequence, ErrorCode::InvalidSequence, "catalog.sequence")?;
    Ok((Value::Object(object), sequence))
}

/// 构造“注释序号与目录序号不一致”的错误。
fn sequence_mismatch(trusted_sequence: u64, catalog_sequence: u64) -> Error {
    Error::new(
        ErrorCode::SequenceMismatch,
        format!("trusted comment 序号 {trusted_sequence} 与目录序号 {catalog_sequence} 不一致"),
    )
}

/// 核对 trusted comment 序号与目录序号。
///
/// 单独成函数，是为了让两条公开路径共用同一处比较，并让“序号不一致”分支有一个不依赖签名的
/// 单元测试：按照新的发布口径，合法签名不会再覆盖这种样本，集成测试无法从外部构造它。
fn ensure_sequence_agrees(trusted_sequence: u64, catalog_sequence: u64) -> Result<(), Error> {
    if trusted_sequence == catalog_sequence {
        Ok(())
    } else {
        Err(sequence_mismatch(trusted_sequence, catalog_sequence))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::MAX_SEQUENCE;

    /// 断言错误码；单元测试不依赖 tests/support 的集成测试工具。
    fn assert_code<T>(result: Result<T, Error>, expected: ErrorCode) {
        match result {
            Ok(_) => panic!("期望 {expected}，实际解析成功"),
            Err(error) => assert_eq!(error.code(), expected, "{error}"),
        }
    }

    #[test]
    fn catalog_sequence_must_be_a_canonical_decimal_integer() {
        assert_eq!(parse_catalog(br#"{"sequence":8}"#).expect("规范序号").1, 8);
        assert_eq!(
            parse_catalog(format!("{{\"sequence\":{MAX_SEQUENCE}}}").as_bytes())
                .expect("安全整数上界")
                .1,
            MAX_SEQUENCE
        );

        let mut bom = vec![0xef, 0xbb, 0xbf];
        bom.extend_from_slice(br#"{"sequence":1}"#);

        let cases: [(&[u8], ErrorCode); 12] = [
            (b"not a json", ErrorCode::InvalidCatalog),
            (br#"[{"sequence":1}]"#, ErrorCode::InvalidCatalog),
            (bom.as_slice(), ErrorCode::InvalidCatalog),
            (
                b"{\"sequence\":1,\"name\":\"\xff\"}",
                ErrorCode::InvalidCatalog,
            ),
            (br#"{"schemaVersion":1}"#, ErrorCode::InvalidSequence),
            (br#"{"sequence":"8"}"#, ErrorCode::InvalidSequence),
            (br#"{"sequence":0}"#, ErrorCode::InvalidSequence),
            (br#"{"sequence":-1}"#, ErrorCode::InvalidSequence),
            (br#"{"sequence":1.5}"#, ErrorCode::InvalidSequence),
            (br#"{"sequence":8.0}"#, ErrorCode::InvalidSequence),
            (br#"{"sequence":8e0}"#, ErrorCode::InvalidSequence),
            (
                br#"{"sequence":9007199254740992}"#,
                ErrorCode::InvalidSequence,
            ),
        ];
        for (bytes, expected) in cases {
            assert_code(parse_catalog(bytes), expected);
        }
    }

    #[test]
    fn trusted_and_catalog_sequences_must_match() {
        assert!(ensure_sequence_agrees(7, 7).is_ok());
        assert_code(ensure_sequence_agrees(7, 8), ErrorCode::SequenceMismatch);
        assert_code(ensure_sequence_agrees(8, 7), ErrorCode::SequenceMismatch);
    }
}
