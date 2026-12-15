// @author kongweiguang

//! NSH 运行时核心：实例注册、实例级 HostChannel、逐次权限核验与受控方法分派。
//!
//! 每个打开的面板拥有独立 `HostChannel` 与随机实例 ID；HostChannel 处理器闭包只
//! 持有弱引用和实例令牌，所有调用先核对实例存活/代次/授权 epoch，再冻结该次调用
//! 的活请求副本做 v1 校验。权限查询与敏感方法执行都逐次回调 `AuthorizationOracle`
//! 和 `HostServices`，不在运行时内部缓存长期授权或直接调用系统能力。

use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, Weak};
use std::time::Instant;

use base64::Engine as _;
use nsh_engine::{HostCall as NshHostCall, HostChannel};
use runba_contracts::{
    ErrorCode, Event, EventKind, EventType, HostCall, HostCallResult, HostMethod, Permission,
    Request, Uuid, host_method_policy, validate_event_for_instance, validate_host_call_for_request,
};
use runba_plugin_manager::RuntimeDescriptor;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use crate::auth::{AuthorizationOracle, effective_grants};
use crate::config::NshRuntimeConfig;
use crate::error::{NshError, NshErrorKind};
use crate::ids::{UuidFactory, now_unix_ms};
use crate::policy::{
    HOST_CALL_NAME, HOST_EVENT_NAME, NshLaunch, SelectedCommand, build_policy, build_request,
    ensure_descriptor_authorization, read_bundle_source, read_descriptor_source,
    select_view_command,
};
use crate::protocol::{
    CallIdentity, decode_host_call_value, error_result, map_validation_error, ok_result,
    validate_result_before_reply,
};
use crate::services::{
    HostServiceContext, HostServiceError, HostServiceResult, HostServices, LocalHostServices,
};
use crate::stop::NshStopReason;
use crate::ui_sets::ensure_nsh_ui_sets;

/// 实例令牌：每次打开面板绑定插件、请求、实例、代次、授权 epoch 与绑定代次。
///
/// HostChannel 处理器闭包持有该令牌；任何旧实例或旧代次的迟到调用即使绕过 NSH
/// 队列，也会在核心注册表比对失败后被拒绝，不能进入新实例或宿主服务。
/// `epoch` 仍是打开时的公开授权 epoch（每次权限变更递增），`binding_epoch` 是
/// 仅失效事件提升的绑定连续性标识；后续 host.call 核对绑定代次，使真正新增
/// 权限时存活面板可继续调用，同时旧令牌无法在撤销重授/重启/升级/重装后复活。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InstanceToken {
    pub plugin_id: String,
    pub instance_id: String,
    pub request_id: String,
    pub generation: u64,
    pub epoch: u64,
    #[serde(default)]
    pub binding_epoch: u64,
}

/// 核心实例状态；由运行时状态机与面板生命周期共同推进。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum InstanceStatus {
    Active,
    Hidden,
    Stopped,
    Reclaimed,
    Failed,
}

impl InstanceStatus {
    /// 输出稳定状态名。
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Active => "active",
            Self::Hidden => "hidden",
            Self::Stopped => "stopped",
            Self::Reclaimed => "reclaimed",
            Self::Failed => "failed",
        }
    }

    /// 是否仍允许处理 HostChannel 回调；隐藏实例短期保留，停止/回收/失败均拒绝。
    pub fn is_live(self) -> bool {
        matches!(self, Self::Active | Self::Hidden)
    }
}

/// 一次打开面板的会话返回；面板持有令牌与各自独立的 HostChannel。
#[derive(Debug, Clone)]
pub struct NshSession {
    pub token: InstanceToken,
    pub request: Request,
    pub channel: HostChannel,
    pub source: String,
    pub entry_path: PathBuf,
    pub nsh_data_dir: PathBuf,
}

/// `HostServices` 收到的一次调用快照状态的只读副本，供测试与文档检查。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HostLogEntry {
    pub plugin_id: String,
    pub instance_id: String,
    pub level: String,
    pub message: String,
    pub at_unix_ms: u64,
}

/// 运行时向宿主面板转发的最小窗口/生命周期意图。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PanelAction {
    pub plugin_id: String,
    pub instance_id: String,
    #[serde(flatten)]
    pub kind: PanelActionKind,
}

/// 面板动作类别；P17 可在 GPUI 轮询中消费 detach，面板自身在 tick 同步停止/回收状态。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "kebab-case")]
pub enum PanelActionKind {
    Hide,
    Detach,
    Stop { reason: String },
    Reclaim,
}

/// 实例停用结果，供测试核对旧令牌确实失效。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StoppedInstance {
    pub token: InstanceToken,
    pub reason: NshStopReason,
}

/// 回收候选；返回给宿主用于停止对应 GPUI AppView。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReclaimedInstance {
    pub token: InstanceToken,
    pub reason: NshStopReason,
}

/// 内核共享状态；`NshRuntime` 克隆共享同一份实例表与主题/日志/动作队列。
struct Core {
    oracle: Arc<dyn AuthorizationOracle>,
    services: Arc<dyn HostServices>,
    config: NshRuntimeConfig,
    instances: Mutex<HashMap<String, InstanceRecord>>,
    plugin_generations: Mutex<HashMap<String, u64>>,
    ids: UuidFactory,
    theme_dark: Mutex<bool>,
    logs: Mutex<VecDeque<HostLogEntry>>,
    actions: Mutex<Vec<PanelAction>>,
    stale_rejections: AtomicU64,
}

/// 实例级准入闸门：只串行化“调用是否仍可进入分派”的决定点，不包住外部回调。
///
/// 停止/撤权在同一把 per-instance 锁上把 live 置 false；调用在完成全部 oracle
/// 查询后必须再次通过该闸门才能进入分派。这样既不会在停止与宿主服务执行之间留下
/// 未受控窗口，也不会持有全局实例表锁或本闸门锁执行 HostServices 外部回调。
struct InstanceGate {
    live: Mutex<bool>,
}

impl InstanceGate {
    /// 创建默认放行的实例闸门；只有建立实例记录时才打开。
    fn new() -> Arc<Self> {
        Arc::new(Self {
            live: Mutex::new(true),
        })
    }

    /// 尝试取得一次分派准入；返回的 CallAdmission 只表示本次决定已线性化。
    fn try_enter(&self) -> Option<CallAdmission> {
        let live = self
            .live
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        (*live).then_some(CallAdmission)
    }

    /// 永久关闭闸门；停止/回收/失败后新调用不再能进入任何分派或宿主服务。
    fn close(&self) {
        let mut live = self
            .live
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        *live = false;
    }
}

/// 分派准入凭证；不持有任何锁，确保外部回调执行期间不阻塞停止流程。
struct CallAdmission;

struct InstanceRecord {
    token: InstanceToken,
    descriptor: RuntimeDescriptor,
    selected: SelectedCommand,
    request: Request,
    channel: HostChannel,
    gate: Arc<InstanceGate>,
    status: InstanceStatus,
    stop_reason: Option<NshStopReason>,
    last_used: Instant,
    hidden_at: Option<Instant>,
    theme_subscriptions: BTreeSet<String>,
    clipboard_subscriptions: BTreeSet<String>,
}

/// 冻结的一次调用所需数据；锁外执行后端时只使用这份副本，不跨锁持有实例引用。
struct FrozenCall {
    token: InstanceToken,
    request: Request,
    descriptor: RuntimeDescriptor,
    command_permissions: Option<Vec<Permission>>,
    gate: Arc<InstanceGate>,
}

/// 运行时公开句柄，可克隆跨线程用于 P11 生命周期端口与 GPUI 面板。
#[derive(Clone)]
pub struct NshRuntime {
    core: Arc<Core>,
}

impl std::fmt::Debug for NshRuntime {
    /// 只输出实例数量等摘要，避免把插件清单或调用数据带进调试日志。
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let count = self
            .core
            .instances
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .len();
        formatter
            .debug_struct("NshRuntime")
            .field("instances", &count)
            .field("config", &self.core.config)
            .finish()
    }
}

impl NshRuntime {
    /// 用显式授权端口与受控服务构造运行时；所有配置先校验再发布实例。
    pub fn new(
        oracle: Arc<dyn AuthorizationOracle>,
        services: Arc<dyn HostServices>,
        config: NshRuntimeConfig,
    ) -> Result<Self, NshError> {
        config.validate()?;
        Ok(Self {
            core: Arc::new(Core {
                oracle,
                services,
                config,
                instances: Mutex::new(HashMap::new()),
                plugin_generations: Mutex::new(HashMap::new()),
                ids: UuidFactory::new(),
                theme_dark: Mutex::new(false),
                logs: Mutex::new(VecDeque::new()),
                actions: Mutex::new(Vec::new()),
                stale_rejections: AtomicU64::new(0),
            }),
        })
    }

    /// 使用默认本地隔离存储服务与默认配置构造；敏感亲统能力仍保持未接入。
    pub fn with_oracle(oracle: Arc<dyn AuthorizationOracle>) -> Result<Self, NshError> {
        Self::new(
            oracle,
            Arc::new(LocalHostServices::new()),
            NshRuntimeConfig::default(),
        )
    }

    /// 返回运行时配置副本，供面板与测试读取。
    pub fn config(&self) -> &NshRuntimeConfig {
        &self.core.config
    }

    /// 返回 NSH 引擎实际使用的限额，每次打开新 AppView 时传入。
    pub fn nsh_limits(&self) -> nsh_engine::Limits {
        self.core.config.vm.to_limits()
    }

    /// 返回共享的受控宿主服务端口；测试可据此读取调用记录。
    pub fn services(&self) -> Arc<dyn HostServices> {
        self.core.services.clone()
    }

    /// 返回共享授权端口；需要模拟授权变化时可与传入的 `StaticOracle` 共享。
    pub fn oracle(&self) -> Arc<dyn AuthorizationOracle> {
        self.core.oracle.clone()
    }

    /// 为指定描述符与启动参数创建独立实例，读取磁盘 JS 并绑定实例级 HostChannel。
    pub fn open_instance(
        &self,
        descriptor: &RuntimeDescriptor,
        launch: &NshLaunch,
    ) -> Result<NshSession, NshError> {
        // 真实启动公共路径先保证完整 nsh/base UI 集已注册，再创建任何 AppView。
        ensure_nsh_ui_sets();
        ensure_descriptor_authorization(descriptor)?;
        let selected = select_view_command(descriptor, launch)?;
        let (snapshot, binding_epoch) = self
            .core
            .oracle
            .snapshot_with_binding(&descriptor.plugin_id)
            .ok_or_else(|| {
                NshError::new(
                    NshErrorKind::PermissionDenied,
                    "插件当前没有有效授权，不能打开 NSH 面板",
                )
            })?;
        if !snapshot.effective {
            return Err(NshError::new(
                NshErrorKind::PermissionDenied,
                "插件未激活，拒绝创建 NSH 实例",
            ));
        }
        if binding_epoch == 0 {
            return Err(NshError::new(
                NshErrorKind::PermissionDenied,
                "插件实例绑定代次无效，拒绝创建 NSH 实例",
            ));
        }
        if snapshot.epoch != descriptor.authorization.epoch {
            return Err(NshError::new(
                NshErrorKind::PermissionDenied,
                "描述符授权代次已过期，请重新解析运行时描述符",
            ));
        }
        if !descriptor.data_dir.is_absolute() {
            return Err(NshError::new(
                NshErrorKind::InvalidDescriptor,
                "插件数据目录必须是绝对路径，拒绝写入未隔离目录",
            ));
        }
        let source = read_bundle_source(&selected, &self.core.config.descriptor_limits())?;
        let nsh_data_dir = descriptor.data_dir.join("nsh-runtime");
        std::fs::create_dir_all(&nsh_data_dir).map_err(|error| {
            NshError::new(
                NshErrorKind::BundleIo,
                format!("创建 NSH 隔离数据目录失败：{error}"),
            )
        })?;

        let request_id = self.core.ids.next();
        let instance_id = self.core.ids.next();
        let generation = {
            let mut generations = self
                .core
                .plugin_generations
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let next = generations
                .get(&descriptor.plugin_id)
                .copied()
                .unwrap_or(0)
                .checked_add(1)
                .ok_or_else(|| NshError::new(NshErrorKind::InvalidRequest, "插件实例代次溢出"))?;
            generations.insert(descriptor.plugin_id.clone(), next);
            next
        };
        let request = build_request(descriptor, launch, &request_id, &instance_id, generation)?;
        let token = InstanceToken {
            plugin_id: descriptor.plugin_id.clone(),
            instance_id: instance_id.clone(),
            request_id: request_id.clone(),
            generation,
            epoch: snapshot.epoch,
            binding_epoch,
        };
        let channel = HostChannel::new();
        channel.set_params(launch_params(&request));

        let weak = Arc::downgrade(&self.core);
        let handler_token = token.clone();
        channel.handle(HOST_CALL_NAME, move |call| {
            dispatch_channel_call(weak.clone(), &handler_token, call);
        });

        let record = InstanceRecord {
            token: token.clone(),
            descriptor: descriptor.clone(),
            selected: selected.clone(),
            request: request.clone(),
            channel: channel.clone(),
            gate: InstanceGate::new(),
            status: InstanceStatus::Active,
            stop_reason: None,
            last_used: Instant::now(),
            hidden_at: None,
            theme_subscriptions: BTreeSet::new(),
            clipboard_subscriptions: BTreeSet::new(),
        };
        self.core
            .instances
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .insert(instance_id, record);

        Ok(NshSession {
            token,
            request,
            channel,
            source,
            entry_path: selected.entry_path,
            nsh_data_dir,
        })
    }

    /// 为存活面板刷新同一绑定代次下的公开授权快照，供回收/重试/恢复重开前更新描述符。
    ///
    /// 仅当插件仍有效、版本未变且实例绑定代次与打开时一致时才允许把描述符
    /// authorization 更新到当前公开 epoch；撤销后重授、禁用重启、版本切换或重装
    /// 会改变绑定代次，必须返回 PermissionDenied，不能借刷新让失效实例复活。
    pub fn refresh_descriptor_authorization(
        &self,
        descriptor: &mut RuntimeDescriptor,
        expected_binding_epoch: u64,
    ) -> Result<(), NshError> {
        let (snapshot, binding_epoch) = self
            .core
            .oracle
            .snapshot_with_binding(&descriptor.plugin_id)
            .ok_or_else(|| {
                NshError::new(
                    NshErrorKind::PermissionDenied,
                    "插件当前没有有效授权，不能重新打开面板",
                )
            })?;
        if !snapshot.effective {
            return Err(NshError::new(
                NshErrorKind::PermissionDenied,
                "插件未激活，拒绝重新打开面板",
            ));
        }
        if snapshot.plugin_version != descriptor.version {
            return Err(NshError::new(
                NshErrorKind::PermissionDenied,
                "插件版本已变化，需重新解析运行时描述符",
            ));
        }
        if expected_binding_epoch == 0
            || binding_epoch == 0
            || binding_epoch != expected_binding_epoch
        {
            return Err(NshError::new(
                NshErrorKind::PermissionDenied,
                "授权状态或实例绑定代次已变化，旧面板不能重新打开",
            ));
        }
        if snapshot.epoch < descriptor.authorization.epoch {
            return Err(NshError::new(
                NshErrorKind::PermissionDenied,
                "描述符授权代次发生倒退，拒绝重新打开面板",
            ));
        }
        descriptor.authorization = snapshot;
        Ok(())
    }

    /// 从当前描述符入口重新读取磁盘源码；不绑定具体命令上下文，供面板 reload 使用。
    pub fn read_entry_source(&self, descriptor: &RuntimeDescriptor) -> Result<String, NshError> {
        read_descriptor_source(descriptor, &self.core.config.descriptor_limits())
    }

    /// 构造当前策略下的 NSH Bundle；每次调用重新创建策略，避免修改共享状态。
    pub fn make_bundle(&self, source: String) -> nsh_engine::Bundle {
        let _ = build_policy();
        nsh_engine::Bundle::source(source)
            .with_app_id(None)
            .with_policy(build_policy())
    }

    /// 直接分派一个 v1 HostCall 载荷；供核心/测试复用同一套校验与分派路径。
    pub fn dispatch_host_call(&self, instance_id: &str, payload: Value) -> HostCallResult {
        let token = self
            .core
            .instances
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .get(instance_id)
            .map(|record| record.token.clone());
        match token {
            Some(token) => self.core.process_host_call(&token, &payload),
            None => {
                self.core.stale_rejections.fetch_add(1, Ordering::SeqCst);
                let identity = CallIdentity::without_request(&payload);
                error_result(
                    &identity,
                    ErrorCode::Unavailable,
                    "NSH 实例已结束或不存在，拒绝旧回调",
                    false,
                )
            }
        }
    }

    /// 标记实例进入隐藏状态并记录最近使用；隐藏期间仍保留 JS 状态。
    pub fn mark_hidden(&self, instance_id: &str) {
        if let Some(record) = self
            .core
            .instances
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .get_mut(instance_id)
            && record.status == InstanceStatus::Active
        {
            record.status = InstanceStatus::Hidden;
            let now = Instant::now();
            record.hidden_at = Some(now);
            record.last_used = now;
        }
    }

    /// 恢复显示隐藏实例，更新最近使用并允许继续接收回调。
    pub fn mark_shown(&self, instance_id: &str) {
        if let Some(record) = self
            .core
            .instances
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .get_mut(instance_id)
            && matches!(
                record.status,
                InstanceStatus::Active | InstanceStatus::Hidden
            )
        {
            record.status = InstanceStatus::Active;
            record.hidden_at = None;
            record.last_used = Instant::now();
        }
    }

    /// 停止单个插件的全部实例；同步关闭处理器、清空订阅并返回被停止令牌。
    ///
    /// P11 `PluginLifecycle::stop_instance` 调用此方法后才返回，保证管理器完成
    /// 禁用/更新/卸载/撤权时旧实例的回调已经不能进入业务服务。
    pub fn stop_plugin(&self, plugin_id: &str, reason: NshStopReason) -> Vec<StoppedInstance> {
        let ids: Vec<String> = self
            .core
            .instances
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .values()
            .filter(|record| {
                record.token.plugin_id == plugin_id
                    && !matches!(
                        record.status,
                        InstanceStatus::Stopped | InstanceStatus::Reclaimed
                    )
            })
            .map(|record| record.token.instance_id.clone())
            .collect();
        ids.into_iter()
            .filter_map(|id| self.core.stop_instance(&id, reason))
            .collect()
    }

    /// 停止全部实例；宿主退出或测试清理使用，单项失败不阻断其余实例。
    pub fn stop_all(&self, reason: NshStopReason) -> Vec<StoppedInstance> {
        let ids: Vec<String> = self
            .core
            .instances
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .keys()
            .cloned()
            .collect();
        ids.into_iter()
            .filter_map(|id| self.core.stop_instance(&id, reason))
            .collect()
    }

    /// 停止单个实例并返回停止记录；已停止/已回收时返回 None 保持幂等。
    pub fn stop_instance(
        &self,
        instance_id: &str,
        reason: NshStopReason,
    ) -> Option<StoppedInstance> {
        self.core.stop_instance(instance_id, reason)
    }

    /// 面板主动回收实例（异常回退、安全模式或宿主关闭时）；移除处理器并拒绝旧回调。
    pub fn reclaim_instance(
        &self,
        instance_id: &str,
        reason: NshStopReason,
    ) -> Option<ReclaimedInstance> {
        let token = {
            let mut instances = self
                .core
                .instances
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let record = instances.get_mut(instance_id)?;
            if matches!(
                record.status,
                InstanceStatus::Stopped | InstanceStatus::Reclaimed
            ) {
                return None;
            }
            record.gate.close();
            record.status = InstanceStatus::Reclaimed;
            record.stop_reason = Some(reason);
            record.hidden_at = None;
            record.channel.remove_handler(HOST_CALL_NAME);
            record.theme_subscriptions.clear();
            record.clipboard_subscriptions.clear();
            record.token.clone()
        };
        self.core.push_action(&token, PanelActionKind::Reclaim);
        Some(ReclaimedInstance { token, reason })
    }

    /// 标记实例进入错误边界失败状态并立即关闭 HostChannel；用于安全模式/不可继续回退。
    pub fn mark_failed(&self, instance_id: &str) -> Option<InstanceToken> {
        let mut instances = self
            .core
            .instances
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let record = instances.get_mut(instance_id)?;
        if matches!(
            record.status,
            InstanceStatus::Stopped | InstanceStatus::Reclaimed
        ) {
            return None;
        }
        record.gate.close();
        record.status = InstanceStatus::Failed;
        record.stop_reason = Some(NshStopReason::SafeMode);
        record.hidden_at = None;
        record.channel.remove_handler(HOST_CALL_NAME);
        record.theme_subscriptions.clear();
        record.clipboard_subscriptions.clear();
        Some(record.token.clone())
    }

    /// 面板销毁时彻底移除实例记录，避免注册表长期保留已释放通道。
    pub fn release_instance(&self, instance_id: &str) {
        let mut instances = self
            .core
            .instances
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(mut record) = instances.remove(instance_id) {
            record.gate.close();
            record.channel.remove_handler(HOST_CALL_NAME);
            record.theme_subscriptions.clear();
            record.clipboard_subscriptions.clear();
        }
    }

    /// 按隐藏保留期与内存压力回收隐藏实例；返回回收列表供面板停止 AppView。
    ///
    /// 过期时间按 `hidden_at`，内存压力按最近使用时间淘汰最旧项；同一实例只回收一次，
    /// 回收后处理器已移除，任何迟到回调都无法进入旧或新实例。
    pub fn sweep_hidden(&self, now: Instant, pressure: bool) -> Vec<ReclaimedInstance> {
        let mut instances = self
            .core
            .instances
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let mut hidden: Vec<(String, Instant, Option<Instant>)> = instances
            .values()
            .filter(|record| record.status == InstanceStatus::Hidden)
            .map(|record| {
                (
                    record.token.instance_id.clone(),
                    record.last_used,
                    record.hidden_at,
                )
            })
            .collect();
        hidden.sort_by_key(|(_, last_used, _)| *last_used);

        let mut to_reclaim: Vec<String> = Vec::new();
        for (id, _, hidden_at) in &hidden {
            if hidden_at
                .map(|at| now.saturating_duration_since(at) >= self.core.config.hidden_retention)
                .unwrap_or(false)
            {
                to_reclaim.push(id.clone());
            }
        }
        if pressure {
            let excess = hidden
                .len()
                .saturating_sub(self.core.config.max_hidden_instances);
            for (id, _, _) in hidden.iter().take(excess) {
                if !to_reclaim.contains(id) {
                    to_reclaim.push(id.clone());
                }
            }
        }

        let mut reclaimed = Vec::new();
        for id in to_reclaim {
            if let Some(record) = instances.get_mut(&id) {
                record.gate.close();
                record.status = InstanceStatus::Reclaimed;
                record.stop_reason = Some(NshStopReason::HiddenReclaimed);
                record.hidden_at = None;
                record.channel.remove_handler(HOST_CALL_NAME);
                record.theme_subscriptions.clear();
                record.clipboard_subscriptions.clear();
                let token = record.token.clone();
                self.core.push_action(&token, PanelActionKind::Reclaim);
                reclaimed.push(ReclaimedInstance {
                    token,
                    reason: NshStopReason::HiddenReclaimed,
                });
            }
        }
        reclaimed
    }

    /// 设置共享亮暗态并向所有已订阅主题的活实例投递 v1 `theme.changed` 事件。
    pub fn set_theme_dark(&self, dark: bool) {
        let changed = {
            let mut state = self
                .core
                .theme_dark
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if *state == dark {
                false
            } else {
                *state = dark;
                true
            }
        };
        if changed {
            self.core.broadcast_theme(dark);
        }
    }

    /// 当前共享亮暗态；`theme.current` 读取该值。
    pub fn theme_dark(&self) -> bool {
        *self
            .core
            .theme_dark
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// 读取有界日志缓冲区副本；用于验收断言 logger.log 与探针事件。
    pub fn logs(&self) -> Vec<HostLogEntry> {
        self.core
            .logs
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .iter()
            .cloned()
            .collect()
    }

    /// 清空日志缓冲区；测试在阶段断言前调用，不暴露给插件。
    pub fn clear_logs(&self) {
        self.core
            .logs
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clear();
    }

    /// 取走并清除指定实例的待处理面板动作；P17 可据此执行 detach 或诊断。
    pub fn take_panel_actions(&self, instance_id: &str) -> Vec<PanelAction> {
        let mut actions = self
            .core
            .actions
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let mut taken = Vec::new();
        let mut remaining = Vec::new();
        for action in actions.drain(..) {
            if action.instance_id == instance_id {
                taken.push(action);
            } else {
                remaining.push(action);
            }
        }
        *actions = remaining;
        taken
    }

    /// 返回旧实例/旧代次/撤权回调被拒绝的累计次数，作为回归证据。
    pub fn stale_rejections(&self) -> u64 {
        self.core.stale_rejections.load(Ordering::SeqCst)
    }

    /// 查询实例当前状态与停止原因；用于面板同步与验收。
    pub fn instance_status(
        &self,
        instance_id: &str,
    ) -> Option<(InstanceStatus, Option<NshStopReason>)> {
        self.core
            .instances
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .get(instance_id)
            .map(|record| (record.status, record.stop_reason))
    }

    /// 返回实例请求的冻结副本；用于 P17 调试/报告，不暴露给插件。
    pub fn instance_request(&self, instance_id: &str) -> Option<Request> {
        self.core
            .instances
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .get(instance_id)
            .map(|record| record.request.clone())
    }

    /// 返回实例打开时绑定的令牌副本；用于面板/测试验证代次。
    pub fn instance_token(&self, instance_id: &str) -> Option<InstanceToken> {
        self.core
            .instances
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .get(instance_id)
            .map(|record| record.token.clone())
    }
}

impl Core {
    /// 供 HostChannel 处理器使用的入口：先解析载荷关联，再走完整逐次核验。
    fn process_host_call(&self, token: &InstanceToken, payload: &Value) -> HostCallResult {
        let frozen = match self.freeze_live_call(token, payload) {
            Ok(frozen) => frozen,
            Err(result) => return *result,
        };

        let identity_fallback = CallIdentity::from_raw(payload, &frozen.request);
        let call = match decode_host_call_value(payload) {
            Ok(call) => call,
            Err(error) => {
                let code = map_validation_error(&error);
                return error_result(&identity_fallback, code, error.to_string(), false);
            }
        };
        let identity = CallIdentity::from_call(&call);

        // 先取当前权威快照与绑定代次；真正新增权限只推进 epoch，不改变绑定
        // 代次，存活面板继续逐次核验当前权限；任何失效事件都会提升绑定代次，
        // 立即停止实例并拒绝旧回调。版本也一并核对，防止版本切换后旧令牌复活。
        let snapshot = match self.oracle.snapshot_with_binding(&frozen.token.plugin_id) {
            Some((snapshot, binding_epoch))
                if snapshot.effective
                    && snapshot.plugin_version == frozen.descriptor.version
                    && binding_epoch == frozen.token.binding_epoch
                    && snapshot.epoch >= frozen.token.epoch =>
            {
                snapshot
            }
            Some(_) | None => {
                self.mark_authorization_changed(&frozen.token);
                self.stale_rejections.fetch_add(1, Ordering::SeqCst);
                return error_result(
                    &identity,
                    ErrorCode::PermissionDenied,
                    "授权状态或代次已变化，旧实例已停止，请重新打开面板",
                    false,
                );
            }
        };

        let grants = effective_grants(&snapshot, frozen.command_permissions.as_ref());
        if let Err(error) = validate_host_call_for_request(&call, &frozen.request, &grants) {
            let code = map_validation_error(&error);
            return error_result(&identity, code, error.to_string(), false);
        }

        if let Some(policy) = host_method_policy(call.method)
            && let Some(required) = policy.permission
            && let Err(error) = self.check_live_permission(&frozen.token, &call, required)
        {
            return error_result(&identity, error.code, error.message, error.retryable);
        }

        // 在完成全部 oracle 查询之后再越过实例级闸门：停止/撤权与这里在同一把
        // per-instance 锁上线性化，且锁只覆盖判断瞬间，不持锁执行外部回调。
        let _admission = match frozen.gate.try_enter() {
            Some(admission) => admission,
            None => {
                self.stale_rejections.fetch_add(1, Ordering::SeqCst);
                return error_result(
                    &identity,
                    ErrorCode::Unavailable,
                    "实例已停止或授权已变化，拒绝进入宿主服务",
                    false,
                );
            }
        };

        let dark = *self
            .theme_dark
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let service_context = HostServiceContext {
            plugin_id: frozen.token.plugin_id.clone(),
            plugin_version: frozen.descriptor.version.clone(),
            command_id: frozen.request.command_id.as_str().to_owned(),
            request_id: frozen.request.request_id.as_str().to_owned(),
            instance_id: frozen.request.instance_id.as_str().to_owned(),
            generation: frozen.request.generation,
            data_dir: frozen.descriptor.data_dir.clone(),
            settings_namespace: frozen.descriptor.settings_namespace.clone(),
            storage_namespace: frozen.descriptor.storage_namespace.clone(),
            dark,
        };

        let result = match self.dispatch_method(&call, &frozen, &service_context) {
            Ok(map) => {
                if !self.token_is_live(&frozen.token) {
                    self.stale_rejections.fetch_add(1, Ordering::SeqCst);
                    return error_result(
                        &identity,
                        ErrorCode::Unavailable,
                        "实例在调用完成前已停止，丢弃迟到结果",
                        false,
                    );
                }
                let ok = ok_result(&identity, map);
                validate_result_before_reply(&call, ok, &frozen.request)
            }
            Err(error) => {
                let result = error_result(&identity, error.code, error.message, error.retryable);
                validate_result_before_reply(&call, result, &frozen.request)
            }
        };

        if !self.token_is_live(&frozen.token) {
            self.stale_rejections.fetch_add(1, Ordering::SeqCst);
            return error_result(
                &identity,
                ErrorCode::Unavailable,
                "实例在回执发出前已停止，丢弃迟到结果",
                false,
            );
        }
        result
    }

    /// 冻结一次调用所需的活请求副本与实例描述符；失败时直接生成拒绝回执。
    fn freeze_live_call(
        &self,
        token: &InstanceToken,
        payload: &Value,
    ) -> Result<FrozenCall, Box<HostCallResult>> {
        let mut instances = self
            .instances
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let Some(record) = instances.get_mut(&token.instance_id) else {
            self.stale_rejections.fetch_add(1, Ordering::SeqCst);
            let identity = CallIdentity::without_request(payload);
            return Err(Box::new(error_result(
                &identity,
                ErrorCode::Unavailable,
                "NSH 实例不存在或已释放，拒绝旧回调",
                false,
            )));
        };
        if record.token != *token || !record.status.is_live() {
            self.stale_rejections.fetch_add(1, Ordering::SeqCst);
            let identity = CallIdentity::from_raw(payload, &record.request);
            return Err(Box::new(error_result(
                &identity,
                ErrorCode::Unavailable,
                "NSH 实例已停止或令牌已过期，拒绝旧回调",
                false,
            )));
        }
        record.last_used = Instant::now();
        let command_permissions = record.selected.command.permissions.clone();
        let gate = record.gate.clone();
        Ok(FrozenCall {
            token: record.token.clone(),
            request: record.request.clone(),
            descriptor: record.descriptor.clone(),
            command_permissions,
            gate,
        })
    }

    /// 在 v1 校验通过后再次逐项调用 oracle，覆盖快照与执行之间发生的撤销。
    fn check_live_permission(
        &self,
        token: &InstanceToken,
        call: &HostCall,
        required: &str,
    ) -> HostServiceResult<()> {
        let plugin_id = &token.plugin_id;
        match required {
            "network" => {
                let url = arg_str(&call.args, "url")?;
                let host = https_host(url).ok_or_else(|| {
                    HostServiceError::new(
                        ErrorCode::PermissionDenied,
                        "network.fetch URL 无法解析出 HTTPS host",
                    )
                })?;
                if !self.oracle.has_network_permission(plugin_id, &host) {
                    return Err(HostServiceError::new(
                        ErrorCode::PermissionDenied,
                        format!("缺少当前生效的 network 权限：{host}"),
                    ));
                }
            }
            "command.invoke" => {
                let target = arg_str(&call.args, "pluginId")?;
                let permission = format!("command.invoke:{target}");
                if !self.oracle.has_permission(plugin_id, &permission) {
                    return Err(HostServiceError::new(
                        ErrorCode::PermissionDenied,
                        format!("缺少当前生效的 {permission} 权限"),
                    ));
                }
            }
            other => {
                if !self.oracle.has_permission(plugin_id, other) {
                    return Err(HostServiceError::new(
                        ErrorCode::PermissionDenied,
                        format!("缺少当前生效的 {other} 权限"),
                    ));
                }
            }
        }
        Ok(())
    }

    /// 按 v1 方法目录分派到运行时元数据或受控宿主服务。
    fn dispatch_method(
        &self,
        call: &HostCall,
        frozen: &FrozenCall,
        context: &HostServiceContext,
    ) -> HostServiceResult<BTreeMap<String, Value>> {
        let mut result = BTreeMap::new();
        match call.method {
            HostMethod::AppInfo => {
                result.insert("version".to_owned(), json!(self.config.host_version));
                result.insert("platform".to_owned(), json!(platform_name()));
            }
            HostMethod::AppOpenUrl => {
                let url = arg_str(&call.args, "url")?;
                let opened = self.services.app_open_url(context, url)?;
                result.insert("opened".to_owned(), json!(opened));
            }
            HostMethod::PlatformInfo => {
                result.insert("platform".to_owned(), json!(platform_name()));
                result.insert("arch".to_owned(), json!(std::env::consts::ARCH));
                result.insert("locales".to_owned(), json!(self.config.locales));
            }
            HostMethod::ContextCurrent => {
                let value = serde_json::to_value(&frozen.request.context).map_err(|error| {
                    HostServiceError::new(
                        ErrorCode::Internal,
                        format!("序列化冻结上下文失败：{error}"),
                    )
                })?;
                result.insert("context".to_owned(), value);
            }
            HostMethod::ThemeCurrent => {
                result.insert("dark".to_owned(), json!(self.theme_is_dark()));
            }
            HostMethod::ThemeSubscribe => {
                let id = self
                    .core_add_subscription(&frozen.token, SubscriptionKind::Theme)
                    .map_err(|message| HostServiceError::new(ErrorCode::Unavailable, message))?;
                result.insert("subscriptionId".to_owned(), json!(id));
            }
            HostMethod::ThemeUnsubscribe => {
                let id = arg_str(&call.args, "subscriptionId")?;
                self.core_remove_subscription(&frozen.token, SubscriptionKind::Theme, id)
                    .map_err(|message| HostServiceError::new(ErrorCode::NotFound, message))?;
            }
            HostMethod::ClipboardSubscribe => {
                let id = self
                    .core_add_subscription(&frozen.token, SubscriptionKind::Clipboard)
                    .map_err(|message| HostServiceError::new(ErrorCode::Unavailable, message))?;
                result.insert("subscriptionId".to_owned(), json!(id));
            }
            HostMethod::ClipboardUnsubscribe => {
                let id = arg_str(&call.args, "subscriptionId")?;
                self.core_remove_subscription(&frozen.token, SubscriptionKind::Clipboard, id)
                    .map_err(|message| HostServiceError::new(ErrorCode::NotFound, message))?;
            }
            HostMethod::WindowHide => {
                self.hide_by_call(&frozen.token)
                    .map_err(|message| HostServiceError::new(ErrorCode::Unavailable, message))?;
            }
            HostMethod::WindowDetach => {
                if !self.token_is_live(&frozen.token) {
                    return Err(HostServiceError::new(ErrorCode::Unavailable, "实例已停止"));
                }
                self.push_action(&frozen.token, PanelActionKind::Detach);
            }
            HostMethod::LoggerLog => {
                let level = arg_str(&call.args, "level")?;
                let message = arg_str(&call.args, "message")?;
                self.record_log(&frozen.token, level, message);
            }
            HostMethod::StorageGet => {
                let key = arg_str(&call.args, "key")?;
                let value = self.services.storage_get(context, key)?;
                result.insert("value".to_owned(), json!(value));
            }
            HostMethod::StorageSet => {
                let key = arg_str(&call.args, "key")?;
                let value = arg_str(&call.args, "value")?;
                self.services.storage_set(context, key, value)?;
            }
            HostMethod::StorageDelete => {
                let key = arg_str(&call.args, "key")?;
                self.services.storage_delete(context, key)?;
            }
            HostMethod::StorageList => {
                let prefix = call.args.get("prefix").and_then(Value::as_str);
                let keys = self.services.storage_list(context, prefix)?;
                result.insert("keys".to_owned(), json!(keys));
            }
            HostMethod::SettingsGet => {
                let key = arg_str(&call.args, "key")?;
                let value = self.services.settings_get(context, key)?;
                result.insert("value".to_owned(), json!(value));
            }
            HostMethod::SettingsSet => {
                let key = arg_str(&call.args, "key")?;
                let value = arg_str(&call.args, "value")?;
                self.services.settings_set(context, key, value)?;
            }
            HostMethod::ClipboardReadText => {
                let text = self.services.clipboard_read_text(context)?;
                result.insert("text".to_owned(), json!(text));
            }
            HostMethod::ClipboardWriteText => {
                let text = arg_str(&call.args, "text")?;
                let sensitive = arg_bool_default(&call.args, "sensitive", false)?;
                self.services
                    .clipboard_write_text(context, text, sensitive)?;
            }
            HostMethod::ClipboardWriteImage => {
                let handle_id = arg_str(&call.args, "handleId")?;
                let sensitive = arg_bool_default(&call.args, "sensitive", false)?;
                self.services
                    .clipboard_write_image(context, handle_id, sensitive)?;
            }
            HostMethod::ClipboardWritePng => {
                let base64 = arg_str(&call.args, "base64")?;
                let sensitive = arg_bool_default(&call.args, "sensitive", false)?;
                self.services
                    .clipboard_write_png(context, base64, sensitive)?;
            }
            HostMethod::ClipboardHistory => {
                let op = arg_str(&call.args, "op")?;
                let payload = arg_str(&call.args, "payload")?;
                let encoded = self.services.clipboard_history(context, op, payload)?;
                result.insert("result".to_owned(), json!(encoded));
            }
            HostMethod::FilesPick => {
                let extensions =
                    call.args
                        .get("extensions")
                        .and_then(Value::as_array)
                        .map(|items| {
                            items
                                .iter()
                                .filter_map(Value::as_str)
                                .map(str::to_owned)
                                .collect::<Vec<_>>()
                        });
                let handles = self.services.files_pick(context, extensions.as_deref())?;
                result.insert("handles".to_owned(), json!(handles));
            }
            HostMethod::FilesSave => {
                let suggested_name = arg_str(&call.args, "suggestedName")?;
                let mime = call.args.get("mime").and_then(Value::as_str);
                let handle = self.services.files_save(context, suggested_name, mime)?;
                result.insert("handle".to_owned(), json!(handle));
            }
            HostMethod::FilesReadText => {
                let handle_id = arg_str(&call.args, "handleId")?;
                let max_bytes = arg_opt_i64(&call.args, "maxBytes")?;
                let output = self
                    .services
                    .files_read_text(context, handle_id, max_bytes)?;
                result.insert("text".to_owned(), json!(output.text));
                result.insert("truncated".to_owned(), json!(output.truncated));
                result.insert("size".to_owned(), json!(output.size));
            }
            HostMethod::FilesReadBytes => {
                let handle_id = arg_str(&call.args, "handleId")?;
                let offset = arg_opt_i64(&call.args, "offset")?;
                let max_bytes = arg_opt_i64(&call.args, "maxBytes")?;
                let output = self
                    .services
                    .files_read_bytes(context, handle_id, offset, max_bytes)?;
                result.insert("base64".to_owned(), json!(output.base64));
                result.insert("truncated".to_owned(), json!(output.truncated));
                result.insert("size".to_owned(), json!(output.size));
            }
            HostMethod::FilesWriteText => {
                let handle_id = arg_str(&call.args, "handleId")?;
                let text = arg_str(&call.args, "text")?;
                let append = arg_bool_default(&call.args, "append", false)?;
                let output = self
                    .services
                    .files_write_text(context, handle_id, text, append)?;
                result.insert("written".to_owned(), json!(output.written));
                result.insert("sha256".to_owned(), json!(output.sha256));
            }
            HostMethod::FilesWriteBytes => {
                let handle_id = arg_str(&call.args, "handleId")?;
                let base64 = arg_str(&call.args, "base64")?;
                let append = arg_bool_default(&call.args, "append", false)?;
                let output = self
                    .services
                    .files_write_bytes(context, handle_id, base64, append)?;
                result.insert("written".to_owned(), json!(output.written));
                result.insert("sha256".to_owned(), json!(output.sha256));
            }
            HostMethod::NetworkFetch => {
                let url = arg_str(&call.args, "url")?;
                let method = call
                    .args
                    .get("method")
                    .and_then(Value::as_str)
                    .unwrap_or("GET");
                let output = self.services.network_fetch(context, url, method)?;
                result.insert("status".to_owned(), json!(output.status));
                result.insert("mime".to_owned(), json!(output.mime));
                result.insert("text".to_owned(), json!(output.text));
                result.insert("truncated".to_owned(), json!(output.truncated));
            }
            HostMethod::RandomBytes => {
                let length = arg_i64(&call.args, "length")?;
                if !(1..=1024).contains(&length) {
                    return Err(HostServiceError::invalid_request(
                        "random.bytes length 必须在 1–1024",
                    ));
                }
                let bytes = self.services.random_bytes(context, length as usize)?;
                if bytes.len() != length as usize {
                    return Err(HostServiceError::new(
                        ErrorCode::Internal,
                        "宿主服务返回的随机字节长度与请求不一致",
                    ));
                }
                let encoded = base64::engine::general_purpose::STANDARD.encode(&bytes);
                result.insert("base64".to_owned(), json!(encoded));
                result.insert("length".to_owned(), json!(bytes.len()));
            }
            HostMethod::CommandInvoke => {
                let target_plugin = arg_str(&call.args, "pluginId")?;
                let command_id = arg_str(&call.args, "commandId")?;
                self.services
                    .command_invoke(context, target_plugin, command_id)?;
            }
            HostMethod::DialogConfirm => {
                let title = arg_str(&call.args, "title")?;
                let message = arg_str(&call.args, "message")?;
                let confirm_label = call.args.get("confirmLabel").and_then(Value::as_str);
                let cancel_label = call.args.get("cancelLabel").and_then(Value::as_str);
                let confirmed = self.services.dialog_confirm(
                    context,
                    title,
                    message,
                    confirm_label,
                    cancel_label,
                )?;
                result.insert("confirmed".to_owned(), json!(confirmed));
            }
            HostMethod::NotificationShow => {
                let title = arg_str(&call.args, "title")?;
                let body = arg_str(&call.args, "body")?;
                self.services.notification_show(context, title, body)?;
            }
        }
        Ok(result)
    }

    /// 停止单个实例并通知面板；重复停止幂等。
    fn stop_instance(&self, instance_id: &str, reason: NshStopReason) -> Option<StoppedInstance> {
        let token = {
            let mut instances = self
                .instances
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let record = instances.get_mut(instance_id)?;
            if matches!(
                record.status,
                InstanceStatus::Stopped | InstanceStatus::Reclaimed
            ) {
                return None;
            }
            record.gate.close();
            record.status = InstanceStatus::Stopped;
            record.stop_reason = Some(reason);
            record.hidden_at = None;
            record.channel.remove_handler(HOST_CALL_NAME);
            record.theme_subscriptions.clear();
            record.clipboard_subscriptions.clear();
            record.token.clone()
        };
        self.push_action(
            &token,
            PanelActionKind::Stop {
                reason: reason.as_str().to_owned(),
            },
        );
        Some(StoppedInstance { token, reason })
    }

    /// 授权变化时停止实例；与显式 stop 分开保留原因。
    fn mark_authorization_changed(&self, token: &InstanceToken) {
        let _ = self.stop_instance(&token.instance_id, NshStopReason::AuthorizationChanged);
    }

    /// 核对令牌仍指向同一活跃/隐藏实例；停止后立即返回 false。
    fn token_is_live(&self, token: &InstanceToken) -> bool {
        self.instances
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .get(&token.instance_id)
            .is_some_and(|record| record.token == *token && record.status.is_live())
    }

    /// 添加主题或剪贴板订阅；只有活实例可获得订阅 ID。
    fn core_add_subscription(
        &self,
        token: &InstanceToken,
        kind: SubscriptionKind,
    ) -> Result<String, String> {
        let id = self.ids.next();
        let mut instances = self
            .instances
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let record = instances
            .get_mut(&token.instance_id)
            .filter(|record| record.token == *token && record.status.is_live())
            .ok_or_else(|| "实例已停止，不能创建订阅".to_owned())?;
        match kind {
            SubscriptionKind::Theme => {
                record.theme_subscriptions.insert(id.clone());
            }
            SubscriptionKind::Clipboard => {
                record.clipboard_subscriptions.insert(id.clone());
            }
        }
        Ok(id)
    }

    /// 移除订阅；订阅不存在返回原因，调用方映射为 not-found。
    fn core_remove_subscription(
        &self,
        token: &InstanceToken,
        kind: SubscriptionKind,
        id: &str,
    ) -> Result<(), String> {
        let mut instances = self
            .instances
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let record = instances
            .get_mut(&token.instance_id)
            .filter(|record| record.token == *token && record.status.is_live())
            .ok_or_else(|| "实例已停止".to_owned())?;
        let removed = match kind {
            SubscriptionKind::Theme => record.theme_subscriptions.remove(id),
            SubscriptionKind::Clipboard => record.clipboard_subscriptions.remove(id),
        };
        if removed {
            Ok(())
        } else {
            Err(format!("订阅 {id} 不存在或已取消"))
        }
    }

    /// 插件请求隐藏自己的窗口：标记隐藏并排队通知面板。
    fn hide_by_call(&self, token: &InstanceToken) -> Result<(), String> {
        let mut instances = self
            .instances
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let record = instances
            .get_mut(&token.instance_id)
            .filter(|record| record.token == *token && record.status.is_live())
            .ok_or_else(|| "实例已停止".to_owned())?;
        record.status = InstanceStatus::Hidden;
        let now = Instant::now();
        record.hidden_at = Some(now);
        record.last_used = now;
        drop(instances);
        self.push_action(token, PanelActionKind::Hide);
        Ok(())
    }

    /// 记录有界诊断日志；只来自插件显式 logger.log，不自动复制剪贴板或输入正文。
    fn record_log(&self, token: &InstanceToken, level: &str, message: &str) {
        let bounded: String = message.chars().take(1024).collect();
        let entry = HostLogEntry {
            plugin_id: token.plugin_id.clone(),
            instance_id: token.instance_id.clone(),
            level: level.to_owned(),
            message: bounded,
            at_unix_ms: now_unix_ms(),
        };
        let mut logs = self
            .logs
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        logs.push_back(entry);
        while logs.len() > 256 {
            logs.pop_front();
        }
    }

    /// 排队面板动作；面板自身同步状态，不依赖动作队列顺序，重复动作不致命。
    fn push_action(&self, token: &InstanceToken, kind: PanelActionKind) {
        self.actions
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .push(PanelAction {
                plugin_id: token.plugin_id.clone(),
                instance_id: token.instance_id.clone(),
                kind,
            });
    }

    /// 读取共享主题亮暗态。
    fn theme_is_dark(&self) -> bool {
        *self
            .theme_dark
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// 向订阅主题的活实例发送 v1 `theme.changed` 事件；停止/取消订阅后不再投递。
    fn broadcast_theme(&self, dark: bool) {
        let mut deliveries: Vec<(HostChannel, Event, Request)> = Vec::new();
        {
            let instances = self
                .instances
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            for record in instances.values().filter(|record| record.status.is_live()) {
                for subscription_id in &record.theme_subscriptions {
                    let event = Event {
                        kind: EventKind::ThemeChanged,
                        dark: Some(dark),
                        entry_kind: None,
                        generation: record.request.generation,
                        handle: None,
                        handles: None,
                        instance_id: record.request.instance_id.clone(),
                        schema_version: 1,
                        sensitive: None,
                        subscription_id: Uuid(subscription_id.clone()),
                        text: None,
                        r#type: EventType::Event,
                    };
                    if validate_event_for_instance(
                        &event,
                        &record.request.instance_id,
                        record.request.generation,
                    )
                    .is_ok()
                    {
                        deliveries.push((record.channel.clone(), event, record.request.clone()));
                    }
                }
            }
        }
        for (channel, event, _) in deliveries {
            if let Ok(value) = serde_json::to_value(&event) {
                let _ = channel.send(HOST_EVENT_NAME, value);
            }
        }
    }
}

/// 订阅种类；分别跟踪主题与剪贴板订阅，取消后不再投递。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SubscriptionKind {
    Theme,
    Clipboard,
}

/// 从 HostChannel 处理器闭包分派调用；弱引用失效时明确拒绝，不 panic。
fn dispatch_channel_call(weak: Weak<Core>, token: &InstanceToken, call: NshHostCall) {
    if call.is_post() {
        // 唯一授予的 host 名称 runba.host 按 v1 HostCall 设计；post 无回执且不执行。
        return;
    }
    let Some(core) = weak.upgrade() else {
        call.reject("Runba NSH 运行时已释放");
        return;
    };
    let payload = call.data().clone();
    let result = core.process_host_call(token, &payload);
    match serde_json::to_value(&result) {
        Ok(value) => call.resolve(value),
        Err(error) => call.reject(format!("编码 HostCallResult 失败：{error}")),
    }
}

/// 由冻结请求生成启动参数，供 P14 包装层读取关联字段并构造 HostCall。
fn launch_params(request: &Request) -> Map<String, Value> {
    let mut params = Map::new();
    params.insert("requestId".to_owned(), json!(request.request_id.as_str()));
    params.insert("instanceId".to_owned(), json!(request.instance_id.as_str()));
    params.insert("generation".to_owned(), json!(request.generation));
    params.insert("pluginId".to_owned(), json!(request.plugin_id.as_str()));
    params.insert("commandId".to_owned(), json!(request.command_id.as_str()));
    params.insert(
        "context".to_owned(),
        serde_json::to_value(&request.context).unwrap_or(Value::Null),
    );
    if let Some(timeout_ms) = request.timeout_ms {
        params.insert("timeoutMs".to_owned(), json!(timeout_ms));
    }
    if let Some(locale) = &request.locale {
        params.insert("locale".to_owned(), json!(locale.as_str()));
    }
    params
}

/// 读取必填字符串参数；v1 校验已做严格检查，这里仍返回显式错误而非 panic。
fn arg_str<'a>(args: &'a BTreeMap<String, Value>, key: &str) -> HostServiceResult<&'a str> {
    args.get(key)
        .and_then(Value::as_str)
        .ok_or_else(|| HostServiceError::invalid_request(format!("缺少或类型错误的参数 {key}")))
}

/// 读取必填整数参数。
fn arg_i64(args: &BTreeMap<String, Value>, key: &str) -> HostServiceResult<i64> {
    args.get(key)
        .and_then(Value::as_i64)
        .ok_or_else(|| HostServiceError::invalid_request(format!("缺少或类型错误的参数 {key}")))
}

/// 读取可选整数参数。
fn arg_opt_i64(args: &BTreeMap<String, Value>, key: &str) -> HostServiceResult<Option<i64>> {
    match args.get(key) {
        None => Ok(None),
        Some(Value::Number(number)) => number
            .as_i64()
            .map(Some)
            .ok_or_else(|| HostServiceError::invalid_request(format!("参数 {key} 不是整数"))),
        Some(_) => Err(HostServiceError::invalid_request(format!(
            "参数 {key} 不是整数"
        ))),
    }
}

/// 读取可选布尔参数，缺省为 `default`。
fn arg_bool_default(
    args: &BTreeMap<String, Value>,
    key: &str,
    default: bool,
) -> HostServiceResult<bool> {
    match args.get(key) {
        None => Ok(default),
        Some(Value::Bool(value)) => Ok(*value),
        Some(_) => Err(HostServiceError::invalid_request(format!(
            "参数 {key} 不是布尔值"
        ))),
    }
}

/// 从已校验的 HTTPS URL 提取 host；用于执行前独立查询网络授权。
fn https_host(url: &str) -> Option<String> {
    let rest = url.strip_prefix("https://")?;
    let authority = rest.split(['/', '?', '#']).next()?;
    let host = authority
        .rsplit('@')
        .next()?
        .split(':')
        .next()?
        .to_ascii_lowercase();
    (!host.is_empty()).then_some(host)
}

/// 当前编译目标在 v1 平台枚举中的小写名称。
pub fn platform_name() -> &'static str {
    if cfg!(target_os = "windows") {
        "windows"
    } else if cfg!(target_os = "macos") {
        "macos"
    } else {
        "linux"
    }
}
