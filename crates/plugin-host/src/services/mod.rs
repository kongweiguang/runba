// @author kongweiguang

//! P17h 宿主服务组合：同一 `HostServiceStack` 同时实现 P12 `HostCallHandler` 与
//! P13 `HostServices`，接到 `PluginHostEngine` 供桌面与 CLI 共用。
//!
//! 设计原因：P12 与 P13 的入口类型不同，但插件看到的 v1 能力、授权快照、隔离
//! 存储、资源句柄、错误码与隐私规则必须完全一致。这里把两条入口都收敛到同一个
//! `AccessContext` 与同一组 `op_*` 实现：每次调用都实时回读 P11 授权快照、代次、
//! 数据目录与权限收窄，不缓存权限；系统剪贴板/文件选择/交互回调只通过注入后端
//! 执行，默认拒绝，不触碰正式用户数据。P20 的剪贴板监听与历史不在此实现。

mod clipboard_history;
mod png;
mod resources;
mod types;

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::fs;
use std::io::Write as _;
use std::net::IpAddr;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{SystemTime, UNIX_EPOCH};

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use runba_contracts::{
    Action, ActionKind, ErrorCode, HostCall, HostMethod, Permission, ResourceKind, ResourceOrigin,
    domain_matches, is_plugin_id,
};
use runba_nsh_runtime::{
    FileReadBytesOutput, FileReadTextOutput, FileWriteOutput, HostLogEntry, HostServiceContext,
    HostServiceError, HostServiceResult, HostServices, NetworkFetchOutput, platform_name,
};
use runba_plugin_manager::{AuthorizationSnapshot, PluginManager};
use runba_script_runtime::{HostCallContext, HostCallError, HostCallHandler};
use serde_json::{Value, json};
use url::Url;

pub use clipboard_history::ClipboardHistoryService;
use resources::{
    HandleDirection, IssueRequest, ResourceStore, read_bytes_bounded, read_image_bounded,
    read_text_bounded, write_bytes_bounded,
};
pub use types::{
    ClipboardAutoPasteBackend, ClipboardBackend, ClipboardFile, ClipboardHistoryClock,
    ClipboardHistoryContent, ClipboardHistoryEvent, ClipboardHistoryEventSink,
    ClipboardHistoryEventSource, ClipboardHistoryHostConfig, ClipboardHistoryImage,
    ClipboardHistoryKeyService, ClipboardHistoryKeyStatus, ClipboardImage, ClipboardSystemEvent,
    ConfirmDialog, HostAccessContext, HostServiceBindings, InteractionBackend, NetworkFetchRequest,
    NetworkFetchResponse, NetworkTransport, NotificationRequest, ResourceBackend, SaveTarget,
    SelectedResource, SystemClipboardHistoryClock, UnavailableClipboardHistoryKeyService,
    UnsupportedClipboardAutoPasteBackend, UnsupportedClipboardBackend,
    UnsupportedClipboardHistoryEventSource, UnsupportedInteractionBackend,
    UnsupportedResourceBackend, UreqNetworkTransport, WindowAction,
};

/// v1 `HostCallResult.result` 中 `string` 字段的最大字符数（如 storage/settings 值）。
const MAX_RESULT_STRING_CHARS: usize = 8192;
/// 单次存储/设置写入值上限（1 MiB 字符，来自 v1 `text`）。
const MAX_TEXT_CHARS: usize = 1_048_576;
/// 受控网络正文最大字节数（同时保证解码后字符数不超过 1 MiB 文本上限）。
const MAX_NETWORK_BYTES: usize = 1_048_576;
/// 日志环形缓冲条数与单条字符上限，避免插件日志膨胀诊断数据。
const MAX_LOG_ENTRIES: usize = 256;
const MAX_LOG_CHARS: usize = 1024;
/// 单个插件一次 `files.pick` 最多签发的句柄数量（v1 resource-handles 上限）。
const MAX_PICKED_HANDLES: usize = 100;
/// 顺序递增临时文件序号；仅用于原子写同目录临时名，不作为随机源。
static STORE_TMP_SEQ: AtomicU64 = AtomicU64::new(1);
/// `clipboard.writePng` 解码后 PNG 最大字节数（6 MiB，与 v1 Base64 参数上限对齐）。
pub const CLIPBOARD_PNG_MAX_BYTES: usize = png::MAX_PNG_BYTES;
/// `clipboard.writePng` PNG 单边最大像素数。
pub const CLIPBOARD_PNG_MAX_SIDE: u32 = png::MAX_PNG_SIDE;
/// `clipboard.writePng` PNG 总像素上限。
pub const CLIPBOARD_PNG_MAX_PIXELS: u64 = png::MAX_PNG_PIXELS;

/// 声明式动作执行结果摘要；不包含文本或 URL 参数，便于宿主只按类型展示回执。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DeclaredActionOutcome {
    CopiedText {
        sensitive: bool,
    },
    OpenedUrl,
    InvokedCommand {
        plugin_id: String,
        command_id: String,
    },
}

/// 订阅台账类型：P12 处理器维护主题/剪贴板订阅 ID；P13 由运行时自身维护。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SubscriptionKind {
    Theme,
    Clipboard,
}

#[derive(Debug, Clone)]
struct SubscriptionRecord {
    plugin_id: String,
    kind: SubscriptionKind,
}

/// 已签发但尚未执行的声明式动作批次：绑定原命令、版本与授权 epoch。
///
/// 调用方只持有公开动作切片，无法自行证明其来自哪次授权；服务层在命令成功
/// 返回时登记原始动作副本，执行时按当前授权 epoch/版本匹配并一次性消费，
/// 从而拒绝旧代次、替换后的动作或重复复用旧输出。
#[derive(Debug, Clone)]
struct DeclaredActionBatch {
    plugin_id: String,
    plugin_version: String,
    epoch: u64,
    command_id: String,
    actions: Vec<Action>,
}

/// 从 P12 或 P13 上下文归一化后的内部访问上下文。
#[derive(Debug, Clone)]
struct AccessContext {
    public: HostAccessContext,
    frozen_grants: Option<Vec<Permission>>,
    settings_namespace: String,
    storage_namespace: String,
}

/// P17h 一致服务组合；由 `PluginHostEngine` 持有并同时喂给 P12 与 P13。
pub struct HostServiceStack {
    manager: PluginManager,
    host_version: String,
    locales: Vec<String>,
    bindings: HostServiceBindings,
    resources: ResourceStore,
    store_lock: Mutex<()>,
    logs: Mutex<VecDeque<HostLogEntry>>,
    subscriptions: Mutex<HashMap<String, SubscriptionRecord>>,
    declared_action_batches: Mutex<Vec<DeclaredActionBatch>>,
    clipboard_history: Arc<ClipboardHistoryService>,
    theme_dark: AtomicBool,
}

impl std::fmt::Debug for HostServiceStack {
    /// 只输出可安全诊断的计数，不输出存储值、句柄路径或后端状态。
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("HostServiceStack")
            .field("host_version", &self.host_version)
            .field("handles", &self.resource_handle_count())
            .field("theme_dark", &self.theme_dark())
            .finish()
    }
}

impl HostServiceStack {
    /// 用管理器当前宿主版本默认元数据构造服务组合；桌面需要语言列表时使用
    /// `new_with_metadata`，保证 P12/P13 的 `platform.info` 一致。
    pub fn new(manager: PluginManager, bindings: HostServiceBindings) -> Self {
        let host_version = manager.config().host_version.clone();
        let locales = vec!["zh-Hans".to_owned(), "en".to_owned()];
        Self::new_with_metadata(manager, bindings, host_version, locales)
    }

    /// 用引擎解析后的宿主版本和 locale 列表构造，确保 `app.info`/`platform.info`
    /// 与 P13 `NshRuntimeConfig` 返回值一致。
    pub fn new_with_metadata(
        manager: PluginManager,
        bindings: HostServiceBindings,
        host_version: String,
        locales: Vec<String>,
    ) -> Self {
        Self::new_with_metadata_and_history(
            manager,
            bindings,
            host_version,
            locales,
            ClipboardHistoryHostConfig::default(),
        )
    }

    /// 带剪贴板历史端口构造服务组合：数据目录取 P06 宿主数据根，历史放在
    /// `clipboard-history/history.v1.enc`；未注入系统端口时默认关闭且仅会话。
    pub fn new_with_metadata_and_history(
        manager: PluginManager,
        bindings: HostServiceBindings,
        host_version: String,
        locales: Vec<String>,
        history_config: ClipboardHistoryHostConfig,
    ) -> Self {
        let clipboard_history = ClipboardHistoryService::new(
            manager.paths().data_dir().to_path_buf(),
            bindings.clipboard.clone(),
            history_config,
        );
        Self {
            manager,
            host_version,
            locales,
            bindings,
            resources: ResourceStore::new(),
            store_lock: Mutex::new(()),
            logs: Mutex::new(VecDeque::new()),
            subscriptions: Mutex::new(HashMap::new()),
            declared_action_batches: Mutex::new(Vec::new()),
            clipboard_history,
            theme_dark: AtomicBool::new(false),
        }
    }

    /// 返回剪贴板历史服务供桌面诊断或测试检查状态；实际插件访问仍只走受控方法。
    pub fn clipboard_history(&self) -> Arc<ClipboardHistoryService> {
        self.clipboard_history.clone()
    }

    /// 返回宿主服务显式日志副本（只含 `logger.log` 的裁剪单行文本）。
    pub fn logs(&self) -> Vec<HostLogEntry> {
        self.logs
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .iter()
            .cloned()
            .collect()
    }

    /// 清空服务日志缓冲；只供测试/诊断，不暴露给插件。
    pub fn clear_logs(&self) {
        self.logs
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clear();
    }

    /// 当前共享亮暗态，供 P12 `theme.current` 与桌面主题同步读取。
    pub fn theme_dark(&self) -> bool {
        self.theme_dark.load(Ordering::SeqCst)
    }

    /// 同步共享亮暗态；引擎会同时更新 P13 `NshRuntime`。
    pub fn set_theme_dark(&self, dark: bool) {
        self.theme_dark.store(dark, Ordering::SeqCst);
    }

    /// 返回当前有效资源句柄数量，供测试验证停止/卸载后资源已撤销。
    pub fn resource_handle_count(&self) -> usize {
        self.resources.count()
    }

    /// 撤销指定插件的全部资源句柄、订阅台账与待执行声明式动作；由 P11 生命周期
    /// 停止回调触发，确保停止/更新/卸载/撤权后旧输出不能继续执行。
    pub fn revoke_plugin(&self, plugin_id: &str) {
        self.resources.revoke_plugin(plugin_id);
        self.subscriptions
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .retain(|_, record| record.plugin_id != plugin_id);
        self.declared_action_batches
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .retain(|batch| batch.plugin_id != plugin_id);
        self.clipboard_history.revoke_plugin(plugin_id);
    }

    /// 宿主开始退出前标记剪贴板历史关闭，使随后逐个插件 stop 回调不会清空
    /// 已持久化的独立授权配置；引擎退出流程由 `shutdown` 最终停源。
    pub(crate) fn begin_shutdown(&self) {
        self.clipboard_history.begin_shutdown();
    }

    /// 清空全部资源句柄、订阅、待执行声明式动作并停止剪贴板历史事件源；
    /// 宿主关闭或引擎退出时调用，不删除已加密的历史条目。
    pub fn revoke_all(&self) {
        self.resources.revoke_all();
        self.subscriptions
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clear();
        self.declared_action_batches
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clear();
        self.clipboard_history.shutdown();
    }

    /// 登记一次成功命令返回的原始声明式动作副本，并绑定其插件版本与授权 epoch。
    ///
    /// 引擎在 P12 命令成功返回时调用；仅由服务内部登记，调用方不能构造登记项。
    /// 缓冲上限 128 批，避免长时间未执行动作无限累积内存。
    pub(crate) fn register_declared_actions(
        &self,
        plugin_id: &str,
        plugin_version: &str,
        epoch: u64,
        command_id: &str,
        actions: &[Action],
    ) {
        if actions.is_empty() {
            return;
        }
        let mut batches = self
            .declared_action_batches
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        batches.push(DeclaredActionBatch {
            plugin_id: plugin_id.to_owned(),
            plugin_version: plugin_version.to_owned(),
            epoch,
            command_id: command_id.to_owned(),
            actions: actions.to_vec(),
        });
        while batches.len() > 128 {
            batches.remove(0);
        }
    }

    /// 执行 P12 声明式动作结果：只接受引擎登记且与当前授权 epoch/版本一致的原始
    /// 命令输出，按内容精确匹配并一次性消费；替换、过期或重复复用的输出一律拒绝。
    /// `copy-text` 走受控剪贴板、`open-url` 走交互回调，`invoke-command` 只允许
    /// 指向自身插件；不自动执行路径/应用启动等宿主动作。
    pub fn execute_declared_actions(
        &self,
        plugin_id: &str,
        actions: &[Action],
    ) -> HostServiceResult<Vec<DeclaredActionOutcome>> {
        let snapshot = self
            .manager
            .authorization(plugin_id)
            .map_err(|_| permission_denied("插件当前未激活或授权不可用"))?;
        if !snapshot.effective || snapshot.epoch == 0 {
            return Err(permission_denied("插件当前未激活，不能执行声明式动作"));
        }
        if actions.is_empty() {
            return Err(HostServiceError::new(
                ErrorCode::InvalidRequest,
                "声明式动作列表为空",
            ));
        }
        let batch = {
            let mut batches = self
                .declared_action_batches
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let Some(index) = batches.iter().position(|batch| {
                batch.plugin_id == plugin_id
                    && batch.plugin_version == snapshot.plugin_version
                    && batch.epoch == snapshot.epoch
                    && batch.actions == actions
            }) else {
                return Err(permission_denied(
                    "声明式动作不是当前授权代次的原始命令输出、已被替换或已执行",
                ));
            };
            batches.remove(index)
        };
        let context = HostAccessContext {
            plugin_id: plugin_id.to_owned(),
            plugin_version: batch.plugin_version.clone(),
            command_id: batch.command_id.clone(),
            request_id: crate::new_uuid(),
            instance_id: crate::new_uuid(),
            generation: batch.epoch,
            data_dir: self.expected_data_dir(plugin_id)?,
            dark: self.theme_dark(),
        };
        let mut outcomes = Vec::with_capacity(batch.actions.len());
        for action in &batch.actions {
            match action.kind {
                ActionKind::CopyText => {
                    let text = action.text.as_deref().ok_or_else(|| {
                        HostServiceError::new(ErrorCode::InvalidRequest, "copy-text 缺少文本")
                    })?;
                    let sensitive = action.sensitive.unwrap_or(false);
                    self.bindings
                        .clipboard
                        .write_text(&context, text, sensitive)?;
                    outcomes.push(DeclaredActionOutcome::CopiedText { sensitive });
                }
                ActionKind::OpenUrl => {
                    let url = action
                        .url
                        .as_ref()
                        .map(|value| value.as_str())
                        .ok_or_else(|| {
                            HostServiceError::new(ErrorCode::InvalidRequest, "open-url 缺少地址")
                        })?;
                    validate_https_url(url)?;
                    self.bindings.interaction.open_url(&context, url)?;
                    outcomes.push(DeclaredActionOutcome::OpenedUrl);
                }
                ActionKind::InvokeCommand => {
                    let target = action
                        .plugin_id
                        .as_ref()
                        .map(|value| value.as_str())
                        .ok_or_else(|| {
                            HostServiceError::new(
                                ErrorCode::InvalidRequest,
                                "invoke-command 缺少目标",
                            )
                        })?;
                    let command = action
                        .command_id
                        .as_ref()
                        .map(|value| value.as_str())
                        .ok_or_else(|| {
                            HostServiceError::new(
                                ErrorCode::InvalidRequest,
                                "invoke-command 缺少命令",
                            )
                        })?;
                    if target != plugin_id {
                        return Err(permission_denied("插件动作只能调用自身命令"));
                    }
                    self.bindings
                        .interaction
                        .invoke_command(&context, target, command)?;
                    outcomes.push(DeclaredActionOutcome::InvokedCommand {
                        plugin_id: target.to_owned(),
                        command_id: command.to_owned(),
                    });
                }
                other => {
                    return Err(HostServiceError::new(
                        ErrorCode::Unsupported,
                        format!("宿主不执行插件动作 {}", other.as_str()),
                    ));
                }
            }
        }
        Ok(outcomes)
    }

    /// 从 P12 运行时上下文构造统一访问上下文；描述符与请求关联不一致时拒绝。
    fn access_from_script(
        &self,
        context: &HostCallContext<'_>,
    ) -> HostServiceResult<AccessContext> {
        let descriptor = context.descriptor;
        let request = context.request;
        if descriptor.plugin_id != request.plugin_id.as_str()
            || descriptor.authorization.epoch != request.generation
        {
            return Err(permission_denied("请求与当前插件描述符代次不一致"));
        }
        Ok(AccessContext {
            public: HostAccessContext {
                plugin_id: descriptor.plugin_id.clone(),
                plugin_version: descriptor.version.clone(),
                command_id: request.command_id.as_str().to_owned(),
                request_id: request.request_id.as_str().to_owned(),
                instance_id: request.instance_id.as_str().to_owned(),
                generation: request.generation,
                data_dir: descriptor.data_dir.clone(),
                dark: self.theme_dark(),
            },
            frozen_grants: Some(context.grants.to_vec()),
            settings_namespace: descriptor.settings_namespace.clone(),
            storage_namespace: descriptor.storage_namespace.clone(),
        })
    }

    /// 从 P13 运行时上下文构造统一访问上下文；P13 冻结的请求上下文在运行时侧已
    /// 完成命令收窄，服务层仍会重新读取 P11 快照与命令权限。
    fn access_from_nsh(context: &HostServiceContext) -> AccessContext {
        AccessContext {
            public: HostAccessContext {
                plugin_id: context.plugin_id.clone(),
                plugin_version: context.plugin_version.clone(),
                command_id: context.command_id.clone(),
                request_id: context.request_id.clone(),
                instance_id: context.instance_id.clone(),
                generation: context.generation,
                data_dir: context.data_dir.clone(),
                dark: context.dark,
            },
            frozen_grants: None,
            settings_namespace: context.settings_namespace.clone(),
            storage_namespace: context.storage_namespace.clone(),
        }
    }

    /// 校验插件数据目录与 P11 记录一致且为绝对路径，禁止插件伪造其他目录。
    fn expected_data_dir(&self, plugin_id: &str) -> HostServiceResult<PathBuf> {
        if !is_plugin_id(plugin_id) {
            return Err(permission_denied("插件 ID 不符合 v1 约定"));
        }
        let expected = self
            .manager
            .plugin_data_dir(plugin_id)
            .map_err(|_| permission_denied("插件未安装或当前不可访问独立数据目录"))?;
        if !expected.is_absolute() {
            return Err(HostServiceError::new(
                ErrorCode::Internal,
                "插件隔离数据目录不是绝对路径",
            ));
        }
        Ok(expected)
    }

    /// 每次调用实时核验授权快照、代次、版本、数据目录与命名空间，不使用缓存。
    fn ensure_live(&self, access: &AccessContext) -> HostServiceResult<AuthorizationSnapshot> {
        let context = &access.public;
        let snapshot = self
            .manager
            .authorization(&context.plugin_id)
            .map_err(|_| permission_denied("插件当前未激活或授权不可用"))?;
        // P12 的 request.generation 等于授权 epoch，可直接核对；P13 的 request.generation
        // 是实例代次，授权 epoch 由 P13 实例令牌与逐次准入闸门校验，这里复核快照有效、
        // 版本一致、权限与数据目录实时生效即可，不能把实例代次误当授权 epoch。
        let epoch_matches = match &access.frozen_grants {
            Some(_) => snapshot.epoch == context.generation,
            None => true,
        };
        if !snapshot.effective
            || !epoch_matches
            || snapshot.plugin_version != context.plugin_version
        {
            return Err(permission_denied(
                "插件授权状态、版本或代次已变化，请重新解析运行时",
            ));
        }
        let expected_dir = self.expected_data_dir(&context.plugin_id)?;
        if !context.data_dir.is_absolute() || context.data_dir != expected_dir {
            return Err(permission_denied("插件数据目录与 P11 隔离记录不一致"));
        }
        if access.storage_namespace != format!("plugin:{}", context.plugin_id)
            || access.settings_namespace != format!("plugin-settings:{}", context.plugin_id)
        {
            return Err(permission_denied("插件存储或设置命名空间与 P11 记录不一致"));
        }
        Ok(snapshot)
    }

    /// 校验方法权限：实时生效集合、P12 冻结 grants、命令级收窄与 P11 即时核验四者
    /// 同时满足才放行，防止授权快照与执行之间发生撤权或命令越权。
    fn authorize(
        &self,
        access: &AccessContext,
        base: &str,
        argument: Option<&str>,
    ) -> HostServiceResult<AuthorizationSnapshot> {
        let snapshot = self.ensure_live(access)?;
        if !snapshot
            .effective_granted
            .iter()
            .any(|grant| grant_matches(grant, base, argument))
        {
            return Err(permission_denied(&format!("缺少当前生效的 {base} 权限")));
        }
        if let Some(frozen) = &access.frozen_grants
            && !frozen
                .iter()
                .any(|grant| grant_matches(grant.as_str(), base, argument))
        {
            return Err(permission_denied(&format!(
                "当前命令的 {base} 权限已被收窄或未获运行时授权"
            )));
        }
        let details = self
            .manager
            .get_plugin(&access.public.plugin_id)
            .map_err(|_| permission_denied("插件当前不可用"))?;
        let command = details
            .manifest
            .commands
            .iter()
            .find(|command| command.id.as_str() == access.public.command_id)
            .ok_or_else(|| {
                HostServiceError::new(ErrorCode::InvalidRequest, "当前命令不在插件清单中")
            })?;
        if let Some(command_permissions) = &command.permissions
            && !command_permissions
                .iter()
                .any(|grant| grant_matches(grant.as_str(), base, argument))
        {
            return Err(permission_denied(&format!("当前命令未声明 {base} 权限")));
        }
        let live_allowed = match (base, argument) {
            ("network", Some(host)) => self
                .manager
                .has_network_permission(&access.public.plugin_id, host),
            ("command.invoke", Some(target)) => self.manager.has_permission(
                &access.public.plugin_id,
                &format!("command.invoke:{target}"),
            ),
            _ => self.manager.has_permission(&access.public.plugin_id, base),
        };
        if !live_allowed {
            return Err(permission_denied(&format!("缺少当前生效的 {base} 权限")));
        }
        Ok(snapshot)
    }

    /// 隔离存储文件路径：固定 `<plugin-data>/runtime-host/<file>`，键只作为 JSON 值。
    fn store_path(&self, access: &AccessContext, file: &str) -> PathBuf {
        access.public.data_dir.join("runtime-host").join(file)
    }

    /// 读取隔离 JSON map；文件缺失视为空，损坏或符号链接拒绝且不覆盖原件。
    fn load_map(
        &self,
        access: &AccessContext,
        file: &str,
    ) -> HostServiceResult<BTreeMap<String, String>> {
        let path = self.store_path(access, file);
        if let Ok(metadata) = fs::symlink_metadata(&path)
            && (metadata.file_type().is_symlink() || !metadata.is_file())
        {
            return Err(HostServiceError::new(
                ErrorCode::Internal,
                "隔离存储路径不是普通文件",
            ));
        }
        match fs::read(&path) {
            Ok(bytes) => serde_json::from_slice(&bytes).map_err(|_| {
                HostServiceError::new(ErrorCode::Internal, "隔离存储文件损坏，已保留原件")
            }),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(BTreeMap::new()),
            Err(_) => Err(HostServiceError::new(
                ErrorCode::Internal,
                "读取隔离存储失败",
            )),
        }
    }

    /// 原子写回隔离 JSON map：先写同目录临时文件并刷新，再替换目标，避免半写状态。
    fn save_map(
        &self,
        access: &AccessContext,
        file: &str,
        map: &BTreeMap<String, String>,
    ) -> HostServiceResult<()> {
        let path = self.store_path(access, file);
        let parent = path
            .parent()
            .ok_or_else(|| HostServiceError::new(ErrorCode::Internal, "隔离存储路径缺少父目录"))?;
        if let Ok(metadata) = fs::symlink_metadata(parent)
            && (metadata.file_type().is_symlink() || !metadata.is_dir())
        {
            return Err(HostServiceError::new(
                ErrorCode::Internal,
                "隔离存储目录不是普通目录",
            ));
        }
        fs::create_dir_all(parent)
            .map_err(|_| HostServiceError::new(ErrorCode::Internal, "创建隔离存储目录失败"))?;
        let bytes = serde_json::to_vec(map)
            .map_err(|_| HostServiceError::new(ErrorCode::Internal, "序列化隔离存储失败"))?;
        let seq = STORE_TMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let tmp = parent.join(format!(
            "{}.tmp-{}-{seq}",
            path.file_name()
                .and_then(|name| name.to_str())
                .unwrap_or("store"),
            std::process::id()
        ));
        let write_result = (|| -> std::io::Result<()> {
            let mut tmp_file = fs::File::create(&tmp)?;
            tmp_file.write_all(&bytes)?;
            tmp_file.sync_all()?;
            drop(tmp_file);
            fs::rename(&tmp, &path)
        })();
        if write_result.is_err() {
            let _ = fs::remove_file(&tmp);
            return Err(HostServiceError::new(
                ErrorCode::Internal,
                "替换隔离存储文件失败",
            ));
        }
        Ok(())
    }

    /// 串行化同进程读改写；锁中毒按内部错误拒绝而不是继续半状态写入。
    fn lock_store(&self) -> HostServiceResult<MutexGuard<'_, ()>> {
        self.store_lock
            .lock()
            .map_err(|_| HostServiceError::new(ErrorCode::Internal, "隔离存储锁已损坏"))
    }

    /// 读取存储键并校验 key；结果超过 v1 字符串上限时返回 resource-limit 而不截断数据。
    fn op_storage_get(
        &self,
        access: &AccessContext,
        key: &str,
    ) -> HostServiceResult<Option<String>> {
        self.authorize(access, "storage", None)?;
        validate_storage_key(key)?;
        let _guard = self.lock_store()?;
        let map = self.load_map(access, "storage.json")?;
        let value = map.get(key).cloned();
        ensure_result_string(value)
    }

    /// 校验值大小后写入隔离存储 map；值内容不进入错误或日志。
    fn op_storage_set(
        &self,
        access: &AccessContext,
        key: &str,
        value: &str,
    ) -> HostServiceResult<()> {
        self.authorize(access, "storage", None)?;
        validate_storage_key(key)?;
        validate_text_value(value)?;
        let _guard = self.lock_store()?;
        let mut map = self.load_map(access, "storage.json")?;
        map.insert(key.to_owned(), value.to_owned());
        self.save_map(access, "storage.json", &map)
    }

    /// 删除存储键；不存在时幂等成功，仍写入规范 map 保持原子性。
    fn op_storage_delete(&self, access: &AccessContext, key: &str) -> HostServiceResult<()> {
        self.authorize(access, "storage", None)?;
        validate_storage_key(key)?;
        let _guard = self.lock_store()?;
        let mut map = self.load_map(access, "storage.json")?;
        map.remove(key);
        self.save_map(access, "storage.json", &map)
    }

    /// 按前缀列出隔离存储键，结果升序且受 v1 string[] 上限约束。
    fn op_storage_list(
        &self,
        access: &AccessContext,
        prefix: Option<&str>,
    ) -> HostServiceResult<Vec<String>> {
        self.authorize(access, "storage", None)?;
        if let Some(prefix) = prefix
            && !prefix.is_empty()
        {
            validate_storage_key(prefix)?;
        }
        let _guard = self.lock_store()?;
        let map = self.load_map(access, "storage.json")?;
        let keys: Vec<String> = map
            .keys()
            .filter(|key| prefix.is_none_or(|prefix| key.starts_with(prefix)))
            .cloned()
            .collect();
        if keys.len() > 64 {
            return Err(HostServiceError::new(
                ErrorCode::ResourceLimit,
                "存储键列表超过 v1 64 项上限，请使用前缀过滤",
            ));
        }
        Ok(keys)
    }

    /// 读取插件设置键；与用户存储分文件保存，权限独立为 `settings`。
    fn op_settings_get(
        &self,
        access: &AccessContext,
        key: &str,
    ) -> HostServiceResult<Option<String>> {
        self.authorize(access, "settings", None)?;
        validate_storage_key(key)?;
        let _guard = self.lock_store()?;
        let map = self.load_map(access, "settings.json")?;
        ensure_result_string(map.get(key).cloned())
    }

    /// 写入插件设置键；只写插件独立目录的 settings.json。
    fn op_settings_set(
        &self,
        access: &AccessContext,
        key: &str,
        value: &str,
    ) -> HostServiceResult<()> {
        self.authorize(access, "settings", None)?;
        validate_storage_key(key)?;
        validate_text_value(value)?;
        let _guard = self.lock_store()?;
        let mut map = self.load_map(access, "settings.json")?;
        map.insert(key.to_owned(), value.to_owned());
        self.save_map(access, "settings.json", &map)
    }

    /// 剪贴板读取：结果按 v1 `string|null` 限制裁剪到 8192 字符，不记录文本。
    fn op_clipboard_read_text(&self, access: &AccessContext) -> HostServiceResult<Option<String>> {
        self.authorize(access, "clipboard.read", None)?;
        let value = self.bindings.clipboard.read_text(&access.public)?;
        Ok(value.map(|text| text.chars().take(MAX_RESULT_STRING_CHARS).collect()))
    }

    /// 剪贴板写文本：敏感标记原样交给注入后端，不写日志/存储。
    fn op_clipboard_write_text(
        &self,
        access: &AccessContext,
        text: &str,
        sensitive: bool,
    ) -> HostServiceResult<()> {
        self.authorize(access, "clipboard.write", None)?;
        self.bindings
            .clipboard
            .write_text(&access.public, text, sensitive)
    }

    /// 剪贴板历史调用：先按活请求实时核验 `clipboard.watch`，再交给历史服务
    /// 校验独立授权与参数，最后把结果对象编码成有界 JSON 字符串回执。
    fn op_clipboard_history(
        &self,
        access: &AccessContext,
        op: &str,
        payload: &str,
    ) -> HostServiceResult<String> {
        self.authorize(access, "clipboard.watch", None)?;
        let result = self
            .clipboard_history
            .dispatch(&access.public, op, payload)?;
        let encoded = serde_json::to_string(&result)
            .map_err(|_| HostServiceError::new(ErrorCode::Internal, "编码剪贴板历史结果失败"))?;
        if encoded.chars().count() > MAX_TEXT_CHARS {
            return Err(HostServiceError::new(
                ErrorCode::ResourceLimit,
                "剪贴板历史结果超过 v1 文本上限",
            ));
        }
        Ok(encoded)
    }

    /// 剪贴板写图片：只接受宿主签发、属于当前插件/代次的 image 句柄，≤16 MiB。
    fn op_clipboard_write_image(
        &self,
        access: &AccessContext,
        handle_id: &str,
        sensitive: bool,
    ) -> HostServiceResult<()> {
        self.authorize(access, "clipboard.write", None)?;
        let record = self.resources.lookup(
            &access.public.plugin_id,
            access.public.generation,
            handle_id,
            HandleDirection::Read,
        )?;
        if record.handle.kind != ResourceKind::Image {
            return Err(HostServiceError::new(
                ErrorCode::InvalidRequest,
                "clipboard.writeImage 需要图片资源句柄",
            ));
        }
        let bytes = read_image_bounded(&record.path, record.handle.size)?;
        let image = ClipboardImage {
            name: record.handle.name.clone(),
            mime: record.handle.mime.as_str().to_owned(),
            bytes,
        };
        self.bindings
            .clipboard
            .write_image(&access.public, &image, sensitive)
    }

    /// 直接复制插件生成的 PNG 字节：只要求 clipboard.write，不签发或放宽任何文件
    /// 句柄方向；先由有界 PNG 校验拒绝坏数据/超限图片，再交给注入 ClipboardBackend。
    fn op_clipboard_write_png(
        &self,
        access: &AccessContext,
        base64: &str,
        sensitive: bool,
    ) -> HostServiceResult<()> {
        self.authorize(access, "clipboard.write", None)?;
        let bytes = png::decode_png_base64(base64)?;
        let image = ClipboardImage {
            name: "clipboard.png".to_owned(),
            mime: "image/png".to_owned(),
            bytes,
        };
        self.bindings
            .clipboard
            .write_image(&access.public, &image, sensitive)
    }

    /// 让用户选择文件并签发只读句柄；扩展名筛选由宿主再次核对。
    fn op_files_pick(
        &self,
        access: &AccessContext,
        extensions: Option<&[String]>,
    ) -> HostServiceResult<Vec<runba_contracts::ResourceHandle>> {
        self.authorize(access, "files.open", None)?;
        let selected = self
            .bindings
            .resources
            .pick_files(&access.public, extensions)?;
        if selected.len() > MAX_PICKED_HANDLES {
            return Err(HostServiceError::new(
                ErrorCode::ResourceLimit,
                "一次选择返回的资源句柄超过 100 个",
            ));
        }
        let requests = selected
            .into_iter()
            .map(|item| IssueRequest {
                owner_plugin: &access.public.plugin_id,
                generation: access.public.generation,
                path: item.path,
                direction: HandleDirection::Read,
                origin: ResourceOrigin::FilePicker,
                name: item.name,
                mime: item.mime,
                kind: item.kind,
                extension_filter: extensions,
            })
            .collect();
        self.resources.issue_batch(requests)
    }

    /// 让用户选择保存位置并签发只写句柄；元数据由宿主验证，路径不返回插件。
    fn op_files_save(
        &self,
        access: &AccessContext,
        suggested_name: &str,
        mime: Option<&str>,
    ) -> HostServiceResult<runba_contracts::ResourceHandle> {
        self.authorize(access, "files.save", None)?;
        if suggested_name.trim().is_empty() || suggested_name.chars().any(char::is_control) {
            return Err(HostServiceError::new(
                ErrorCode::InvalidRequest,
                "suggestedName 必须是非空单行文件名",
            ));
        }
        let target = self
            .bindings
            .resources
            .save_file(&access.public, suggested_name, mime)?;
        self.resources.issue(IssueRequest {
            owner_plugin: &access.public.plugin_id,
            generation: access.public.generation,
            path: target.path,
            direction: HandleDirection::Write,
            origin: ResourceOrigin::FilePicker,
            name: target.name,
            mime: target.mime,
            kind: target.kind,
            extension_filter: None,
        })
    }

    /// 按只读句柄有界读取文本；错误不回显路径或文件内容。
    fn op_files_read_text(
        &self,
        access: &AccessContext,
        handle_id: &str,
        max_bytes: Option<i64>,
    ) -> HostServiceResult<FileReadTextOutput> {
        self.authorize(access, "files.open", None)?;
        let record = self.resources.lookup(
            &access.public.plugin_id,
            access.public.generation,
            handle_id,
            HandleDirection::Read,
        )?;
        let (text, truncated, size) = read_text_bounded(&record.path, max_bytes)?;
        Ok(FileReadTextOutput {
            text,
            truncated,
            size,
        })
    }

    /// 按只读句柄有界读取字节并编码标准 Base64。
    fn op_files_read_bytes(
        &self,
        access: &AccessContext,
        handle_id: &str,
        offset: Option<i64>,
        max_bytes: Option<i64>,
    ) -> HostServiceResult<FileReadBytesOutput> {
        self.authorize(access, "files.open", None)?;
        let record = self.resources.lookup(
            &access.public.plugin_id,
            access.public.generation,
            handle_id,
            HandleDirection::Read,
        )?;
        let (bytes, truncated, size) = read_bytes_bounded(&record.path, offset, max_bytes)?;
        Ok(FileReadBytesOutput {
            base64: STANDARD.encode(bytes),
            truncated,
            size,
        })
    }

    /// 按只写句柄写入文本并返回写入字节数与 SHA-256。
    fn op_files_write_text(
        &self,
        access: &AccessContext,
        handle_id: &str,
        text: &str,
        append: bool,
    ) -> HostServiceResult<FileWriteOutput> {
        self.authorize(access, "files.save", None)?;
        validate_text_value(text)?;
        let record = self.resources.lookup(
            &access.public.plugin_id,
            access.public.generation,
            handle_id,
            HandleDirection::Write,
        )?;
        let (written, sha256) = write_bytes_bounded(&record.path, text.as_bytes(), append)?;
        Ok(FileWriteOutput { written, sha256 })
    }

    /// 按只写句柄写入标准 Base64 字节，解码失败与超限均拒绝。
    fn op_files_write_bytes(
        &self,
        access: &AccessContext,
        handle_id: &str,
        base64: &str,
        append: bool,
    ) -> HostServiceResult<FileWriteOutput> {
        self.authorize(access, "files.save", None)?;
        if base64.len() > 8_388_608 {
            return Err(HostServiceError::new(
                ErrorCode::ResourceLimit,
                "Base64 数据超过 v1 上限",
            ));
        }
        let bytes = STANDARD.decode(base64).map_err(|_| {
            HostServiceError::new(ErrorCode::InvalidRequest, "base64 不是标准 Base64")
        })?;
        let record = self.resources.lookup(
            &access.public.plugin_id,
            access.public.generation,
            handle_id,
            HandleDirection::Write,
        )?;
        let (written, sha256) = write_bytes_bounded(&record.path, &bytes, append)?;
        Ok(FileWriteOutput { written, sha256 })
    }

    /// 受控网络抓取：验证 HTTPS/host 与当前 network 授权后交给注入传输，并对
    /// 响应做字节上限、MIME 规范化和有界文本解码；错误不回显 URL 或正文。
    fn op_network_fetch(
        &self,
        access: &AccessContext,
        url: &str,
        method: &str,
    ) -> HostServiceResult<NetworkFetchOutput> {
        let (_, host) = validate_https_url(url)?;
        if method != "GET" && method != "HEAD" {
            return Err(HostServiceError::new(
                ErrorCode::InvalidRequest,
                "network.fetch 仅支持 GET/HEAD",
            ));
        }
        self.authorize(access, "network", Some(&host))?;
        let response = self.bindings.network.fetch(&NetworkFetchRequest {
            url: url.to_owned(),
            method: method.to_owned(),
            max_bytes: MAX_NETWORK_BYTES,
        })?;
        if !(100..=599).contains(&response.status) {
            return Err(HostServiceError::new(
                ErrorCode::Internal,
                "受控网络响应状态超出 100–599",
            ));
        }
        let mut body = response.body;
        let mut truncated = response.truncated;
        if body.len() > MAX_NETWORK_BYTES {
            body.truncate(MAX_NETWORK_BYTES);
            truncated = true;
        }
        let mime = normalize_mime(&response.mime);
        let text = String::from_utf8_lossy(&body).into_owned();
        Ok(NetworkFetchOutput {
            status: i64::from(response.status),
            mime,
            text,
            truncated,
        })
    }

    /// 从操作系统安全随机源读取 1–1024 字节；不播种、不落盘、不写日志。
    fn op_random_bytes(&self, access: &AccessContext, length: usize) -> HostServiceResult<Vec<u8>> {
        self.authorize(access, "random", None)?;
        if !(1..=1024).contains(&length) {
            return Err(HostServiceError::new(
                ErrorCode::InvalidRequest,
                "random.bytes length 必须在 1–1024 之间",
            ));
        }
        let mut bytes = vec![0u8; length];
        fill_csprng(&mut bytes)?;
        Ok(bytes)
    }

    /// 跨插件调用：权限必须精确指向目标插件，目标插件当前必须 Active，再交注入回调。
    fn op_command_invoke(
        &self,
        access: &AccessContext,
        target_plugin: &str,
        command_id: &str,
    ) -> HostServiceResult<()> {
        if target_plugin == access.public.plugin_id {
            return Err(permission_denied("command.invoke 不能指向自身"));
        }
        self.authorize(access, "command.invoke", Some(target_plugin))?;
        let target = self
            .manager
            .authorization(target_plugin)
            .map_err(|_| HostServiceError::new(ErrorCode::NotFound, "目标插件不存在或未激活"))?;
        if !target.effective {
            return Err(HostServiceError::new(
                ErrorCode::NotFound,
                "目标插件当前未激活",
            ));
        }
        self.bindings
            .interaction
            .invoke_command(&access.public, target_plugin, command_id)
    }

    /// 确认对话框回调；默认后端拒绝，测试注入记录器验证参数与权限。
    fn op_dialog_confirm(
        &self,
        access: &AccessContext,
        title: &str,
        message: &str,
        confirm_label: Option<&str>,
        cancel_label: Option<&str>,
    ) -> HostServiceResult<bool> {
        self.authorize(access, "dialog", None)?;
        let request = ConfirmDialog {
            title: title.to_owned(),
            message: message.to_owned(),
            confirm_label: confirm_label.map(str::to_owned),
            cancel_label: cancel_label.map(str::to_owned),
        };
        self.bindings.interaction.confirm(&access.public, &request)
    }

    /// 通知回调；只转发标题/正文，不自动落日志。
    fn op_notification_show(
        &self,
        access: &AccessContext,
        title: &str,
        body: &str,
    ) -> HostServiceResult<()> {
        self.authorize(access, "notification", None)?;
        let request = NotificationRequest {
            title: title.to_owned(),
            body: body.to_owned(),
        };
        self.bindings.interaction.notify(&access.public, &request)
    }

    /// 窗口动作回调（P12 脚本路径；P13 同能力由运行时内部处理）。
    fn op_window_action(
        &self,
        access: &AccessContext,
        action: WindowAction,
    ) -> HostServiceResult<()> {
        self.authorize(access, "window", None)?;
        self.bindings
            .interaction
            .window_action(&access.public, action)
    }

    /// 插件请求打开外部 HTTPS 链接：无插件权限捷径但必须经宿主明确确认；
    /// 用户取消不会调用 open_url，确认成功后也只在注入的交互后端打开，禁止自动打开。
    fn op_app_open_url(&self, access: &AccessContext, url: &str) -> HostServiceResult<bool> {
        self.ensure_live(access)?;
        let (_, _host) = validate_https_url(url)?;
        let dialog = ConfirmDialog {
            title: "确认打开外部链接".to_owned(),
            message: format!(
                "插件 {} 请求在浏览器中打开此链接：{}",
                access.public.plugin_id, url
            ),
            confirm_label: Some("打开".to_owned()),
            cancel_label: Some("取消".to_owned()),
        };
        if !self.bindings.interaction.confirm(&access.public, &dialog)? {
            return Ok(false);
        }
        self.bindings.interaction.open_url(&access.public, url)?;
        Ok(true)
    }

    /// 记录插件显式日志：只保留清洗后的单行文本和上限内长度，不记录参数或结果。
    fn op_logger_log(
        &self,
        access: &AccessContext,
        level: &str,
        message: &str,
    ) -> HostServiceResult<()> {
        self.ensure_live(access)?;
        if !matches!(level, "debug" | "info" | "warn" | "error") {
            return Err(HostServiceError::new(
                ErrorCode::InvalidRequest,
                "logger level 必须是 debug/info/warn/error",
            ));
        }
        let cleaned: String = message
            .chars()
            .map(|character| {
                if character.is_control() {
                    ' '
                } else {
                    character
                }
            })
            .take(MAX_LOG_CHARS)
            .collect();
        let entry = HostLogEntry {
            plugin_id: access.public.plugin_id.clone(),
            instance_id: access.public.instance_id.clone(),
            level: level.to_owned(),
            message: cleaned.trim().to_owned(),
            at_unix_ms: now_unix_ms(),
        };
        let mut logs = self
            .logs
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        logs.push_back(entry);
        while logs.len() > MAX_LOG_ENTRIES {
            logs.pop_front();
        }
        Ok(())
    }

    /// 创建订阅台账记录并返回不可预测 UUID；P13 订阅由运行时自身处理，不走此表。
    fn add_subscription(
        &self,
        access: &AccessContext,
        kind: SubscriptionKind,
    ) -> HostServiceResult<String> {
        let id = secure_uuid()?;
        self.subscriptions
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .insert(
                id.clone(),
                SubscriptionRecord {
                    plugin_id: access.public.plugin_id.clone(),
                    kind,
                },
            );
        Ok(id)
    }

    /// 移除当前插件自己的订阅；不存在或其他插件持有的 ID 统一返回 not-found。
    fn remove_subscription(
        &self,
        access: &AccessContext,
        kind: SubscriptionKind,
        id: &str,
    ) -> HostServiceResult<()> {
        let mut subscriptions = self
            .subscriptions
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let Some(record) = subscriptions.get(id) else {
            return Err(HostServiceError::new(
                ErrorCode::NotFound,
                "订阅不存在或已取消",
            ));
        };
        if record.plugin_id != access.public.plugin_id || record.kind != kind {
            return Err(HostServiceError::new(
                ErrorCode::NotFound,
                "订阅不存在或已取消",
            ));
        }
        subscriptions.remove(id);
        Ok(())
    }

    /// P12 方法分派：全部业务方法调用与 P13 相同的 `op_*`，仅在此处解析 v1 JSON 参数
    /// 与构造扁平结果字段。
    fn dispatch_script(
        &self,
        access: &AccessContext,
        call: &HostCall,
    ) -> HostServiceResult<BTreeMap<String, Value>> {
        let mut result = BTreeMap::new();
        let args = &call.args;
        match call.method {
            HostMethod::AppInfo => {
                self.ensure_live(access)?;
                result.insert("version".to_owned(), json!(self.host_version));
                result.insert("platform".to_owned(), json!(platform_name()));
            }
            HostMethod::AppOpenUrl => {
                let url = arg_str(args, "url")?;
                let opened = self.op_app_open_url(access, url)?;
                result.insert("opened".to_owned(), json!(opened));
            }
            HostMethod::PlatformInfo => {
                self.ensure_live(access)?;
                result.insert("platform".to_owned(), json!(platform_name()));
                result.insert("arch".to_owned(), json!(std::env::consts::ARCH));
                result.insert("locales".to_owned(), json!(self.locales));
            }
            HostMethod::ContextCurrent => {
                self.ensure_live(access)?;
                return Err(HostServiceError::new(
                    ErrorCode::Internal,
                    "context.current 必须由运行时返回冻结上下文",
                ));
            }
            HostMethod::StorageGet => {
                let key = arg_str(args, "key")?;
                let value = self.op_storage_get(access, key)?;
                result.insert("value".to_owned(), json!(value));
            }
            HostMethod::StorageSet => {
                let key = arg_str(args, "key")?;
                let value = arg_str(args, "value")?;
                self.op_storage_set(access, key, value)?;
            }
            HostMethod::StorageDelete => {
                let key = arg_str(args, "key")?;
                self.op_storage_delete(access, key)?;
            }
            HostMethod::StorageList => {
                let prefix = arg_opt_str(args, "prefix")?;
                let keys = self.op_storage_list(access, prefix)?;
                result.insert("keys".to_owned(), json!(keys));
            }
            HostMethod::SettingsGet => {
                let key = arg_str(args, "key")?;
                let value = self.op_settings_get(access, key)?;
                result.insert("value".to_owned(), json!(value));
            }
            HostMethod::SettingsSet => {
                let key = arg_str(args, "key")?;
                let value = arg_str(args, "value")?;
                self.op_settings_set(access, key, value)?;
            }
            HostMethod::ClipboardReadText => {
                let text = self.op_clipboard_read_text(access)?;
                result.insert("text".to_owned(), json!(text));
            }
            HostMethod::ClipboardWriteText => {
                let text = arg_str(args, "text")?;
                let sensitive = arg_bool_default(args, "sensitive", false)?;
                self.op_clipboard_write_text(access, text, sensitive)?;
            }
            HostMethod::ClipboardWriteImage => {
                let handle_id = arg_str(args, "handleId")?;
                let sensitive = arg_bool_default(args, "sensitive", false)?;
                self.op_clipboard_write_image(access, handle_id, sensitive)?;
            }
            HostMethod::ClipboardWritePng => {
                let base64 = arg_str(args, "base64")?;
                let sensitive = arg_bool_default(args, "sensitive", false)?;
                self.op_clipboard_write_png(access, base64, sensitive)?;
            }
            HostMethod::ClipboardSubscribe => {
                self.authorize(access, "clipboard.watch", None)?;
                let id = self.add_subscription(access, SubscriptionKind::Clipboard)?;
                result.insert("subscriptionId".to_owned(), json!(id));
            }
            HostMethod::ClipboardUnsubscribe => {
                self.authorize(access, "clipboard.watch", None)?;
                let id = arg_str(args, "subscriptionId")?;
                self.remove_subscription(access, SubscriptionKind::Clipboard, id)?;
            }
            HostMethod::ClipboardHistory => {
                let op = arg_str(args, "op")?;
                let payload = arg_str(args, "payload")?;
                let encoded = self.op_clipboard_history(access, op, payload)?;
                result.insert("result".to_owned(), json!(encoded));
            }
            HostMethod::FilesPick => {
                let extensions = arg_opt_string_list(args, "extensions")?;
                let handles = self.op_files_pick(access, extensions.as_deref())?;
                result.insert("handles".to_owned(), json!(handles));
            }
            HostMethod::FilesSave => {
                let suggested_name = arg_str(args, "suggestedName")?;
                let mime = arg_opt_str(args, "mime")?;
                let handle = self.op_files_save(access, suggested_name, mime)?;
                result.insert("handle".to_owned(), json!(handle));
            }
            HostMethod::FilesReadText => {
                let handle_id = arg_str(args, "handleId")?;
                let max_bytes = arg_opt_i64(args, "maxBytes")?;
                let output = self.op_files_read_text(access, handle_id, max_bytes)?;
                result.insert("text".to_owned(), json!(output.text));
                result.insert("truncated".to_owned(), json!(output.truncated));
                result.insert("size".to_owned(), json!(output.size));
            }
            HostMethod::FilesReadBytes => {
                let handle_id = arg_str(args, "handleId")?;
                let offset = arg_opt_i64(args, "offset")?;
                let max_bytes = arg_opt_i64(args, "maxBytes")?;
                let output = self.op_files_read_bytes(access, handle_id, offset, max_bytes)?;
                result.insert("base64".to_owned(), json!(output.base64));
                result.insert("truncated".to_owned(), json!(output.truncated));
                result.insert("size".to_owned(), json!(output.size));
            }
            HostMethod::FilesWriteText => {
                let handle_id = arg_str(args, "handleId")?;
                let text = arg_str(args, "text")?;
                let append = arg_bool_default(args, "append", false)?;
                let output = self.op_files_write_text(access, handle_id, text, append)?;
                result.insert("written".to_owned(), json!(output.written));
                result.insert("sha256".to_owned(), json!(output.sha256));
            }
            HostMethod::FilesWriteBytes => {
                let handle_id = arg_str(args, "handleId")?;
                let base64 = arg_str(args, "base64")?;
                let append = arg_bool_default(args, "append", false)?;
                let output = self.op_files_write_bytes(access, handle_id, base64, append)?;
                result.insert("written".to_owned(), json!(output.written));
                result.insert("sha256".to_owned(), json!(output.sha256));
            }
            HostMethod::NetworkFetch => {
                let url = arg_str(args, "url")?;
                let method = arg_opt_str(args, "method")?.unwrap_or("GET");
                let output = self.op_network_fetch(access, url, method)?;
                result.insert("status".to_owned(), json!(output.status));
                result.insert("mime".to_owned(), json!(output.mime));
                result.insert("text".to_owned(), json!(output.text));
                result.insert("truncated".to_owned(), json!(output.truncated));
            }
            HostMethod::RandomBytes => {
                let length = arg_i64(args, "length")?;
                if !(1..=1024).contains(&length) {
                    return Err(HostServiceError::new(
                        ErrorCode::InvalidRequest,
                        "random.bytes length 必须在 1–1024 之间",
                    ));
                }
                let bytes = self.op_random_bytes(access, length as usize)?;
                result.insert("base64".to_owned(), json!(STANDARD.encode(&bytes)));
                result.insert("length".to_owned(), json!(bytes.len()));
            }
            HostMethod::WindowHide => {
                self.op_window_action(access, WindowAction::Hide)?;
            }
            HostMethod::WindowDetach => {
                self.op_window_action(access, WindowAction::Detach)?;
            }
            HostMethod::ThemeCurrent => {
                self.ensure_live(access)?;
                result.insert("dark".to_owned(), json!(self.theme_dark()));
            }
            HostMethod::ThemeSubscribe => {
                self.ensure_live(access)?;
                let id = self.add_subscription(access, SubscriptionKind::Theme)?;
                result.insert("subscriptionId".to_owned(), json!(id));
            }
            HostMethod::ThemeUnsubscribe => {
                self.ensure_live(access)?;
                let id = arg_str(args, "subscriptionId")?;
                self.remove_subscription(access, SubscriptionKind::Theme, id)?;
            }
            HostMethod::DialogConfirm => {
                let title = arg_str(args, "title")?;
                let message = arg_str(args, "message")?;
                let confirm_label = arg_opt_str(args, "confirmLabel")?;
                let cancel_label = arg_opt_str(args, "cancelLabel")?;
                let confirmed =
                    self.op_dialog_confirm(access, title, message, confirm_label, cancel_label)?;
                result.insert("confirmed".to_owned(), json!(confirmed));
            }
            HostMethod::NotificationShow => {
                let title = arg_str(args, "title")?;
                let body = arg_str(args, "body")?;
                self.op_notification_show(access, title, body)?;
            }
            HostMethod::LoggerLog => {
                let level = arg_str(args, "level")?;
                let message = arg_str(args, "message")?;
                self.op_logger_log(access, level, message)?;
            }
            HostMethod::CommandInvoke => {
                let target = arg_str(args, "pluginId")?;
                let command = arg_str(args, "commandId")?;
                self.op_command_invoke(access, target, command)?;
            }
        }
        Ok(result)
    }
}

impl HostCallHandler for HostServiceStack {
    /// P12 入口：解析活请求描述符/代次并转交统一 `dispatch_script`，错误保持 v1
    /// 稳定码与可重试标记；`context.current` 返回冻结请求副本而不进入业务服务。
    fn call(
        &self,
        context: HostCallContext<'_>,
        call: &HostCall,
    ) -> Result<BTreeMap<String, Value>, HostCallError> {
        let result = (|| -> HostServiceResult<BTreeMap<String, Value>> {
            let access = self.access_from_script(&context)?;
            if call.method == HostMethod::ContextCurrent {
                self.ensure_live(&access)?;
                let mut map = BTreeMap::new();
                map.insert(
                    "context".to_owned(),
                    serde_json::to_value(&context.request.context).map_err(|_| {
                        HostServiceError::new(ErrorCode::Internal, "序列化冻结上下文失败")
                    })?,
                );
                return Ok(map);
            }
            self.dispatch_script(&access, call)
        })();
        result.map_err(to_host_call_error)
    }
}

impl HostServices for HostServiceStack {
    /// P13 剪贴板读入口复用统一实现与实时权限核验。
    fn clipboard_read_text(
        &self,
        context: &HostServiceContext,
    ) -> HostServiceResult<Option<String>> {
        let access = Self::access_from_nsh(context);
        self.op_clipboard_read_text(&access)
    }

    /// P13 剪贴板写文本入口；敏感标记原样传给注入后端。
    fn clipboard_write_text(
        &self,
        context: &HostServiceContext,
        text: &str,
        sensitive: bool,
    ) -> HostServiceResult<()> {
        let access = Self::access_from_nsh(context);
        self.op_clipboard_write_text(&access, text, sensitive)
    }

    /// P13 剪贴板写图片入口；句柄归属、方向与大小由统一资源表核验。
    fn clipboard_write_image(
        &self,
        context: &HostServiceContext,
        handle_id: &str,
        sensitive: bool,
    ) -> HostServiceResult<()> {
        let access = Self::access_from_nsh(context);
        self.op_clipboard_write_image(&access, handle_id, sensitive)
    }

    /// P13 直接复制 PNG 入口；与 P12 共用同一有界校验与剪贴板后端写入。
    fn clipboard_write_png(
        &self,
        context: &HostServiceContext,
        base64: &str,
        sensitive: bool,
    ) -> HostServiceResult<()> {
        let access = Self::access_from_nsh(context);
        self.op_clipboard_write_png(&access, base64, sensitive)
    }

    /// P13 确认后打开 HTTPS 链接入口；与 P12 共用同一宿主确认与交互后端。
    fn app_open_url(&self, context: &HostServiceContext, url: &str) -> HostServiceResult<bool> {
        let access = Self::access_from_nsh(context);
        self.op_app_open_url(&access, url)
    }

    /// P13 剪贴板历史入口复用同一实时授权、独立授权与有界 JSON 编码实现。
    fn clipboard_history(
        &self,
        context: &HostServiceContext,
        op: &str,
        payload: &str,
    ) -> HostServiceResult<String> {
        let access = Self::access_from_nsh(context);
        self.op_clipboard_history(&access, op, payload)
    }

    /// P13 隔离存储读取入口。
    fn storage_get(
        &self,
        context: &HostServiceContext,
        key: &str,
    ) -> HostServiceResult<Option<String>> {
        let access = Self::access_from_nsh(context);
        self.op_storage_get(&access, key)
    }

    /// P13 隔离存储写入入口。
    fn storage_set(
        &self,
        context: &HostServiceContext,
        key: &str,
        value: &str,
    ) -> HostServiceResult<()> {
        let access = Self::access_from_nsh(context);
        self.op_storage_set(&access, key, value)
    }

    /// P13 隔离存储删除入口。
    fn storage_delete(&self, context: &HostServiceContext, key: &str) -> HostServiceResult<()> {
        let access = Self::access_from_nsh(context);
        self.op_storage_delete(&access, key)
    }

    /// P13 隔离存储列表入口。
    fn storage_list(
        &self,
        context: &HostServiceContext,
        prefix: Option<&str>,
    ) -> HostServiceResult<Vec<String>> {
        let access = Self::access_from_nsh(context);
        self.op_storage_list(&access, prefix)
    }

    /// P13 文件选择入口；必须由注入资源后端返回用户选择结果。
    fn files_pick(
        &self,
        context: &HostServiceContext,
        extensions: Option<&[String]>,
    ) -> HostServiceResult<Vec<runba_contracts::ResourceHandle>> {
        let access = Self::access_from_nsh(context);
        self.op_files_pick(&access, extensions)
    }

    /// P13 保存位置选择入口。
    fn files_save(
        &self,
        context: &HostServiceContext,
        suggested_name: &str,
        mime: Option<&str>,
    ) -> HostServiceResult<runba_contracts::ResourceHandle> {
        let access = Self::access_from_nsh(context);
        self.op_files_save(&access, suggested_name, mime)
    }

    /// P13 按句柄有界读取文本入口。
    fn files_read_text(
        &self,
        context: &HostServiceContext,
        handle_id: &str,
        max_bytes: Option<i64>,
    ) -> HostServiceResult<FileReadTextOutput> {
        let access = Self::access_from_nsh(context);
        self.op_files_read_text(&access, handle_id, max_bytes)
    }

    /// P13 按句柄有界读取字节入口。
    fn files_read_bytes(
        &self,
        context: &HostServiceContext,
        handle_id: &str,
        offset: Option<i64>,
        max_bytes: Option<i64>,
    ) -> HostServiceResult<FileReadBytesOutput> {
        let access = Self::access_from_nsh(context);
        self.op_files_read_bytes(&access, handle_id, offset, max_bytes)
    }

    /// P13 按保存句柄写入文本入口。
    fn files_write_text(
        &self,
        context: &HostServiceContext,
        handle_id: &str,
        text: &str,
        append: bool,
    ) -> HostServiceResult<FileWriteOutput> {
        let access = Self::access_from_nsh(context);
        self.op_files_write_text(&access, handle_id, text, append)
    }

    /// P13 按保存句柄写入 Base64 字节入口。
    fn files_write_bytes(
        &self,
        context: &HostServiceContext,
        handle_id: &str,
        base64: &str,
        append: bool,
    ) -> HostServiceResult<FileWriteOutput> {
        let access = Self::access_from_nsh(context);
        self.op_files_write_bytes(&access, handle_id, base64, append)
    }

    /// P13 受控网络抓取入口。
    fn network_fetch(
        &self,
        context: &HostServiceContext,
        url: &str,
        method: &str,
    ) -> HostServiceResult<NetworkFetchOutput> {
        let access = Self::access_from_nsh(context);
        self.op_network_fetch(&access, url, method)
    }

    /// P13 CSPRNG 入口；由 P13 运行时编码 Base64，服务只返回原始安全随机字节。
    fn random_bytes(
        &self,
        context: &HostServiceContext,
        length: usize,
    ) -> HostServiceResult<Vec<u8>> {
        let access = Self::access_from_nsh(context);
        self.op_random_bytes(&access, length)
    }

    /// P13 设置读取入口。
    fn settings_get(
        &self,
        context: &HostServiceContext,
        key: &str,
    ) -> HostServiceResult<Option<String>> {
        let access = Self::access_from_nsh(context);
        self.op_settings_get(&access, key)
    }

    /// P13 设置写入入口。
    fn settings_set(
        &self,
        context: &HostServiceContext,
        key: &str,
        value: &str,
    ) -> HostServiceResult<()> {
        let access = Self::access_from_nsh(context);
        self.op_settings_set(&access, key, value)
    }

    /// P13 跨插件命令调用入口。
    fn command_invoke(
        &self,
        context: &HostServiceContext,
        target_plugin: &str,
        command_id: &str,
    ) -> HostServiceResult<()> {
        let access = Self::access_from_nsh(context);
        self.op_command_invoke(&access, target_plugin, command_id)
    }

    /// P13 确认对话框入口。
    fn dialog_confirm(
        &self,
        context: &HostServiceContext,
        title: &str,
        message: &str,
        confirm_label: Option<&str>,
        cancel_label: Option<&str>,
    ) -> HostServiceResult<bool> {
        let access = Self::access_from_nsh(context);
        self.op_dialog_confirm(&access, title, message, confirm_label, cancel_label)
    }

    /// P13 通知入口。
    fn notification_show(
        &self,
        context: &HostServiceContext,
        title: &str,
        body: &str,
    ) -> HostServiceResult<()> {
        let access = Self::access_from_nsh(context);
        self.op_notification_show(&access, title, body)
    }
}

/// 将服务错误转为 P12 `HostCallError`，保留稳定码与可重试标记。
fn to_host_call_error(error: HostServiceError) -> HostCallError {
    let mut mapped = HostCallError::new(error.code, error.message);
    if error.retryable {
        mapped = mapped.retryable(true);
    }
    mapped
}

/// 构造统一权限拒绝错误，文案不包含用户数据或路径。
fn permission_denied(message: &str) -> HostServiceError {
    HostServiceError::new(ErrorCode::PermissionDenied, message)
}

/// 校验存储键与 v1 规则一致：`[a-z0-9][a-z0-9._-]{0,63}`，且不含 `..` 或以点结尾。
fn validate_storage_key(key: &str) -> HostServiceResult<()> {
    let bytes = key.as_bytes();
    let valid = !bytes.is_empty()
        && bytes.len() <= 64
        && (bytes[0].is_ascii_lowercase() || bytes[0].is_ascii_digit())
        && bytes[1..].iter().all(|byte| {
            byte.is_ascii_lowercase()
                || byte.is_ascii_digit()
                || matches!(*byte, b'.' | b'_' | b'-')
        })
        && !key.contains("..")
        && !key.ends_with('.');
    if valid {
        Ok(())
    } else {
        Err(HostServiceError::new(
            ErrorCode::InvalidRequest,
            "存储键不符合 v1 格式",
        ))
    }
}

/// 校验文本写入不超过 v1 `text` 的 1 MiB 字符上限。
fn validate_text_value(value: &str) -> HostServiceResult<()> {
    if value.chars().count() > MAX_TEXT_CHARS {
        return Err(HostServiceError::new(
            ErrorCode::ResourceLimit,
            "文本超过 v1 1 MiB 字符上限",
        ));
    }
    Ok(())
}

/// 结果 value 超过 v1 字符串读取上限时返回错误，不截断用户存储数据。
fn ensure_result_string(value: Option<String>) -> HostServiceResult<Option<String>> {
    if value
        .as_ref()
        .is_some_and(|text| text.chars().count() > MAX_RESULT_STRING_CHARS)
    {
        return Err(HostServiceError::new(
            ErrorCode::ResourceLimit,
            "存储值超过 v1 读取上限",
        ));
    }
    Ok(value)
}

/// 判断一条权限授权是否匹配所需基础权限与参数（网络域名通配/精确目标插件）。
fn grant_matches(grant: &str, required_base: &str, required_argument: Option<&str>) -> bool {
    let (base, argument) = match grant.split_once(':') {
        Some((base, argument)) => (base, Some(argument)),
        None => (grant, None),
    };
    if base != required_base {
        return false;
    }
    match required_argument {
        None => argument.is_none(),
        Some(target) => match required_base {
            "network" => argument.is_some_and(|allowed| domain_matches(allowed, target)),
            _ => argument == Some(target),
        },
    }
}

/// 校验受控网络 URL：必须 HTTPS、无凭据、无显式端口、host 为公开域名且非 IP/本地名。
fn validate_https_url(raw: &str) -> HostServiceResult<(Url, String)> {
    if raw.is_empty() || raw.chars().count() > 8192 {
        return Err(HostServiceError::new(
            ErrorCode::InvalidRequest,
            "network.fetch URL 长度超出范围",
        ));
    }
    if raw
        .chars()
        .any(|character| character.is_control() || character.is_whitespace())
    {
        return Err(HostServiceError::new(
            ErrorCode::InvalidRequest,
            "URL 不能包含空白或控制字符",
        ));
    }
    let url = Url::parse(raw).map_err(|_| {
        HostServiceError::new(ErrorCode::InvalidRequest, "network.fetch URL 无法解析")
    })?;
    if url.scheme() != "https" {
        return Err(HostServiceError::new(
            ErrorCode::InvalidRequest,
            "network.fetch 只允许 HTTPS",
        ));
    }
    if !url.username().is_empty() || url.password().is_some() {
        return Err(HostServiceError::new(
            ErrorCode::InvalidRequest,
            "network.fetch URL 不能包含凭据",
        ));
    }
    if has_explicit_port(raw) || url.port().is_some() {
        return Err(HostServiceError::new(
            ErrorCode::InvalidRequest,
            "network.fetch URL 不能包含显式端口",
        ));
    }
    let host = url
        .host_str()
        .ok_or_else(|| {
            HostServiceError::new(ErrorCode::InvalidRequest, "network.fetch URL 缺少 host")
        })?
        .to_ascii_lowercase();
    if !is_public_network_host(&host) {
        return Err(HostServiceError::new(
            ErrorCode::InvalidRequest,
            "network.fetch host 必须是公开域名",
        ));
    }
    Ok((url, host))
}

/// 判断 URL authority 是否显式写了端口（包括默认 `:443`；url crate 会归一化掉）。
fn has_explicit_port(raw: &str) -> bool {
    let Some((_, rest)) = raw.split_once("://") else {
        return false;
    };
    let authority = rest.split(['/', '?', '#']).next().unwrap_or_default();
    if let Some(rest) = authority.strip_prefix('[') {
        rest.find(']')
            .is_some_and(|end| rest[end + 1..].starts_with(':'))
    } else {
        authority.contains(':')
    }
}

/// 校验网络 host 为公开域名：拒绝 IP 字面量、localhost 与本地私有后缀。
fn is_public_network_host(host: &str) -> bool {
    if host.is_empty() || host.len() > 253 {
        return false;
    }
    if host.parse::<IpAddr>().is_ok()
        || host.starts_with('[')
        || host.contains(':')
        || host == "localhost"
        || host.ends_with(".localhost")
        || host.ends_with(".local")
        || host.ends_with(".internal")
        || host.ends_with(".localdomain")
        || host.ends_with(".home.arpa")
    {
        return false;
    }
    let labels: Vec<&str> = host.split('.').collect();
    if labels.len() < 2 {
        return false;
    }
    labels.iter().all(|label| {
        !label.is_empty()
            && label.len() <= 63
            && !label.starts_with('-')
            && !label.ends_with('-')
            && label
                .bytes()
                .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-')
    })
}

/// 使用 getrandom 填充操作系统安全随机源；失败时不回退到时间戳/关联 UUID。
fn fill_csprng(bytes: &mut [u8]) -> HostServiceResult<()> {
    getrandom::fill(bytes).map_err(|_| {
        HostServiceError::new(ErrorCode::Unavailable, "系统安全随机源不可用").retryable()
    })
}

/// 生成不可预测的小写 UUID v4，用于资源句柄和订阅 ID；与关联 UUID 生成器隔离。
pub(super) fn secure_uuid() -> HostServiceResult<String> {
    let mut bytes = [0u8; 16];
    fill_csprng(&mut bytes)?;
    bytes[6] = (bytes[6] & 0x0f) | 0x40;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    Ok(format!(
        "{:02x}{:02x}{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}",
        bytes[0],
        bytes[1],
        bytes[2],
        bytes[3],
        bytes[4],
        bytes[5],
        bytes[6],
        bytes[7],
        bytes[8],
        bytes[9],
        bytes[10],
        bytes[11],
        bytes[12],
        bytes[13],
        bytes[14],
        bytes[15]
    ))
}

/// 归一化网络响应 MIME；非法值回退 text/plain，保证结果通过 v1 校验。
fn normalize_mime(raw: &str) -> String {
    let base = raw
        .split(';')
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    if resources::is_valid_mime(&base) {
        base
    } else {
        "text/plain".to_owned()
    }
}

/// 读取当前 Unix 毫秒时间，仅用于日志条目时间戳。
fn now_unix_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_millis() as u64)
        .unwrap_or(0)
}

/// 从已校验 args 读取必填字符串；缺失/类型错误仍返回稳定 invalid-request。
fn arg_str<'a>(args: &'a BTreeMap<String, Value>, key: &str) -> HostServiceResult<&'a str> {
    args.get(key)
        .and_then(Value::as_str)
        .ok_or_else(|| HostServiceError::new(ErrorCode::InvalidRequest, format!("缺少参数 {key}")))
}

/// 读取可选字符串；字段存在但类型错误时拒绝。
fn arg_opt_str<'a>(
    args: &'a BTreeMap<String, Value>,
    key: &str,
) -> HostServiceResult<Option<&'a str>> {
    match args.get(key) {
        None => Ok(None),
        Some(Value::String(value)) => Ok(Some(value)),
        Some(_) => Err(HostServiceError::new(
            ErrorCode::InvalidRequest,
            format!("参数 {key} 类型错误"),
        )),
    }
}

/// 读取必填整数参数。
fn arg_i64(args: &BTreeMap<String, Value>, key: &str) -> HostServiceResult<i64> {
    args.get(key).and_then(Value::as_i64).ok_or_else(|| {
        HostServiceError::new(ErrorCode::InvalidRequest, format!("缺少整数参数 {key}"))
    })
}

/// 读取可选整数参数。
fn arg_opt_i64(args: &BTreeMap<String, Value>, key: &str) -> HostServiceResult<Option<i64>> {
    match args.get(key) {
        None => Ok(None),
        Some(Value::Number(number)) => number.as_i64().map(Some).ok_or_else(|| {
            HostServiceError::new(ErrorCode::InvalidRequest, format!("参数 {key} 不是整数"))
        }),
        Some(_) => Err(HostServiceError::new(
            ErrorCode::InvalidRequest,
            format!("参数 {key} 不是整数"),
        )),
    }
}

/// 读取可选布尔参数并提供默认值。
fn arg_bool_default(
    args: &BTreeMap<String, Value>,
    key: &str,
    default: bool,
) -> HostServiceResult<bool> {
    match args.get(key) {
        None => Ok(default),
        Some(Value::Bool(value)) => Ok(*value),
        Some(_) => Err(HostServiceError::new(
            ErrorCode::InvalidRequest,
            format!("参数 {key} 不是布尔值"),
        )),
    }
}

/// 读取可选字符串数组参数（如 files.pick extensions）。
fn arg_opt_string_list(
    args: &BTreeMap<String, Value>,
    key: &str,
) -> HostServiceResult<Option<Vec<String>>> {
    match args.get(key) {
        None => Ok(None),
        Some(Value::Array(items)) => {
            let mut output = Vec::with_capacity(items.len());
            for item in items {
                let Some(value) = item.as_str() else {
                    return Err(HostServiceError::new(
                        ErrorCode::InvalidRequest,
                        format!("参数 {key} 只能包含字符串"),
                    ));
                };
                output.push(value.to_owned());
            }
            Ok(Some(output))
        }
        Some(_) => Err(HostServiceError::new(
            ErrorCode::InvalidRequest,
            format!("参数 {key} 不是字符串数组"),
        )),
    }
}
