// @author kongweiguang

//! 稳定错误码与错误类型。

use std::fmt;

/// 契约定义的稳定错误码（P03m 第 6 节）。
///
/// 只覆盖消费侧：发布侧的 `INVALID_PRIVATE_KEY`、`INVALID_SEED` 不在这里出现，因为宿主不接触
/// 私钥；把签名专用码放进验证库，会让人误以为这里能签名。宿主按码分支决定丢弃快照、提示
/// 升级宿主还是进入恢复流程，不要用消息文案做判断。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ErrorCode {
    /// 字节、序号或注释参数不合法，调用方需修正参数。
    InvalidInput,
    /// 公钥文本、长度、算法标签或 key id 派生值与契约不符。
    InvalidPublicKey,
    /// 签名文件行数、前缀、Base64、长度或字符集错误。
    InvalidSignatureFile,
    /// trusted comment 缺少 Runba 序号前缀或序号不规范。
    InvalidTrustedComment,
    /// 算法标签不是纯 Ed25519 的 `Ed`。
    UnsupportedAlgorithm,
    /// 签名块 key id 与所用公钥的派生 key id 不一致。
    KeyIdMismatch,
    /// 目录字节与文件签名不符。
    InvalidSignature,
    /// trusted comment 被改或键不对，全局签名不成立。
    InvalidGlobalSignature,
    /// 目录不是合法 UTF-8、含 BOM、不是 JSON 对象。
    InvalidCatalog,
    /// 目录序号缺失、非整数或越界。
    InvalidSequence,
    /// trusted comment 序号与目录序号不一致。
    SequenceMismatch,
    /// 目录序号低于已保存的最后有效序号。
    SequenceRollback,
    /// 相同序号出现不同目录字节。
    SequenceConflict,
    /// 宿主保存的最后有效状态损坏。
    InvalidState,
    /// 密钥环重复、为空或状态与上界配置错误。
    InvalidKeyring,
    /// 签名使用的键不在预信任集合中。
    UnknownKey,
    /// 密钥已轮换，序号超过其可用上界。
    RetiredKey,
    /// 密钥已撤销，任何序号都拒绝。
    RevokedKey,
}

impl ErrorCode {
    /// 契约里的字符串码。
    ///
    /// 用编译期常量而不是 `format!` 生成，保证日志、告警和测试断言使用同一种写法；宿主可以
    /// 直接把它写进结构化日志，不需要再维护一份枚举到字符串的映射。
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::InvalidInput => "INVALID_INPUT",
            Self::InvalidPublicKey => "INVALID_PUBLIC_KEY",
            Self::InvalidSignatureFile => "INVALID_SIGNATURE_FILE",
            Self::InvalidTrustedComment => "INVALID_TRUSTED_COMMENT",
            Self::UnsupportedAlgorithm => "UNSUPPORTED_ALGORITHM",
            Self::KeyIdMismatch => "KEY_ID_MISMATCH",
            Self::InvalidSignature => "INVALID_SIGNATURE",
            Self::InvalidGlobalSignature => "INVALID_GLOBAL_SIGNATURE",
            Self::InvalidCatalog => "INVALID_CATALOG",
            Self::InvalidSequence => "INVALID_SEQUENCE",
            Self::SequenceMismatch => "SEQUENCE_MISMATCH",
            Self::SequenceRollback => "SEQUENCE_ROLLBACK",
            Self::SequenceConflict => "SEQUENCE_CONFLICT",
            Self::InvalidState => "INVALID_STATE",
            Self::InvalidKeyring => "INVALID_KEYRING",
            Self::UnknownKey => "UNKNOWN_KEY",
            Self::RetiredKey => "RETIRED_KEY",
            Self::RevokedKey => "REVOKED_KEY",
        }
    }
}

impl fmt::Display for ErrorCode {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.as_str())
    }
}

/// 带错误码的失败。
///
/// 为什么不用 `io::Error` 或字符串错误：三类原因需要不同恢复动作——不可信数据直接丢弃、
/// 宿主内置配置错误要提示修复、本地状态损坏要进入恢复流程——而文案会随语言和措辞变化。
/// 码与可读消息分开存放，使程序判断不依赖字符串匹配。
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Error {
    code: ErrorCode,
    message: String,
}

impl Error {
    /// 构造错误。`message` 面向诊断和日志，不作为程序判断依据。
    pub fn new(code: ErrorCode, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
        }
    }

    /// 稳定错误码。
    pub fn code(&self) -> ErrorCode {
        self.code
    }

    /// 面向人的诊断消息，可能包含 key id、序号和上限等上下文。
    pub fn message(&self) -> &str {
        &self.message
    }
}

impl fmt::Display for Error {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "{}: {}", self.code, self.message)
    }
}

impl std::error::Error for Error {}
