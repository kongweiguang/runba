// @author kongweiguang

//! Runba 静态市场目录签名的宿主侧验证库，实现 P03m 冻结的字节契约。
//!
//! 本 crate 只做“消费”：解析签名文件与公钥文本、按宿主内置密钥环选键、验证 Ed25519 签名、
//! 读取受全局签名保护的目录序号、与宿主已保存的最后有效状态比较。它不签名、不读写文件、
//! 不管理私钥，也不校验目录 schema——目录结构仍以 `runba-contracts` 为准，这里只读取
//! `sequence` 一个字段，避免出现第二份目录定义。
//!
//! 验证顺序是契约的一部分（文档第 5 节），调用方不应重排：
//!
//! 1. 签名文件文本、行数、前缀、Base64、块长度、算法标签；
//! 2. 用签名块里的 key id 在预信任环中选键；
//! 3. 对目录原始字节做 Ed25519 验签；
//! 4. 对 `signature || trusted comment` 做全局验签；
//! 5. 解析 trusted comment 中的序号；
//! 6. 按密钥状态判定可用性（active / retired 上界 / revoked）；
//! 7. 解析目录：严格 UTF-8、无 BOM、JSON 对象、`sequence` 安全整数；
//! 8. 核对 trusted comment 序号与目录序号；
//! 9. 与本地保存的最后有效快照比较（回退、同序冲突、幂等）。
//!
//! 序号口径：目录 JSON 和 trusted comment 中的序号都必须是十进制正整数字面量（1..=2^53-1）。
//! `8.0`、`8e0`、`"8"`、前导零和越界值一律拒绝，发布侧也只签这种规范序号；本 crate 不提供
//! 从浮点或字符串“修正”序号的入口，避免两侧对同一份字节得出不同结论。
//!
//! 密码学原语全部来自成熟库：Ed25519 用 `ed25519-dalek`，SHA-256 用 `sha2`，Base64 用
//! `base64`。本 crate 不实现曲线运算、哈希或编码算法。字节布局与 minisign 纯 Ed25519
//! （legacy `Ed`）模式一致，dev-dependency `minisign-verify` 在测试中独立交叉验证，
//! 但运行时不依赖它对签名的合并校验，因为契约要求区分“文件签名失败”和“全局签名失败”。
//!
//! 非目标：P15 发布流水线、快照存储、目录 JSON 结构校验、界面提示和密钥分发。

#![forbid(unsafe_code)]
#![warn(missing_docs)]

mod crypto;
mod error;
mod format;
mod keyring;
mod snapshot;
mod text;

pub use crypto::{
    CatalogDigest, KEY_ID_BYTES, KeyId, PUBLIC_KEY_BYTES, SIGNATURE_BYTES, derive_key_id,
};
pub use error::{Error, ErrorCode};
pub use format::{
    PUBLIC_KEY_BLOB_BYTES, PublicKey, SIGNATURE_BLOB_BYTES, SignatureFile, build_trusted_comment,
    format_key_id,
};
pub use keyring::{KeyEntry, KeyRing, KeyStatus};
pub use snapshot::{
    AcceptRequest, AcceptedCatalog, CatalogState, VerifiedCatalog, accept_catalog_snapshot,
    verify_catalog_signature,
};

/// 固定签名文件名，发布侧与宿主侧都不得改名。
pub const SIGNATURE_FILE_NAME: &str = "catalog.json.minisig";

/// 纯 Ed25519 算法标签，与 minisign `Ed` 一致；`ED`（BLAKE2b 预哈希）不被接受。
pub const ALGORITHM: &str = "Ed";

/// 签名文件首行前缀。该行只用于展示，不受签名保护。
pub const UNTRUSTED_COMMENT_PREFIX: &str = "untrusted comment: ";

/// 签名文件第三行前缀。
pub const TRUSTED_COMMENT_PREFIX: &str = "trusted comment: ";

/// 写入方固定的 untrusted comment。读取方不做信任判断。
pub const DEFAULT_UNTRUSTED_COMMENT: &str = "Runba market catalog signature";

/// trusted comment 的 Runba 语法前缀，后接规范十进制序号。
pub const TRUSTED_COMMENT_SEQUENCE_PREFIX: &str = "runba-market catalog sequence=";

/// 目录字节上限。上限只用于避免无界内存，正常目录远小于该值。
pub const MAX_CATALOG_BYTES: usize = 32 * 1024 * 1024;

/// 签名文件上限，正常文件约 289 字节。
pub const MAX_SIGNATURE_FILE_BYTES: usize = 16 * 1024;

/// 单行注释上限，避免构造超长行拖垮展示或日志。
pub const MAX_COMMENT_BYTES: usize = 512;

/// 公钥文本上限；两行 `.pub` 实际约 120 字节。
pub const MAX_PUBLIC_KEY_TEXT_BYTES: usize = 4096;

/// 序号上限，与 JSON 安全整数一致（2^53-1）。
///
/// 为什么不用 `u64::MAX`：序号同时出现在 JSON 与 trusted comment 中，其他实现（JavaScript、
/// 数据库数值列）可能只有双精度整数，超过该值会被静默舍入；提前拒绝比事后比较出错更安全。
pub const MAX_SEQUENCE: u64 = 9_007_199_254_740_991;
