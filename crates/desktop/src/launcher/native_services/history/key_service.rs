// @author kongweiguang

//! P20k 系统密钥与认证加密后端。
//!
//! 生产实现通过 `keyring` 把 32 字节随机历史密钥存入平台凭据库（Windows 凭据管理器、
//! macOS 钥匙串、Linux Secret Service），再使用成熟 XChaCha20-Poly1305 对历史明文
//! 做带 AAD 的认证加密。密钥读取或保存失败、凭据内容损坏时只让 P20h 回退为会话
//! 内存模式并返回明确提示，绝不自造加密算法或在无密钥时写明文文件。

use std::sync::{Arc, Mutex, MutexGuard};

use chacha20poly1305::aead::{Aead, KeyInit, Payload};
use chacha20poly1305::{Key, XChaCha20Poly1305, XNonce};
use runba_contracts::ErrorCode;
use runba_nsh_runtime::{HostServiceError, HostServiceResult};
use runba_plugin_host::{ClipboardHistoryKeyService, ClipboardHistoryKeyStatus};
use zeroize::{Zeroize, Zeroizing};

/// 历史主密钥长度与 XChaCha20-Poly1305 扩展随机数长度。
const KEY_LENGTH: usize = 32;
const NONCE_LENGTH: usize = 24;
const TAG_LENGTH: usize = 16;
/// 密文信封版本；未来轮换格式时旧版本可明确拒绝而不是误读。
const SEAL_VERSION: u8 = 1;
/// 单次加密明文上限；远高于正常历史文件，只防异常调用占满内存。
const MAX_SEAL_PLAINTEXT_BYTES: usize = 256 * 1024 * 1024;
/// 系统凭据库中的服务名与账号名；只定位密钥，不包含用户数据。
const KEYRING_SERVICE: &str = "Runba.ClipboardHistory";
const KEYRING_ACCOUNT: &str = "history-key-v1";

const KEY_UNAVAILABLE_NOTICE: &str = "系统密钥服务不可用，剪贴板历史仅保留在本次会话";
const KEY_INVALID_NOTICE: &str = "系统密钥格式无效，剪贴板历史仅保留在本次会话";

/// 凭据库或随机源失败标记；不携带平台错误详情，避免把密钥环境信息带进状态。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct KeyOperationError;

/// 系统凭据库端口；抽象出来让测试只使用内存替身，绝不读写真实用户密钥。
pub trait HistoryCredentialVault: Send + Sync {
    /// 读取已有密钥；`Ok(None)` 表示凭据库可用但尚未创建密钥，`Err` 表示不可用。
    fn load_secret(&self) -> Result<Option<Vec<u8>>, KeyOperationError>;

    /// 保存新建密钥；失败时上层只能保留会话模式，不能假称持久化成功。
    fn store_secret(&self, secret: &[u8]) -> Result<(), KeyOperationError>;
}

/// 平台凭据库实现；只在 `status`/`seal`/`open` 被调用时访问系统凭据管理器。
struct SystemCredentialVault;

impl HistoryCredentialVault for SystemCredentialVault {
    /// 通过 keyring 读取原始密钥字节；未创建密钥视为可继续初始化，不代表故障。
    fn load_secret(&self) -> Result<Option<Vec<u8>>, KeyOperationError> {
        let entry =
            keyring::Entry::new(KEYRING_SERVICE, KEYRING_ACCOUNT).map_err(|_| KeyOperationError)?;
        match entry.get_secret() {
            Ok(secret) => Ok(Some(secret)),
            Err(keyring::Error::NoEntry) => Ok(None),
            Err(_) => Err(KeyOperationError),
        }
    }

    /// 将 32 字节密钥写入平台凭据库；任何系统拒绝都统一向上报不可用。
    fn store_secret(&self, secret: &[u8]) -> Result<(), KeyOperationError> {
        let entry =
            keyring::Entry::new(KEYRING_SERVICE, KEYRING_ACCOUNT).map_err(|_| KeyOperationError)?;
        entry.set_secret(secret).map_err(|_| KeyOperationError)
    }
}

/// 随机字节源端口；测试注入确定性替身，生产使用系统安全随机数。
pub trait KeyRandomSource: Send + Sync {
    /// 填充给定缓冲区；失败时拒绝创建密钥和 nonce，不使用时间或自造 PRNG 兜底。
    fn fill_bytes(&self, buffer: &mut [u8]) -> Result<(), KeyOperationError>;
}

/// 生产随机源：直接调用调用系统 CSPRNG 的 `getrandom`。
struct OsKeyRandom;

impl KeyRandomSource for OsKeyRandom {
    /// 调用操作系统安全随机源；失败返回错误让加密/密钥创建失败而不是降低安全性。
    fn fill_bytes(&self, buffer: &mut [u8]) -> Result<(), KeyOperationError> {
        getrandom::fill(buffer).map_err(|_| KeyOperationError)
    }
}

/// 平台密钥服务；缓存已读取/创建的密钥并串行化首次访问。
pub struct NativeClipboardHistoryKeyService {
    vault: Arc<dyn HistoryCredentialVault>,
    random: Arc<dyn KeyRandomSource>,
    key_cache: Mutex<Option<Zeroizing<[u8; KEY_LENGTH]>>>,
}

impl std::fmt::Debug for NativeClipboardHistoryKeyService {
    /// 只输出服务类型，不打印缓存密钥、凭据库名称或错误细节。
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("NativeClipboardHistoryKeyService")
    }
}

impl NativeClipboardHistoryKeyService {
    /// 构造生产密钥服务；不访问凭据库，首次 status/seal/open 才按需读取或创建密钥。
    pub fn new() -> Self {
        Self::with_vault_and_random(Arc::new(SystemCredentialVault), Arc::new(OsKeyRandom))
    }

    /// 使用显式凭据库与随机源构造，供隔离测试验证加密、持久化重载与故障回退。
    pub fn with_vault_and_random(
        vault: Arc<dyn HistoryCredentialVault>,
        random: Arc<dyn KeyRandomSource>,
    ) -> Self {
        Self {
            vault,
            random,
            key_cache: Mutex::new(None),
        }
    }

    /// 读取缓存密钥副本；返回 `Zeroizing` 让副本离开作用域自动清零。
    fn cached_key(&self) -> Option<Zeroizing<[u8; KEY_LENGTH]>> {
        lock_cache(&self.key_cache)
            .as_ref()
            .map(|key| Zeroizing::new(**key))
    }

    /// 从凭据库加载已有密钥；格式错误时明确失败且不覆盖损坏凭据。
    fn load_existing_key(&self) -> HostServiceResult<Zeroizing<[u8; KEY_LENGTH]>> {
        if let Some(key) = self.cached_key() {
            return Ok(key);
        }
        let mut cache = lock_cache(&self.key_cache);
        if let Some(key) = cache.as_ref() {
            return Ok(Zeroizing::new(**key));
        }
        match self.vault.load_secret() {
            Ok(Some(mut bytes)) => {
                if bytes.len() != KEY_LENGTH {
                    bytes.zeroize();
                    return Err(HostServiceError::new(
                        ErrorCode::Unavailable,
                        "系统密钥格式无效，本次仅保留会话数据",
                    ));
                }
                let mut key = [0u8; KEY_LENGTH];
                key.copy_from_slice(&bytes);
                bytes.zeroize();
                let key = Zeroizing::new(key);
                *cache = Some(Zeroizing::new(*key));
                Ok(key)
            }
            Ok(None) => Err(HostServiceError::new(
                ErrorCode::NotFound,
                "系统密钥尚未创建，无法解密剪贴板历史",
            )),
            Err(KeyOperationError) => Err(HostServiceError::new(
                ErrorCode::Unavailable,
                "系统密钥服务不可用，本次仅保留会话数据",
            )),
        }
    }

    /// 为加密取得密钥：已有则加载，不存在则生成并写入凭据库后才缓存使用。
    fn ensure_key_for_seal(&self) -> HostServiceResult<Zeroizing<[u8; KEY_LENGTH]>> {
        if let Some(key) = self.cached_key() {
            return Ok(key);
        }
        let mut cache = lock_cache(&self.key_cache);
        if let Some(key) = cache.as_ref() {
            return Ok(Zeroizing::new(**key));
        }
        match self.vault.load_secret() {
            Ok(Some(mut bytes)) => {
                if bytes.len() != KEY_LENGTH {
                    bytes.zeroize();
                    return Err(HostServiceError::new(
                        ErrorCode::Unavailable,
                        "系统密钥格式无效，本次仅保留会话数据",
                    ));
                }
                let mut key = [0u8; KEY_LENGTH];
                key.copy_from_slice(&bytes);
                bytes.zeroize();
                let key = Zeroizing::new(key);
                *cache = Some(Zeroizing::new(*key));
                Ok(key)
            }
            Ok(None) => {
                let mut key = Zeroizing::new([0u8; KEY_LENGTH]);
                self.random.fill_bytes(&mut key[..]).map_err(|_| {
                    HostServiceError::new(ErrorCode::Unavailable, "无法生成剪贴板历史密钥")
                })?;
                self.vault.store_secret(&key[..]).map_err(|_| {
                    HostServiceError::new(
                        ErrorCode::Unavailable,
                        "无法保存系统密钥，本次仅保留会话数据",
                    )
                })?;
                *cache = Some(Zeroizing::new(*key));
                Ok(key)
            }
            Err(KeyOperationError) => Err(HostServiceError::new(
                ErrorCode::Unavailable,
                "系统密钥服务不可用，本次仅保留会话数据",
            )),
        }
    }

    /// 把密文信封拆成 nonce 与 AEAD 密文；格式不合法直接拒绝，不尝试猜测。
    fn parse_envelope(ciphertext: &[u8]) -> Option<([u8; NONCE_LENGTH], &[u8])> {
        if ciphertext.len() < 1 + NONCE_LENGTH + TAG_LENGTH {
            return None;
        }
        if ciphertext[0] != SEAL_VERSION {
            return None;
        }
        let mut nonce = [0u8; NONCE_LENGTH];
        nonce.copy_from_slice(&ciphertext[1..1 + NONCE_LENGTH]);
        Some((nonce, &ciphertext[1 + NONCE_LENGTH..]))
    }
}

impl Default for NativeClipboardHistoryKeyService {
    /// 与 `new` 一致，方便桌面组合根直接注入生产服务。
    fn default() -> Self {
        Self::new()
    }
}

impl ClipboardHistoryKeyService for NativeClipboardHistoryKeyService {
    /// 探测凭据库并校验已有密钥格式；不存在密钥时返回可创建但不主动写入。
    fn status(&self) -> ClipboardHistoryKeyStatus {
        if self.cached_key().is_some() {
            return ClipboardHistoryKeyStatus {
                available: true,
                notice: None,
            };
        }
        let mut cache = lock_cache(&self.key_cache);
        if cache.is_some() {
            return ClipboardHistoryKeyStatus {
                available: true,
                notice: None,
            };
        }
        match self.vault.load_secret() {
            Ok(Some(mut bytes)) => {
                if bytes.len() != KEY_LENGTH {
                    bytes.zeroize();
                    return ClipboardHistoryKeyStatus {
                        available: false,
                        notice: Some(KEY_INVALID_NOTICE.to_owned()),
                    };
                }
                let mut key = [0u8; KEY_LENGTH];
                key.copy_from_slice(&bytes);
                bytes.zeroize();
                *cache = Some(Zeroizing::new(key));
                ClipboardHistoryKeyStatus {
                    available: true,
                    notice: None,
                }
            }
            Ok(None) => ClipboardHistoryKeyStatus {
                available: true,
                notice: None,
            },
            Err(KeyOperationError) => ClipboardHistoryKeyStatus {
                available: false,
                notice: Some(KEY_UNAVAILABLE_NOTICE.to_owned()),
            },
        }
    }

    /// 使用随机 XChaCha20-Poly1305 nonce 加密并输出 `[版本|nonce|密文+tag]`。
    fn seal(&self, plaintext: &[u8], aad: &[u8]) -> HostServiceResult<Vec<u8>> {
        if plaintext.len() > MAX_SEAL_PLAINTEXT_BYTES {
            return Err(HostServiceError::new(
                ErrorCode::ResourceLimit,
                "剪贴板历史加密载荷超过上限",
            ));
        }
        let key = self.ensure_key_for_seal()?;
        let mut nonce = [0u8; NONCE_LENGTH];
        self.random.fill_bytes(&mut nonce).map_err(|_| {
            HostServiceError::new(ErrorCode::Unavailable, "无法生成剪贴板历史加密随机数")
        })?;
        let key_array = Key::from(*key);
        let cipher = XChaCha20Poly1305::new(&key_array);
        let nonce_array = XNonce::from(nonce);
        let sealed = cipher
            .encrypt(
                &nonce_array,
                Payload {
                    msg: plaintext,
                    aad,
                },
            )
            .map_err(|_| HostServiceError::new(ErrorCode::Unavailable, "加密剪贴板历史失败"))?;
        let mut envelope = Vec::with_capacity(1 + NONCE_LENGTH + sealed.len());
        envelope.push(SEAL_VERSION);
        envelope.extend_from_slice(&nonce);
        envelope.extend_from_slice(&sealed);
        Ok(envelope)
    }

    /// 校验信封、密钥与 AAD 后解密密文；失败统一为不含数据细节的 unavailable。
    fn open(&self, ciphertext: &[u8], aad: &[u8]) -> HostServiceResult<Vec<u8>> {
        let (nonce, sealed) = Self::parse_envelope(ciphertext).ok_or_else(|| {
            HostServiceError::new(ErrorCode::Unavailable, "剪贴板历史密文格式无效")
        })?;
        let key = self.load_existing_key()?;
        let key_array = Key::from(*key);
        let cipher = XChaCha20Poly1305::new(&key_array);
        let nonce_array = XNonce::from(nonce);
        cipher
            .decrypt(&nonce_array, Payload { msg: sealed, aad })
            .map_err(|_| HostServiceError::new(ErrorCode::Unavailable, "剪贴板历史无法解密"))
    }
}

/// 获取密钥缓存锁；锁中毒时恢复内部状态而不是永久禁止历史加密。
fn lock_cache<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicBool, Ordering};

    use super::*;

    /// 内存凭据库替身；记录读写次数并可模拟不可用与存储失败。
    #[derive(Default)]
    struct FakeVaultState {
        secret: Option<Vec<u8>>,
        fail_load: bool,
        fail_store: bool,
        loads: usize,
        stores: usize,
    }

    #[derive(Default)]
    struct FakeVault {
        state: Mutex<FakeVaultState>,
    }

    impl HistoryCredentialVault for FakeVault {
        /// 模拟读取凭据库；只操作本机内存，不调用 keyring 或系统密钥库。
        fn load_secret(&self) -> Result<Option<Vec<u8>>, KeyOperationError> {
            let mut state = lock_cache(&self.state);
            state.loads += 1;
            if state.fail_load {
                return Err(KeyOperationError);
            }
            Ok(state.secret.clone())
        }

        /// 模拟写入凭据库；失败时不修改已存在内容。
        fn store_secret(&self, secret: &[u8]) -> Result<(), KeyOperationError> {
            let mut state = lock_cache(&self.state);
            state.stores += 1;
            if state.fail_store {
                return Err(KeyOperationError);
            }
            state.secret = Some(secret.to_vec());
            Ok(())
        }
    }

    /// 确定性随机源替身；测试不使用系统 RNG，也不产生外部副作用。
    #[derive(Default)]
    struct FakeRandom {
        counter: Mutex<u64>,
        fail: AtomicBool,
    }

    impl KeyRandomSource for FakeRandom {
        /// 用固定伪随机序列填充缓冲区；失败开关用于验证错误分支。
        fn fill_bytes(&self, buffer: &mut [u8]) -> Result<(), KeyOperationError> {
            if self.fail.load(Ordering::SeqCst) {
                return Err(KeyOperationError);
            }
            let mut counter = lock_cache(&self.counter);
            for byte in buffer {
                *counter = counter
                    .wrapping_mul(6364136223846793005)
                    .wrapping_add(1442695040888963407);
                *byte = (*counter >> 33) as u8;
            }
            Ok(())
        }
    }

    /// 构造带内存替身的密钥服务，确保不接触真实用户密钥。
    fn fake_service() -> (
        NativeClipboardHistoryKeyService,
        Arc<FakeVault>,
        Arc<FakeRandom>,
    ) {
        let vault = Arc::new(FakeVault::default());
        let random = Arc::new(FakeRandom::default());
        let service =
            NativeClipboardHistoryKeyService::with_vault_and_random(vault.clone(), random.clone());
        (service, vault, random)
    }

    /// 首次 seal 创建并持久化 32 字节密钥，输出带版本与随机 nonce 的信封。
    #[test]
    fn seal_open_roundtrip_uses_aead_and_random_nonce() {
        let (service, vault, _random) = fake_service();
        assert!(service.status().available);
        assert_eq!(lock_cache(&vault.state).secret, None);

        let first = service
            .seal(b"history-secret", b"runba.clipboard.history.v1")
            .expect("首次加密应创建密钥");
        let second = service
            .seal(b"history-secret", b"runba.clipboard.history.v1")
            .expect("二次加密应复用密钥");
        assert_eq!(first[0], SEAL_VERSION);
        assert_ne!(first[1..1 + NONCE_LENGTH], second[1..1 + NONCE_LENGTH]);
        assert_ne!(first, second, "随机 nonce 必须产生不同密文");
        let stored = lock_cache(&vault.state).secret.clone().expect("密钥已保存");
        assert_eq!(stored.len(), KEY_LENGTH);
        assert_eq!(lock_cache(&vault.state).stores, 1);

        assert_eq!(
            service
                .open(&first, b"runba.clipboard.history.v1")
                .expect("正确 AAD 解密"),
            b"history-secret"
        );
        assert!(
            service.open(&first, b"wrong-aad").is_err(),
            "AAD 不匹配必须拒绝解密"
        );
        let mut tampered = first.clone();
        let last = tampered.len() - 1;
        tampered[last] ^= 0xff;
        assert!(
            service
                .open(&tampered, b"runba.clipboard.history.v1")
                .is_err()
        );
    }

    /// 新服务实例从同一凭据库读取密钥后仍能解密旧密文，模拟重启后恢复。
    #[test]
    fn persisted_key_survives_service_restart() {
        let (first_service, vault, random) = fake_service();
        let sealed = first_service.seal(b"persisted", b"aad").expect("首次加密");
        let second_service =
            NativeClipboardHistoryKeyService::with_vault_and_random(vault.clone(), random);
        assert!(second_service.status().available);
        assert_eq!(
            second_service.open(&sealed, b"aad").expect("重启后解密"),
            b"persisted"
        );
        assert_eq!(lock_cache(&vault.state).stores, 1);
    }

    /// 凭据库不可用、密钥损坏与存储失败时只返回明确不可用，不伪造持久化。
    #[test]
    fn unavailable_or_invalid_vault_falls_back_without_overwriting() {
        let (service, vault, _random) = fake_service();
        lock_cache(&vault.state).fail_load = true;
        let status = service.status();
        assert!(!status.available);
        assert!(
            status
                .notice
                .as_deref()
                .unwrap_or("")
                .contains("仅保留在本次会话")
        );
        let error = service
            .seal(b"session-only", b"aad")
            .expect_err("无密钥服务");
        assert_eq!(error.code, ErrorCode::Unavailable);
        assert!(!error.message.contains("session-only"));
        assert_eq!(lock_cache(&vault.state).stores, 0);

        lock_cache(&vault.state).fail_load = false;
        lock_cache(&vault.state).secret = Some(vec![1, 2, 3]);
        let status = service.status();
        assert!(!status.available);
        assert!(status.notice.as_deref().unwrap_or("").contains("格式无效"));
        let error = service.seal(b"x", b"aad").expect_err("损坏密钥必须拒绝");
        assert_eq!(error.code, ErrorCode::Unavailable);
        assert_eq!(
            lock_cache(&vault.state).secret,
            Some(vec![1, 2, 3]),
            "损坏凭据不得被覆盖"
        );
    }

    /// 凭据写入失败或随机源失败时加密失败且不留下半初始化缓存。
    #[test]
    fn store_and_random_failures_keep_session_only() {
        let (service, vault, _random) = fake_service();
        lock_cache(&vault.state).fail_store = true;
        let error = service
            .seal(b"x", b"aad")
            .expect_err("保存密钥失败必须拒绝");
        assert_eq!(error.code, ErrorCode::Unavailable);
        assert_eq!(lock_cache(&vault.state).secret, None);
        assert!(service.open(&[SEAL_VERSION], b"aad").is_err());

        let (service, vault, random) = fake_service();
        random.fail.store(true, Ordering::SeqCst);
        let error = service.seal(b"x", b"aad").expect_err("随机源失败必须拒绝");
        assert_eq!(error.code, ErrorCode::Unavailable);
        assert_eq!(lock_cache(&vault.state).stores, 0);

        random.fail.store(false, Ordering::SeqCst);
        assert!(service.seal(b"x", b"aad").is_ok(), "随机恢复后应能重试");
    }

    /// 空凭据库上 open 不得生成新密钥或覆盖，只返回稳定错误。
    #[test]
    fn open_without_existing_key_does_not_create_key() {
        let (service, vault, _random) = fake_service();
        let error = service
            .open(&[SEAL_VERSION; 64], b"aad")
            .expect_err("无密钥不能解密");
        assert_eq!(error.code, ErrorCode::NotFound);
        assert_eq!(lock_cache(&vault.state).stores, 0);
    }
}
