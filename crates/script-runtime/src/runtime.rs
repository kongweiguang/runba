// @author kongweiguang

//! 受限脚本运行时：工作进程、IPC、能力核验与 P11 生命周期接线。

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::ffi::OsStr;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::sync::{Arc, Mutex, MutexGuard, TryLockError, Weak};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use runba_application::CancelToken;
use runba_contracts::{
    Action, CancelReason, CommandMode, ErrorBody, ErrorCode, HostCall, HostCallResult,
    HostCallResultStatus, HostCallResultType, HostCallType, HostMethod, IssueCode, Output,
    OutputKind, Permission, Request, Response, ResponseStatus, ResponseType, Runtime, Uuid,
    ValidationError, decode_output, validate_exchange, validate_host_call_for_request,
    validate_host_call_result_for_request, validate_manifest, validate_request,
};
use runba_plugin_manager::{
    LifecycleError, PluginLifecycle, RegisteredCommand, RuntimeDescriptor, StopReason,
};
use serde_json::Value;

use crate::error::{HostCallError, ScriptRuntimeError};
use crate::protocol::{
    FrameError, HostToWorker, WORKER_MAX_FRAME_BYTES, WORKER_PROTOCOL_VERSION, WorkerToHost,
    read_frame, reject_binary_source, sanitize_error_message, sanitized_error_body, write_frame,
};

/// 运行时配置；生产可沿用默认值，只为打包位置或资源策略调整。
#[derive(Debug, Clone)]
pub struct ScriptRuntimeConfig {
    /// `runba-script-worker` 可执行文件路径；为空时按同目录与上级目录自动查找。
    pub worker_program: Option<PathBuf>,
    /// 单帧 IPC 上限；同时限制脚本源码、宿主回执与输出帧，不得超过协议固定上限。
    pub max_frame_bytes: usize,
    /// 单个入口 JS 源码的最大字节数；入口必须为 UTF-8 文本源码。
    pub max_source_bytes: usize,
    /// 请求未指定 `timeoutMs` 时的默认执行时限（v1 请求显式超时仍为 1000–600000 毫秒）。
    pub default_timeout_ms: u32,
    /// 健康检查加载脚本（包含顶层执行与 `runbaMain` 检查）的时限。
    pub load_timeout_ms: u64,
    /// QuickJS 堆内存上限；由工作进程在创建运行时前设置。
    pub memory_limit_bytes: usize,
    /// QuickJS 栈深度上限，防止递归耗尽宿主/子进程栈。
    pub stack_limit_bytes: usize,
    /// 单次命令请求允许的宿主调用次数上限，宿主与工作进程分别计数。
    pub max_host_calls: u32,
    /// 空闲工作进程回收时间；0 关闭后台自动回收，仍可显式调用 `reclaim_idle`。
    pub idle_timeout_ms: u64,
    /// 同一插件最多保留的常驻实例工作进程数；回收时只淘汰空闲 LRU，不杀活跃请求。
    pub max_instances_per_plugin: usize,
    /// 全部插件最多保留的常驻实例工作进程总数；达到上限且均活跃时拒绝新实例。
    pub max_workers_total: usize,
}

impl Default for ScriptRuntimeConfig {
    /// 默认 16 MiB 帧、4 MiB 源码、15 秒默认超时、5 秒健康检查、32 MiB 堆和 512 KiB 栈。
    /// 实例策略默认每插件最多 4 个、全局最多 16 个常驻进程，空闲 30 秒后回收。
    fn default() -> Self {
        Self {
            worker_program: None,
            max_frame_bytes: WORKER_MAX_FRAME_BYTES,
            max_source_bytes: 4 * 1024 * 1024,
            default_timeout_ms: 15_000,
            load_timeout_ms: 5_000,
            memory_limit_bytes: 32 * 1024 * 1024,
            stack_limit_bytes: 512 * 1024,
            max_host_calls: 256,
            idle_timeout_ms: 30_000,
            max_instances_per_plugin: 4,
            max_workers_total: 16,
        }
    }
}

impl ScriptRuntimeConfig {
    /// 校验资源上限组合；过小上限会让任何合法请求都无法编码，过大帧则突破工作进程上限。
    fn validate(&self) -> Result<(), ScriptRuntimeError> {
        if self.max_frame_bytes < 1024 || self.max_frame_bytes > WORKER_MAX_FRAME_BYTES {
            return Err(ScriptRuntimeError::InvalidConfig(format!(
                "max_frame_bytes 必须在 1024..={WORKER_MAX_FRAME_BYTES} 之间"
            )));
        }
        if self.max_source_bytes == 0 || self.max_source_bytes >= self.max_frame_bytes {
            return Err(ScriptRuntimeError::InvalidConfig(
                "max_source_bytes 必须大于 0 且小于单帧上限".to_owned(),
            ));
        }
        if self.default_timeout_ms == 0 {
            return Err(ScriptRuntimeError::InvalidConfig(
                "default_timeout_ms 必须大于 0".to_owned(),
            ));
        }
        if self.load_timeout_ms == 0 {
            return Err(ScriptRuntimeError::InvalidConfig(
                "load_timeout_ms 必须大于 0".to_owned(),
            ));
        }
        if self.memory_limit_bytes < 256 * 1024 {
            return Err(ScriptRuntimeError::InvalidConfig(
                "memory_limit_bytes 不能小于 256 KiB".to_owned(),
            ));
        }
        if self.stack_limit_bytes < 64 * 1024 {
            return Err(ScriptRuntimeError::InvalidConfig(
                "stack_limit_bytes 不能小于 64 KiB".to_owned(),
            ));
        }
        if self.max_host_calls == 0 || self.max_host_calls > 4096 {
            return Err(ScriptRuntimeError::InvalidConfig(
                "max_host_calls 必须在 1..=4096 之间".to_owned(),
            ));
        }
        if self.max_instances_per_plugin == 0 || self.max_instances_per_plugin > 256 {
            return Err(ScriptRuntimeError::InvalidConfig(
                "max_instances_per_plugin 必须在 1..=256 之间".to_owned(),
            ));
        }
        if self.max_workers_total == 0 || self.max_workers_total > 1024 {
            return Err(ScriptRuntimeError::InvalidConfig(
                "max_workers_total 必须在 1..=1024 之间".to_owned(),
            ));
        }
        Ok(())
    }
}

/// 宿主调用处理器看到的只读上下文。
///
/// `grants` 已按清单授权快照与命令级 `permissions` 收窄；处理器不得绕过运行时自行
/// 放宽权限，也不要把 `args` 中的敏感内容写入日志或诊断。
pub struct HostCallContext<'a> {
    pub descriptor: &'a RuntimeDescriptor,
    pub request: &'a Request,
    pub grants: &'a [Permission],
}

/// 受控宿主调用端口；实现必须同步、有界并只执行与授权匹配的方法。
///
/// 运行时已完成 v1 HostCall 构造、权限与方法校验以及回执校验；`context.current`
/// 由运行时直接返回请求冻结副本，不进入该处理器。真实剪贴板、密钥等能力由上层宿主
/// 实现决定，本 crate 不提供也不触发任何系统剪贴板或密钥访问。
pub trait HostCallHandler: Send + Sync {
    /// 执行一次已通过运行时预检的宿主调用，返回 v1 方法目录要求的结果字段。
    fn call(
        &self,
        context: HostCallContext<'_>,
        call: &HostCall,
    ) -> Result<BTreeMap<String, Value>, HostCallError>;
}

/// 默认宿主端口：所有未由运行时内部处理的方法都返回 `unavailable`，便于纯计算插件
/// 或测试隔离运行，不会意外接触真实系统能力。
#[derive(Debug, Default)]
pub struct DenyHostCalls;

impl HostCallHandler for DenyHostCalls {
    /// 明确拒绝而非返回空结果，避免调用方把“未接入”误判为成功。
    fn call(
        &self,
        _context: HostCallContext<'_>,
        call: &HostCall,
    ) -> Result<BTreeMap<String, Value>, HostCallError> {
        Err(HostCallError::unavailable(format!(
            "宿主未提供 {} 方法实现",
            call.method.as_str()
        )))
    }
}

/// 一次命令执行的结果：合法 v1 响应与宿主需要执行的声明式动作。
///
/// `action` 运行时不会执行任何系统动作；宿主应读取 `declared_actions` 并通过自己的
/// 受控动作执行器（例如用户确认后打开 HTTPS 链接或写入剪贴板）执行，不能直接信任
/// 任意 URL/文本到系统 API。脚本与 `nsh` 即时命令的 `declared_actions` 恒为空。
#[derive(Debug, Clone)]
pub struct CommandOutcome {
    pub response: Response,
    pub declared_actions: Vec<Action>,
}

impl CommandOutcome {
    /// 判断响应是否为成功状态，供宿主和测试快速分支；详细错误仍读 `response.error`。
    pub fn is_success(&self) -> bool {
        self.response.status == ResponseStatus::Ok
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct WorkerKey {
    plugin_id: String,
    generation: u64,
    instance_id: String,
}

struct WorkerSlot {
    key: WorkerKey,
    source_fingerprint: u64,
    child: Mutex<Child>,
    stdin: Mutex<ChildStdin>,
    incoming: Mutex<Receiver<Result<WorkerToHost, String>>>,
    alive: AtomicBool,
    loaded: AtomicBool,
    active_requests: AtomicUsize,
    last_used: Mutex<Instant>,
    serial: Mutex<()>,
    pid: u32,
}

impl WorkerSlot {
    /// 标记请求开始使用槽位；在运行时状态锁内调用，保证回收线程不会在请求排队/执行期间误杀。
    fn begin_use(&self) {
        if let Ok(mut last_used) = self.last_used.lock() {
            *last_used = Instant::now();
        }
        self.active_requests.fetch_add(1, Ordering::SeqCst);
    }

    /// 标记请求结束；更新最近使用时间，供空闲超时和 LRU 排序使用。
    fn end_use(&self) {
        if let Ok(mut last_used) = self.last_used.lock() {
            *last_used = Instant::now();
        }
        self.active_requests.fetch_sub(1, Ordering::SeqCst);
    }

    /// 是否仍有请求在排队或执行；活跃槽位不允许被空闲回收或数量上限淘汰误杀。
    fn is_active(&self) -> bool {
        self.active_requests.load(Ordering::SeqCst) > 0
    }

    /// 读取最近使用时间副本；锁中毒时保守视为刚刚使用，避免误判为空闲。
    fn last_used_at(&self) -> Instant {
        match self.last_used.lock() {
            Ok(guard) => *guard,
            Err(poisoned) => *poisoned.into_inner(),
        }
    }

    /// 判断是否可自动回收：无活跃请求且空闲时间达到配置阈值。
    fn is_expired_idle(&self, timeout_ms: u64, now: Instant) -> bool {
        if timeout_ms == 0 || self.is_active() {
            return false;
        }
        now.saturating_duration_since(self.last_used_at()) >= Duration::from_millis(timeout_ms)
    }

    /// 终止并回收子进程；重复调用保持幂等，已退出进程只做回收而不当失败。
    fn kill(&self) -> Result<(), String> {
        self.alive.store(false, Ordering::SeqCst);
        self.loaded.store(false, Ordering::SeqCst);
        let mut child = match self.child.lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        };
        match child.try_wait() {
            Ok(Some(_)) => return Ok(()),
            Ok(None) => {}
            Err(_) => {}
        }
        if let Err(error) = child.kill()
            && child.try_wait().ok().flatten().is_none()
        {
            return Err(format!("终止脚本工作进程失败：{error}"));
        }
        if let Err(error) = child.wait() {
            return Err(format!("回收脚本工作进程失败：{error}"));
        }
        Ok(())
    }
}

struct RuntimeState {
    /// 插件 → 当前允许的授权代次（来自 P11 描述符 authorization.epoch）。
    active: HashMap<String, u64>,
    /// 插件 → 已停止/失败的最高代次，任何不大于它的请求都必须被拒绝。
    revoked: HashMap<String, u64>,
    workers: HashMap<WorkerKey, Arc<WorkerSlot>>,
}

/// 请求持有槽位的 RAII 租约：开始时活跃计数加一，任何返回/错误路径退出时都减一，
/// 防止空闲回收或 LRU 淘汰误杀仍有排队/执行请求的进程。
struct SlotLease {
    slot: Arc<WorkerSlot>,
}

impl SlotLease {
    /// 在状态锁保护下登记一次请求使用；调用方保证槽位已在映射中或即将插入且不再被淘汰。
    fn new(slot: Arc<WorkerSlot>) -> Self {
        slot.begin_use();
        Self { slot }
    }

    /// 读取受租约保护的槽位引用，供执行路径锁定串行通道和通信。
    fn slot(&self) -> &Arc<WorkerSlot> {
        &self.slot
    }
}

impl Drop for SlotLease {
    /// 释放活跃计数并刷新最近使用时间；槽位若已被停止/丢弃则只计数，不影响映射。
    fn drop(&mut self) {
        self.slot.end_use();
    }
}

struct Inner {
    config: ScriptRuntimeConfig,
    state: Mutex<RuntimeState>,
    stop_reaper: AtomicBool,
}

impl Inner {
    /// 回收所有已超时空闲进程及已死亡的空闲槽位；活跃请求始终保留，返回已摘除槽位数。
    fn reclaim_idle_workers(&self, only_expired: bool) -> usize {
        let drained: Vec<Arc<WorkerSlot>> = match self.state.lock() {
            Ok(mut state) => {
                let now = Instant::now();
                let timeout = self.config.idle_timeout_ms;
                let keys: Vec<WorkerKey> = state
                    .workers
                    .iter()
                    .filter(|(_, slot)| {
                        if slot.is_active() {
                            return false;
                        }
                        if only_expired {
                            !slot.alive.load(Ordering::SeqCst) || slot.is_expired_idle(timeout, now)
                        } else {
                            true
                        }
                    })
                    .map(|(key, _)| key.clone())
                    .collect();
                let mut drained = Vec::new();
                for key in keys {
                    if let Some(slot) = state.workers.remove(&key) {
                        drained.push(slot);
                    }
                }
                drained
            }
            Err(poisoned) => {
                let mut state = poisoned.into_inner();
                state.workers.drain().map(|(_, slot)| slot).collect()
            }
        };
        let count = drained.len();
        for slot in drained {
            let _ = slot.kill();
        }
        count
    }
}

impl Drop for Inner {
    /// 运行时最后一个句柄释放时停止后台回收并回收所有常驻工作进程，避免遗留子进程。
    fn drop(&mut self) {
        self.stop_reaper.store(true, Ordering::SeqCst);
        let drained: Vec<Arc<WorkerSlot>> = match self.state.lock() {
            Ok(mut state) => state.workers.drain().map(|(_, slot)| slot).collect(),
            Err(poisoned) => poisoned
                .into_inner()
                .workers
                .drain()
                .map(|(_, slot)| slot)
                .collect(),
        };
        for slot in drained {
            let _ = slot.kill();
        }
    }
}

/// P12 受限脚本运行时句柄；克隆共享同一组工作进程与代次状态。
#[derive(Clone)]
pub struct ScriptRuntime {
    inner: Arc<Inner>,
}

impl ScriptRuntime {
    /// 构造运行时并校验配置；不会启动工作进程，也不会读取任何用户数据目录。
    ///
    /// 配置了 `idle_timeout_ms > 0` 时会启动一个仅持有 `Weak<Inner>` 的后台回收线程，
    /// 定期摘除空闲超时或已死亡的空闲工作进程；活跃请求由槽位活跃计数保护，
    /// 不会被后台回收线程终止。
    pub fn new(config: ScriptRuntimeConfig) -> Result<Self, ScriptRuntimeError> {
        config.validate()?;
        let idle_timeout_ms = config.idle_timeout_ms;
        let inner = Arc::new(Inner {
            config,
            state: Mutex::new(RuntimeState {
                active: HashMap::new(),
                revoked: HashMap::new(),
                workers: HashMap::new(),
            }),
            stop_reaper: AtomicBool::new(false),
        });
        if idle_timeout_ms > 0 {
            let weak: Weak<Inner> = Arc::downgrade(&inner);
            let interval = Duration::from_millis((idle_timeout_ms / 4).clamp(10, 250));
            thread::Builder::new()
                .name("runba-script-reaper".to_owned())
                .spawn(move || {
                    loop {
                        thread::sleep(interval);
                        let Some(inner) = weak.upgrade() else {
                            break;
                        };
                        if inner.stop_reaper.load(Ordering::SeqCst) {
                            break;
                        }
                        inner.reclaim_idle_workers(true);
                    }
                })
                .map_err(|error| {
                    ScriptRuntimeError::Internal(format!(
                        "无法启动脚本工作进程空闲回收线程：{error}"
                    ))
                })?;
        }
        Ok(Self { inner })
    }

    /// 使用默认配置创建运行时。
    pub fn with_defaults() -> Result<Self, ScriptRuntimeError> {
        Self::new(ScriptRuntimeConfig::default())
    }

    /// 返回当前生效配置，供宿主确认路径与限额。
    pub fn config(&self) -> &ScriptRuntimeConfig {
        &self.inner.config
    }

    /// 执行一次命令请求；`action`、`script` 与 `nsh` 的即时命令共用此入口。
    ///
    /// 描述符、请求和能力校验失败返回 `Err`（未进入执行）；脚本异常、权限拒绝、非法
    /// 输出、超时、取消与工作进程异常退出都返回带完整请求关联的 v1 `Response`，调用方
    /// 应通过 [`validate_exchange`] 可接受的字段读取状态与错误码。`cancel` 只表示用户
    /// 取消；请求超时与 P11 停止回调分别合成 `timeout`/`shutdown` 取消响应。
    pub fn execute(
        &self,
        descriptor: &RuntimeDescriptor,
        request: &Request,
        host: &dyn HostCallHandler,
        cancel: &CancelToken,
    ) -> Result<CommandOutcome, ScriptRuntimeError> {
        // 每次入口顺带做一次惰性过期回收，避免后台线程调度误差让空闲进程多保留。
        self.inner.reclaim_idle_workers(true);
        let command = self.prepare_command(descriptor, request)?;
        self.ensure_activation(descriptor)?;
        match command.mode_plan {
            CommandPlan::Action(actions) => {
                let response = self.ok_response(
                    request,
                    Output {
                        kind: OutputKind::None,
                        items: None,
                        sensitive: None,
                        text: None,
                    },
                )?;
                Ok(CommandOutcome {
                    response,
                    declared_actions: actions,
                })
            }
            CommandPlan::UnsupportedContext => {
                let body = sanitized_error_body(
                    ErrorCode::UnsupportedContext,
                    "当前命令不接受该输入上下文类型",
                    Some(false),
                );
                let response = self.error_response(request, body)?;
                Ok(CommandOutcome {
                    response,
                    declared_actions: Vec::new(),
                })
            }
            CommandPlan::Script(plan) => {
                self.execute_script(descriptor, request, host, cancel, plan)
            }
        }
    }

    /// 主动释放单个实例的常驻工作进程；仅当该实例当前没有排队/执行中的请求时生效。
    ///
    /// 返回 `true` 表示槽位已从运行时移除并终止进程；`false` 表示不存在或仍有活跃请求，
    /// 为避免误杀不会终止（调用方可在请求完成后重试）。释放实例不撤销插件代次，同一
    /// 代次的其他实例与后续同名实例重建仍可继续使用；已停止/回滚代次仍由撤销表永久拒绝。
    pub fn release_instance(
        &self,
        plugin_id: &str,
        generation: u64,
        instance_id: &str,
    ) -> Result<bool, ScriptRuntimeError> {
        let key = WorkerKey {
            plugin_id: plugin_id.to_owned(),
            generation,
            instance_id: instance_id.to_owned(),
        };
        let removed = {
            let mut state = self.lock_state()?;
            match state.workers.get(&key) {
                Some(slot) if slot.is_active() => return Ok(false),
                Some(_) => state.workers.remove(&key),
                None => return Ok(false),
            }
        };
        if let Some(slot) = removed {
            slot.kill().map_err(|message| {
                ScriptRuntimeError::Internal(sanitize_error_message(
                    &message,
                    "释放实例工作进程失败",
                ))
            })?;
            Ok(true)
        } else {
            Ok(false)
        }
    }

    /// 按请求携带的插件 ID、代次与实例 ID 主动释放对应常驻实例进程。
    pub fn release_instance_for_request(
        &self,
        request: &Request,
    ) -> Result<bool, ScriptRuntimeError> {
        self.release_instance(
            request.plugin_id.as_str(),
            request.generation,
            request.instance_id.as_str(),
        )
    }

    /// 显式回收当前所有空闲实例工作进程（不等待 idle_timeout，也不影响活跃请求）；
    /// 返回实际终止并摘除的进程数量。活跃代次与撤销表保持不变。
    pub fn reclaim_idle(&self) -> Result<usize, ScriptRuntimeError> {
        Ok(self.inner.reclaim_idle_workers(false))
    }

    /// 返回指定插件当前存活常驻工作进程 PID 列表（按 PID 升序），供诊断与回归观察。
    pub fn worker_pids(&self, plugin_id: &str) -> Vec<u32> {
        self.inner.reclaim_idle_workers(true);
        let Ok(state) = self.inner.state.lock() else {
            return Vec::new();
        };
        let mut pids: Vec<u32> = state
            .workers
            .values()
            .filter(|slot| slot.key.plugin_id == plugin_id && slot.alive.load(Ordering::SeqCst))
            .map(|slot| slot.pid)
            .collect();
        pids.sort_unstable();
        pids
    }

    /// 返回当前所有存活常驻工作进程总数；仅用于资源观察，不暴露给插件脚本。
    pub fn worker_count(&self) -> usize {
        self.inner.reclaim_idle_workers(true);
        let Ok(state) = self.inner.state.lock() else {
            return 0;
        };
        state
            .workers
            .values()
            .filter(|slot| slot.alive.load(Ordering::SeqCst))
            .count()
    }

    /// 返回指定插件当前常驻工作进程 PID；没有工作进程（action/nsh view 或尚未执行）时返回空。
    ///
    /// 仅用于诊断和回归测试观察超时/取消后是否已杀死并重建进程，不暴露给插件脚本。
    pub fn worker_pid(&self, plugin_id: &str) -> Option<u32> {
        self.inner.reclaim_idle_workers(true);
        let state = self.inner.state.lock().ok()?;
        state
            .workers
            .values()
            .filter(|slot| slot.key.plugin_id == plugin_id && slot.alive.load(Ordering::SeqCst))
            .max_by_key(|slot| slot.key.generation)
            .map(|slot| slot.pid)
    }

    /// 停止并回收全部工作进程，保留活跃代次记录；宿主退出时可作为补充清理调用。
    pub fn shutdown(&self) -> Result<(), ScriptRuntimeError> {
        let drained: Vec<Arc<WorkerSlot>> = {
            let mut state = self.lock_state()?;
            state.workers.drain().map(|(_, slot)| slot).collect()
        };
        let mut first_error = None;
        for slot in drained {
            if let Err(error) = slot.kill() {
                first_error.get_or_insert(error);
            }
        }
        match first_error {
            Some(error) => Err(ScriptRuntimeError::Internal(sanitize_error_message(
                &error,
                "回收脚本工作进程失败",
            ))),
            None => Ok(()),
        }
    }

    /// 读取受保护运行时状态；锁中毒时返回内部错误而不是继续使用不确定的代次表。
    fn lock_state(&self) -> Result<MutexGuard<'_, RuntimeState>, ScriptRuntimeError> {
        self.inner
            .state
            .lock()
            .map_err(|_| ScriptRuntimeError::Internal("脚本运行时状态锁已损坏".to_owned()))
    }

    /// 校验描述符清单、运行时、授权快照与请求关联，并决定本次执行路径。
    ///
    /// 清单与请求仍走 P03 契约校验，避免绕过 P11 手工构造的描述符进入运行时；命令级
    /// permissions 只从有效授权中收窄，不能扩张。`nsh` 只有 instant 命令走本运行时，
    /// view 命令明确返回 UnsupportedCommandMode 交给 P13。
    fn prepare_command(
        &self,
        descriptor: &RuntimeDescriptor,
        request: &Request,
    ) -> Result<PreparedCommand, ScriptRuntimeError> {
        validate_descriptor(descriptor)?;
        validate_request(request).map_err(|error| {
            ScriptRuntimeError::InvalidRequest(format!(
                "请求不符合 v1 契约：{}",
                sanitize_error_message(&error.to_string(), "请求校验失败")
            ))
        })?;
        if request.plugin_id.as_str() != descriptor.plugin_id {
            return Err(ScriptRuntimeError::InvalidRequest(
                "请求 pluginId 与运行时描述符不一致".to_owned(),
            ));
        }
        if request.generation != descriptor.authorization.epoch {
            return Err(ScriptRuntimeError::StaleGeneration(format!(
                "请求代次 {} 与描述符授权代次 {} 不一致",
                request.generation, descriptor.authorization.epoch
            )));
        }
        if !descriptor.authorization.effective {
            return Err(ScriptRuntimeError::PluginNotActive(
                "插件授权快照不是 Active 有效状态".to_owned(),
            ));
        }
        let command = descriptor
            .manifest
            .commands
            .iter()
            .find(|command| command.id.as_str() == request.command_id.as_str())
            .ok_or_else(|| {
                ScriptRuntimeError::InvalidRequest("请求命令不在插件清单中".to_owned())
            })?;

        let mode_plan = match descriptor.runtime {
            Runtime::Action => {
                if command.mode != CommandMode::Action {
                    return Err(ScriptRuntimeError::UnsupportedCommandMode(
                        "action 运行时只执行 action 模式命令".to_owned(),
                    ));
                }
                let actions = command.actions.clone().ok_or_else(|| {
                    ScriptRuntimeError::InvalidDescriptor("action 命令缺少声明式动作".to_owned())
                })?;
                if !command.accepts.contains(&request.context.kind) {
                    CommandPlan::UnsupportedContext
                } else {
                    CommandPlan::Action(actions)
                }
            }
            Runtime::Script => {
                if matches!(command.mode, CommandMode::View) {
                    return Err(ScriptRuntimeError::UnsupportedCommandMode(
                        "script 运行时不支持 view 模式".to_owned(),
                    ));
                }
                let entry = descriptor.entry_path.as_ref().ok_or_else(|| {
                    ScriptRuntimeError::InvalidDescriptor("script 运行时缺少 entry_path".to_owned())
                })?;
                if !command.accepts.contains(&request.context.kind) {
                    CommandPlan::UnsupportedContext
                } else {
                    CommandPlan::Script(ScriptPlan {
                        entry_path: entry.clone(),
                        label: "entry",
                        grants: command_grants(descriptor, command.permissions.as_deref()),
                    })
                }
            }
            Runtime::Nsh => {
                if command.mode == CommandMode::View {
                    return Err(ScriptRuntimeError::UnsupportedCommandMode(
                        "nsh view 命令由 P13 NSH 运行时处理".to_owned(),
                    ));
                }
                if command.mode != CommandMode::Instant {
                    return Err(ScriptRuntimeError::UnsupportedCommandMode(
                        "nsh 只有 instant 命令由脚本运行时执行".to_owned(),
                    ));
                }
                let entry = descriptor.instant_entry_path.as_ref().ok_or_else(|| {
                    ScriptRuntimeError::InvalidDescriptor(
                        "nsh instant 命令缺少 instant_entry_path".to_owned(),
                    )
                })?;
                if !command.accepts.contains(&request.context.kind) {
                    CommandPlan::UnsupportedContext
                } else {
                    CommandPlan::Script(ScriptPlan {
                        entry_path: entry.clone(),
                        label: "instant",
                        grants: command_grants(descriptor, command.permissions.as_deref()),
                    })
                }
            }
        };
        Ok(PreparedCommand { mode_plan })
    }

    /// 激活/续用描述符代次，并回收旧代次工作进程。
    ///
    /// P11 的授权代次单调递增；若运行时记录的最高停止/失败代次不小于该值，说明描述符
    /// 已过期或被回滚撤销，必须在启动任何新进程前拒绝。
    fn ensure_activation(&self, descriptor: &RuntimeDescriptor) -> Result<(), ScriptRuntimeError> {
        let plugin_id = descriptor.plugin_id.as_str();
        let epoch = descriptor.authorization.epoch;
        let mut drained = Vec::new();
        {
            let mut state = self.lock_state()?;
            if state
                .revoked
                .get(plugin_id)
                .is_some_and(|revoked| *revoked >= epoch)
            {
                return Err(ScriptRuntimeError::StaleGeneration(
                    "请求代次已被停止或激活失败撤销".to_owned(),
                ));
            }
            if let Some(active) = state.active.get(plugin_id)
                && *active > epoch
            {
                return Err(ScriptRuntimeError::StaleGeneration(
                    "请求代次落后于当前活动实例".to_owned(),
                ));
            }
            state.active.insert(plugin_id.to_owned(), epoch);
            let stale_keys: Vec<WorkerKey> = state
                .workers
                .keys()
                .filter(|key| key.plugin_id == plugin_id && key.generation != epoch)
                .cloned()
                .collect();
            for key in stale_keys {
                if let Some(slot) = state.workers.remove(&key) {
                    drained.push(slot);
                }
            }
        }
        for slot in drained {
            let _ = slot.kill();
        }
        Ok(())
    }

    /// 健康检查成功后的激活登记：替换旧代次并回收陈旧实例，但不启动常驻执行进程。
    fn mark_active_after_health(
        &self,
        descriptor: &RuntimeDescriptor,
    ) -> Result<(), ScriptRuntimeError> {
        let plugin_id = descriptor.plugin_id.as_str();
        let epoch = descriptor.authorization.epoch;
        let mut drained = Vec::new();
        {
            let mut state = self.lock_state()?;
            if state
                .revoked
                .get(plugin_id)
                .is_some_and(|revoked| *revoked >= epoch)
            {
                return Err(ScriptRuntimeError::StaleGeneration(
                    "激活代次已被停止或失败回滚撤销".to_owned(),
                ));
            }
            if let Some(active) = state.active.get(plugin_id)
                && *active > epoch
            {
                return Err(ScriptRuntimeError::StaleGeneration(
                    "激活代次落后于当前活动实例".to_owned(),
                ));
            }
            state.active.insert(plugin_id.to_owned(), epoch);
            let keys: Vec<WorkerKey> = state
                .workers
                .keys()
                .filter(|key| key.plugin_id == plugin_id)
                .cloned()
                .collect();
            for key in keys {
                if let Some(slot) = state.workers.remove(&key) {
                    drained.push(slot);
                }
            }
        }
        for slot in drained {
            let _ = slot.kill();
        }
        Ok(())
    }

    /// 将某插件至少指定代次标记为已撤销，并回收该插件全部工作进程；健康失败时调用。
    fn revoke_at_least(&self, plugin_id: &str, epoch: u64) {
        let mut drained = Vec::new();
        {
            let mut state = match self.inner.state.lock() {
                Ok(state) => state,
                Err(poisoned) => poisoned.into_inner(),
            };
            let mut revoked = state
                .revoked
                .get(plugin_id)
                .copied()
                .unwrap_or(0)
                .max(epoch);
            if let Some(active) = state.active.remove(plugin_id) {
                revoked = revoked.max(active);
            }
            let keys: Vec<WorkerKey> = state
                .workers
                .keys()
                .filter(|key| key.plugin_id == plugin_id)
                .cloned()
                .collect();
            for key in keys {
                if let Some(slot) = state.workers.remove(&key) {
                    revoked = revoked.max(slot.key.generation);
                    drained.push(slot);
                }
            }
            state.revoked.insert(plugin_id.to_owned(), revoked);
        }
        for slot in drained {
            let _ = slot.kill();
        }
    }

    /// 停止某个插件全部工作进程并撤销当前/已知最高代次；供 P11 stop_instance 调用。
    fn stop_plugin_instance(&self, plugin_id: &str) -> Result<(), ScriptRuntimeError> {
        let mut drained = Vec::new();
        {
            let mut state = self.lock_state()?;
            let mut revoked = state.revoked.get(plugin_id).copied().unwrap_or(0);
            if let Some(active) = state.active.remove(plugin_id) {
                revoked = revoked.max(active);
            }
            let keys: Vec<WorkerKey> = state
                .workers
                .keys()
                .filter(|key| key.plugin_id == plugin_id)
                .cloned()
                .collect();
            for key in keys {
                if let Some(slot) = state.workers.remove(&key) {
                    revoked = revoked.max(slot.key.generation);
                    drained.push(slot);
                }
            }
            if revoked > 0 || state.revoked.contains_key(plugin_id) {
                state.revoked.insert(plugin_id.to_owned(), revoked);
            }
        }
        let mut error = None;
        for slot in drained {
            if let Err(message) = slot.kill() {
                error.get_or_insert(message);
            }
        }
        if let Some(message) = error {
            return Err(ScriptRuntimeError::Internal(sanitize_error_message(
                &message,
                "停止插件工作进程失败",
            )));
        }
        Ok(())
    }

    /// 校验入口路径位于插件根目录内、是普通 `.js` 文件且为合法 UTF-8 源码；
    /// 同时执行大小上限、NUL/二进制拒绝，保证不读取 `.nshc` 字节码或包外文件。
    fn load_entry_source(
        &self,
        descriptor: &RuntimeDescriptor,
        entry_path: &Path,
        label: &str,
    ) -> Result<(String, String), ScriptRuntimeError> {
        let root = fs::canonicalize(&descriptor.root_dir).map_err(|error| {
            ScriptRuntimeError::InvalidDescriptor(format!(
                "插件根目录不可用：{}",
                sanitize_error_message(&error.to_string(), "根目录读取失败")
            ))
        })?;
        let entry = fs::canonicalize(entry_path).map_err(|error| {
            ScriptRuntimeError::InvalidDescriptor(format!(
                "{label} 脚本入口不可用：{}",
                sanitize_error_message(&error.to_string(), "入口读取失败")
            ))
        })?;
        if !entry.starts_with(&root) {
            return Err(ScriptRuntimeError::InvalidDescriptor(
                "脚本入口不在插件根目录内".to_owned(),
            ));
        }
        let metadata = fs::symlink_metadata(entry_path).map_err(|error| {
            ScriptRuntimeError::InvalidDescriptor(format!(
                "{label} 脚本入口元数据不可用：{}",
                sanitize_error_message(&error.to_string(), "元数据失败")
            ))
        })?;
        if metadata.file_type().is_symlink() || !metadata.file_type().is_file() {
            return Err(ScriptRuntimeError::InvalidDescriptor(
                "脚本入口必须是普通文件且不是符号链接".to_owned(),
            ));
        }
        if entry.extension().and_then(OsStr::to_str) != Some("js") {
            return Err(ScriptRuntimeError::InvalidDescriptor(
                "脚本入口必须是 .js 源码，拒绝字节码、source map 或其他文件".to_owned(),
            ));
        }
        let max_bytes = self.inner.config.max_source_bytes;
        if metadata.len() == 0 || metadata.len() > max_bytes as u64 {
            return Err(ScriptRuntimeError::InvalidDescriptor(format!(
                "{label} 脚本入口大小必须在 1..={max_bytes} 字节"
            )));
        }
        let bytes = fs::read(&entry).map_err(|error| {
            ScriptRuntimeError::InvalidDescriptor(format!(
                "无法读取{label}脚本源码：{}",
                sanitize_error_message(&error.to_string(), "读取失败")
            ))
        })?;
        if bytes.is_empty() || bytes.len() > max_bytes {
            return Err(ScriptRuntimeError::InvalidDescriptor(format!(
                "{label} 脚本入口大小超出 {max_bytes} 字节上限"
            )));
        }
        let source = String::from_utf8(bytes).map_err(|_| {
            ScriptRuntimeError::InvalidDescriptor(
                "脚本入口不是合法 UTF-8 文本源码，拒绝二进制或字节码".to_owned(),
            )
        })?;
        let source = source
            .strip_prefix('\u{feff}')
            .unwrap_or(&source)
            .to_owned();
        if let Err(reason) = reject_binary_source(&source) {
            return Err(ScriptRuntimeError::InvalidDescriptor(reason.to_owned()));
        }
        Ok((source, format!("runba-{label}.js")))
    }

    /// 解析工作进程可执行文件：显式配置优先，其次当前可执行文件同目录及最多两级上级目录。
    fn resolve_worker_program(&self) -> Result<PathBuf, ScriptRuntimeError> {
        if let Some(configured) = &self.inner.config.worker_program {
            if configured.is_file() {
                return Ok(configured.clone());
            }
            return Err(ScriptRuntimeError::WorkerUnavailable(
                "配置的 runba-script-worker 可执行文件不存在".to_owned(),
            ));
        }
        let file_name = format!("runba-script-worker{}", std::env::consts::EXE_SUFFIX);
        let Ok(current) = std::env::current_exe() else {
            return Err(ScriptRuntimeError::WorkerUnavailable(
                "无法定位宿主可执行文件以查找 runba-script-worker".to_owned(),
            ));
        };
        let mut directory = current.parent();
        for _ in 0..3 {
            let Some(dir) = directory else {
                break;
            };
            let candidate = dir.join(&file_name);
            if candidate.is_file() {
                return Ok(candidate);
            }
            directory = dir.parent();
        }
        Err(ScriptRuntimeError::WorkerUnavailable(
            "找不到 runba-script-worker；请将其放在宿主可执行文件同目录或显式配置路径".to_owned(),
        ))
    }

    /// 启动一个独立工作进程并建立有界读线程；进程不继承宿主环境变量且 stderr 丢弃。
    fn create_slot(
        &self,
        key: &WorkerKey,
        source_fingerprint: u64,
    ) -> Result<Arc<WorkerSlot>, ScriptRuntimeError> {
        let program = self.resolve_worker_program()?;
        let mut command = Command::new(program);
        command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .env_clear();
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            // CREATE_NO_WINDOW：桌面 GUI 唤起子进程时不弹出控制台窗口。
            command.creation_flags(0x0800_0000);
        }
        let mut child = command.spawn().map_err(|error| {
            ScriptRuntimeError::WorkerUnavailable(format!(
                "无法启动脚本工作进程：{}",
                sanitize_error_message(&error.to_string(), "启动失败")
            ))
        })?;
        let Some(stdin) = child.stdin.take() else {
            let _ = child.kill();
            let _ = child.wait();
            return Err(ScriptRuntimeError::WorkerUnavailable(
                "脚本工作进程缺少 stdin 管道".to_owned(),
            ));
        };
        let Some(stdout) = child.stdout.take() else {
            let _ = child.kill();
            let _ = child.wait();
            return Err(ScriptRuntimeError::WorkerUnavailable(
                "脚本工作进程缺少 stdout 管道".to_owned(),
            ));
        };
        let pid = child.id();
        let (sender, receiver) = mpsc::sync_channel::<Result<WorkerToHost, String>>(4);
        let slot = Arc::new(WorkerSlot {
            key: key.clone(),
            source_fingerprint,
            child: Mutex::new(child),
            stdin: Mutex::new(stdin),
            incoming: Mutex::new(receiver),
            alive: AtomicBool::new(true),
            loaded: AtomicBool::new(false),
            active_requests: AtomicUsize::new(0),
            last_used: Mutex::new(Instant::now()),
            serial: Mutex::new(()),
            pid,
        });
        let thread_slot = slot.clone();
        let spawn_result = thread::Builder::new()
            .name(format!("runba-script-io-{pid}"))
            .spawn(move || {
                let mut stdout = stdout;
                loop {
                    if !thread_slot.alive.load(Ordering::SeqCst) {
                        break;
                    }
                    match read_frame::<_, WorkerToHost>(&mut stdout, WORKER_MAX_FRAME_BYTES) {
                        Ok(Some(message)) => {
                            if sender.send(Ok(message)).is_err() {
                                break;
                            }
                        }
                        Ok(None) => {
                            thread_slot.alive.store(false, Ordering::SeqCst);
                            let _ = sender.send(Err("脚本工作进程已退出".to_owned()));
                            break;
                        }
                        Err(error) => {
                            thread_slot.alive.store(false, Ordering::SeqCst);
                            let _ = sender.send(Err(error.to_string()));
                            break;
                        }
                    }
                }
            });
        if let Err(error) = spawn_result {
            let _ = slot.kill();
            return Err(ScriptRuntimeError::WorkerUnavailable(format!(
                "无法启动脚本工作进程读线程：{error}"
            )));
        }
        Ok(slot)
    }

    /// 摘除已死亡或空闲超时的非活跃槽位；调用方持有状态锁，终止操作留给解锁后执行。
    fn collect_reclaimable_locked(
        state: &mut RuntimeState,
        timeout_ms: u64,
        now: Instant,
        only_expired: bool,
        drained: &mut Vec<Arc<WorkerSlot>>,
    ) {
        let keys: Vec<WorkerKey> = state
            .workers
            .iter()
            .filter(|(_, slot)| {
                if slot.is_active() {
                    return false;
                }
                !slot.alive.load(Ordering::SeqCst)
                    || !only_expired
                    || slot.is_expired_idle(timeout_ms, now)
            })
            .map(|(key, _)| key.clone())
            .collect();
        for key in keys {
            if let Some(slot) = state.workers.remove(&key) {
                drained.push(slot);
            }
        }
    }

    /// 预检是否有可能为新实例腾出配额；只读不改映射，最终淘汰在启动后持锁复核。
    fn check_room_available_locked(
        state: &RuntimeState,
        plugin_id: &str,
        max_instances_per_plugin: usize,
        max_workers_total: usize,
    ) -> Result<(), ScriptRuntimeError> {
        let plugin_count = state
            .workers
            .values()
            .filter(|slot| slot.key.plugin_id == plugin_id && slot.alive.load(Ordering::SeqCst))
            .count();
        let total_count = state
            .workers
            .values()
            .filter(|slot| slot.alive.load(Ordering::SeqCst))
            .count();
        if plugin_count < max_instances_per_plugin && total_count < max_workers_total {
            return Ok(());
        }
        let has_idle_same_plugin = state.workers.values().any(|slot| {
            slot.key.plugin_id == plugin_id
                && slot.alive.load(Ordering::SeqCst)
                && !slot.is_active()
        });
        let has_idle_any = state
            .workers
            .values()
            .any(|slot| slot.alive.load(Ordering::SeqCst) && !slot.is_active());
        if plugin_count >= max_instances_per_plugin {
            if has_idle_same_plugin {
                return Ok(());
            }
            return Err(ScriptRuntimeError::WorkerLimitReached(format!(
                "同一插件最多保留 {max_instances_per_plugin} 个常驻工作进程，现有实例均有请求在执行"
            )));
        }
        if has_idle_any {
            return Ok(());
        }
        Err(ScriptRuntimeError::WorkerLimitReached(format!(
            "全局最多保留 {max_workers_total} 个常驻工作进程，现有实例均有请求在执行"
        )))
    }

    /// 为新实例腾出配额：清理死亡/空闲超时槽位，仍超限时按 LRU 淘汰空闲槽位。
    /// 仅淘汰 `active_requests == 0` 的槽位；若配额全被活跃请求占用则返回
    /// `WorkerLimitReached`，绝不误杀活跃请求或影响其请求关联。
    fn make_room_locked(
        state: &mut RuntimeState,
        plugin_id: &str,
        max_instances_per_plugin: usize,
        max_workers_total: usize,
        timeout_ms: u64,
        now: Instant,
        drained: &mut Vec<Arc<WorkerSlot>>,
    ) -> Result<(), ScriptRuntimeError> {
        Self::collect_reclaimable_locked(state, timeout_ms, now, true, drained);
        loop {
            let plugin_count = state
                .workers
                .values()
                .filter(|slot| slot.key.plugin_id == plugin_id && slot.alive.load(Ordering::SeqCst))
                .count();
            let total_count = state
                .workers
                .values()
                .filter(|slot| slot.alive.load(Ordering::SeqCst))
                .count();
            if plugin_count < max_instances_per_plugin && total_count < max_workers_total {
                return Ok(());
            }
            let chosen = if plugin_count >= max_instances_per_plugin {
                state
                    .workers
                    .iter()
                    .filter(|(key, slot)| {
                        key.plugin_id == plugin_id
                            && slot.alive.load(Ordering::SeqCst)
                            && !slot.is_active()
                    })
                    .min_by_key(|(_, slot)| slot.last_used_at())
                    .map(|(key, _)| key.clone())
            } else {
                state
                    .workers
                    .iter()
                    .filter(|(_, slot)| slot.alive.load(Ordering::SeqCst) && !slot.is_active())
                    .min_by_key(|(_, slot)| slot.last_used_at())
                    .map(|(key, _)| key.clone())
            };
            match chosen {
                Some(key) => {
                    if let Some(slot) = state.workers.remove(&key) {
                        drained.push(slot);
                    }
                }
                None => {
                    let message = if plugin_count >= max_instances_per_plugin {
                        format!(
                            "同一插件最多保留 {max_instances_per_plugin} 个常驻工作进程，现有实例均有请求在执行"
                        )
                    } else {
                        format!(
                            "全局最多保留 {max_workers_total} 个常驻工作进程，现有实例均有请求在执行"
                        )
                    };
                    return Err(ScriptRuntimeError::WorkerLimitReached(message));
                }
            }
        }
    }

    /// 获取或新建可复用工作进程；同一实例代次复用同一进程，源码指纹变化或进程已死则重建。
    ///
    /// 返回的 [`SlotLease`] 在状态锁内登记活跃计数，保证回收线程/配额淘汰不会与正在排队或
    /// 执行的请求竞态；新建前预检配额，启动后持锁复核并按 LRU 淘汰空闲槽位，配额全被
    /// 活跃请求占用时拒绝新实例而不是误杀已有请求。
    fn obtain_slot(
        &self,
        descriptor: &RuntimeDescriptor,
        key: &WorkerKey,
        source_fingerprint: u64,
    ) -> Result<SlotLease, ScriptRuntimeError> {
        let plugin_id = descriptor.plugin_id.as_str();
        let epoch = descriptor.authorization.epoch;
        let max_plugin = self.inner.config.max_instances_per_plugin;
        let max_total = self.inner.config.max_workers_total;
        let timeout_ms = self.inner.config.idle_timeout_ms;
        let mut old_to_kill = Vec::new();
        {
            let mut state = self.lock_state()?;
            if !activation_allowed(&state, plugin_id, epoch) {
                return Err(ScriptRuntimeError::StaleGeneration(
                    "插件实例已停止或代次已变化".to_owned(),
                ));
            }
            if let Some(existing) = state.workers.get(key) {
                if existing.alive.load(Ordering::SeqCst)
                    && existing.source_fingerprint == source_fingerprint
                {
                    return Ok(SlotLease::new(existing.clone()));
                }
                if let Some(stale) = state.workers.remove(key) {
                    old_to_kill.push(stale);
                }
            }
            if let Err(error) =
                Self::check_room_available_locked(&state, plugin_id, max_plugin, max_total)
            {
                drop(state);
                for slot in old_to_kill {
                    let _ = slot.kill();
                }
                return Err(error);
            }
        }
        for slot in old_to_kill {
            let _ = slot.kill();
        }

        let candidate = self.create_slot(key, source_fingerprint)?;
        let mut kill_after: Vec<Arc<WorkerSlot>> = Vec::new();
        let lease;
        {
            let mut state = self.lock_state()?;
            if !activation_allowed(&state, plugin_id, epoch) {
                drop(state);
                let _ = candidate.kill();
                return Err(ScriptRuntimeError::StaleGeneration(
                    "插件实例在启动工作进程期间已停止".to_owned(),
                ));
            }
            if let Some(existing) = state.workers.get(key) {
                if existing.alive.load(Ordering::SeqCst)
                    && existing.source_fingerprint == source_fingerprint
                {
                    let existing_lease = SlotLease::new(existing.clone());
                    drop(state);
                    let _ = candidate.kill();
                    for slot in kill_after {
                        let _ = slot.kill();
                    }
                    return Ok(existing_lease);
                }
                if let Some(stale) = state.workers.remove(key) {
                    kill_after.push(stale);
                }
            }
            let now = Instant::now();
            match Self::make_room_locked(
                &mut state,
                plugin_id,
                max_plugin,
                max_total,
                timeout_ms,
                now,
                &mut kill_after,
            ) {
                Ok(()) => {
                    lease = SlotLease::new(candidate.clone());
                    state.workers.insert(key.clone(), candidate.clone());
                }
                Err(error) => {
                    drop(state);
                    let _ = candidate.kill();
                    for slot in kill_after {
                        let _ = slot.kill();
                    }
                    return Err(error);
                }
            }
        }
        for slot in kill_after {
            let _ = slot.kill();
        }
        Ok(lease)
    }

    /// 在截止时间与取消/代次检查下等待工作进程串行执行锁，避免并发请求打乱 IPC 帧。
    fn acquire_serial<'a>(
        &self,
        slot: &'a WorkerSlot,
        control: ExecutionControl<'_>,
    ) -> Result<MutexGuard<'a, ()>, WaitFailure> {
        loop {
            self.check_control(control)?;
            match slot.serial.try_lock() {
                Ok(guard) => return Ok(guard),
                Err(TryLockError::Poisoned(_)) => {
                    return Err(WaitFailure::Protocol("工作进程执行锁已损坏".to_owned()));
                }
                Err(TryLockError::WouldBlock) => {
                    thread::sleep(Duration::from_millis(5));
                }
            }
        }
    }

    /// 统一的超时/取消/代次检查；每 10ms 轮询一次即可同时响应取消与 P11 停止回调。
    fn check_control(&self, control: ExecutionControl<'_>) -> Result<(), WaitFailure> {
        if control.cancel.is_cancelled() {
            return Err(WaitFailure::Cancelled);
        }
        if Instant::now() >= control.deadline {
            return Err(WaitFailure::Timeout);
        }
        if let Some((plugin_id, epoch)) = control.activation {
            let state = self
                .inner
                .state
                .lock()
                .map_err(|_| WaitFailure::Protocol("运行时状态锁已损坏".to_owned()))?;
            if !activation_allowed(&state, plugin_id, epoch) {
                return Err(WaitFailure::Stopped);
            }
        }
        Ok(())
    }

    /// 向工作进程写一帧；写失败视为进程已断开或帧超限，由调用方回收并重建。
    fn write_worker(&self, slot: &WorkerSlot, message: &HostToWorker) -> Result<(), FrameError> {
        let mut stdin = match slot.stdin.lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        };
        write_frame(&mut *stdin, message, self.inner.config.max_frame_bytes)
    }

    /// 等待下一帧工作进程消息，同时响应取消、超时与插件停止回调。
    fn recv_worker(
        &self,
        slot: &WorkerSlot,
        incoming: &Receiver<Result<WorkerToHost, String>>,
        control: ExecutionControl<'_>,
    ) -> Result<WorkerToHost, WaitFailure> {
        loop {
            self.check_control(control)?;
            if !slot.alive.load(Ordering::SeqCst) && incoming.try_recv().is_err() {
                return Err(WaitFailure::Dead("脚本工作进程已退出".to_owned()));
            }
            let remaining = control.deadline.saturating_duration_since(Instant::now());
            let wait = remaining.min(Duration::from_millis(10));
            match incoming.recv_timeout(wait) {
                Ok(Ok(message)) => return Ok(message),
                Ok(Err(reason)) => {
                    // P11 停止回调会主动杀子进程，通道随后报断开；先复核代次/取消状态，
                    // 避免把宿主停止误报成工作进程崩溃。
                    self.check_control(control)?;
                    return Err(WaitFailure::Dead(reason));
                }
                Err(RecvTimeoutError::Timeout) => continue,
                Err(RecvTimeoutError::Disconnected) => {
                    self.check_control(control)?;
                    return Err(WaitFailure::Dead("脚本工作进程通道已断开".to_owned()));
                }
            }
        }
    }

    /// 发送加载帧并等待 Loaded/LoadError；不启动新进程，只使用已创建的槽位。
    fn load_slot(
        &self,
        slot: &WorkerSlot,
        incoming: &Receiver<Result<WorkerToHost, String>>,
        source: &str,
        filename: &str,
        control: ExecutionControl<'_>,
    ) -> Result<(), LoadFailure> {
        let message = HostToWorker::Load {
            protocol_version: WORKER_PROTOCOL_VERSION,
            source: source.to_owned(),
            filename: filename.to_owned(),
            memory_limit_bytes: self.inner.config.memory_limit_bytes,
            stack_limit_bytes: self.inner.config.stack_limit_bytes,
            max_host_calls: self.inner.config.max_host_calls,
        };
        self.write_worker(slot, &message)
            .map_err(|error| LoadFailure::Dead(error.to_string()))?;
        match self.recv_worker(slot, incoming, control) {
            Ok(WorkerToHost::Loaded) => {
                slot.loaded.store(true, Ordering::SeqCst);
                Ok(())
            }
            Ok(WorkerToHost::LoadError { error }) => Err(LoadFailure::Rejected(error)),
            Ok(_) => Err(LoadFailure::Protocol(
                "加载阶段收到非预期工作进程消息".to_owned(),
            )),
            Err(failure) => Err(LoadFailure::Wait(failure)),
        }
    }

    /// 健康检查专用加载探测：独立临时进程加载入口、确认 `runbaMain` 可用后立即回收。
    fn probe_source(&self, source: &str, filename: &str) -> Result<(), ScriptRuntimeError> {
        let key = WorkerKey {
            plugin_id: "__health-probe__".to_owned(),
            generation: 0,
            instance_id: next_uuid().0,
        };
        let slot = self.create_slot(&key, source_fingerprint(source))?;
        let deadline = Instant::now() + Duration::from_millis(self.inner.config.load_timeout_ms);
        let cancel = CancelToken::new();
        let loaded = {
            let _serial = match slot.serial.lock() {
                Ok(guard) => guard,
                Err(poisoned) => poisoned.into_inner(),
            };
            let incoming = match slot.incoming.lock() {
                Ok(guard) => guard,
                Err(poisoned) => poisoned.into_inner(),
            };
            let control = ExecutionControl {
                deadline,
                cancel: &cancel,
                activation: None,
            };
            self.load_slot(&slot, &incoming, source, filename, control)
        };
        let kill_result = slot.kill();
        match (loaded, kill_result) {
            (Ok(()), Ok(())) => Ok(()),
            (Ok(()), Err(message)) => Err(ScriptRuntimeError::Internal(sanitize_error_message(
                &message,
                "回收健康检查工作进程失败",
            ))),
            (Err(LoadFailure::Rejected(error)), _) => Err(ScriptRuntimeError::Internal(format!(
                "脚本健康检查失败：{}",
                sanitize_error_message(&error.message, "入口加载失败")
            ))),
            (Err(LoadFailure::Wait(WaitFailure::Timeout)), _) => Err(ScriptRuntimeError::Internal(
                "脚本健康检查超时，已终止工作进程".to_owned(),
            )),
            (Err(LoadFailure::Wait(WaitFailure::Cancelled)), _) => Err(
                ScriptRuntimeError::Internal("脚本健康检查被取消".to_owned()),
            ),
            (Err(LoadFailure::Wait(WaitFailure::Stopped)), _) => Err(ScriptRuntimeError::Internal(
                "脚本健康检查期间插件已停止".to_owned(),
            )),
            (Err(LoadFailure::Wait(WaitFailure::HostCallLimit)), _) => Err(
                ScriptRuntimeError::Internal("脚本健康检查期间出现非预期宿主调用".to_owned()),
            ),
            (Err(LoadFailure::Wait(WaitFailure::Dead(reason))), _) => {
                Err(ScriptRuntimeError::Internal(format!(
                    "脚本健康检查工作进程异常退出：{}",
                    sanitize_error_message(&reason, "进程退出")
                )))
            }
            (Err(LoadFailure::Wait(WaitFailure::Protocol(reason))), _) => {
                Err(ScriptRuntimeError::Internal(format!(
                    "脚本健康检查协议异常：{}",
                    sanitize_error_message(&reason, "协议异常")
                )))
            }
            (Err(LoadFailure::Dead(reason)), _) => Err(ScriptRuntimeError::Internal(format!(
                "脚本健康检查加载失败：{}",
                sanitize_error_message(&reason, "加载失败")
            ))),
            (Err(LoadFailure::Protocol(reason)), _) => Err(ScriptRuntimeError::Internal(format!(
                "脚本健康检查协议异常：{}",
                sanitize_error_message(&reason, "协议异常")
            ))),
        }
    }

    /// 执行脚本命令：获取/重建进程、加载源码、分发请求并处理受控宿主调用直到终态。
    fn execute_script(
        &self,
        descriptor: &RuntimeDescriptor,
        request: &Request,
        host: &dyn HostCallHandler,
        cancel: &CancelToken,
        plan: ScriptPlan,
    ) -> Result<CommandOutcome, ScriptRuntimeError> {
        let timeout_ms = request
            .timeout_ms
            .unwrap_or(self.inner.config.default_timeout_ms);
        let deadline = Instant::now() + Duration::from_millis(u64::from(timeout_ms));
        // 撤销/代次校验已在 execute 的 ensure_activation 完成；此处再读取源码，
        // 这样卸载删除版本目录后的旧描述符仍优先返回 stale-generation 而不是文件缺失。
        let (source, filename) =
            self.load_entry_source(descriptor, &plan.entry_path, plan.label)?;
        let key = WorkerKey {
            plugin_id: descriptor.plugin_id.clone(),
            generation: descriptor.authorization.epoch,
            instance_id: request.instance_id.as_str().to_owned(),
        };
        let fingerprint = source_fingerprint(&source);
        let activation = (
            descriptor.plugin_id.as_str(),
            descriptor.authorization.epoch,
        );
        let control = ExecutionControl {
            deadline,
            cancel,
            activation: Some(activation),
        };

        // 取得槽位并等待串行执行权；租约在锁内登记活跃计数，后台回收/配额淘汰不会
        // 误杀排队中的请求。若旧进程被并发失败请求杀死，则循环丢弃死槽并重建。
        let mut lease = self.obtain_slot(descriptor, &key, fingerprint)?;
        let serial = loop {
            let candidate = match self.acquire_serial(lease.slot(), control) {
                Ok(serial) => serial,
                Err(failure) => {
                    // 等待同一实例上一请求时超时/取消，不杀掉仍在执行其他请求的进程。
                    let response = self.wait_failure_response(request, failure)?;
                    return Ok(CommandOutcome {
                        response,
                        declared_actions: Vec::new(),
                    });
                }
            };
            if lease.slot().alive.load(Ordering::SeqCst) {
                break candidate;
            }
            drop(candidate);
            let dead_slot = lease.slot().clone();
            self.discard_slot(&key, &dead_slot);
            drop(lease);
            lease = self.obtain_slot(descriptor, &key, fingerprint)?;
        };
        let slot = lease.slot().clone();

        let outcome = {
            let incoming = match slot.incoming.lock() {
                Ok(guard) => guard,
                Err(poisoned) => poisoned.into_inner(),
            };
            let mut load_rejected = None;
            if !slot.loaded.load(Ordering::SeqCst) {
                match self.load_slot(&slot, &incoming, &source, &filename, control) {
                    Ok(()) => {}
                    Err(LoadFailure::Rejected(error)) => load_rejected = Some(error),
                    Err(LoadFailure::Wait(failure)) => {
                        drop(incoming);
                        drop(serial);
                        self.discard_slot(&key, &slot);
                        let response = self.wait_failure_response(request, failure)?;
                        return Ok(CommandOutcome {
                            response,
                            declared_actions: Vec::new(),
                        });
                    }
                    Err(LoadFailure::Dead(reason)) => {
                        drop(incoming);
                        drop(serial);
                        self.discard_slot(&key, &slot);
                        let body = sanitized_error_body(
                            ErrorCode::Unavailable,
                            &format!(
                                "脚本工作进程加载期间退出：{}",
                                sanitize_error_message(&reason, "进程退出")
                            ),
                            Some(true),
                        );
                        let response = self.error_response(request, body)?;
                        return Ok(CommandOutcome {
                            response,
                            declared_actions: Vec::new(),
                        });
                    }
                    Err(LoadFailure::Protocol(reason)) => {
                        drop(incoming);
                        drop(serial);
                        self.discard_slot(&key, &slot);
                        let body = sanitized_error_body(
                            ErrorCode::Internal,
                            &format!(
                                "脚本工作进程加载协议异常：{}",
                                sanitize_error_message(&reason, "协议异常")
                            ),
                            Some(false),
                        );
                        let response = self.error_response(request, body)?;
                        return Ok(CommandOutcome {
                            response,
                            declared_actions: Vec::new(),
                        });
                    }
                }
            }
            if let Some(error) = load_rejected {
                drop(incoming);
                drop(serial);
                self.discard_slot(&key, &slot);
                let body = sanitized_error_body(error.code, &error.message, error.retryable);
                let response = self.error_response(request, body)?;
                return Ok(CommandOutcome {
                    response,
                    declared_actions: Vec::new(),
                });
            }
            let session = HostSession {
                descriptor,
                request,
                host,
                grants: &plan.grants,
            };
            self.run_on_slot(&slot, &incoming, &session, control)
        };

        drop(serial);
        match outcome {
            Ok(response) => {
                // 终态返回前再次核对取消/停止，防止停止回调与工作进程回执发生竞态后泄漏旧代次结果。
                if let Err(failure) = self.check_control(control) {
                    self.discard_slot(&key, &slot);
                    let response = self.wait_failure_response(request, failure)?;
                    return Ok(CommandOutcome {
                        response,
                        declared_actions: Vec::new(),
                    });
                }
                Ok(CommandOutcome {
                    response,
                    declared_actions: Vec::new(),
                })
            }
            Err(failure) => {
                self.discard_slot(&key, &slot);
                let response = self.wait_failure_response(request, failure)?;
                Ok(CommandOutcome {
                    response,
                    declared_actions: Vec::new(),
                })
            }
        }
    }

    /// 在一个已加载的工作进程上执行请求并处理宿主调用往返。
    fn run_on_slot(
        &self,
        slot: &Arc<WorkerSlot>,
        incoming: &Receiver<Result<WorkerToHost, String>>,
        session: &HostSession<'_>,
        control: ExecutionControl<'_>,
    ) -> Result<Response, WaitFailure> {
        let request = session.request;
        self.write_worker(
            slot,
            &HostToWorker::Execute {
                request: request.clone(),
            },
        )
        .map_err(|error| WaitFailure::Dead(error.to_string()))?;
        let mut host_calls = 0_u32;
        let mut expected_seq = 1_u64;
        loop {
            let message = self.recv_worker(slot, incoming, control)?;
            match message {
                WorkerToHost::HostCall {
                    call_seq,
                    method,
                    args,
                } => {
                    if call_seq != expected_seq {
                        return Err(WaitFailure::Protocol("宿主调用序号乱序或重复".to_owned()));
                    }
                    expected_seq = expected_seq.saturating_add(1);
                    host_calls = host_calls.saturating_add(1);
                    if host_calls > self.inner.config.max_host_calls {
                        return Err(WaitFailure::HostCallLimit);
                    }
                    self.check_control(control)?;
                    let call_result = self.process_host_call(session, &method, args);
                    self.check_control(control)?;
                    self.write_worker(
                        slot,
                        &HostToWorker::HostCallResult {
                            call_seq,
                            result: call_result,
                        },
                    )
                    .map_err(|error| WaitFailure::Dead(error.to_string()))?;
                }
                WorkerToHost::Output {
                    request_id,
                    instance_id,
                    generation,
                    output,
                } => {
                    if request_id != request.request_id
                        || instance_id != request.instance_id
                        || generation != request.generation
                    {
                        return Err(WaitFailure::Protocol(
                            "工作进程结果关联字段与请求不一致".to_owned(),
                        ));
                    }
                    let bytes = serde_json::to_vec(&output).map_err(|_| {
                        WaitFailure::Protocol("工作进程输出无法重新编码".to_owned())
                    })?;
                    let decoded = match decode_output(&bytes) {
                        Ok(output) => output,
                        Err(_) => {
                            let body = sanitized_error_body(
                                ErrorCode::InvalidRequest,
                                "脚本返回值不符合 v1 Output 契约",
                                Some(false),
                            );
                            return self
                                .error_response(request, body)
                                .map_err(ScriptRuntimeError::into_wait_failure);
                        }
                    };
                    let response = Response {
                        schema_version: 1,
                        r#type: ResponseType::Response,
                        status: ResponseStatus::Ok,
                        cancel_reason: None,
                        error: None,
                        output: Some(decoded),
                        generation: request.generation,
                        instance_id: request.instance_id.clone(),
                        request_id: request.request_id.clone(),
                    };
                    match validate_exchange(request, &response) {
                        Ok(()) => return Ok(response),
                        Err(_) => {
                            let body = sanitized_error_body(
                                ErrorCode::InvalidRequest,
                                "脚本输出未通过请求关联校验",
                                Some(false),
                            );
                            return self
                                .error_response(request, body)
                                .map_err(ScriptRuntimeError::into_wait_failure);
                        }
                    }
                }
                WorkerToHost::Error {
                    request_id,
                    instance_id,
                    generation,
                    error,
                } => {
                    if request_id != request.request_id
                        || instance_id != request.instance_id
                        || generation != request.generation
                    {
                        return Err(WaitFailure::Protocol(
                            "工作进程错误关联字段与请求不一致".to_owned(),
                        ));
                    }
                    let body = sanitized_error_body(error.code, &error.message, error.retryable);
                    return self
                        .error_response(request, body)
                        .map_err(ScriptRuntimeError::into_wait_failure);
                }
                WorkerToHost::Loaded | WorkerToHost::LoadError { .. } => {
                    return Err(WaitFailure::Protocol(
                        "执行阶段收到非预期加载消息".to_owned(),
                    ));
                }
            }
        }
    }

    /// 构造 v1 HostCall、按命令收窄权限校验、调用宿主处理器并校验回执关联与字段。
    fn process_host_call(
        &self,
        session: &HostSession<'_>,
        method: &str,
        args: BTreeMap<String, Value>,
    ) -> HostCallResult {
        let descriptor = session.descriptor;
        let request = session.request;
        let grants = session.grants;
        let host = session.host;
        let call_id = next_uuid();
        let method_value = serde_json::to_value(method).unwrap_or(Value::Null);
        let method_enum: HostMethod = match serde_json::from_value(method_value) {
            Ok(method) => method,
            Err(_) => {
                return host_call_envelope(
                    request,
                    call_id,
                    HostCallResultStatus::Error,
                    None,
                    Some(sanitized_error_body(
                        ErrorCode::Unsupported,
                        "未知宿主方法",
                        Some(false),
                    )),
                );
            }
        };
        let call = HostCall {
            schema_version: 1,
            r#type: HostCallType::HostCall,
            call_id: call_id.clone(),
            request_id: request.request_id.clone(),
            instance_id: request.instance_id.clone(),
            generation: request.generation,
            method: method_enum,
            args,
        };
        if let Err(error) = validate_host_call_for_request(&call, request, grants) {
            let (code, message) = map_host_validation_error(&error, method_enum);
            return host_call_envelope(
                request,
                call_id,
                HostCallResultStatus::Error,
                None,
                Some(sanitized_error_body(code, &message, Some(false))),
            );
        }
        let result = if call.method == HostMethod::ContextCurrent {
            // context.current 必须返回请求冻结上下文，由运行时内部应答，避免常驻进程读后续输入。
            let mut map = BTreeMap::new();
            map.insert(
                "context".to_owned(),
                serde_json::to_value(&request.context).unwrap_or(Value::Null),
            );
            Ok(map)
        } else {
            host.call(
                HostCallContext {
                    descriptor,
                    request,
                    grants,
                },
                &call,
            )
        };
        let result_envelope = match result {
            Ok(map) => host_call_envelope(
                request,
                call_id.clone(),
                HostCallResultStatus::Ok,
                Some(map),
                None,
            ),
            Err(error) => host_call_envelope(
                request,
                call_id.clone(),
                HostCallResultStatus::Error,
                None,
                Some(sanitized_error_body(
                    error.code,
                    &error.message,
                    error.retryable,
                )),
            ),
        };
        if validate_host_call_result_for_request(&call, &result_envelope, request).is_err() {
            return host_call_envelope(
                request,
                call_id,
                HostCallResultStatus::Error,
                None,
                Some(sanitized_error_body(
                    ErrorCode::Internal,
                    "宿主回执未通过 v1 校验",
                    Some(false),
                )),
            );
        }
        result_envelope
    }

    /// 丢弃并终止指定槽位；只在映射仍指向同一槽位时移除，避免误删已被替换的新进程。
    fn discard_slot(&self, key: &WorkerKey, slot: &Arc<WorkerSlot>) {
        if let Ok(mut state) = self.inner.state.lock()
            && state
                .workers
                .get(key)
                .is_some_and(|current| Arc::ptr_eq(current, slot))
        {
            state.workers.remove(key);
        }
        let _ = slot.kill();
    }

    /// 将等待/控制类失败映射为与请求关联的 v1 取消或错误响应。
    fn wait_failure_response(
        &self,
        request: &Request,
        failure: WaitFailure,
    ) -> Result<Response, ScriptRuntimeError> {
        match failure {
            WaitFailure::Timeout => self.cancelled_response(request, CancelReason::Timeout),
            WaitFailure::Cancelled => self.cancelled_response(request, CancelReason::User),
            WaitFailure::Stopped => self.cancelled_response(request, CancelReason::Shutdown),
            WaitFailure::HostCallLimit => {
                let body = sanitized_error_body(
                    ErrorCode::ResourceLimit,
                    "单次命令宿主调用次数超出上限",
                    Some(false),
                );
                self.error_response(request, body)
            }
            WaitFailure::Dead(reason) => {
                let message = if reason.trim().is_empty() {
                    "脚本工作进程异常退出".to_owned()
                } else {
                    format!(
                        "脚本工作进程异常退出：{}",
                        sanitize_error_message(&reason, "进程退出")
                    )
                };
                let body = sanitized_error_body(ErrorCode::Unavailable, &message, Some(true));
                self.error_response(request, body)
            }
            WaitFailure::Protocol(reason) => {
                let message = format!(
                    "脚本工作进程协议异常：{}",
                    sanitize_error_message(&reason, "通信异常")
                );
                let body = sanitized_error_body(ErrorCode::Internal, &message, Some(false));
                self.error_response(request, body)
            }
        }
    }

    /// 构造并校验 ok 响应；如果输出关联校验失败则转换为请求关联的错误响应。
    fn ok_response(
        &self,
        request: &Request,
        output: Output,
    ) -> Result<Response, ScriptRuntimeError> {
        let response = Response {
            schema_version: 1,
            r#type: ResponseType::Response,
            status: ResponseStatus::Ok,
            cancel_reason: None,
            error: None,
            output: Some(output),
            generation: request.generation,
            instance_id: request.instance_id.clone(),
            request_id: request.request_id.clone(),
        };
        validate_exchange(request, &response).map_err(|error| {
            ScriptRuntimeError::Internal(format!(
                "合成响应未通过 v1 关联校验：{}",
                sanitize_error_message(&error.to_string(), "关联校验失败")
            ))
        })?;
        Ok(response)
    }

    /// 构造并校验 error 响应，错误正文先清理为单行且长度合规。
    fn error_response(
        &self,
        request: &Request,
        error: ErrorBody,
    ) -> Result<Response, ScriptRuntimeError> {
        let response = Response {
            schema_version: 1,
            r#type: ResponseType::Response,
            status: ResponseStatus::Error,
            cancel_reason: None,
            error: Some(error),
            output: None,
            generation: request.generation,
            instance_id: request.instance_id.clone(),
            request_id: request.request_id.clone(),
        };
        validate_exchange(request, &response).map_err(|validation| {
            ScriptRuntimeError::Internal(format!(
                "合成错误响应未通过 v1 校验：{}",
                sanitize_error_message(&validation.to_string(), "响应校验失败")
            ))
        })?;
        Ok(response)
    }

    /// 构造并校验 cancelled 响应，保留 timeout/user/shutdown 原因供宿主丢弃迟到结果。
    fn cancelled_response(
        &self,
        request: &Request,
        reason: CancelReason,
    ) -> Result<Response, ScriptRuntimeError> {
        let response = Response {
            schema_version: 1,
            r#type: ResponseType::Response,
            status: ResponseStatus::Cancelled,
            cancel_reason: Some(reason),
            error: None,
            output: None,
            generation: request.generation,
            instance_id: request.instance_id.clone(),
            request_id: request.request_id.clone(),
        };
        validate_exchange(request, &response).map_err(|validation| {
            ScriptRuntimeError::Internal(format!(
                "合成取消响应未通过 v1 校验：{}",
                sanitize_error_message(&validation.to_string(), "响应校验失败")
            ))
        })?;
        Ok(response)
    }
}

impl Default for ScriptRuntime {
    /// 默认配置构造；配置校验理论上不会失败，因此失败时以明确 panic 暴露内部缺陷。
    fn default() -> Self {
        Self::with_defaults().expect("默认 ScriptRuntimeConfig 必须合法")
    }
}

impl PluginLifecycle for ScriptRuntime {
    /// 在 P11 首次激活/启用/修复时真实加载入口并检查 `runbaMain`；`action` 只检查清单。
    ///
    /// `nsh` 只探测 `instantEntry`（即时命令），`view` 入口由 P13 负责；失败时主动终止
    /// 探测进程并撤销该代次，随后 P11 会调用 `stop_instance(ActivationFailed)`，旧代次
    /// 回调与描述符不会再被接受。
    fn check_health(&self, activation: &RuntimeDescriptor) -> Result<(), LifecycleError> {
        let plugin_id = activation.plugin_id.clone();
        let epoch = activation.authorization.epoch;
        let result = self.check_health_inner(activation);
        if result.is_err() {
            self.revoke_at_least(&plugin_id, epoch);
        }
        result.map_err(|error| {
            LifecycleError::new(sanitize_error_message(
                &error.to_string(),
                "脚本运行时健康检查失败",
            ))
        })
    }

    /// 停止插件全部工作进程并撤销当前/已知最高代次；重复调用幂等。
    fn stop_instance(&self, plugin_id: &str, _reason: StopReason) -> Result<(), LifecycleError> {
        self.stop_plugin_instance(plugin_id).map_err(|error| {
            LifecycleError::new(sanitize_error_message(
                &error.to_string(),
                "脚本运行时停止失败",
            ))
        })
    }

    /// 脚本运行时不为命令注册维护额外缓存，无需在该通知中做工作。
    fn commands_changed(&self, _commands: &[RegisteredCommand]) {}
}

impl ScriptRuntime {
    /// 健康检查主逻辑：按运行时选择入口文件、真实加载并等待 `runbaMain` 检查完成。
    fn check_health_inner(&self, descriptor: &RuntimeDescriptor) -> Result<(), ScriptRuntimeError> {
        validate_descriptor(descriptor)?;
        match descriptor.runtime {
            Runtime::Action => {
                if descriptor.manifest.commands.is_empty() {
                    return Err(ScriptRuntimeError::InvalidDescriptor(
                        "action 插件没有声明命令".to_owned(),
                    ));
                }
                self.mark_active_after_health(descriptor)?;
                Ok(())
            }
            Runtime::Script => {
                let entry = descriptor.entry_path.as_ref().ok_or_else(|| {
                    ScriptRuntimeError::InvalidDescriptor("script 运行时缺少 entry_path".to_owned())
                })?;
                let (source, filename) = self.load_entry_source(descriptor, entry, "entry")?;
                self.probe_source(&source, &filename)?;
                self.mark_active_after_health(descriptor)?;
                Ok(())
            }
            Runtime::Nsh => {
                let has_instant = descriptor
                    .manifest
                    .commands
                    .iter()
                    .any(|command| command.mode == CommandMode::Instant);
                match (has_instant, descriptor.instant_entry_path.as_ref()) {
                    (true, Some(entry)) => {
                        let (source, filename) =
                            self.load_entry_source(descriptor, entry, "instant")?;
                        self.probe_source(&source, &filename)?;
                    }
                    (true, None) => {
                        return Err(ScriptRuntimeError::InvalidDescriptor(
                            "nsh instant 命令缺少 instantEntry".to_owned(),
                        ));
                    }
                    (false, Some(_)) => {
                        return Err(ScriptRuntimeError::InvalidDescriptor(
                            "nsh 没有 instant 命令却声明了 instantEntry".to_owned(),
                        ));
                    }
                    (false, None) => {
                        // 仅 view 命令的 NSH 插件由 P13 负责加载视图入口。
                    }
                }
                self.mark_active_after_health(descriptor)?;
                Ok(())
            }
        }
    }
}

struct PreparedCommand {
    mode_plan: CommandPlan,
}

enum CommandPlan {
    Action(Vec<Action>),
    UnsupportedContext,
    Script(ScriptPlan),
}

struct ScriptPlan {
    entry_path: PathBuf,
    label: &'static str,
    grants: Vec<Permission>,
}

/// 一次执行共享的截止时间、取消令牌与代次检查参数。
#[derive(Clone, Copy)]
struct ExecutionControl<'a> {
    deadline: Instant,
    cancel: &'a CancelToken,
    activation: Option<(&'a str, u64)>,
}

/// 宿主调用往返所需的只读会话参数，收拢后避免在各内部函数间重复传递长参数表。
struct HostSession<'a> {
    descriptor: &'a RuntimeDescriptor,
    request: &'a Request,
    host: &'a dyn HostCallHandler,
    grants: &'a [Permission],
}

enum WaitFailure {
    Timeout,
    Cancelled,
    Stopped,
    HostCallLimit,
    Dead(String),
    Protocol(String),
}

enum LoadFailure {
    Rejected(ErrorBody),
    Wait(WaitFailure),
    Dead(String),
    Protocol(String),
}

impl ScriptRuntimeError {
    /// 将响应构造错误折叠为协议/内部等待失败，便于统一丢弃工作进程并回传关联响应。
    fn into_wait_failure(self) -> WaitFailure {
        WaitFailure::Protocol(sanitize_error_message(&self.to_string(), "响应构造失败"))
    }
}

/// 判断运行时状态是否仍允许指定插件代次执行或接收回调。
fn activation_allowed(state: &RuntimeState, plugin_id: &str, epoch: u64) -> bool {
    state.active.get(plugin_id).copied() == Some(epoch)
        && state
            .revoked
            .get(plugin_id)
            .is_none_or(|revoked| *revoked < epoch)
}

/// 校验描述符清单、运行时字段、插件 ID 与授权快照归属，防止手工描述符越权。
fn validate_descriptor(descriptor: &RuntimeDescriptor) -> Result<(), ScriptRuntimeError> {
    if descriptor.plugin_id.is_empty()
        || descriptor.plugin_id != descriptor.manifest.id.as_str()
        || descriptor.manifest.runtime != descriptor.runtime
    {
        return Err(ScriptRuntimeError::InvalidDescriptor(
            "描述符插件 ID、清单 ID 或运行时不一致".to_owned(),
        ));
    }
    validate_manifest(&descriptor.manifest).map_err(|error| {
        ScriptRuntimeError::InvalidDescriptor(format!(
            "描述符清单不符合 v1 契约：{}",
            sanitize_error_message(&error.to_string(), "清单校验失败")
        ))
    })?;
    if descriptor.authorization.plugin_id != descriptor.plugin_id
        || descriptor.authorization.plugin_version != descriptor.version
    {
        return Err(ScriptRuntimeError::InvalidDescriptor(
            "描述符授权快照与插件身份不一致".to_owned(),
        ));
    }
    if descriptor.authorization.epoch == 0 {
        return Err(ScriptRuntimeError::InvalidDescriptor(
            "描述符授权代次必须从 1 开始".to_owned(),
        ));
    }
    Ok(())
}

/// 按清单声明、有效授权与命令级 permissions 求交集，只收窄不扩张。
///
/// 即使调用方伪造了描述符授权快照，运行时也不会授予清单未声明的权限；P11 正常
/// 快照还被命令级 permissions 进一步收窄。
fn command_grants(
    descriptor: &RuntimeDescriptor,
    command_permissions: Option<&[Permission]>,
) -> Vec<Permission> {
    let declared: BTreeSet<&str> = descriptor
        .manifest
        .permissions
        .iter()
        .map(|permission| permission.as_str())
        .collect();
    let effective: BTreeSet<&str> = descriptor
        .authorization
        .effective_granted
        .iter()
        .map(String::as_str)
        .filter(|permission| declared.contains(permission))
        .collect();
    let narrowed: Option<BTreeSet<&str>> =
        command_permissions.map(|list| list.iter().map(|permission| permission.as_str()).collect());
    let mut grants: Vec<Permission> = effective
        .into_iter()
        .filter(|permission| {
            narrowed
                .as_ref()
                .is_none_or(|narrowed| narrowed.contains(permission))
        })
        .map(|permission| Permission(permission.to_owned()))
        .collect();
    grants.sort_by(|left, right| left.as_str().cmp(right.as_str()));
    grants
}

/// 将 v1 宿主调用校验失败映射为脚本可见的稳定 ErrorCode，不把原始参数回显给插件。
fn map_host_validation_error(error: &ValidationError, method: HostMethod) -> (ErrorCode, String) {
    let codes = error.codes();
    if codes.contains(&IssueCode::PermissionDenied) {
        return (
            ErrorCode::PermissionDenied,
            format!("缺少宿主调用权限：{}", method.as_str()),
        );
    }
    if codes.contains(&IssueCode::UnknownMethod) {
        return (ErrorCode::Unsupported, "未知宿主方法".to_owned());
    }
    if codes.contains(&IssueCode::InvalidContext) {
        return (ErrorCode::InvalidContext, "宿主调用上下文不合法".to_owned());
    }
    (
        ErrorCode::InvalidRequest,
        "宿主调用参数或方法不符合 v1 契约".to_owned(),
    )
}

/// 构造带请求关联字段的 HostCallResult；用于成功、拒绝和校验失败回执。
fn host_call_envelope(
    request: &Request,
    call_id: Uuid,
    status: HostCallResultStatus,
    result: Option<BTreeMap<String, Value>>,
    error: Option<ErrorBody>,
) -> HostCallResult {
    HostCallResult {
        schema_version: 1,
        r#type: HostCallResultType::HostCallResult,
        status,
        call_id,
        request_id: request.request_id.clone(),
        instance_id: request.instance_id.clone(),
        generation: request.generation,
        result,
        error,
    }
}

/// 计算源码指纹用于同实例槽位复用判断；P11 版本切换由代次隔离，这里只防本进程内错配。
fn source_fingerprint(source: &str) -> u64 {
    let mut hash = 0xcbf2_9ce4_8422_2325_u64;
    for byte in source.as_bytes() {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    hash
}

static UUID_COUNTER: AtomicU64 = AtomicU64::new(1);

/// 生成小写 RFC 4122 v4 形状的关联 UUID；只用于 callId 关联，不作为安全随机数或密钥。
fn next_uuid() -> Uuid {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos() as u64)
        .unwrap_or(0);
    let counter = UUID_COUNTER.fetch_add(1, Ordering::Relaxed);
    let pid = u64::from(std::process::id());
    let first = splitmix64(nanos ^ pid.rotate_left(17));
    let second = splitmix64(counter ^ first.rotate_left(29));
    let mut bytes = [0_u8; 16];
    bytes[..8].copy_from_slice(&first.to_le_bytes());
    bytes[8..].copy_from_slice(&second.to_le_bytes());
    bytes[6] = (bytes[6] & 0x0f) | 0x40;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    let formatted = format!(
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
    );
    Uuid(formatted)
}

/// 64 位混合函数，给关联 UUID 提供进程内唯一性所需的雪崩分布。
fn splitmix64(mut value: u64) -> u64 {
    value = value.wrapping_add(0x9e37_79b9_7f4a_7c15);
    let mut z = value;
    z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    z ^ (z >> 31)
}
