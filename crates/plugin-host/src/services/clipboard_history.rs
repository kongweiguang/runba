// @author kongweiguang

//! P20 剪贴板历史服务：实现 v1 `clipboard.history` 的全部操作、默认关闭与单独
//! 授权、受控事件源采集、去重/搜索/收藏/置顶/合并/清理、敏感过滤、睡眠唤醒、
//! 自动粘贴退回复制，以及可用系统密钥时的认证加密持久化。
//!
//! 本模块不访问真实系统剪贴板、系统密钥库或自动粘贴：所有系统能力都经
//! [`ClipboardHistoryHostConfig`] 注入，默认实现明确拒绝/不可用；测试只注入
//! 隔离事件源、测试密钥端口与临时数据目录，绝不自造生产加密算法。

use std::collections::VecDeque;
use std::fs;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, Weak};

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use runba_contracts::ErrorCode;
use runba_nsh_runtime::{HostServiceError, HostServiceResult};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};

use super::types::{
    ClipboardAutoPasteBackend, ClipboardBackend, ClipboardFile, ClipboardHistoryClock,
    ClipboardHistoryContent, ClipboardHistoryEvent, ClipboardHistoryEventSink,
    ClipboardHistoryEventSource, ClipboardHistoryHostConfig, ClipboardHistoryImage,
    ClipboardHistoryKeyService, ClipboardImage, ClipboardSystemEvent,
};

/// 加密历史文件固定魔数；无密钥时绝不写任何历史文件，避免把明文落盘。
const HISTORY_MAGIC: &[u8] = b"RUNBA-CLIPBOARD-HISTORY-V1\n";
/// 认证加密附加数据；版本变化时旧密文自然拒绝解密而不是误读。
const HISTORY_AAD: &[u8] = b"runba.clipboard.history.v1";
/// 历史文件相对宿主数据目录的固定子目录与文件名。
const HISTORY_DIR: &str = "clipboard-history";
const HISTORY_FILE: &str = "history.v1.enc";
/// 与契约一致的 v1 payload 上限（字符数）。
const MAX_PAYLOAD_CHARS: usize = 65_536;
/// 单条文本历史最多保存的字符数；更长的剪贴板文本直接跳过并记录提示。
const MAX_TEXT_CHARS: usize = 65_536;
/// 单条图片最大字节数，与 P17 受控图片写入上限保持一致。
const MAX_IMAGE_BYTES: usize = 16 * 1024 * 1024;
/// 列表单条展示文本上限；完整正文仍保存在宿主供检索/复制/合并使用。
const MAX_LIST_TEXT_CHARS: usize = 4_000;
/// 单次列表返回 JSON 的目标字符上限，低于 v1 `text` 的 1 MiB 并留出余量。
const MAX_RESULT_CHARS: usize = 900_000;
/// 列表默认/最大条数与内部写入回声抑制窗口。
const DEFAULT_LIST_LIMIT: usize = 100;
const MAX_LIST_LIMIT: usize = 200;
const ECHO_SUPPRESS_WINDOW_MS: u64 = 5_000;
const MAX_PENDING_ECHOES: usize = 8;
/// 默认与边界策略值，与官方剪贴板插件表单范围一致。
const DEFAULT_RETENTION_DAYS: u32 = 7;
const DEFAULT_MAX_ITEMS: usize = 500;
const DEFAULT_MAX_BYTES: u64 = 50 * 1024 * 1024;
const MIN_MAX_ITEMS: usize = 10;
const MAX_MAX_ITEMS: usize = 10_000;
const MIN_RETENTION_DAYS: u32 = 1;
const MAX_RETENTION_DAYS: u32 = 365;
const MIN_MAX_BYTES: u64 = 1024 * 1024;
const MAX_MAX_BYTES: u64 = 1024 * 1024 * 1024;
const MAX_EXCLUDED_APPS: usize = 64;
const MAX_APP_NAME_CHARS: usize = 128;
const MAX_ITEM_ID_CHARS: usize = 128;
const MAX_MERGE_ITEMS: usize = 100;
const MAX_QUERY_CHARS: usize = 512;
/// 临时文件序号；只用于同目录原子替换名，不作为随机源或密钥材料。
static HISTORY_TMP_SEQ: AtomicU64 = AtomicU64::new(1);

/// 新历史配置的默认值：默认关闭且未授权；不影响已持久化配置的加载。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
struct HistoryConfig {
    enabled: bool,
    authorized_plugin: Option<String>,
    excluded_apps: Vec<String>,
    retention_days: u32,
    max_items: usize,
    max_bytes: u64,
}

impl Default for HistoryConfig {
    /// 默认关闭、无授权插件；策略值采用界面默认范围，保证旧文件缺字段也能安全读取。
    fn default() -> Self {
        Self {
            enabled: false,
            authorized_plugin: None,
            excluded_apps: Vec::new(),
            retention_days: DEFAULT_RETENTION_DAYS,
            max_items: DEFAULT_MAX_ITEMS,
            max_bytes: DEFAULT_MAX_BYTES,
        }
    }
}

/// 持久化的文件条目：保留宿主内部路径用于复制，但任何列表 JSON 只输出名称。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct StoredFile {
    name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    path: Option<String>,
    #[serde(default)]
    size_bytes: u64,
}

/// 内存与加密文件共用的历史条目结构；图片以 Base64 保存以便 JSON 加密落盘。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct StoredEntry {
    id: String,
    kind: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    text: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    source_app: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    mime: Option<String>,
    #[serde(default)]
    file_names: Vec<String>,
    #[serde(default)]
    files: Vec<StoredFile>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    image_base64: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    width: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    height: Option<u32>,
    size_bytes: u64,
    created_at_ms: u64,
    favorite: bool,
    pinned: bool,
    duplicate_count: u64,
    use_count: u64,
    fingerprint: String,
}

/// 加密文件明文 JSON 外层；版本字段防止未来结构被静默误解。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct PersistedHistory {
    version: u32,
    config: HistoryConfig,
    entries: Vec<StoredEntry>,
}

/// 服务内部全部可变状态；所有读写都在同一把锁内串行化，避免并发采集与操作交错。
struct HistoryState {
    config: HistoryConfig,
    entries: Vec<StoredEntry>,
    paused: bool,
    suspended: bool,
    shutdown: bool,
    source_started: bool,
    /// 最近一次确认启动的事件源所属授权插件；用于阻止旧/残留监听替新授权收事件。
    source_owner: Option<String>,
    /// 事件源停止失败后保持待重试标记；确认停止前拒绝新授权与残留事件。
    source_stop_pending: bool,
    storage_healthy: bool,
    store_corrupt: bool,
    /// 磁盘上已有加密历史但尚未成功读取；成功重载前禁止落盘覆盖原件。
    store_unread: bool,
    last_error: Option<String>,
    pending_echoes: VecDeque<(String, u64)>,
}

impl Default for HistoryState {
    /// 初始为默认关闭状态；持久化配置在服务构造后的加载阶段再覆盖。
    fn default() -> Self {
        Self {
            config: HistoryConfig::default(),
            entries: Vec::new(),
            paused: false,
            suspended: false,
            shutdown: false,
            source_started: false,
            source_owner: None,
            source_stop_pending: false,
            storage_healthy: false,
            store_corrupt: false,
            store_unread: false,
            last_error: None,
            pending_echoes: VecDeque::new(),
        }
    }
}

/// 加密历史读取失败分类：未读可等密钥/文件恢复后重试，损坏则永久保留原件并阻止写入。
enum StoreLoadFailure {
    Unread(String),
    Corrupt(String),
}

impl StoreLoadFailure {
    /// 取出供状态展示的清洗后单行原因；不回显历史正文或密钥。
    fn message(&self) -> String {
        match self {
            Self::Unread(message) | Self::Corrupt(message) => message.clone(),
        }
    }
}

/// 剪贴板历史服务；由 `HostServiceStack` 持有，插件只能经 v1 方法进入。
pub struct ClipboardHistoryService {
    history_dir: PathBuf,
    history_path: PathBuf,
    state: Mutex<HistoryState>,
    /// 串行化事件源 start/stop，避免并发 status/revoke 导致重复启动或漏停。
    source_lock: Mutex<()>,
    source: Arc<dyn ClipboardHistoryEventSource>,
    keys: Arc<dyn ClipboardHistoryKeyService>,
    auto_paste: Arc<dyn ClipboardAutoPasteBackend>,
    clock: Arc<dyn ClipboardHistoryClock>,
    clipboard: Arc<dyn ClipboardBackend>,
    sink: Arc<dyn ClipboardHistoryEventSink>,
}

impl std::fmt::Debug for ClipboardHistoryService {
    /// 诊断只输出安全计数与开关，不输出历史正文、路径或密钥状态细节。
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let state = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        formatter
            .debug_struct("ClipboardHistoryService")
            .field("enabled", &state.config.enabled)
            .field("authorized", &state.config.authorized_plugin.is_some())
            .field("entries", &state.entries.len())
            .field("source_started", &state.source_started)
            .field("source_stop_pending", &state.source_stop_pending)
            .field("store_unread", &state.store_unread)
            .finish()
    }
}

/// 弱引用事件接收器：避免事件源持有服务形成循环引用，服务销毁后回调自动失效。
struct ServiceEventSink {
    service: Weak<ClipboardHistoryService>,
}

impl ClipboardHistoryEventSink for ServiceEventSink {
    /// 事件源回调只转发给仍存活的服务；已销毁服务的迟到事件直接丢弃。
    fn on_clipboard_event(&self, event: ClipboardHistoryEvent) {
        if let Some(service) = self.service.upgrade() {
            service.handle_clipboard_event(event);
        }
    }

    /// 系统睡眠/唤醒通知同样通过弱引用转发，避免卸载后继续改状态。
    fn on_system_event(&self, event: ClipboardSystemEvent) {
        if let Some(service) = self.service.upgrade() {
            service.handle_system_event(event);
        }
    }
}

impl ClipboardHistoryService {
    /// 构造服务并加载已有加密历史；`data_root` 是宿主 P06 数据目录，历史放在
    /// 其下的 `clipboard-history/`，避免与插件存储/设置混用。构造本身不启动事件源。
    pub fn new(
        data_root: PathBuf,
        clipboard: Arc<dyn ClipboardBackend>,
        config: ClipboardHistoryHostConfig,
    ) -> Arc<Self> {
        let history_dir = data_root.join(HISTORY_DIR);
        let history_path = history_dir.join(HISTORY_FILE);
        let service = Arc::new_cyclic(|weak| {
            let sink: Arc<dyn ClipboardHistoryEventSink> = Arc::new(ServiceEventSink {
                service: weak.clone(),
            });
            Self {
                history_dir,
                history_path,
                state: Mutex::new(HistoryState::default()),
                source_lock: Mutex::new(()),
                source: config.event_source,
                keys: config.key_service,
                auto_paste: config.auto_paste,
                clock: config.clock,
                clipboard,
                sink,
            }
        });
        service.load_store();
        service
    }

    /// 处理来自 `HostServiceStack` 的一次已授权调用：解析有界 JSON 负载并执行
    /// 对应操作。权限/活请求由服务栈先核验，本层再做授权插件与参数边界核验。
    pub fn dispatch(
        &self,
        context: &super::types::HostAccessContext,
        op: &str,
        payload: &str,
    ) -> HostServiceResult<Value> {
        let payload_chars = payload.chars().count();
        if payload_chars > MAX_PAYLOAD_CHARS {
            return Err(invalid_request("剪贴板历史 payload 超过 65536 字符上限"));
        }
        let parsed: Value = serde_json::from_str(payload)
            .map_err(|_| invalid_request("剪贴板历史 payload 不是合法 JSON"))?;
        let object = parsed
            .as_object()
            .ok_or_else(|| invalid_request("剪贴板历史 payload 必须是 JSON 对象"))?;
        let _ = self.try_recover_unread_store();
        match op {
            "status" => self.op_status(context, object),
            "configure" => self.op_configure(context, object),
            "list" => self.op_list(context, object),
            "favorite" => self.op_favorite(context, object, true),
            "pin" => self.op_pin(context, object, true),
            "copy" => self.op_copy(context, object),
            "paste" => self.op_paste(context, object),
            "merge" => self.op_merge(context, object),
            "remove" => self.op_remove(context, object),
            "clear" => self.op_clear(context, object),
            "pause" => self.op_pause(context, object),
            "resume" => self.op_resume(context, object),
            _ => Err(invalid_request("不支持的剪贴板历史操作")),
        }
    }

    /// 从加密文件加载历史与配置；无密钥时只提示会话模式且不读取/覆盖密文，
    /// 解密或格式失败时保留原文件并按会话模式继续，避免损坏数据被清空。
    fn load_store(&self) {
        let key_status = self.keys.status();
        let mut state = self.lock_state();
        state.storage_healthy = key_status.available;
        if !self.history_path.exists() {
            state.store_unread = false;
            return;
        }
        if !key_status.available {
            let notice = match key_status.notice {
                Some(notice) => format!("{notice}；已有加密历史未读取"),
                None => "系统密钥服务不可用，已有加密历史未读取".to_owned(),
            };
            Self::apply_load_failure(&mut state, StoreLoadFailure::Unread(notice));
            return;
        }
        if let Err(failure) = self.load_encrypted_locked(&mut state) {
            Self::apply_load_failure(&mut state, failure);
        }
    }

    /// 将一次读取失败写入状态：可重试的未读会阻止后续落盘，损坏则保留原件并永久
    /// 阻止自动覆盖，两者都让状态明确显示仅会话与原因。
    fn apply_load_failure(state: &mut HistoryState, failure: StoreLoadFailure) {
        let message = sanitize_error_notice(&failure.message());
        state.storage_healthy = false;
        state.last_error = Some(message);
        match failure {
            StoreLoadFailure::Unread(_) => {
                state.store_unread = true;
                state.store_corrupt = false;
            }
            StoreLoadFailure::Corrupt(_) => {
                state.store_unread = false;
                state.store_corrupt = true;
            }
        }
    }

    /// 读取并校验磁盘上的加密历史，成功后用文件权威状态替换内存。密钥不可用或
    /// I/O 失败返回可重试未读，格式/解密/配置损坏返回损坏；绝不覆盖原文件。
    fn load_encrypted_locked(&self, state: &mut HistoryState) -> Result<(), StoreLoadFailure> {
        let key_status = self.keys.status();
        if !key_status.available {
            let notice = match key_status.notice {
                Some(notice) => format!("{notice}；已有加密历史未读取"),
                None => "系统密钥服务不可用，已有加密历史未读取".to_owned(),
            };
            return Err(StoreLoadFailure::Unread(notice));
        }
        let bytes = fs::read(&self.history_path).map_err(|_| {
            StoreLoadFailure::Unread(
                "读取剪贴板历史文件失败，已保留原文件，本次仅保留会话数据".to_owned(),
            )
        })?;
        if !bytes.starts_with(HISTORY_MAGIC) {
            return Err(StoreLoadFailure::Corrupt(
                "剪贴板历史加密文件格式不正确，已保留原文件".to_owned(),
            ));
        }
        let sealed = &bytes[HISTORY_MAGIC.len()..];
        let plain = self.keys.open(sealed, HISTORY_AAD).map_err(|_| {
            StoreLoadFailure::Corrupt("剪贴板历史无法解密，已保留原文件".to_owned())
        })?;
        let persisted: PersistedHistory = serde_json::from_slice::<PersistedHistory>(&plain)
            .map_err(|_| {
                StoreLoadFailure::Corrupt("剪贴板历史内容格式不正确，已保留原文件".to_owned())
            })?;
        if persisted.version != 1 {
            return Err(StoreLoadFailure::Corrupt(
                "剪贴板历史内容格式不正确，已保留原文件".to_owned(),
            ));
        }
        if !config_is_valid(&persisted.config) {
            return Err(StoreLoadFailure::Corrupt(
                "剪贴板历史配置超出范围，已保留原文件".to_owned(),
            ));
        }
        state.config = persisted.config;
        state.entries = persisted.entries;
        state.pending_echoes.clear();
        let now = self.now_ms();
        let _ = cleanup_locked(state, now);
        state.storage_healthy = true;
        state.store_corrupt = false;
        state.store_unread = false;
        state.last_error = None;
        Ok(())
    }

    /// 密钥恢复后尝试重新加载尚未读取的既有加密历史；成功前保持 `store_unread`
    /// 阻止任何落盘覆盖，成功后恢复权威条目与配置再允许后续写入。
    fn try_recover_unread_store(&self) -> bool {
        if !self.keys.status().available {
            return false;
        }
        let mut state = self.lock_state();
        if !state.store_unread || state.store_corrupt {
            return false;
        }
        if !self.history_path.exists() {
            state.store_unread = false;
            state.storage_healthy = true;
            state.last_error = None;
            return true;
        }
        match self.load_encrypted_locked(&mut state) {
            Ok(()) => true,
            Err(failure) => {
                Self::apply_load_failure(&mut state, failure);
                false
            }
        }
    }

    /// 将当前配置与条目用系统密钥端口认证加密后原子写入；密钥不可用、文件
    /// 损坏或存在尚未成功读取的既有密文时拒绝写入，避免明文或覆盖未读历史。
    fn persist_locked(&self, state: &mut HistoryState) {
        if state.store_corrupt || state.store_unread {
            state.storage_healthy = false;
            if state.store_unread && state.last_error.is_none() {
                state.last_error = Some("已有加密剪贴板历史尚未读取，暂不写入以免覆盖".to_owned());
            }
            return;
        }
        let key_status = self.keys.status();
        if !key_status.available {
            state.storage_healthy = false;
            return;
        }
        let persisted = PersistedHistory {
            version: 1,
            config: state.config.clone(),
            entries: state.entries.clone(),
        };
        let plain = match serde_json::to_vec(&persisted) {
            Ok(plain) => plain,
            Err(_) => {
                state.storage_healthy = false;
                state.last_error = Some("序列化剪贴板历史失败，本次仅保留会话数据".to_owned());
                return;
            }
        };
        let sealed = match self.keys.seal(&plain, HISTORY_AAD) {
            Ok(sealed) => sealed,
            Err(_) => {
                state.storage_healthy = false;
                state.last_error = Some("加密剪贴板历史失败，本次仅保留会话数据".to_owned());
                return;
            }
        };
        let mut bytes = Vec::with_capacity(HISTORY_MAGIC.len() + sealed.len());
        bytes.extend_from_slice(HISTORY_MAGIC);
        bytes.extend_from_slice(&sealed);
        match write_atomic(&self.history_dir, &self.history_path, &bytes) {
            Ok(()) => {
                state.storage_healthy = true;
                if state
                    .last_error
                    .as_deref()
                    .is_some_and(is_persistence_error)
                {
                    state.last_error = None;
                }
            }
            Err(_) => {
                state.storage_healthy = false;
                state.last_error = Some("写入剪贴板历史文件失败，本次仅保留会话数据".to_owned());
            }
        }
    }

    /// 读取当前时间供操作与测试隔离时钟复用；服务操作内部不直接调用系统时间。
    fn now_ms(&self) -> u64 {
        self.clock.now_unix_ms()
    }

    /// 获取状态锁；锁中毒按内部错误路径处理但仍恢复内部数据，避免宿主崩溃。
    fn lock_state(&self) -> MutexGuard<'_, HistoryState> {
        self.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// 校验当前插件是否为已启用历史的授权插件；所有数据操作都必须通过此检查。
    fn caller_authorized(state: &HistoryState, plugin_id: &str) -> bool {
        state.config.enabled && state.config.authorized_plugin.as_deref() == Some(plugin_id)
    }

    /// 确保当前调用插件已启用并单独授权；错误不包含插件参数或历史内容。
    fn require_authorized(state: &HistoryState, plugin_id: &str) -> HostServiceResult<()> {
        if Self::caller_authorized(state, plugin_id) {
            Ok(())
        } else {
            Err(HostServiceError::new(
                ErrorCode::PermissionDenied,
                "剪贴板历史未启用、未单独授权或授权插件不匹配",
            ))
        }
    }

    /// 计算当前配置期望绑定的事件源插件；暂停、关闭或无授权时要求无监听。
    fn desired_source_owner(state: &HistoryState) -> Option<String> {
        if state.config.enabled && !state.paused && !state.shutdown {
            state.config.authorized_plugin.clone()
        } else {
            None
        }
    }

    /// 依据当前配置/暂停/关闭状态与授权归属启动或停止系统事件源；调用源接口时
    /// 不持状态锁以防同步回调死锁。停止失败保留“待重试”并拒绝新授权/残留事件。
    fn reconcile_source(&self) -> HostServiceResult<()> {
        let _source_guard = self
            .source_lock
            .lock()
            .map_err(|_| internal_error("剪贴板历史事件源锁已损坏"))?;
        let (desired_owner, started, owner, stop_pending) = {
            let state = self.lock_state();
            (
                Self::desired_source_owner(&state),
                state.source_started,
                state.source_owner.clone(),
                state.source_stop_pending,
            )
        };
        let needs_stop = started || stop_pending;
        let Some(desired_owner) = desired_owner else {
            if needs_stop {
                self.stop_source_guard_held()?;
            }
            return Ok(());
        };
        if started && owner.as_deref() == Some(desired_owner.as_str()) && !stop_pending {
            return Ok(());
        }
        if needs_stop {
            self.stop_source_guard_held()?;
        }
        match self.source.start(self.sink.clone()) {
            Ok(()) => {
                let mut state = self.lock_state();
                state.source_started = true;
                state.source_owner = Some(desired_owner);
                state.source_stop_pending = false;
                Ok(())
            }
            Err(error) => {
                let start_message = sanitize_error_notice(&error.message);
                let stop_failed = self.source.stop().is_err();
                let mut state = self.lock_state();
                state.source_owner = None;
                state.source_stop_pending = stop_failed;
                state.source_started = stop_failed;
                state.last_error = Some(if stop_failed {
                    format!("{start_message}；停止剪贴板监听失败，监听可能仍在运行，请重试")
                } else {
                    start_message
                });
                Err(error)
            }
        }
    }

    /// 在持有 `source_lock` 时停止事件源；失败保持已启动/待重试状态并记录可见
    /// 错误，只有成功确认停止才清除监听归属并允许后续启动或新授权。
    fn stop_source_guard_held(&self) -> HostServiceResult<()> {
        match self.source.stop() {
            Ok(()) => {
                let mut state = self.lock_state();
                state.source_started = false;
                state.source_owner = None;
                state.source_stop_pending = false;
                if state.last_error.as_deref().is_some_and(is_stop_error) {
                    state.last_error = None;
                }
                Ok(())
            }
            Err(error) => {
                let message = format!(
                    "停止剪贴板监听失败，监听可能仍在运行，请重试：{}",
                    sanitize_error_notice(&error.message)
                );
                let mut state = self.lock_state();
                state.source_started = true;
                state.source_stop_pending = true;
                state.last_error = Some(message);
                Err(error)
            }
        }
    }

    /// 构造状态响应；`authorized` 按调用插件判定，密钥不可用/损坏时明确标示仅会话。
    fn status_locked(
        &self,
        state: &HistoryState,
        plugin_id: &str,
        key_status: super::types::ClipboardHistoryKeyStatus,
    ) -> Value {
        let authorized = Self::caller_authorized(state, plugin_id);
        let persistent = key_status.available
            && state.storage_healthy
            && !state.store_corrupt
            && !state.store_unread;
        let session_only = !persistent;
        let total_bytes: u64 = state.entries.iter().map(|entry| entry.size_bytes).sum();
        let auto_paste_available = self.auto_paste.available();
        let last_error = state.last_error.clone().or_else(|| {
            if !key_status.available {
                key_status.notice.clone()
            } else {
                None
            }
        });
        let mut status = json!({
            "available": true,
            "enabled": state.config.enabled,
            "authorized": authorized,
            "paused": state.paused,
            "encryptionAvailable": key_status.available,
            "keyServiceAvailable": key_status.available,
            "persistent": persistent,
            "sessionOnly": session_only,
            "persistence": if persistent { "encrypted" } else { "session" },
            "storeUnread": state.store_unread,
            "sourceRunning": state.source_started,
            "sourceStopPending": state.source_stop_pending,
            "autoPasteAvailable": auto_paste_available,
            "itemCount": state.entries.len(),
            "totalBytes": total_bytes,
            "maxItems": state.config.max_items,
            "maxBytes": state.config.max_bytes,
            "retentionDays": state.config.retention_days,
            "excludedApps": state.config.excluded_apps,
            "skipSensitive": true,
        });
        if let Some(error) = last_error
            && let Some(object) = status.as_object_mut()
        {
            object.insert("lastError".to_owned(), json!(sanitize_error_notice(&error)));
        }
        status
    }

    /// `status`：清理到期条目；若已持久化启用且调用插件为授权插件，则在活请求
    /// 首次读取状态时懒启动事件源，保持“默认关闭、仅活请求可用”的边界。
    fn op_status(
        &self,
        context: &super::types::HostAccessContext,
        payload: &Map<String, Value>,
    ) -> HostServiceResult<Value> {
        reject_unknown_fields(payload, &[])?;
        let key_status = self.keys.status();
        let now = self.now_ms();
        let should_reconcile = {
            let mut state = self.lock_state();
            let changed = cleanup_locked(&mut state, now);
            if changed {
                self.persist_locked(&mut state);
            }
            let desired_owner = Self::desired_source_owner(&state);
            let caller_can_start =
                Self::caller_authorized(&state, &context.plugin_id) && !state.suspended;
            state.source_stop_pending
                || (state.source_started && state.source_owner != desired_owner)
                || (state.source_owner.is_some() && !state.source_started)
                || (desired_owner.is_some()
                    && !state.source_started
                    && !state.source_stop_pending
                    && caller_can_start)
        };
        if should_reconcile && let Err(error) = self.reconcile_source() {
            let mut state = self.lock_state();
            if !state.source_stop_pending {
                state.last_error = Some(sanitize_error_notice(&error.message));
            }
        }
        let state = self.lock_state();
        Ok(self.status_locked(&state, &context.plugin_id, key_status))
    }

    /// `configure`：原子校验并应用策略；启用时绑定调用插件为唯一授权插件并
    /// 启动事件源，启动失败回滚配置，关闭时停止事件源并撤销单独授权。
    fn op_configure(
        &self,
        context: &super::types::HostAccessContext,
        payload: &Map<String, Value>,
    ) -> HostServiceResult<Value> {
        const ALLOWED: &[&str] = &[
            "enabled",
            "excludedApps",
            "retentionDays",
            "maxItems",
            "maxBytes",
        ];
        reject_unknown_fields(payload, ALLOWED)?;
        let enabled_patch = optional_bool(payload, "enabled")?;
        let excluded_patch = optional_excluded_apps(payload, "excludedApps")?;
        let retention_patch = optional_u32_range(
            payload,
            "retentionDays",
            MIN_RETENTION_DAYS,
            MAX_RETENTION_DAYS,
        )?;
        let max_items_patch =
            optional_usize_range(payload, "maxItems", MIN_MAX_ITEMS, MAX_MAX_ITEMS)?;
        let max_bytes_patch =
            optional_u64_range(payload, "maxBytes", MIN_MAX_BYTES, MAX_MAX_BYTES)?;

        let now = self.now_ms();
        let key_status = self.keys.status();
        let previous_config = {
            let mut state = self.lock_state();
            let caller_authorized = Self::caller_authorized(&state, &context.plugin_id);
            if let Some(owner) = state.config.authorized_plugin.as_deref()
                && owner != context.plugin_id
                && state.config.enabled
            {
                return Err(HostServiceError::new(
                    ErrorCode::PermissionDenied,
                    "剪贴板历史已由其他插件单独授权，不能在未关闭前接管",
                ));
            }
            if enabled_patch != Some(true) && !caller_authorized {
                return Err(HostServiceError::new(
                    ErrorCode::PermissionDenied,
                    "剪贴板历史默认关闭，需要调用方先单独授权启用",
                ));
            }
            let previous = state.config.clone();
            let mut next = previous.clone();
            if let Some(enabled) = enabled_patch {
                if enabled {
                    next.enabled = true;
                    next.authorized_plugin = Some(context.plugin_id.clone());
                } else {
                    next.enabled = false;
                    next.authorized_plugin = None;
                }
            }
            if let Some(excluded) = excluded_patch {
                next.excluded_apps = excluded;
            }
            if let Some(retention) = retention_patch {
                next.retention_days = retention;
            }
            if let Some(max_items) = max_items_patch {
                next.max_items = max_items;
            }
            if let Some(max_bytes) = max_bytes_patch {
                next.max_bytes = max_bytes;
            }
            let was_paused = state.paused;
            let changed_enabled = enabled_patch.is_some();
            state.config = next;
            if changed_enabled {
                state.paused = false;
            }
            let _ = cleanup_locked(&mut state, now);
            (previous, was_paused)
        };

        if let Err(error) = self.reconcile_source() {
            let mut state = self.lock_state();
            state.config = previous_config.0;
            state.paused = previous_config.1;
            if !state.source_stop_pending {
                state.last_error = Some(sanitize_error_notice(&error.message));
            }
            // 启动/停止失败时把配置（通常仍关闭）尽量写回，避免磁盘残留半启用状态。
            self.persist_locked(&mut state);
            return Err(error);
        }
        let status_value = {
            let mut state = self.lock_state();
            self.persist_locked(&mut state);
            self.status_locked(&state, &context.plugin_id, key_status)
        };
        Ok(status_value)
    }

    /// `list`：按全文、种类与收藏/置顶过滤，置顶优先并按最近出现时间倒序分页；
    /// 返回 JSON 有字符预算，超限时减少返回条目而不是产生非法 v1 回执。
    fn op_list(
        &self,
        context: &super::types::HostAccessContext,
        payload: &Map<String, Value>,
    ) -> HostServiceResult<Value> {
        const ALLOWED: &[&str] = &[
            "query",
            "limit",
            "kind",
            "favoriteOnly",
            "pinnedOnly",
            "cursor",
        ];
        reject_unknown_fields(payload, ALLOWED)?;
        let query = optional_string(payload, "query", MAX_QUERY_CHARS)?.unwrap_or("");
        let limit = optional_usize_range(payload, "limit", 1, MAX_LIST_LIMIT)?
            .unwrap_or(DEFAULT_LIST_LIMIT);
        let kind = optional_kind(payload)?;
        let favorite_only = optional_bool(payload, "favoriteOnly")?.unwrap_or(false);
        let pinned_only = optional_bool(payload, "pinnedOnly")?.unwrap_or(false);
        let cursor = optional_cursor(payload)?.unwrap_or(0);
        let now = self.now_ms();
        let mut state = self.lock_state();
        Self::require_authorized(&state, &context.plugin_id)?;
        if cleanup_locked(&mut state, now) {
            self.persist_locked(&mut state);
        }
        let tokens: Vec<String> = query
            .split_whitespace()
            .map(|token| token.to_lowercase())
            .collect();
        let mut matching: Vec<&StoredEntry> = state
            .entries
            .iter()
            .filter(|entry| {
                if let Some(kind) = kind
                    && entry.kind != kind
                {
                    return false;
                }
                if favorite_only && !entry.favorite {
                    return false;
                }
                if pinned_only && !entry.pinned {
                    return false;
                }
                if tokens.is_empty() {
                    return true;
                }
                let haystack = search_haystack(entry);
                tokens.iter().all(|token| haystack.contains(token))
            })
            .collect();
        matching.sort_by(|left, right| {
            right
                .pinned
                .cmp(&left.pinned)
                .then_with(|| right.created_at_ms.cmp(&left.created_at_ms))
                .then_with(|| left.id.cmp(&right.id))
        });
        let total = matching.len();
        let page: Vec<&StoredEntry> = matching.into_iter().skip(cursor).take(limit).collect();
        let mut items: Vec<Value> = page.iter().map(|entry| entry_to_json(entry)).collect();
        let mut has_more = cursor.saturating_add(items.len()) < total;
        let mut next_cursor = if has_more {
            Some((cursor + items.len()).to_string())
        } else {
            None
        };
        let mut response = json!({
            "items": items,
            "total": total,
            "hasMore": has_more,
        });
        if let Some(next) = &next_cursor
            && let Some(object) = response.as_object_mut()
        {
            object.insert("nextCursor".to_owned(), json!(next));
        }
        while serialized_chars(&response) > MAX_RESULT_CHARS && items.len() > 1 {
            items.pop();
            has_more = true;
            next_cursor = Some((cursor + items.len()).to_string());
            response = json!({
                "items": items,
                "total": total,
                "hasMore": has_more,
                "nextCursor": next_cursor,
            });
        }
        Ok(response)
    }

    /// `favorite` 切换收藏；目标不存在返回稳定 not-found，成功后加密落盘。
    fn op_favorite(
        &self,
        context: &super::types::HostAccessContext,
        payload: &Map<String, Value>,
        _favorite_op: bool,
    ) -> HostServiceResult<Value> {
        let id = required_id(payload, "id")?;
        let favorite = required_bool(payload, "favorite")?;
        let now = self.now_ms();
        let mut state = self.lock_state();
        Self::require_authorized(&state, &context.plugin_id)?;
        let _ = cleanup_locked(&mut state, now);
        let Some(entry) = state.entries.iter_mut().find(|entry| entry.id == id) else {
            return Err(not_found("剪贴板历史条目不存在"));
        };
        entry.favorite = favorite;
        self.persist_locked(&mut state);
        Ok(json!({ "id": id, "favorite": favorite }))
    }

    /// `pin` 切换置顶；与收藏一致保存并返回权威布尔值。
    fn op_pin(
        &self,
        context: &super::types::HostAccessContext,
        payload: &Map<String, Value>,
        _pin_op: bool,
    ) -> HostServiceResult<Value> {
        let id = required_id(payload, "id")?;
        let pinned = required_bool(payload, "pinned")?;
        let now = self.now_ms();
        let mut state = self.lock_state();
        Self::require_authorized(&state, &context.plugin_id)?;
        let _ = cleanup_locked(&mut state, now);
        let Some(entry) = state.entries.iter_mut().find(|entry| entry.id == id) else {
            return Err(not_found("剪贴板历史条目不存在"));
        };
        entry.pinned = pinned;
        self.persist_locked(&mut state);
        Ok(json!({ "id": id, "pinned": pinned }))
    }

    /// 把指定条目复制到系统剪贴板；登记短暂回声抑制，避免平台事件源把本次
    /// 写入再次记成重复条目。复制失败时清掉抑制并返回稳定错误。
    fn copy_entry(
        &self,
        context: &super::types::HostAccessContext,
        id: &str,
    ) -> HostServiceResult<StoredEntry> {
        let now = self.now_ms();
        let entry = {
            let mut state = self.lock_state();
            Self::require_authorized(&state, &context.plugin_id)?;
            if cleanup_locked(&mut state, now) {
                self.persist_locked(&mut state);
            }
            let entry = state
                .entries
                .iter()
                .find(|entry| entry.id == id)
                .cloned()
                .ok_or_else(|| not_found("剪贴板历史条目不存在"))?;
            push_pending_echo(&mut state, &entry.fingerprint, now);
            entry
        };
        let result = match entry.kind.as_str() {
            "text" => {
                let text = entry.text.as_deref().unwrap_or("");
                self.clipboard.write_text(context, text, false)
            }
            "image" => match decode_image_base64(entry.image_base64.as_deref()) {
                Ok(bytes) => {
                    let image = ClipboardImage {
                        name: entry
                            .file_names
                            .first()
                            .cloned()
                            .unwrap_or_else(|| "clipboard.png".to_owned()),
                        mime: entry.mime.clone().unwrap_or_else(|| "image/png".to_owned()),
                        bytes,
                    };
                    self.clipboard.write_image(context, &image, false)
                }
                Err(error) => Err(error),
            },
            "files" => {
                let files: Vec<ClipboardFile> = entry
                    .files
                    .iter()
                    .map(|file| ClipboardFile {
                        name: file.name.clone(),
                        path: file.path.as_deref().map(PathBuf::from),
                        size_bytes: file.size_bytes,
                    })
                    .collect();
                self.clipboard.write_files(context, &files, false)
            }
            _ => Err(internal_error("剪贴板历史条目类型异常")),
        };
        if let Err(error) = result {
            let mut state = self.lock_state();
            remove_pending_echo(&mut state, &entry.fingerprint);
            return Err(error);
        }
        let mut state = self.lock_state();
        if let Some(target) = state.entries.iter_mut().find(|item| item.id == entry.id) {
            target.use_count = target.use_count.saturating_add(1);
        }
        self.persist_locked(&mut state);
        Ok(entry)
    }

    /// `copy`：仅复制选中的历史条目，不尝试自动粘贴。
    fn op_copy(
        &self,
        context: &super::types::HostAccessContext,
        payload: &Map<String, Value>,
    ) -> HostServiceResult<Value> {
        reject_unknown_fields(payload, &["id"])?;
        let id = required_id(payload, "id")?;
        let entry = self.copy_entry(context, &id)?;
        Ok(json!({ "id": id, "kind": entry.kind, "copied": true }))
    }

    /// `paste`：先复制再尝试自动粘贴；自动粘贴不可用或失败时退回复制并返回
    /// 明确 fallback 回执，绝不把复制误报为已粘贴。
    fn op_paste(
        &self,
        context: &super::types::HostAccessContext,
        payload: &Map<String, Value>,
    ) -> HostServiceResult<Value> {
        reject_unknown_fields(payload, &["id"])?;
        let id = required_id(payload, "id")?;
        let _ = self.copy_entry(context, &id)?;
        if self.auto_paste.available() {
            match self.auto_paste.paste(context) {
                Ok(()) => Ok(json!({
                    "id": id,
                    "mode": "pasted",
                    "copied": true,
                    "pasted": true,
                    "fallback": false,
                })),
                Err(error) => {
                    let reason = sanitize_error_notice(&error.message);
                    let message = if reason.is_empty() {
                        "自动粘贴不可用或失败，已复制到剪贴板".to_owned()
                    } else {
                        format!("自动粘贴未完成，已复制到剪贴板：{reason}")
                    };
                    Ok(json!({
                        "id": id,
                        "mode": "copied",
                        "copied": true,
                        "pasted": false,
                        "fallback": true,
                        "message": message,
                    }))
                }
            }
        } else {
            Ok(json!({
                "id": id,
                "mode": "copied",
                "copied": true,
                "pasted": false,
                "fallback": true,
                "message": "自动粘贴不可用，已复制到剪贴板",
            }))
        }
    }

    /// `merge`：按请求顺序合并文本条目后写入剪贴板，并把合并结果作为新文本
    /// 条目记录（同内容按去重规则递增重复次数），空/重复/非文本/缺失均拒绝。
    fn op_merge(
        &self,
        context: &super::types::HostAccessContext,
        payload: &Map<String, Value>,
    ) -> HostServiceResult<Value> {
        reject_unknown_fields(payload, &["ids"])?;
        let ids = required_id_list(payload, "ids", MAX_MERGE_ITEMS)?;
        if ids.is_empty() {
            return Err(invalid_request("合并列表不能为空"));
        }
        let mut seen = std::collections::BTreeSet::new();
        for id in &ids {
            if !seen.insert(id.as_str()) {
                return Err(invalid_request("合并列表包含重复条目"));
            }
        }
        let now = self.now_ms();
        let merged = {
            let mut state = self.lock_state();
            Self::require_authorized(&state, &context.plugin_id)?;
            let _ = cleanup_locked(&mut state, now);
            let mut parts = Vec::with_capacity(ids.len());
            for id in &ids {
                let entry = state
                    .entries
                    .iter()
                    .find(|entry| entry.id == *id)
                    .ok_or_else(|| not_found("合并列表包含不存在的剪贴板条目"))?;
                if entry.kind != "text" {
                    return Err(invalid_request("只能合并文本类剪贴板条目"));
                }
                parts.push(entry.text.clone().unwrap_or_default());
            }
            parts.join("\n")
        };
        if merged.chars().count() > MAX_TEXT_CHARS {
            return Err(HostServiceError::new(
                ErrorCode::ResourceLimit,
                "合并后的文本超过历史单条长度上限",
            ));
        }
        let fingerprint = text_fingerprint(&merged);
        {
            let mut state = self.lock_state();
            push_pending_echo(&mut state, &fingerprint, now);
        }
        if let Err(error) = self.clipboard.write_text(context, &merged, false) {
            let mut state = self.lock_state();
            remove_pending_echo(&mut state, &fingerprint);
            return Err(error);
        }
        {
            let mut state = self.lock_state();
            let entry = build_text_entry(
                &merged,
                Some("Runba".to_owned()),
                now,
                state.config.max_bytes,
            )
            .map_err(invalid_request)?
            .ok_or_else(|| invalid_request("合并后的文本为空"))?;
            upsert_entry(&mut state, entry);
            let _ = cleanup_locked(&mut state, now);
            self.persist_locked(&mut state);
        }
        Ok(json!({
            "count": ids.len(),
            "copied": true,
            "fallback": false,
        }))
    }

    /// `remove`：删除单条记录；不存在返回 not-found。
    fn op_remove(
        &self,
        context: &super::types::HostAccessContext,
        payload: &Map<String, Value>,
    ) -> HostServiceResult<Value> {
        reject_unknown_fields(payload, &["id"])?;
        let id = required_id(payload, "id")?;
        let mut state = self.lock_state();
        Self::require_authorized(&state, &context.plugin_id)?;
        let Some(index) = state.entries.iter().position(|entry| entry.id == id) else {
            return Err(not_found("剪贴板历史条目不存在"));
        };
        state.entries.remove(index);
        self.persist_locked(&mut state);
        Ok(json!({ "id": id, "removed": true }))
    }

    /// `clear`：清空全部历史条目与待抑制回声，保留当前配置与授权状态。
    fn op_clear(
        &self,
        context: &super::types::HostAccessContext,
        payload: &Map<String, Value>,
    ) -> HostServiceResult<Value> {
        reject_unknown_fields(payload, &[])?;
        let mut state = self.lock_state();
        Self::require_authorized(&state, &context.plugin_id)?;
        let cleared = state.entries.len();
        state.entries.clear();
        state.pending_echoes.clear();
        self.persist_locked(&mut state);
        Ok(json!({ "cleared": cleared }))
    }

    /// `pause`：停止事件源并保留历史；重复暂停幂等返回当前状态。
    fn op_pause(
        &self,
        context: &super::types::HostAccessContext,
        payload: &Map<String, Value>,
    ) -> HostServiceResult<Value> {
        reject_unknown_fields(payload, &[])?;
        {
            let mut state = self.lock_state();
            Self::require_authorized(&state, &context.plugin_id)?;
            state.paused = true;
        }
        if let Err(error) = self.reconcile_source() {
            let mut state = self.lock_state();
            state.last_error = Some(sanitize_error_notice(&error.message));
            return Err(error);
        }
        Ok(json!({ "paused": true }))
    }

    /// `resume`：重新启动事件源；启动失败恢复暂停状态并返回错误。
    fn op_resume(
        &self,
        context: &super::types::HostAccessContext,
        payload: &Map<String, Value>,
    ) -> HostServiceResult<Value> {
        reject_unknown_fields(payload, &[])?;
        {
            let mut state = self.lock_state();
            Self::require_authorized(&state, &context.plugin_id)?;
            state.paused = false;
        }
        if let Err(error) = self.reconcile_source() {
            let mut state = self.lock_state();
            state.paused = true;
            state.last_error = Some(sanitize_error_notice(&error.message));
            return Err(error);
        }
        Ok(json!({ "paused": false }))
    }

    /// 系统剪贴板变化回调：按启用/授权/暂停/睡眠状态过滤，应用排除与敏感
    /// 过滤，去重合并或新增后执行限额清理和加密持久化。
    fn handle_clipboard_event(&self, event: ClipboardHistoryEvent) {
        let _ = self.try_recover_unread_store();
        let now = event.timestamp_ms.unwrap_or_else(|| self.now_ms());
        let mut state = self.lock_state();
        if state.shutdown || state.suspended || state.paused || state.source_stop_pending {
            return;
        }
        if state.config.authorized_plugin.is_none() || !state.config.enabled {
            return;
        }
        if state.source_owner.as_deref() != state.config.authorized_plugin.as_deref() {
            return;
        }
        if event.sensitive {
            return;
        }
        if let Some(source_app) = event.source_app.as_deref()
            && excluded_app_match(&state.config.excluded_apps, source_app)
        {
            return;
        }
        prune_pending_echoes(&mut state, now);
        let candidate = match build_entry_from_event(
            &event,
            now,
            state.config.max_bytes,
            &state.config.excluded_apps,
        ) {
            Ok(Some(entry)) => entry,
            Ok(None) => return,
            Err(message) => {
                state.last_error = Some(message.to_owned());
                return;
            }
        };
        if consume_pending_echo(&mut state, &candidate.fingerprint, now) {
            return;
        }
        upsert_entry(&mut state, candidate);
        let _ = cleanup_locked(&mut state, now);
        self.persist_locked(&mut state);
    }

    /// 系统睡眠/唤醒回调：睡眠期间丢弃变化但保留历史与事件源；唤醒后恢复
    /// 采集并在需要时确保事件源仍运行（源自身仍负责送来唤醒通知）。
    fn handle_system_event(&self, event: ClipboardSystemEvent) {
        {
            let mut state = self.lock_state();
            match event {
                ClipboardSystemEvent::Suspend => {
                    state.suspended = true;
                }
                ClipboardSystemEvent::Resume => {
                    state.suspended = false;
                }
            }
        }
        if event == ClipboardSystemEvent::Resume {
            let _ = self.reconcile_source();
        }
    }

    /// 插件停止/撤权/禁用/卸载回调：正常运行时立即同步停止事件源并撤销
    /// 单独授权/关闭启用（保留历史）；宿主退出标记后只停止源、保留持久化配置。
    pub fn revoke_plugin(&self, plugin_id: &str) {
        let should_clear = {
            let state = self.lock_state();
            !state.shutdown && state.config.authorized_plugin.as_deref() == Some(plugin_id)
        };
        if should_clear {
            let mut state = self.lock_state();
            state.config.enabled = false;
            state.config.authorized_plugin = None;
            state.paused = false;
            state.pending_echoes.clear();
            self.persist_locked(&mut state);
            drop(state);
            // 授权已撤销，立即取消可能仍等待主线程隐藏回执的自动粘贴，尽快退回复制。
            self.auto_paste.cancel_pending();
        }
        // 停止失败由 reconcile_source 记录为可见 last_error/sourceStopPending，
        // 后续 status/configure/revoke 会继续重试；确认停止前拒绝新授权与事件。
        let _ = self.reconcile_source();
    }

    /// 宿主开始退出：先标记 shutdown，使随后 P11 对每个插件的 stop 回调只停源
    /// 不清空持久化启用/授权配置；真正关闭由后续 `shutdown` 完成。
    pub fn begin_shutdown(&self) {
        self.lock_state().shutdown = true;
        // 退出开始即取消未完成的自动粘贴交接，避免引擎线程继续等待主线程回执。
        self.auto_paste.cancel_pending();
    }

    /// 宿主退出清理：停止事件源并幂等标记关闭；停止失败保持待重试/可见状态，
    /// 不谎报已停止；不写入或删除历史文件。
    pub fn shutdown(&self) {
        self.lock_state().shutdown = true;
        // 最终清理再次取消交接，覆盖未经过 begin_shutdown 的直接关闭路径。
        self.auto_paste.cancel_pending();
        let _ = self.reconcile_source();
    }
}

/// 校验持久化配置范围；损坏或越界配置不被静默套用，而是保留原文件走会话模式。
fn config_is_valid(config: &HistoryConfig) -> bool {
    (MIN_RETENTION_DAYS..=MAX_RETENTION_DAYS).contains(&config.retention_days)
        && (MIN_MAX_ITEMS..=MAX_MAX_ITEMS).contains(&config.max_items)
        && (MIN_MAX_BYTES..=MAX_MAX_BYTES).contains(&config.max_bytes)
        && config.excluded_apps.len() <= MAX_EXCLUDED_APPS
        && config.excluded_apps.iter().all(|app| {
            !app.trim().is_empty()
                && app.chars().count() <= MAX_APP_NAME_CHARS
                && !app.chars().any(char::is_control)
        })
        && config
            .authorized_plugin
            .as_deref()
            .is_none_or(|plugin| !plugin.trim().is_empty())
}

/// 从事件构造持久化条目；返回 `Ok(None)` 表示按策略跳过（空内容/敏感），
/// 返回错误消息表示超过单条上限等需要提示但不崩溃的采集失败。
fn build_entry_from_event(
    event: &ClipboardHistoryEvent,
    now: u64,
    max_bytes: u64,
    excluded_apps: &[String],
) -> Result<Option<StoredEntry>, &'static str> {
    let source_app = event
        .source_app
        .as_deref()
        .map(sanitize_source_app)
        .filter(|app| !app.is_empty() && !excluded_app_match(excluded_apps, app));
    let id = new_entry_id()?;
    match &event.content {
        ClipboardHistoryContent::Text(text) => build_text_entry(text, source_app, now, max_bytes),
        ClipboardHistoryContent::Image(image) => {
            build_image_entry(image, source_app, now, max_bytes, id)
        }
        ClipboardHistoryContent::Files(files) => {
            build_files_entry(files, source_app, now, max_bytes, id)
        }
    }
}

/// 构造文本条目；识别到敏感模式时直接跳过（不记录、不报错以免提示正文）。
fn build_text_entry(
    text: &str,
    source_app: Option<String>,
    now: u64,
    max_bytes: u64,
) -> Result<Option<StoredEntry>, &'static str> {
    if text.is_empty() || looks_sensitive_text(text) {
        return Ok(None);
    }
    if text.chars().count() > MAX_TEXT_CHARS {
        return Err("单个文本超过历史长度上限，未记录");
    }
    let size_bytes = text.len() as u64;
    if size_bytes > max_bytes {
        return Err("内容超过容量上限，未记录");
    }
    Ok(Some(StoredEntry {
        id: new_entry_id()?,
        kind: "text".to_owned(),
        text: Some(text.to_owned()),
        source_app,
        mime: None,
        file_names: Vec::new(),
        files: Vec::new(),
        image_base64: None,
        width: None,
        height: None,
        size_bytes,
        created_at_ms: now,
        favorite: false,
        pinned: false,
        duplicate_count: 1,
        use_count: 0,
        fingerprint: text_fingerprint(text),
    }))
}

/// 构造图片条目；只保存元信息与 Base64 字节，列表永不回传字节本身。
fn build_image_entry(
    image: &ClipboardHistoryImage,
    source_app: Option<String>,
    now: u64,
    max_bytes: u64,
    id: String,
) -> Result<Option<StoredEntry>, &'static str> {
    if image.bytes.is_empty() {
        return Ok(None);
    }
    if image.bytes.len() > MAX_IMAGE_BYTES {
        return Err("剪贴板图片超过 16 MiB 上限，未记录");
    }
    let size_bytes = image.bytes.len() as u64;
    if size_bytes > max_bytes {
        return Err("内容超过容量上限，未记录");
    }
    let name = sanitize_display_name(&image.name).unwrap_or_else(|| "clipboard.png".to_owned());
    let mime = sanitize_mime(&image.mime).unwrap_or_else(|| "image/png".to_owned());
    let fingerprint = image_fingerprint(&image.bytes);
    Ok(Some(StoredEntry {
        id,
        kind: "image".to_owned(),
        text: None,
        source_app,
        mime: Some(mime),
        file_names: vec![name],
        files: Vec::new(),
        image_base64: Some(STANDARD.encode(&image.bytes)),
        width: image.width,
        height: image.height,
        size_bytes,
        created_at_ms: now,
        favorite: false,
        pinned: false,
        duplicate_count: 1,
        use_count: 0,
        fingerprint,
    }))
}

/// 构造文件条目；只把安全展示名校验后输出，真实路径仅留在宿主内部用于复制。
fn build_files_entry(
    files: &[ClipboardFile],
    source_app: Option<String>,
    now: u64,
    max_bytes: u64,
    id: String,
) -> Result<Option<StoredEntry>, &'static str> {
    let mut stored_files = Vec::new();
    for file in files {
        let Some(name) = sanitize_display_name(&file.name) else {
            continue;
        };
        stored_files.push(StoredFile {
            name,
            path: file
                .path
                .as_ref()
                .and_then(|path| path.to_str())
                .map(str::to_owned),
            size_bytes: file.size_bytes,
        });
    }
    if stored_files.is_empty() {
        return Ok(None);
    }
    let size_bytes: u64 = stored_files
        .iter()
        .fold(0u64, |total, file| total.saturating_add(file.size_bytes));
    if size_bytes > max_bytes {
        return Err("内容超过容量上限，未记录");
    }
    let file_names = stored_files
        .iter()
        .map(|file| file.name.clone())
        .collect::<Vec<_>>();
    let fingerprint = files_fingerprint(&stored_files);
    Ok(Some(StoredEntry {
        id,
        kind: "files".to_owned(),
        text: None,
        source_app,
        mime: None,
        file_names,
        files: stored_files,
        image_base64: None,
        width: None,
        height: None,
        size_bytes,
        created_at_ms: now,
        favorite: false,
        pinned: false,
        duplicate_count: 1,
        use_count: 0,
        fingerprint,
    }))
}

/// 去重合并：相同指纹只更新最近时间与重复次数，保留收藏/置顶与首次 ID；
/// 否则追加新条目。调用方需持有状态锁。
fn upsert_entry(state: &mut HistoryState, mut entry: StoredEntry) {
    if let Some(existing) = state
        .entries
        .iter_mut()
        .find(|existing| existing.fingerprint == entry.fingerprint)
    {
        existing.created_at_ms = entry.created_at_ms;
        existing.duplicate_count = existing
            .duplicate_count
            .saturating_add(entry.duplicate_count);
        if existing.source_app.is_none() {
            existing.source_app = entry.source_app.take();
        }
        if existing.size_bytes == 0 {
            existing.size_bytes = entry.size_bytes;
        }
        return;
    }
    state.entries.push(entry);
}

/// 到期与限额清理：先移除过期未收藏/未置顶项，再按数量/容量从最旧的非收藏、
/// 非置顶项开始淘汰，只有它们仍不足时才淘汰收藏/置顶项，保证硬上限始终满足。
fn cleanup_locked(state: &mut HistoryState, now_ms: u64) -> bool {
    let before_len = state.entries.len();
    let before_bytes: u64 = state.entries.iter().map(|entry| entry.size_bytes).sum();
    let retention_ms = u64::from(state.config.retention_days)
        .saturating_mul(24)
        .saturating_mul(60)
        .saturating_mul(60)
        .saturating_mul(1_000);
    let cutoff = now_ms.saturating_sub(retention_ms);
    state
        .entries
        .retain(|entry| entry.favorite || entry.pinned || entry.created_at_ms >= cutoff);
    remove_oldest_until(state, |state| state.entries.len() <= state.config.max_items);
    remove_oldest_until(state, |state| {
        state
            .entries
            .iter()
            .map(|entry| entry.size_bytes)
            .sum::<u64>()
            <= state.config.max_bytes
    });
    let after_bytes: u64 = state.entries.iter().map(|entry| entry.size_bytes).sum();
    state.entries.len() != before_len || after_bytes != before_bytes
}

/// 按保护优先级淘汰最旧条目直到谓词满足：先淘汰最旧的非收藏非置顶项，
/// 再淘汰最旧的收藏/置顶项；每次只移除一个避免多删。
fn remove_oldest_until(state: &mut HistoryState, satisfied: impl Fn(&HistoryState) -> bool) {
    let mut guard = 0usize;
    while !satisfied(state) && !state.entries.is_empty() && guard < 100_000 {
        guard += 1;
        let victim = state
            .entries
            .iter()
            .enumerate()
            .filter(|(_, entry)| !entry.favorite && !entry.pinned)
            .min_by_key(|(_, entry)| (entry.created_at_ms, entry.id.clone()))
            .map(|(index, _)| index)
            .or_else(|| {
                state
                    .entries
                    .iter()
                    .enumerate()
                    .min_by_key(|(_, entry)| (entry.created_at_ms, entry.id.clone()))
                    .map(|(index, _)| index)
            });
        let Some(index) = victim else {
            break;
        };
        state.entries.remove(index);
    }
}

/// 列表条目展示 JSON：字段与插件 `normalizeHistoryItem` 对齐，正文按展示上限
/// 截断并明确保留收藏/置顶/重复/使用计数，绝不输出图片字节或文件真实路径。
fn entry_to_json(entry: &StoredEntry) -> Value {
    let display_text = if entry.kind == "text" {
        entry
            .text
            .as_deref()
            .unwrap_or("")
            .chars()
            .take(MAX_LIST_TEXT_CHARS)
            .collect::<String>()
    } else {
        String::new()
    };
    let mut object = Map::new();
    object.insert("id".to_owned(), json!(entry.id));
    object.insert("kind".to_owned(), json!(entry.kind));
    object.insert("text".to_owned(), json!(display_text));
    if let Some(source_app) = &entry.source_app {
        object.insert("sourceApp".to_owned(), json!(source_app));
    }
    if let Some(mime) = &entry.mime {
        object.insert("mime".to_owned(), json!(mime));
    }
    object.insert("fileNames".to_owned(), json!(entry.file_names));
    object.insert(
        "fileCount".to_owned(),
        json!(if entry.kind == "files" {
            entry.file_names.len().max(1)
        } else {
            entry.file_names.len()
        }),
    );
    object.insert("sizeBytes".to_owned(), json!(entry.size_bytes));
    if let Some(width) = entry.width {
        object.insert("width".to_owned(), json!(width));
    }
    if let Some(height) = entry.height {
        object.insert("height".to_owned(), json!(height));
    }
    object.insert("createdAt".to_owned(), json!(entry.created_at_ms));
    object.insert("favorite".to_owned(), json!(entry.favorite));
    object.insert("pinned".to_owned(), json!(entry.pinned));
    object.insert("sensitive".to_owned(), json!(false));
    object.insert("duplicateCount".to_owned(), json!(entry.duplicate_count));
    object.insert("useCount".to_owned(), json!(entry.use_count));
    Value::Object(object)
}

/// 构造全文搜索字符串：覆盖完整正文、文件名与来源应用，全部转小写供不区分
/// 大小写的分词检索使用；命中依据不改变条目原始内容。
fn search_haystack(entry: &StoredEntry) -> String {
    let mut parts = Vec::new();
    if let Some(text) = &entry.text {
        parts.push(text.clone());
    }
    if !entry.file_names.is_empty() {
        parts.push(entry.file_names.join(" "));
    }
    if let Some(source_app) = &entry.source_app {
        parts.push(source_app.clone());
    }
    parts.join("\n").to_lowercase()
}

/// 计算响应 JSON 序列化后的字符数，用于保证 v1 `text` 回执不超过 1 MiB。
fn serialized_chars(value: &Value) -> usize {
    serde_json::to_string(value)
        .map(|text| text.chars().count())
        .unwrap_or(usize::MAX)
}

/// 文本指纹：对完整正文做 SHA-256，避免把正文作为内存键或日志输出。
fn text_fingerprint(text: &str) -> String {
    format!("text:{}", sha256_hex(text.as_bytes()))
}

/// 图片指纹：对原始图片字节做 SHA-256，重复复制相同图片合并为同一条历史。
fn image_fingerprint(bytes: &[u8]) -> String {
    format!("image:{}", sha256_hex(bytes))
}

/// 文件列表指纹：按顺序混合文件名、大小与宿主内部路径，路径不进入返回值。
fn files_fingerprint(files: &[StoredFile]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(b"files:");
    for file in files {
        hasher.update(file.name.as_bytes());
        hasher.update(b"\0");
        hasher.update(file.size_bytes.to_le_bytes());
        hasher.update(b"\0");
        if let Some(path) = &file.path {
            hasher.update(path.as_bytes());
        }
        hasher.update(b"\n");
    }
    format!("files:{}", hex(&hasher.finalize()))
}

/// 计算 SHA-256 十六进制文本；仅用于内容指纹去重，不作为安全密钥材料。
fn sha256_hex(bytes: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    hex(&hasher.finalize())
}

/// 字节转小写十六进制字符串。
fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

/// 生成历史条目不可预测 ID；与宿主订阅/句柄 ID 一样使用系统随机源，失败时
/// 回退到明确错误而不是时间戳可猜 ID。由于构造返回静态消息，这里调用失败则
/// 使用宿主已有的安全 UUID 生成器封装（返回 `&'static str` 的边界见调用方）。
fn new_entry_id() -> Result<String, &'static str> {
    super::secure_uuid().map_err(|_| "系统安全随机源不可用，无法记录历史条目")
}

/// 解码图片 Base64；持久化内容由宿主自己写入，仍严格校验避免损坏数据进入
/// 平台图片写入路径。
fn decode_image_base64(encoded: Option<&str>) -> HostServiceResult<Vec<u8>> {
    let encoded = encoded.ok_or_else(|| internal_error("剪贴板图片条目缺少内容"))?;
    STANDARD
        .decode(encoded)
        .map_err(|_| internal_error("剪贴板图片条目内容损坏"))
}

/// 标记一次内部写入的指纹，限制队列长度，防止连续复制或事件缺失时无限积累。
fn push_pending_echo(state: &mut HistoryState, fingerprint: &str, now: u64) {
    state
        .pending_echoes
        .push_back((fingerprint.to_owned(), now));
    while state.pending_echoes.len() > MAX_PENDING_ECHOES {
        state.pending_echoes.pop_front();
    }
}

/// 移除一个指定指纹的内部写入抑制记录；复制失败时撤销，避免误抑制后续真实复制。
fn remove_pending_echo(state: &mut HistoryState, fingerprint: &str) {
    if let Some(index) = state
        .pending_echoes
        .iter()
        .position(|(existing, _)| existing == fingerprint)
    {
        state.pending_echoes.remove(index);
    }
}

/// 清掉超过抑制窗口的回声记录，保证延迟很久的同内容系统事件仍会被正常采集。
fn prune_pending_echoes(state: &mut HistoryState, now: u64) {
    while state
        .pending_echoes
        .front()
        .is_some_and(|(_, timestamp)| now.saturating_sub(*timestamp) > ECHO_SUPPRESS_WINDOW_MS)
    {
        state.pending_echoes.pop_front();
    }
    state
        .pending_echoes
        .retain(|(_, timestamp)| now.saturating_sub(*timestamp) <= ECHO_SUPPRESS_WINDOW_MS);
}

/// 判断事件是否匹配窗口内内部写入回声；匹配时消费该记录并交由调用方跳过采集。
fn consume_pending_echo(state: &mut HistoryState, fingerprint: &str, now: u64) -> bool {
    prune_pending_echoes(state, now);
    if let Some(index) = state
        .pending_echoes
        .iter()
        .position(|(existing, _)| existing == fingerprint)
    {
        state.pending_echoes.remove(index);
        return true;
    }
    false
}

/// 校验来源应用是否命中排除列表：排除项与来源两侧都走同一归一化（路径基名、
/// 不区分大小写、去掉可选 `.exe` 后缀），保证 `KeePassXC` 与 `KeePassXC.exe`
/// 两个方向都能命中，避免按进程名填写的隐私排除失效。
fn excluded_app_match(excluded_apps: &[String], source_app: &str) -> bool {
    let source = normalize_app_name(source_app);
    if source.is_empty() {
        return false;
    }
    excluded_apps
        .iter()
        .any(|excluded| normalize_app_name(excluded) == source)
}

/// 归一化应用名：取最后一个路径分隔符后的基名、去空白、转小写并去掉一个
/// 可选 `.exe` 后缀；调用方必须保证排除项与来源使用同一函数。
fn normalize_app_name(raw: &str) -> String {
    let trimmed = raw.trim();
    let base = trimmed
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or(trimmed)
        .trim()
        .to_lowercase();
    base.strip_suffix(".exe").unwrap_or(&base).to_owned()
}

/// 判断错误是否为可重试的持久化/加密写入失败；只有这类临时错误在下次写入
/// 成功后清除，不能误清停源失败或未读历史等需要继续展示的告警。
fn is_persistence_error(message: &str) -> bool {
    message.contains("序列化剪贴板历史失败")
        || message.contains("加密剪贴板历史失败")
        || message.contains("写入剪贴板历史文件失败")
}

/// 判断错误是否为可重试的剪贴板监听停止失败，确认停止后清除该告警。
fn is_stop_error(message: &str) -> bool {
    message.contains("停止剪贴板监听失败")
}

/// 清理来源应用展示名：去控制字符、截断并保留单行；空值不记录。
fn sanitize_source_app(raw: &str) -> String {
    let cleaned: String = raw
        .chars()
        .map(|character| {
            if character.is_control() {
                ' '
            } else {
                character
            }
        })
        .collect();
    cleaned
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .take(MAX_APP_NAME_CHARS)
        .collect()
}

/// 只取文件名最后一段并去除控制字符，防止文件路径或恶意换行进入列表展示。
fn sanitize_display_name(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let base = trimmed.rsplit(['/', '\\']).next().unwrap_or(trimmed).trim();
    let cleaned: String = base
        .chars()
        .filter(|character| !character.is_control())
        .take(256)
        .collect();
    if cleaned.is_empty() {
        None
    } else {
        Some(cleaned)
    }
}

/// 归一化图片 MIME：只接受小写 `image/type` 形状，非法时回退 image/png 让
/// 平台写入层再次校验内容，不把任意字符串写入元信息。
fn sanitize_mime(raw: &str) -> Option<String> {
    let base = raw
        .split(';')
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    let valid = base.starts_with("image/")
        && base.len() <= 128
        && base.chars().all(|character| {
            character.is_ascii_lowercase()
                || character == '/'
                || character == '+'
                || character == '-'
                || character == '.'
        });
    if valid { Some(base) } else { None }
}

/// 常见敏感文本模式识别：私钥块、密钥/密码赋值、Bearer 授权、JWT、已知令牌
/// 前缀与 Luhn 银行卡号。覆盖常见格式但不能保证识别所有第三方密码管理器内容。
fn looks_sensitive_text(text: &str) -> bool {
    if text.contains("-----BEGIN ") && text.contains("PRIVATE KEY-----") {
        return true;
    }
    let lower = text.to_ascii_lowercase();
    if lower.contains("authorization: bearer ") || lower.contains("authorization=bearer ") {
        return true;
    }
    for line in lower.lines() {
        if has_secret_assignment(line) {
            return true;
        }
        if looks_like_card_number(line) {
            return true;
        }
        if line
            .split(|character: char| {
                character.is_whitespace()
                    || matches!(
                        character,
                        ',' | ';' | '"' | '\'' | '(' | ')' | '[' | ']' | '<' | '>'
                    )
            })
            .any(|token| {
                looks_like_jwt(token)
                    || looks_like_known_token(token)
                    || looks_like_card_number(token)
            })
        {
            return true;
        }
    }
    false
}

/// 判断一行是否为 `password: xxx` / `api_key=xxx` 等明显秘密赋值；要求键
/// 前后是边界且值至少 4 个非掩码字符，避免将普通说明文字大量误判。
fn has_secret_assignment(line: &str) -> bool {
    const KEYS: &[&str] = &[
        "password",
        "passwd",
        "pwd",
        "secret",
        "token",
        "api_key",
        "apikey",
        "api-key",
        "access_key",
        "access-key",
        "client_secret",
        "private_key",
        "private-key",
    ];
    for key in KEYS {
        let mut offset = 0usize;
        while let Some(found) = line[offset..].find(key) {
            let position = offset + found;
            let before = line[..position].chars().next_back();
            let boundary_before = before.is_none_or(|character| {
                !(character.is_ascii_alphanumeric() || character == '_' || character == '-')
            });
            let after_key = position + key.len();
            let rest = line[after_key..].trim_start();
            if boundary_before
                && let Some(value) = rest
                    .strip_prefix('=')
                    .or_else(|| rest.strip_prefix(':'))
                    .map(str::trim)
                && value.chars().count() >= 4
                && !value
                    .chars()
                    .all(|character| character == '*' || character == '.' || character == '-')
            {
                return true;
            }
            offset = after_key;
            if offset >= line.len() {
                break;
            }
        }
    }
    false
}

/// 识别常见三段的 JWT；只检查分段长度与 base64url 字符集，不验证签名。
fn looks_like_jwt(token: &str) -> bool {
    let parts: Vec<&str> = token.split('.').collect();
    if parts.len() != 3 || parts.iter().any(|part| part.len() < 8) {
        return false;
    }
    let base64url = |part: &str| {
        part.bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_')
    };
    (parts[0].starts_with("eyJ") || parts.iter().all(|part| base64url(part)))
        && parts.iter().all(|part| base64url(part))
}

/// 识别常见服务令牌前缀（AWS/GitHub/OpenAI 等）并限制长度，避免普通单词误报。
fn looks_like_known_token(token: &str) -> bool {
    let trimmed = token.trim_matches(|character: char| matches!(character, ',' | ';' | '"' | '\''));
    if trimmed.len() < 16 {
        return false;
    }
    (trimmed.starts_with("AKIA") || trimmed.starts_with("ASIA"))
        && trimmed.len() == 20
        && trimmed
            .chars()
            .all(|character| character.is_ascii_alphanumeric())
        || trimmed.starts_with("ghp_")
        || trimmed.starts_with("gho_")
        || trimmed.starts_with("ghu_")
        || trimmed.starts_with("ghs_")
        || trimmed.starts_with("github_pat_")
        || (trimmed.starts_with("sk-") && trimmed.len() >= 24)
}

/// Luhn 校验银行卡号候选；仅对 13–19 位纯数字（允许空格/连字符分隔）生效。
fn looks_like_card_number(token: &str) -> bool {
    let digits: String = token
        .chars()
        .filter(|character| *character != ' ' && *character != '-')
        .collect();
    if !(13..=19).contains(&digits.len())
        || !digits.chars().all(|character| character.is_ascii_digit())
    {
        return false;
    }
    if digits
        .chars()
        .all(|character| character == digits.as_bytes()[0] as char)
    {
        return false;
    }
    let mut sum = 0u32;
    let mut double = false;
    for character in digits.chars().rev() {
        let Some(digit) = character.to_digit(10) else {
            return false;
        };
        let value = if double {
            let doubled = digit * 2;
            if doubled > 9 { doubled - 9 } else { doubled }
        } else {
            digit
        };
        sum += value;
        double = !double;
    }
    sum.is_multiple_of(10)
}

/// 原子写加密文件：先验证目标目录/文件不是符号链接，再写同目录临时文件、
/// flush 后重命名；失败时清理临时文件并保留原文件不变。
fn write_atomic(dir: &Path, target: &Path, bytes: &[u8]) -> std::io::Result<()> {
    if let Ok(metadata) = fs::symlink_metadata(dir)
        && (metadata.file_type().is_symlink() || !metadata.is_dir())
    {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "clipboard history directory is not a plain directory",
        ));
    }
    if let Ok(metadata) = fs::symlink_metadata(target)
        && (metadata.file_type().is_symlink() || !metadata.is_file())
    {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "clipboard history target is not a plain file",
        ));
    }
    fs::create_dir_all(dir)?;
    let seq = HISTORY_TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let file_name = target
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or(HISTORY_FILE);
    let tmp = dir.join(format!("{file_name}.tmp-{}-{seq}", std::process::id()));
    let result = (|| -> std::io::Result<()> {
        let mut file = fs::File::create(&tmp)?;
        file.write_all(bytes)?;
        file.sync_all()?;
        drop(file);
        fs::rename(&tmp, target)
    })();
    if result.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    result
}

/// 校验 payload 不含未知字段；严格拒绝拼写错误或未来字段静默失效。
fn reject_unknown_fields(payload: &Map<String, Value>, allowed: &[&str]) -> HostServiceResult<()> {
    for key in payload.keys() {
        if !allowed.contains(&key.as_str()) {
            return Err(invalid_request(&format!(
                "剪贴板历史负载包含未知字段 {key}"
            )));
        }
    }
    Ok(())
}

/// 读取可选布尔字段；字段存在但类型错误时返回 invalid-request。
fn optional_bool(payload: &Map<String, Value>, key: &str) -> HostServiceResult<Option<bool>> {
    match payload.get(key) {
        None => Ok(None),
        Some(Value::Bool(value)) => Ok(Some(*value)),
        Some(_) => Err(invalid_request(&format!("字段 {key} 必须是布尔值"))),
    }
}

/// 读取必填布尔字段；缺失或类型错误时拒绝且不回显值。
fn required_bool(payload: &Map<String, Value>, key: &str) -> HostServiceResult<bool> {
    optional_bool(payload, key)?.ok_or_else(|| invalid_request(&format!("缺少布尔字段 {key}")))
}

/// 读取可选字符串并校验字符上限；缺省返回 None，类型错误或超限拒绝。
fn optional_string<'a>(
    payload: &'a Map<String, Value>,
    key: &str,
    max_chars: usize,
) -> HostServiceResult<Option<&'a str>> {
    match payload.get(key) {
        None => Ok(None),
        Some(Value::String(value)) => {
            if value.chars().count() > max_chars {
                return Err(invalid_request(&format!("字段 {key} 超过长度上限")));
            }
            Ok(Some(value))
        }
        Some(_) => Err(invalid_request(&format!("字段 {key} 必须是字符串"))),
    }
}

/// 校验并归一化应用排除列表：支持字符串数组，裁剪空白、去重并限制数量/长度。
fn optional_excluded_apps(
    payload: &Map<String, Value>,
    key: &str,
) -> HostServiceResult<Option<Vec<String>>> {
    let Some(value) = payload.get(key) else {
        return Ok(None);
    };
    let Some(items) = value.as_array() else {
        return Err(invalid_request(&format!("字段 {key} 必须是字符串数组")));
    };
    if items.len() > MAX_EXCLUDED_APPS {
        return Err(invalid_request("excludedApps 最多包含 64 项"));
    }
    let mut output = Vec::new();
    for item in items {
        let Some(raw) = item.as_str() else {
            return Err(invalid_request("excludedApps 只能包含字符串"));
        };
        let trimmed = raw.trim();
        if trimmed.is_empty()
            || trimmed.chars().count() > MAX_APP_NAME_CHARS
            || trimmed.chars().any(char::is_control)
        {
            return Err(invalid_request("excludedApps 条目为空、过长或包含控制字符"));
        }
        if !output
            .iter()
            .any(|existing: &String| existing.eq_ignore_ascii_case(trimmed))
        {
            output.push(trimmed.to_owned());
        }
    }
    Ok(Some(output))
}

/// 读取可选无符号整数并校验闭区间；负数、非整数与越界统一返回 invalid-request。
fn optional_u64_range(
    payload: &Map<String, Value>,
    key: &str,
    min: u64,
    max: u64,
) -> HostServiceResult<Option<u64>> {
    match payload.get(key) {
        None => Ok(None),
        Some(value) => {
            let Some(number) = value.as_u64() else {
                return Err(invalid_request(&format!("字段 {key} 必须是非负整数")));
            };
            if number < min || number > max {
                return Err(invalid_request(&format!("字段 {key} 超出允许范围")));
            }
            Ok(Some(number))
        }
    }
}

/// 读取可选 u32 范围字段；复用 u64 校验后转换，避免重复规则分叉。
fn optional_u32_range(
    payload: &Map<String, Value>,
    key: &str,
    min: u32,
    max: u32,
) -> HostServiceResult<Option<u32>> {
    Ok(optional_u64_range(payload, key, u64::from(min), u64::from(max))?.map(|value| value as u32))
}

/// 读取可选 usize 范围字段；在 64 位平台上范围远小于 usize 上限。
fn optional_usize_range(
    payload: &Map<String, Value>,
    key: &str,
    min: usize,
    max: usize,
) -> HostServiceResult<Option<usize>> {
    Ok(optional_u64_range(payload, key, min as u64, max as u64)?.map(|value| value as usize))
}

/// 读取必填条目 ID：非空、长度受限且不含控制字符，避免内存与响应膨胀。
fn required_id(payload: &Map<String, Value>, key: &str) -> HostServiceResult<String> {
    let Some(value) = payload.get(key) else {
        return Err(invalid_request(&format!("缺少字段 {key}")));
    };
    let Some(raw) = value.as_str() else {
        return Err(invalid_request(&format!("字段 {key} 必须是字符串")));
    };
    if raw.is_empty()
        || raw.chars().count() > MAX_ITEM_ID_CHARS
        || raw.chars().any(char::is_control)
    {
        return Err(invalid_request(&format!("字段 {key} 不是合法条目 ID")));
    }
    Ok(raw.to_owned())
}

/// 读取合并且非空、无控制字符的条目 ID 列表，限制数量避免一次合并过大。
fn required_id_list(
    payload: &Map<String, Value>,
    key: &str,
    max_items: usize,
) -> HostServiceResult<Vec<String>> {
    let Some(value) = payload.get(key) else {
        return Err(invalid_request(&format!("缺少字段 {key}")));
    };
    let Some(items) = value.as_array() else {
        return Err(invalid_request(&format!("字段 {key} 必须是字符串数组")));
    };
    if items.len() > max_items {
        return Err(invalid_request("合并条目数量超过上限"));
    }
    let mut output = Vec::with_capacity(items.len());
    for item in items {
        let Some(raw) = item.as_str() else {
            return Err(invalid_request("合并列表只能包含字符串 ID"));
        };
        if raw.is_empty()
            || raw.chars().count() > MAX_ITEM_ID_CHARS
            || raw.chars().any(char::is_control)
        {
            return Err(invalid_request("合并列表包含非法条目 ID"));
        }
        output.push(raw.to_owned());
    }
    Ok(output)
}

/// 读取可选条目类型过滤，只接受插件协议约定的 text/image/files。
fn optional_kind(payload: &Map<String, Value>) -> HostServiceResult<Option<&'static str>> {
    match payload.get("kind") {
        None => Ok(None),
        Some(Value::String(kind)) if kind == "text" => Ok(Some("text")),
        Some(Value::String(kind)) if kind == "image" => Ok(Some("image")),
        Some(Value::String(kind)) if kind == "files" => Ok(Some("files")),
        Some(_) => Err(invalid_request("kind 只能是 text、image 或 files")),
    }
}

/// 读取可选分页游标：只接受十进制非负整数字符串，避免注入任意占位。
fn optional_cursor(payload: &Map<String, Value>) -> HostServiceResult<Option<usize>> {
    match payload.get("cursor") {
        None => Ok(None),
        Some(Value::String(cursor)) => {
            if cursor.is_empty() || cursor.len() > 18 || !cursor.chars().all(|c| c.is_ascii_digit())
            {
                return Err(invalid_request("cursor 必须是非负整数字符串"));
            }
            cursor
                .parse::<usize>()
                .map(Some)
                .map_err(|_| invalid_request("cursor 超出范围"))
        }
        Some(_) => Err(invalid_request("cursor 必须是非负整数字符串")),
    }
}

/// 截断错误提示到 512 字符并清洗为单行，避免错误消息膨胀或泄露控制字符。
fn sanitize_error_notice(message: &str) -> String {
    message
        .chars()
        .map(|character| {
            if character.is_control() {
                ' '
            } else {
                character
            }
        })
        .take(512)
        .collect::<String>()
        .trim()
        .to_owned()
}

/// 构造 invalid-request 稳定错误。
fn invalid_request(message: &str) -> HostServiceError {
    HostServiceError::new(ErrorCode::InvalidRequest, message)
}

/// 构造 not-found 稳定错误。
fn not_found(message: &str) -> HostServiceError {
    HostServiceError::new(ErrorCode::NotFound, message)
}

/// 构造 internal 稳定错误。
fn internal_error(message: &str) -> HostServiceError {
    HostServiceError::new(ErrorCode::Internal, message)
}
