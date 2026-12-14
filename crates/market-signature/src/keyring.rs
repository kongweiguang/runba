// @author kongweiguang

//! 宿主内置预信任密钥环：轮换、撤销与 retired 上界。
//!
//! 信任来源只能是宿主版本内置的密钥环（或独立的、同样受信的撤销清单），不能读目录自带的
//! 公钥字段：让目录携带“自己的公钥”等于取消签名。本模块只表达状态与判定规则，不实现
//! 密钥分发，也不触碰私钥。

use crate::crypto::KeyId;
use crate::error::{Error, ErrorCode};
use crate::format::{PublicKey, format_key_id};
use crate::text::check_sequence;

/// 密钥在宿主信任表里的状态。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum KeyStatus {
    /// 可用于任意新序号；同一环内允许存在多个 active 键（并行发布或过渡期）。
    Active,
    /// 只接受不超过上界的历史快照，用于平滑轮换。
    Retired,
    /// 任何序号都拒绝，即使签名有效，因为私钥可能已泄露。
    Revoked,
}

/// 预信任密钥环条目。
///
/// 不保存“声明的 key id”：它由公钥派生，额外存一份只会产生覆盖派生值的诱惑。上界只对
/// retired 有意义，其余状态带上界会让“什么时候失效”出现两种解释，构造时直接拒绝。
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct KeyEntry {
    public_key: PublicKey,
    status: KeyStatus,
    accepted_up_to: Option<u64>,
}

impl KeyEntry {
    /// 用公钥与状态构造条目，并校验状态与上界的组合。
    pub fn new(
        public_key: PublicKey,
        status: KeyStatus,
        accepted_up_to: Option<u64>,
    ) -> Result<Self, Error> {
        match (status, accepted_up_to) {
            (KeyStatus::Retired, Some(sequence)) => {
                check_sequence(sequence, ErrorCode::InvalidKeyring, "acceptedUpToSequence")?;
            }
            (KeyStatus::Retired, None) => {
                return Err(Error::new(
                    ErrorCode::InvalidKeyring,
                    "retired 键必须声明 acceptedUpToSequence",
                ));
            }
            (KeyStatus::Active | KeyStatus::Revoked, Some(_)) => {
                return Err(Error::new(
                    ErrorCode::InvalidKeyring,
                    "只有 retired 键可以声明 acceptedUpToSequence",
                ));
            }
            (KeyStatus::Active | KeyStatus::Revoked, None) => {}
        }
        Ok(Self {
            public_key,
            status,
            accepted_up_to,
        })
    }

    /// 从公钥文本构造 active 条目。宿主内置密钥通常以 `.pub` 文本形式随版本编译进来。
    pub fn active(public_key_text: &str) -> Result<Self, Error> {
        Self::from_text(public_key_text, KeyStatus::Active, None)
    }

    /// 从公钥文本构造 retired 条目，上界取旧键最后签发的序号。
    pub fn retired(public_key_text: &str, accepted_up_to: u64) -> Result<Self, Error> {
        Self::from_text(public_key_text, KeyStatus::Retired, Some(accepted_up_to))
    }

    /// 从公钥文本构造 revoked 条目。
    pub fn revoked(public_key_text: &str) -> Result<Self, Error> {
        Self::from_text(public_key_text, KeyStatus::Revoked, None)
    }

    /// 文本构造的共用实现，保证三条路径走同一套状态校验。
    fn from_text(
        public_key_text: &str,
        status: KeyStatus,
        accepted_up_to: Option<u64>,
    ) -> Result<Self, Error> {
        Self::new(PublicKey::parse(public_key_text)?, status, accepted_up_to)
    }

    /// 条目持有的公钥。
    pub fn public_key(&self) -> &PublicKey {
        &self.public_key
    }

    /// 派生 key id，磁盘序。
    pub fn key_id(&self) -> KeyId {
        self.public_key.key_id()
    }

    /// 展示序 key id。
    pub fn key_id_hex(&self) -> String {
        self.public_key.key_id_hex()
    }

    /// 密钥状态。
    pub fn status(&self) -> KeyStatus {
        self.status
    }

    /// retired 键的可用序号上界；其他状态为 `None`。
    pub fn accepted_up_to(&self) -> Option<u64> {
        self.accepted_up_to
    }

    /// 验签通过后判定该键是否仍可用于这个序号。
    ///
    /// 必须是“验签通过之后”：撤销与轮换的判断依赖受全局签名保护的序号，用未认证的文本
    /// 提前判定会让攻击者通过改注释影响结论。契约把它排在第 6 步，晚于两种签名校验。
    pub fn assert_usable(&self, sequence: u64) -> Result<(), Error> {
        match self.status {
            KeyStatus::Revoked => Err(Error::new(
                ErrorCode::RevokedKey,
                format!("签名密钥 {} 已撤销", self.key_id_hex()),
            )),
            KeyStatus::Retired => {
                let accepted_up_to = self.accepted_up_to.expect("构造时已保证 retired 键带上界");
                if sequence > accepted_up_to {
                    return Err(Error::new(
                        ErrorCode::RetiredKey,
                        format!(
                            "签名密钥 {} 已轮换，只能验证序号不超过 {accepted_up_to} 的快照",
                            self.key_id_hex()
                        ),
                    ));
                }
                Ok(())
            }
            KeyStatus::Active => Ok(()),
        }
    }
}

/// 宿主内置的预信任密钥环。
///
/// 用线性查找而不是哈希表：内置密钥通常只有个位数，线性扫描的常数更小，且遍历顺序稳定，
/// 重复项诊断和日志输出不会因哈希顺序变化。重复 key id 在构造期就拒绝，避免“同名键不同
/// 状态”让判定随查询顺序漂移。
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct KeyRing {
    entries: Vec<KeyEntry>,
}

impl KeyRing {
    /// 构造密钥环：必须非空，且 key id 不得重复。
    pub fn new(entries: Vec<KeyEntry>) -> Result<Self, Error> {
        if entries.is_empty() {
            return Err(Error::new(ErrorCode::InvalidKeyring, "密钥环不能为空"));
        }
        for (index, entry) in entries.iter().enumerate() {
            if entries[..index]
                .iter()
                .any(|other| other.key_id() == entry.key_id())
            {
                return Err(Error::new(
                    ErrorCode::InvalidKeyring,
                    format!("密钥环存在重复 key id {}", entry.key_id_hex()),
                ));
            }
        }
        Ok(Self { entries })
    }

    /// 全部条目，顺序与构造时一致。
    pub fn entries(&self) -> &[KeyEntry] {
        &self.entries
    }

    /// 按 key id 选键；未知键直接拒绝，不用“最相近的键”尝试验签。
    pub fn find(&self, key_id: &KeyId) -> Result<&KeyEntry, Error> {
        self.entries
            .iter()
            .find(|entry| entry.key_id() == *key_id)
            .ok_or_else(|| {
                Error::new(
                    ErrorCode::UnknownKey,
                    format!(
                        "签名使用的 key id {} 不在预信任集合中",
                        format_key_id(key_id)
                    ),
                )
            })
    }
}
