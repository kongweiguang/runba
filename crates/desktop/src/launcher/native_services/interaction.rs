// @author kongweiguang

//! P17k 用户显式交互适配器与 P25j 交互调度队列。
//!
//! 确认对话框、系统通知与主动打开链接只在 P17h 服务栈核验权限后同步调用；
//! `window.hide`/`window.detach` 与跨插件 `command.invoke` 需要桌面主线程处理窗口
//! 或异步执行目标命令，因此经有界队列转交，后台引擎线程等待有界回执。
//!
//! 线程与信任边界：
//! - 后台脚本工作循环 / NSH 宿主通道线程可阻塞等待回执，但最多等待队列超时；
//!   GPUI 主线程只调用非阻塞的 `take_requests`，不得反向等待后台命令完成；
//! - 权限、命令收窄与目标解析仍由 `HostServiceStack` 前置核验，队列只做来源实例、
//!   代次、目标命令与循环调用的二次防护，不提供绕过主服务鉴权的通道；
//! - 主线程先校验再 `accept`（记录受理），真正完成窗口动作或目标命令后才
//!   `complete`（记录完成）；超时、撤权、退出与队列丢弃都会唤醒等待线程并取消
//!   目标命令令牌，避免悬挂或迟到执行。

use std::cell::RefCell;
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, SyncSender};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};
use std::{collections::VecDeque, fmt};

use runba_application::CancelToken;
use runba_contracts::ErrorCode;
use runba_nsh_runtime::{HostServiceError, HostServiceResult};
use runba_plugin_host::{
    ConfirmDialog, HostAccessContext, InteractionBackend, NotificationRequest, WindowAction,
};

use super::{ensure_context, validate_open_url};

/// 后台等待主线程受理/完成交互请求的默认上限；覆盖一次 GPUI tick 与短目标命令。
pub(crate) const DEFAULT_INTERACTION_TIMEOUT: Duration = Duration::from_millis(8_000);
/// 待主线程取走的交互请求上限，防止异常插件循环堆满内存。
const MAX_PENDING_REQUESTS: usize = 16;
/// 同一来源实例的未完成请求上限，防止单个插件并行扇出拖垮主线程。
const MAX_ACTIVE_PER_SOURCE: usize = 4;
/// 跨插件调用链最大层级；超过后返回 resource-limit，避免递归耗尽工作进程。
const MAX_INVOCATION_DEPTH: usize = 4;
/// 受控实例调用链登记上限；仅记录由 command.invoke 打开的 NSH 面板链。
const MAX_INSTANCE_CHAINS: usize = 64;

/// 脚本宿主调用来源身份；与 HostAccessContext 字段逐项核对，防止旧请求冒用。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ScriptSourceIdentity {
    pub plugin_id: String,
    pub plugin_version: String,
    pub command_id: String,
    pub request_id: String,
    pub instance_id: String,
    pub generation: u64,
}

impl ScriptSourceIdentity {
    /// 判断持久上下文是否仍与登记来源完全一致；任一身份字段变化都视为旧实例。
    pub(crate) fn matches(&self, context: &HostAccessContext) -> bool {
        self.plugin_id == context.plugin_id
            && self.plugin_version == context.plugin_version
            && self.command_id == context.command_id
            && self.request_id == context.request_id
            && self.instance_id == context.instance_id
            && self.generation == context.generation
    }
}

/// 提交交互请求时的调用来源类型；由 TLS 标记记录，避免用插件清单猜测脚本/NSH。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum InteractionSourceBinding {
    /// 桌面脚本宿主调用包装器登记的活动请求令牌，主线程按令牌实时核对是否仍活动。
    Script { token: u64 },
    /// 脚本声明式动作自调用：服务层只允许指向自身插件，需按自身策略单独防循环。
    DeclaredAction {
        plugin_id: String,
        plugin_version: String,
        command_id: String,
        generation: u64,
    },
    /// P13 NSH 实例宿主通道；主线程按 NshRuntime 实例令牌与状态核对。
    Nsh,
}

/// 交互请求类别；窗口动作只影响来源插件自己的窗口，命令调用必须指向真实目标。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum InteractionRequestKind {
    WindowAction(WindowAction),
    InvokeCommand {
        target_plugin: String,
        command_id: String,
    },
}

/// 队列统计；区分已受理与已完成，供回归断言和诊断确认未把入队当完成。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) struct InteractionStats {
    pub accepted: u64,
    pub completed: u64,
    pub rejected: u64,
    pub cancelled: u64,
    pub timed_out: u64,
}

// 线程本地调用链；脚本执行包装器进入目标命令时压入，宿主调用读取后继续传递。
thread_local! {
    static INVOCATION_CHAIN: RefCell<Vec<String>> = const { RefCell::new(Vec::new()) };
    static SOURCE_MARKER: RefCell<Option<InteractionSourceBinding>> = const { RefCell::new(None) };
}

/// 进入目标命令执行时安装调用链；Drop 恢复旧链，避免 Tokio 复用线程残留上一条链。
pub(crate) struct InvocationScope {
    previous: Vec<String>,
}

impl InvocationScope {
    /// 安装当前调用链并返回 RAII 作用域；仅由执行包装器在后台线程使用。
    pub(crate) fn enter(chain: Vec<String>) -> Self {
        let previous = INVOCATION_CHAIN.with(|slot| slot.replace(chain));
        Self { previous }
    }
}

impl Drop for InvocationScope {
    /// 恢复进入前的线程本地链，确保阻塞池线程复用时不会继承已结束命令的身份。
    fn drop(&mut self) {
        INVOCATION_CHAIN.with(|slot| {
            *slot.borrow_mut() = std::mem::take(&mut self.previous);
        });
    }
}

/// 读取当前线程已安装的调用链副本；为空表示顶层用户命令或 NSH 宿主通道线程。
fn current_thread_chain() -> Vec<String> {
    INVOCATION_CHAIN.with(|slot| slot.borrow().clone())
}

/// 把调用来源标记替换为指定值，返回旧值供 RAII 恢复。
fn replace_source_marker(
    marker: Option<InteractionSourceBinding>,
) -> Option<InteractionSourceBinding> {
    SOURCE_MARKER.with(|slot| slot.replace(marker))
}

/// 读取提交线程当前的来源标记；没有包装器时默认按 NSH 通道严格核对实例令牌。
fn current_source_marker() -> Option<InteractionSourceBinding> {
    SOURCE_MARKER.with(|slot| slot.borrow().clone())
}

/// 一次交互请求的控制块；由提交线程、主线程与取消路径共享，回执通道只发送一次。
struct InteractionControl {
    id: u64,
    deadline: Instant,
    canceled: AtomicBool,
    cancel_token: CancelToken,
    reply: Mutex<Option<SyncSender<HostServiceResult<()>>>>,
}

impl InteractionControl {
    /// 发送一次最终回执并取走发送端；重复完成、超时后迟到完成都只能失败返回。
    fn send_result(&self, result: HostServiceResult<()>) -> bool {
        let reply = self
            .reply
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .take();
        reply.is_some_and(|sender| sender.try_send(result).is_ok())
    }

    /// 第一次取消时标记状态、取消目标执行令牌并唤醒等待线程；重复取消幂等。
    fn cancel_with(&self, error: HostServiceError) -> bool {
        if self.canceled.swap(true, Ordering::SeqCst) {
            return false;
        }
        self.cancel_token.cancel();
        let _ = self.send_result(Err(error));
        true
    }

    /// 当前请求是否已取消或已超过主线程处理时限；不得把过期请求当作有效受理。
    fn is_cancelled_or_expired(&self, now: Instant) -> bool {
        self.canceled.load(Ordering::SeqCst) || now >= self.deadline
    }
}

/// 请求进入队列时冻结的来源、类别与调用链；主线程校验和执行都只读这份副本。
#[derive(Clone)]
struct RequestMeta {
    source: HostAccessContext,
    binding: InteractionSourceBinding,
    kind: InteractionRequestKind,
    invocation_chain: Vec<String>,
}

/// 待主线程取走的队列条目。
struct PendingEntry {
    meta: RequestMeta,
    control: Arc<InteractionControl>,
}

/// 活动请求状态；Pending 可在取消时直接移除，Taken/Accepted 需主线程或完成回调收尾。
#[derive(Clone, Copy, PartialEq, Eq)]
enum RequestStatus {
    Pending,
    Taken,
    Accepted,
}

/// 活动脚本来源登记；令牌、字段身份与来源请求取消令牌共同判定请求是否仍有效。
struct ActiveScriptSource {
    identity: ScriptSourceIdentity,
    cancel: Option<CancelToken>,
}

/// 活动登记；只保存路由所需的插件 ID 与控制块，不保存用户上下文正文。
struct ActiveEntry {
    control: Arc<InteractionControl>,
    source_plugin: String,
    target_plugin: Option<String>,
    source_key: String,
    status: RequestStatus,
}

/// 队列共享状态；锁只覆盖内存队列与计数，不持锁调用唤醒回调或外部回调。
struct QueueState {
    next_id: u64,
    next_source_token: u64,
    pending: VecDeque<PendingEntry>,
    active: HashMap<u64, ActiveEntry>,
    stats: InteractionStats,
    closed: bool,
    active_script_sources: HashMap<u64, ActiveScriptSource>,
    instance_chains: HashMap<String, Vec<String>>,
}

impl Default for QueueState {
    /// 请求与来源令牌均从 1 开始，空队列构造不产生 I/O 或后台线程。
    fn default() -> Self {
        Self {
            next_id: 1,
            next_source_token: 1,
            pending: VecDeque::new(),
            active: HashMap::new(),
            stats: InteractionStats::default(),
            closed: false,
            active_script_sources: HashMap::new(),
            instance_chains: HashMap::new(),
        }
    }
}

/// 队列内部共享对象；克隆句柄共享同一状态与唤醒回调。
struct InteractionQueueInner {
    state: Mutex<QueueState>,
    wake: Mutex<Option<Arc<dyn Fn() + Send + Sync>>>,
    timeout: Duration,
}

impl InteractionQueueInner {
    /// 读取队列状态锁；状态只含内存结构，锁中毒时恢复内部值避免交互永久失效。
    fn lock_state(&self) -> MutexGuard<'_, QueueState> {
        self.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// 在释放状态锁后唤醒 GPUI 主循环；只调用一次已安装回调，不阻塞调用线程。
    fn notify_wake(&self) {
        let wake = self
            .wake
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone();
        if let Some(wake) = wake {
            wake();
        }
    }
}

/// 桌面交互调度队列；由 `LivePlugins` 持有并注入本地适配器与运行时主循环。
#[derive(Clone)]
pub(crate) struct InteractionDispatchQueue {
    inner: Arc<InteractionQueueInner>,
}

impl fmt::Debug for InteractionDispatchQueue {
    /// 只输出类型名，不暴露队列内上下文或窗口信息。
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("InteractionDispatchQueue")
    }
}

impl Default for InteractionDispatchQueue {
    /// 默认使用生产超时；构造无 I/O、不创建线程。
    fn default() -> Self {
        Self::new()
    }
}

impl InteractionDispatchQueue {
    /// 创建默认超时的空队列；只有首次后台调用才会投递请求并唤醒主线程。
    pub(crate) fn new() -> Self {
        Self::with_timeout(DEFAULT_INTERACTION_TIMEOUT)
    }

    /// 创建指定超时的队列；测试用较短超时验证超时与取消，不允许零超时造成忙等。
    pub(crate) fn with_timeout(timeout: Duration) -> Self {
        let timeout = timeout.max(Duration::from_millis(10));
        Self {
            inner: Arc::new(InteractionQueueInner {
                state: Mutex::new(QueueState::default()),
                wake: Mutex::new(None),
                timeout,
            }),
        }
    }

    /// 安装桌面主循环唤醒回调；只保留最后一个回调，不捕获窗口或用户内容。
    pub(crate) fn set_wake_notifier(&self, wake: Arc<dyn Fn() + Send + Sync>) {
        *self
            .inner
            .wake
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(wake);
    }

    /// 当前队列统计快照；区分受理、完成、拒绝、取消与超时供验收核对。
    #[cfg(test)]
    pub(crate) fn stats(&self) -> InteractionStats {
        self.inner.lock_state().stats
    }

    /// 待主线程取走的请求数；用于测试确认超时/取消后未遗留排队项。
    #[cfg(test)]
    pub(crate) fn pending_count(&self) -> usize {
        self.inner.lock_state().pending.len()
    }

    /// 活动请求登记数；用于确认完成或丢弃后没有泄漏控制块。
    #[cfg(test)]
    pub(crate) fn active_count(&self) -> usize {
        self.inner.lock_state().active.len()
    }

    /// 登记一次脚本宿主调用的来源身份与请求取消令牌并设置线程标记；返回守卫撤销。
    pub(crate) fn enter_script_source(
        &self,
        identity: ScriptSourceIdentity,
        cancel: Option<CancelToken>,
    ) -> ScriptSourceGuard {
        let token = {
            let mut state = self.inner.lock_state();
            let token = state.next_source_token;
            state.next_source_token = state.next_source_token.wrapping_add(1).max(1);
            state
                .active_script_sources
                .insert(token, ActiveScriptSource { identity, cancel });
            token
        };
        let previous_marker =
            replace_source_marker(Some(InteractionSourceBinding::Script { token }));
        ScriptSourceGuard {
            inner: Arc::clone(&self.inner),
            token,
            previous_marker,
        }
    }

    /// 判断脚本来源令牌是否仍活动且字段与待执行上下文完全一致；停止/超时后令牌已移除。
    pub(crate) fn script_source_matches(&self, token: u64, context: &HostAccessContext) -> bool {
        self.inner
            .lock_state()
            .active_script_sources
            .get(&token)
            .is_some_and(|entry| entry.identity.matches(context))
    }

    /// 登记声明式动作调用来源标记；声明动作同步执行，守卫结束即恢复旧标记。
    pub(crate) fn enter_declared_action(
        plugin_id: &str,
        plugin_version: &str,
        command_id: &str,
        generation: u64,
    ) -> DeclaredActionGuard {
        let previous_marker =
            replace_source_marker(Some(InteractionSourceBinding::DeclaredAction {
                plugin_id: plugin_id.to_owned(),
                plugin_version: plugin_version.to_owned(),
                command_id: command_id.to_owned(),
                generation,
            }));
        DeclaredActionGuard { previous_marker }
    }

    /// 为 command.invoke 打开的 NSH 实例绑定调用链；面板后续宿主调用据此延续循环防护。
    pub(crate) fn bind_instance_chain(&self, instance_id: &str, chain: Vec<String>) {
        if instance_id.trim().is_empty() || chain.is_empty() {
            return;
        }
        let mut state = self.inner.lock_state();
        if state.instance_chains.len() >= MAX_INSTANCE_CHAINS
            && !state.instance_chains.contains_key(instance_id)
            && let Some(oldest) = state.instance_chains.keys().next().cloned()
        {
            state.instance_chains.remove(&oldest);
        }
        state.instance_chains.insert(instance_id.to_owned(), chain);
    }

    /// 读取实例当前绑定的调用链副本；用于面板重建前保存祖先插件，不改变活动绑定。
    pub(crate) fn instance_chain(&self, instance_id: &str) -> Option<Vec<String>> {
        self.inner
            .lock_state()
            .instance_chains
            .get(instance_id)
            .cloned()
    }

    /// 取回并移除实例调用链；重试/重建释放旧实例前调用，防止旧 ID 链记录滞留或被复用。
    pub(crate) fn take_instance_chain(&self, instance_id: &str) -> Option<Vec<String>> {
        self.inner.lock_state().instance_chains.remove(instance_id)
    }

    /// 面板关闭或实例释放时移除其调用链，避免后续新实例误继承旧链。
    pub(crate) fn release_instance_chain(&self, instance_id: &str) {
        self.inner.lock_state().instance_chains.remove(instance_id);
    }

    /// 清空所有实例调用链；退出、恢复重建或重置测试状态时调用。
    pub(crate) fn clear_instance_chains(&self) {
        self.inner.lock_state().instance_chains.clear();
    }

    /// 解析当前请求的调用链：线程链优先，其次实例链，最后回退到来源插件自身。
    fn resolve_chain(&self, context: &HostAccessContext) -> Vec<String> {
        let thread_chain = current_thread_chain();
        let mut chain = if !thread_chain.is_empty() {
            thread_chain
        } else {
            self.inner
                .lock_state()
                .instance_chains
                .get(&context.instance_id)
                .cloned()
                .unwrap_or_default()
        };
        if chain.last().is_none_or(|last| last != &context.plugin_id) {
            chain.push(context.plugin_id.clone());
        }
        chain
    }

    /// 提交窗口动作请求并在调用线程有界等待主线程最终完成回执；只能从后台引擎线程调用。
    pub(crate) fn window_action(
        &self,
        context: &HostAccessContext,
        action: WindowAction,
    ) -> HostServiceResult<()> {
        ensure_context(context)?;
        let binding = current_source_marker().unwrap_or(InteractionSourceBinding::Nsh);
        let chain = self.resolve_chain(context);
        self.submit(
            context,
            binding,
            InteractionRequestKind::WindowAction(action),
            chain,
        )
    }

    /// 提交跨插件命令请求并在调用线程有界等待真实目标完成或明确失败；不阻塞 GPUI。
    pub(crate) fn invoke_command(
        &self,
        context: &HostAccessContext,
        target_plugin: &str,
        command_id: &str,
    ) -> HostServiceResult<()> {
        ensure_context(context)?;
        let target_plugin = target_plugin.trim();
        let command_id = command_id.trim();
        if target_plugin.is_empty() || command_id.is_empty() {
            return Err(HostServiceError::new(
                ErrorCode::InvalidRequest,
                "command.invoke 缺少目标插件或命令",
            ));
        }
        let binding = current_source_marker().unwrap_or(InteractionSourceBinding::Nsh);
        let mut chain = self.resolve_chain(context);
        let declared_self = matches!(
            &binding,
            InteractionSourceBinding::DeclaredAction {
                plugin_id,
                command_id: origin_command,
                ..
            } if plugin_id == &context.plugin_id
                && plugin_id == target_plugin
                && origin_command != command_id
        );
        if target_plugin == context.plugin_id {
            if !declared_self {
                return Err(HostServiceError::new(
                    ErrorCode::PermissionDenied,
                    "command.invoke 不能指向自身",
                ));
            }
        } else if chain.iter().any(|plugin| plugin == target_plugin) {
            return Err(HostServiceError::new(
                ErrorCode::Conflict,
                "检测到循环调用，已拒绝 command.invoke",
            ));
        }
        if chain.len() >= MAX_INVOCATION_DEPTH {
            return Err(HostServiceError::new(
                ErrorCode::ResourceLimit,
                "跨插件调用层级超过上限，已拒绝",
            ));
        }
        // 声明动作自调用也压入目标插件以累计层级，避免不同命令互相调用无限递归。
        chain.push(target_plugin.to_owned());
        self.submit(
            context,
            binding,
            InteractionRequestKind::InvokeCommand {
                target_plugin: target_plugin.to_owned(),
                command_id: command_id.to_owned(),
            },
            chain,
        )
    }

    /// 统一入队与有界等待实现；入队、取消、超时与完成均只操作内存状态与回执通道。
    fn submit(
        &self,
        context: &HostAccessContext,
        binding: InteractionSourceBinding,
        kind: InteractionRequestKind,
        invocation_chain: Vec<String>,
    ) -> HostServiceResult<()> {
        let (reply, receiver): (
            SyncSender<HostServiceResult<()>>,
            Receiver<HostServiceResult<()>>,
        ) = mpsc::sync_channel(1);
        let now = Instant::now();
        let deadline = now.checked_add(self.inner.timeout).unwrap_or(now);
        let source_key = format!("{}:{}", context.plugin_id, context.instance_id);
        let target_plugin = match &kind {
            InteractionRequestKind::InvokeCommand { target_plugin, .. } => {
                Some(target_plugin.clone())
            }
            InteractionRequestKind::WindowAction(_) => None,
        };
        let (id, source_cancel) = {
            let mut state = self.inner.lock_state();
            if state.closed {
                return Err(HostServiceError::new(
                    ErrorCode::Unavailable,
                    "交互调度已关闭",
                ));
            }
            if state.pending.len() >= MAX_PENDING_REQUESTS {
                return Err(HostServiceError::new(
                    ErrorCode::Unavailable,
                    "交互请求排队已满，请稍后重试",
                )
                .retryable());
            }
            let active_for_source = state
                .active
                .values()
                .filter(|entry| entry.source_key == source_key)
                .count();
            if active_for_source >= MAX_ACTIVE_PER_SOURCE {
                return Err(HostServiceError::new(
                    ErrorCode::ResourceLimit,
                    "同一来源实例的交互请求过多，请稍后重试",
                ));
            }
            let source_cancel = match &binding {
                InteractionSourceBinding::Script { token } => state
                    .active_script_sources
                    .get(token)
                    .and_then(|entry| entry.cancel.clone()),
                _ => None,
            };
            let id = state.next_id;
            state.next_id = state.next_id.wrapping_add(1).max(1);
            let control = Arc::new(InteractionControl {
                id,
                deadline,
                canceled: AtomicBool::new(false),
                cancel_token: CancelToken::new(),
                reply: Mutex::new(Some(reply)),
            });
            state.active.insert(
                id,
                ActiveEntry {
                    control: Arc::clone(&control),
                    source_plugin: context.plugin_id.clone(),
                    target_plugin,
                    source_key,
                    status: RequestStatus::Pending,
                },
            );
            state.pending.push_back(PendingEntry {
                meta: RequestMeta {
                    source: context.clone(),
                    binding,
                    kind,
                    invocation_chain,
                },
                control,
            });
            (id, source_cancel)
        };
        self.inner.notify_wake();
        loop {
            let now = Instant::now();
            if now >= deadline {
                // 回执可能恰好与超时同时到达；先尝试取走成功回执，再按超时收尾。
                if let Ok(result) = receiver.try_recv() {
                    return result;
                }
                self.finish_unfinished(
                    id,
                    HostServiceError::new(ErrorCode::Timeout, "交互请求等待主线程超时").retryable(),
                    true,
                );
                return Err(
                    HostServiceError::new(ErrorCode::Timeout, "交互请求等待主线程超时").retryable(),
                );
            }
            if source_cancel
                .as_ref()
                .is_some_and(|token| token.is_cancelled())
            {
                if let Ok(result) = receiver.try_recv() {
                    return result;
                }
                self.finish_unfinished(
                    id,
                    HostServiceError::new(
                        ErrorCode::Unavailable,
                        "来源脚本请求已取消，交互请求已取消",
                    ),
                    false,
                );
                return Err(HostServiceError::new(
                    ErrorCode::Unavailable,
                    "来源脚本请求已取消，交互请求已取消",
                ));
            }
            let wait = deadline
                .saturating_duration_since(now)
                .min(Duration::from_millis(25));
            match receiver.recv_timeout(wait) {
                Ok(result) => return result,
                Err(RecvTimeoutError::Timeout) => continue,
                Err(RecvTimeoutError::Disconnected) => {
                    self.finish_unfinished(
                        id,
                        HostServiceError::new(ErrorCode::Unavailable, "交互请求回执通道已关闭"),
                        false,
                    );
                    return Err(HostServiceError::new(
                        ErrorCode::Unavailable,
                        "交互请求回执通道已关闭",
                    ));
                }
            }
        }
    }

    /// 等待线程超时、来源取消或回执断开时标记取消并清理仍待处理项；已受理项留给主线程收到取消。
    fn finish_unfinished(&self, id: u64, error: HostServiceError, timed_out: bool) {
        let mut state = self.inner.lock_state();
        let Some(entry) = state.active.get(&id) else {
            return;
        };
        let control = Arc::clone(&entry.control);
        let status = entry.status;
        if control.cancel_with(error) {
            if timed_out {
                state.stats.timed_out = state.stats.timed_out.saturating_add(1);
            } else {
                state.stats.cancelled = state.stats.cancelled.saturating_add(1);
            }
        }
        if status == RequestStatus::Pending {
            state.pending.retain(|item| item.control.id != id);
            state.active.remove(&id);
        }
    }

    /// 主线程非阻塞取走全部待处理请求；过期或已取消项立即回绝并清理活动登记。
    pub(crate) fn take_requests(&self) -> Vec<InteractionRequest> {
        let now = Instant::now();
        let mut state = self.inner.lock_state();
        let mut taken = Vec::new();
        while let Some(entry) = state.pending.pop_front() {
            let id = entry.control.id;
            let expired = now >= entry.control.deadline;
            if entry.control.is_cancelled_or_expired(now) {
                if expired && !entry.control.canceled.swap(true, Ordering::SeqCst) {
                    entry.control.cancel_token.cancel();
                    let _ = entry.control.send_result(Err(HostServiceError::new(
                        ErrorCode::Timeout,
                        "交互请求在主线程处理前已过期",
                    )));
                    state.stats.timed_out = state.stats.timed_out.saturating_add(1);
                }
                state.active.remove(&id);
                continue;
            }
            if let Some(active) = state.active.get_mut(&id) {
                active.status = RequestStatus::Taken;
            }
            taken.push(InteractionRequest {
                inner: Arc::clone(&self.inner),
                control: entry.control,
                meta: entry.meta,
                armed: true,
            });
        }
        taken
    }

    /// 按插件取消所有尚未完成请求（来源或目标涉及该插件），并只释放该插件自身面板的链。
    ///
    /// 关闭单个面板与禁用/撤权目前共用本入口；调用链的末项始终是当前实例所属插件，
    /// 因此仅移除末尾等于 `plugin_id` 的链（被关闭面板自身），不能误删其他仍存活
    /// 面板以该插件为祖先的链，否则会放过反向调用祖先的循环防护。真正禁用/卸载/
    /// 撤权时必须使用的全量链清理由 [`Self::revoke_instance_chains_for_plugin`] 提供。
    pub(crate) fn cancel_for_plugin(&self, plugin_id: &str) {
        let mut cancelled_any = false;
        let mut state = self.inner.lock_state();
        let pending = std::mem::take(&mut state.pending);
        for entry in pending {
            let matches = entry.meta.source.plugin_id == plugin_id
                || matches!(
                    &entry.meta.kind,
                    InteractionRequestKind::InvokeCommand { target_plugin, .. }
                        if target_plugin == plugin_id
                );
            if matches {
                if entry.control.cancel_with(HostServiceError::new(
                    ErrorCode::Unavailable,
                    "来源或目标插件已停止/撤权，交互请求已取消",
                )) {
                    state.stats.cancelled = state.stats.cancelled.saturating_add(1);
                }
                state.active.remove(&entry.control.id);
                cancelled_any = true;
            } else {
                state.pending.push_back(entry);
            }
        }
        let active_ids: Vec<u64> = state
            .active
            .iter()
            .filter(|(_, entry)| {
                entry.source_plugin == plugin_id
                    || entry.target_plugin.as_deref() == Some(plugin_id)
            })
            .map(|(id, _)| *id)
            .collect();
        for id in active_ids {
            if let Some(entry) = state.active.get(&id) {
                if entry.control.cancel_with(HostServiceError::new(
                    ErrorCode::Unavailable,
                    "来源或目标插件已停止/撤权，交互请求已取消",
                )) {
                    state.stats.cancelled = state.stats.cancelled.saturating_add(1);
                }
                cancelled_any = true;
            }
        }
        state
            .instance_chains
            .retain(|_, chain| chain.last().is_none_or(|owner| owner != plugin_id));
        drop(state);
        if cancelled_any {
            self.inner.notify_wake();
        }
    }

    /// 禁用、卸载或撤权插件时移除包含该插件的全部实例调用链（含其他面板的祖先引用）。
    ///
    /// 面板关闭不能调用此方法，否则会误删仍存活面板的祖先链；仅由禁用/卸载/撤权
    /// 生命周期路径经 `LivePlugins::revoke_interactions_for_plugin` 接入。
    pub(crate) fn revoke_instance_chains_for_plugin(&self, plugin_id: &str) {
        self.inner
            .lock_state()
            .instance_chains
            .retain(|_, chain| !chain.iter().any(|plugin| plugin == plugin_id));
    }

    /// 关闭并取消队列中全部请求；退出、恢复重建与测试收尾共用，确保等待线程立即返回。
    pub(crate) fn cancel_all(&self) {
        let mut state = self.inner.lock_state();
        state.closed = true;
        let pending = std::mem::take(&mut state.pending);
        for entry in pending {
            if entry.control.cancel_with(HostServiceError::new(
                ErrorCode::Unavailable,
                "交互调度正在关闭，交互请求已取消",
            )) {
                state.stats.cancelled = state.stats.cancelled.saturating_add(1);
            }
            state.active.remove(&entry.control.id);
        }
        let active: Vec<Arc<InteractionControl>> = state
            .active
            .values()
            .map(|entry| Arc::clone(&entry.control))
            .collect();
        state.active.clear();
        for control in active {
            if control.cancel_with(HostServiceError::new(
                ErrorCode::Unavailable,
                "交互调度正在关闭，交互请求已取消",
            )) {
                state.stats.cancelled = state.stats.cancelled.saturating_add(1);
            }
        }
        state.instance_chains.clear();
        drop(state);
        self.inner.notify_wake();
    }

    /// 清除关闭标记；数据库恢复重建后同一组合根重新开放交互调度。
    pub(crate) fn reopen(&self) {
        self.inner.lock_state().closed = false;
    }
}

/// 脚本宿主调用来源守卫；Drop 时撤销来源令牌并恢复线程原标记，防止旧调用跨请求存活。
pub(crate) struct ScriptSourceGuard {
    inner: Arc<InteractionQueueInner>,
    token: u64,
    previous_marker: Option<InteractionSourceBinding>,
}

impl Drop for ScriptSourceGuard {
    /// 请求结束即移除活动来源令牌；主线程之后校验旧请求会因令牌不存在而拒绝。
    fn drop(&mut self) {
        self.inner
            .lock_state()
            .active_script_sources
            .remove(&self.token);
        replace_source_marker(self.previous_marker.take());
    }
}

/// 声明式动作来源守卫；只恢复线程标记，不改队列活动状态。
pub(crate) struct DeclaredActionGuard {
    previous_marker: Option<InteractionSourceBinding>,
}

impl Drop for DeclaredActionGuard {
    /// 恢复进入声明动作前的来源标记，避免影响同一线程后续宿主调用。
    fn drop(&mut self) {
        replace_source_marker(self.previous_marker.take());
    }
}

/// 主线程从队列取出的请求；必须调用 `accept` 或 `reject` 收尾，Drop 也会回绝等待者。
pub(crate) struct InteractionRequest {
    inner: Arc<InteractionQueueInner>,
    control: Arc<InteractionControl>,
    meta: RequestMeta,
    armed: bool,
}

impl fmt::Debug for InteractionRequest {
    /// 只输出请求 ID 与类别，不打印上下文、参数或调用链内容。
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("InteractionRequest")
            .field("id", &self.control.id)
            .field("kind", &self.meta.kind)
            .finish()
    }
}

impl InteractionRequest {
    /// 请求来源访问上下文；用于与 P11 管理器/NshRuntime 实时核对身份与代次。
    pub(crate) fn source_context(&self) -> &HostAccessContext {
        &self.meta.source
    }

    /// 请求来源绑定类型；脚本令牌、声明动作与 NSH 实例各有独立校验路径。
    pub(crate) fn source_binding(&self) -> &InteractionSourceBinding {
        &self.meta.binding
    }

    /// 请求类别；窗口动作与命令目标共用同一调度队列但走不同执行路由。
    pub(crate) fn kind(&self) -> &InteractionRequestKind {
        &self.meta.kind
    }

    /// 订阅链已包含来源与目标插件；目标执行包装器据此延续循环调用防护。
    pub(crate) fn invocation_chain(&self) -> &[String] {
        &self.meta.invocation_chain
    }

    /// 主线程校验失败时回绝请求；通知等待线程真实失败原因并记录拒绝计数。
    pub(crate) fn reject(mut self, error: HostServiceError) -> bool {
        self.armed = false;
        let already_cancelled = self.control.canceled.load(Ordering::SeqCst);
        let delivered = if already_cancelled {
            false
        } else {
            self.control.send_result(Err(error))
        };
        let mut state = self.inner.lock_state();
        if state.active.remove(&self.control.id).is_some() && !already_cancelled {
            state.stats.rejected = state.stats.rejected.saturating_add(1);
        }
        delivered
    }

    /// 校验通过后受理请求；返回 `AcceptedInteraction` 作为后续真正完成的唯一凭据。
    ///
    /// 若等待线程已超时/取消或请求在排队期间过期，这里不再执行副作用并返回 None。
    pub(crate) fn accept(mut self) -> Option<AcceptedInteraction> {
        self.armed = false;
        let now = Instant::now();
        {
            let mut state = self.inner.lock_state();
            if self.control.canceled.load(Ordering::SeqCst) {
                state.active.remove(&self.control.id);
                return None;
            }
            if now >= self.control.deadline {
                if self.control.cancel_with(HostServiceError::new(
                    ErrorCode::Timeout,
                    "交互请求在受理前已过期",
                )) {
                    state.stats.timed_out = state.stats.timed_out.saturating_add(1);
                }
                state.active.remove(&self.control.id);
                return None;
            }
            let active = state.active.get_mut(&self.control.id)?;
            active.status = RequestStatus::Accepted;
            state.stats.accepted = state.stats.accepted.saturating_add(1);
        }
        Some(AcceptedInteraction {
            inner: Arc::clone(&self.inner),
            control: Arc::clone(&self.control),
            armed: true,
        })
    }
}

impl Drop for InteractionRequest {
    /// 主线程未处理即丢弃请求时回绝等待者并取消目标令牌，避免后台线程悬挂到超时。
    fn drop(&mut self) {
        if !self.armed {
            return;
        }
        let already = self.control.canceled.swap(true, Ordering::SeqCst);
        self.control.cancel_token.cancel();
        if !already {
            let _ = self.control.send_result(Err(HostServiceError::new(
                ErrorCode::Unavailable,
                "交互请求已被宿主丢弃",
            )));
        }
        self.inner.lock_state().active.remove(&self.control.id);
    }
}

/// 已受理交互请求的完成凭据；可克隆取消令牌并异步完成，Drop 未完成会取消并唤醒等待者。
pub(crate) struct AcceptedInteraction {
    inner: Arc<InteractionQueueInner>,
    control: Arc<InteractionControl>,
    armed: bool,
}

impl AcceptedInteraction {
    /// 返回本次请求的取消令牌；目标命令执行必须传入，撤权/超时时会同步取消。
    pub(crate) fn cancel_token(&self) -> CancelToken {
        self.control.cancel_token.clone()
    }

    /// 是否已被来源/目标插件停止、退出或超时取消；执行前应再次检查避免迟到副作用。
    pub(crate) fn is_cancelled(&self) -> bool {
        self.control.is_cancelled_or_expired(Instant::now())
    }

    /// 真正完成窗口动作或目标命令后回传最终结果；已取消/超时后忽略并返回 false。
    pub(crate) fn complete(mut self, result: HostServiceResult<()>) -> bool {
        self.armed = false;
        self.complete_inner(result)
    }

    /// 完成实现：先检查取消/过期，再发送回执并更新完成计数，最后移除活动登记。
    fn complete_inner(&self, result: HostServiceResult<()>) -> bool {
        let now = Instant::now();
        let expired = now >= self.control.deadline;
        let already_canceled = self.control.canceled.load(Ordering::SeqCst);
        if already_canceled || expired {
            if !already_canceled {
                self.control.canceled.store(true, Ordering::SeqCst);
                self.control.cancel_token.cancel();
                let _ = self.control.send_result(Err(HostServiceError::new(
                    ErrorCode::Timeout,
                    "交互请求在完成前已过期",
                )));
            }
            let mut state = self.inner.lock_state();
            if state.active.remove(&self.control.id).is_some() && expired && !already_canceled {
                state.stats.timed_out = state.stats.timed_out.saturating_add(1);
            }
            return false;
        }
        let delivered = self.control.send_result(result);
        let mut state = self.inner.lock_state();
        if state.active.remove(&self.control.id).is_some() {
            state.stats.completed = state.stats.completed.saturating_add(1);
        }
        delivered
    }
}

impl Drop for AcceptedInteraction {
    /// 受理后未完成即被丢弃（如运行时代码路径提前返回）时取消并通知等待线程，避免悬挂。
    fn drop(&mut self) {
        if !self.armed {
            return;
        }
        let first = !self.control.canceled.swap(true, Ordering::SeqCst);
        self.control.cancel_token.cancel();
        if first {
            let _ = self.control.send_result(Err(HostServiceError::new(
                ErrorCode::Unavailable,
                "交互请求未完成即被宿主取消",
            )));
        }
        let mut state = self.inner.lock_state();
        if state.active.remove(&self.control.id).is_some() {
            state.stats.cancelled = state.stats.cancelled.saturating_add(1);
        }
    }
}

/// 系统交互底层接口；测试用记录器替换，避免在测试中弹出窗口或发送通知。
pub(crate) trait InteractionOps: Send + Sync {
    /// 显示确认对话框并返回用户是否选择确认。
    fn confirm(&self, request: &ConfirmDialog) -> Result<bool, ()>;
    /// 发送系统通知；失败时只返回分类错误，不回显标题/正文。
    fn notify(&self, request: &NotificationRequest) -> Result<(), ()>;
    /// 用系统默认浏览器打开已复核的 HTTPS 地址。
    fn open_url(&self, url: &str) -> Result<(), ()>;
}

/// 桌面真实交互适配器；构造不弹窗、不发通知、不启动浏览器。
pub(crate) struct NativeInteraction {
    ops: Option<Arc<dyn InteractionOps>>,
    dispatch: Option<Arc<InteractionDispatchQueue>>,
}

impl NativeInteraction {
    /// 创建使用 rfd/notify-rust/open 的真实交互适配器；窗口与命令回调保持未接线拒绝。
    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) fn new() -> Self {
        Self {
            ops: Some(Arc::new(SystemInteractionOps)),
            dispatch: None,
        }
    }

    /// 创建注入桌面调度队列的真实系统适配器；窗口/命令调用转交主线程队列。
    pub(crate) fn with_dispatch(dispatch: Arc<InteractionDispatchQueue>) -> Self {
        Self {
            ops: Some(Arc::new(SystemInteractionOps)),
            dispatch: Some(dispatch),
        }
    }

    /// 创建隔离环境专用适配器：只开放进程内窗口/命令队列，对话框、通知与浏览器仍拒绝。
    pub(crate) fn isolated_with_dispatch(dispatch: Arc<InteractionDispatchQueue>) -> Self {
        Self {
            ops: None,
            dispatch: Some(dispatch),
        }
    }
}

impl InteractionBackend for NativeInteraction {
    /// 请求系统确认对话框；隔离适配器直接返回 unsupported，不弹真实桌面弹窗。
    fn confirm(
        &self,
        context: &HostAccessContext,
        request: &ConfirmDialog,
    ) -> HostServiceResult<bool> {
        ensure_context(context)?;
        let ops = self
            .ops
            .as_ref()
            .ok_or_else(|| HostServiceError::unsupported("dialog.confirm"))?;
        // 真实与替身适配器都在这里登记模态，覆盖取消、错误与 panic 展开时的计数回收。
        let _modal = super::enter_native_modal();
        ops.confirm(request)
            .map_err(|_| HostServiceError::new(ErrorCode::Unavailable, "无法显示系统确认对话框"))
    }

    /// 发送单次系统通知；不写日志，也不在错误消息中回显通知正文。
    fn notify(
        &self,
        context: &HostAccessContext,
        request: &NotificationRequest,
    ) -> HostServiceResult<()> {
        ensure_context(context)?;
        let ops = self
            .ops
            .as_ref()
            .ok_or_else(|| HostServiceError::unsupported("notification.show"))?;
        ops.notify(request)
            .map_err(|_| HostServiceError::new(ErrorCode::Unavailable, "无法发送系统通知"))
    }

    /// 脚本窗口动作转交主线程队列；未注入队列时明确拒绝而不假装成功。
    fn window_action(
        &self,
        context: &HostAccessContext,
        action: WindowAction,
    ) -> HostServiceResult<()> {
        ensure_context(context)?;
        let Some(dispatch) = &self.dispatch else {
            return Err(HostServiceError::new(
                ErrorCode::Unsupported,
                "窗口动作需由桌面主线程接线",
            ));
        };
        dispatch.window_action(context, action)
    }

    /// 跨插件命令调用转交主线程队列并由真实目标执行；未注入队列时明确拒绝。
    fn invoke_command(
        &self,
        context: &HostAccessContext,
        target_plugin: &str,
        command_id: &str,
    ) -> HostServiceResult<()> {
        ensure_context(context)?;
        if target_plugin.trim().is_empty() || command_id.trim().is_empty() {
            return Err(HostServiceError::new(
                ErrorCode::InvalidRequest,
                "command.invoke 缺少目标插件或命令",
            ));
        }
        let Some(dispatch) = &self.dispatch else {
            return Err(HostServiceError::new(
                ErrorCode::Unsupported,
                "跨插件命令需由桌面组合根接线",
            ));
        };
        dispatch.invoke_command(context, target_plugin, command_id)
    }

    /// 仅打开通过 v1 契约复核的 HTTPS 地址；声明动作已经由用户显式触发。
    fn open_url(&self, context: &HostAccessContext, url: &str) -> HostServiceResult<()> {
        ensure_context(context)?;
        validate_open_url(url)?;
        let ops = self
            .ops
            .as_ref()
            .ok_or_else(|| HostServiceError::unsupported("open-url"))?;
        ops.open_url(url)
            .map_err(|_| HostServiceError::new(ErrorCode::Unavailable, "无法打开系统浏览器"))
    }
}

/// 计算确认框最终展示的确认/取消按钮文字。
///
/// 插件可选标签为空或只有空白时回退到默认中文按钮，避免出现空按钮；
/// 自定义标签保留首尾空白以外的原文本，不截断插件文案。
pub(crate) fn confirm_button_labels(request: &ConfirmDialog) -> (String, String) {
    let confirm = request
        .confirm_label
        .as_deref()
        .map(str::trim)
        .filter(|label| !label.is_empty())
        .unwrap_or("确定")
        .to_owned();
    let cancel = request
        .cancel_label
        .as_deref()
        .map(str::trim)
        .filter(|label| !label.is_empty())
        .unwrap_or("取消")
        .to_owned();
    (confirm, cancel)
}

/// 构造确认对话框按钮集合；Windows 依赖 common-controls-v6 特性才能显示自定义标签。
pub(crate) fn confirm_buttons(request: &ConfirmDialog) -> rfd::MessageButtons {
    let (confirm, cancel) = confirm_button_labels(request);
    rfd::MessageButtons::OkCancelCustom(confirm, cancel)
}

/// 把 rfd 对话框返回值映射为布尔确认结果。
///
/// 自定义按钮返回被点击按钮的文字，因此与确认标签比较；同文按钮（确认和取消
/// 标签相同）无法区分时按未确认处理更保守，避免误把取消当确认。这里通过先比较
/// 取消标签来保证同文本时不误确认。
pub(crate) fn confirm_result(
    confirm_label: &str,
    cancel_label: &str,
    result: rfd::MessageDialogResult,
) -> bool {
    match result {
        rfd::MessageDialogResult::Ok | rfd::MessageDialogResult::Yes => true,
        rfd::MessageDialogResult::No | rfd::MessageDialogResult::Cancel => false,
        rfd::MessageDialogResult::Custom(label) => {
            label == confirm_label && confirm_label != cancel_label
        }
    }
}

/// rfd/notify-rust/open 的真实系统交互实现。
struct SystemInteractionOps;

impl InteractionOps for SystemInteractionOps {
    /// 使用 rfd 模态消息框展示确认请求并返回用户选择。
    fn confirm(&self, request: &ConfirmDialog) -> Result<bool, ()> {
        let (confirm_label, cancel_label) = confirm_button_labels(request);
        let buttons = confirm_buttons(request);
        let result = rfd::MessageDialog::new()
            .set_title(&request.title)
            .set_description(&request.message)
            .set_level(rfd::MessageLevel::Info)
            .set_buttons(buttons)
            .show();
        Ok(confirm_result(&confirm_label, &cancel_label, result))
    }

    /// 使用系统通知服务发送一次短时通知；不附加点击动作或持久通知。
    fn notify(&self, request: &NotificationRequest) -> Result<(), ()> {
        notify_rust::Notification::new()
            .appname("Runba")
            .summary(&request.title)
            .body(&request.body)
            .timeout(notify_rust::Timeout::Milliseconds(5000))
            .show()
            .map(|_| ())
            .map_err(|_| ())
    }

    /// 使用 open 的默认平台启动器打开 HTTPS 地址；未启用 insecure 的 cmd/shell 路径。
    fn open_url(&self, url: &str) -> Result<(), ()> {
        open::that_detached(url).map_err(|_| ())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;
    use std::sync::Mutex;

    use runba_plugin_host::InteractionBackend;

    /// 构造字段完整但不对应真实文件的测试上下文。
    fn test_context() -> HostAccessContext {
        HostAccessContext {
            plugin_id: "dev.runba.p17.native".to_owned(),
            plugin_version: "1.0.0".to_owned(),
            command_id: "run".to_owned(),
            request_id: "request-interaction".to_owned(),
            instance_id: "instance-interaction".to_owned(),
            generation: 1,
            data_dir: PathBuf::from("runba-test-placeholder"),
            dark: false,
        }
    }

    /// 测试交互替身记录请求参数，不弹窗、不发送系统通知、不打开浏览器。
    #[derive(Default)]
    struct FakeInteractionState {
        confirm_result: bool,
        fail: bool,
        #[cfg(test)]
        modal_count_during_confirm: Option<usize>,
        confirms: Vec<ConfirmDialog>,
        notifications: Vec<NotificationRequest>,
        urls: Vec<String>,
    }

    #[derive(Default)]
    struct FakeInteractionOps {
        state: Mutex<FakeInteractionState>,
    }

    impl InteractionOps for FakeInteractionOps {
        /// 记录确认请求并返回预置结果。
        fn confirm(&self, request: &ConfirmDialog) -> Result<bool, ()> {
            let mut state = self
                .state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            #[cfg(test)]
            {
                state.modal_count_during_confirm = Some(super::super::modal::native_modal_count());
            }
            state.confirms.push(request.clone());
            if state.fail {
                return Err(());
            }
            Ok(state.confirm_result)
        }

        /// 记录通知请求，不调用系统通知服务。
        fn notify(&self, request: &NotificationRequest) -> Result<(), ()> {
            let mut state = self
                .state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            state.notifications.push(request.clone());
            if state.fail {
                return Err(());
            }
            Ok(())
        }

        /// 记录已通过校验的打开地址，不启动浏览器。
        fn open_url(&self, url: &str) -> Result<(), ()> {
            let mut state = self
                .state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            state.urls.push(url.to_owned());
            if state.fail {
                return Err(());
            }
            Ok(())
        }
    }

    /// 构造使用内存替身的交互适配器。
    fn fake_interaction() -> (NativeInteraction, Arc<FakeInteractionOps>) {
        let ops = Arc::new(FakeInteractionOps::default());
        let backend = NativeInteraction {
            ops: Some(ops.clone() as Arc<dyn InteractionOps>),
            dispatch: None,
        };
        (backend, ops)
    }

    /// 确认/通知应透传请求，失败映射为不含正文的 unavailable。
    #[test]
    fn confirm_and_notify_propagate_requests_and_hide_body_errors() {
        let _modal_serial = super::super::modal::modal_test_lock();
        assert_eq!(super::super::modal::native_modal_count(), 0);
        let (interaction, ops) = fake_interaction();
        let context = test_context();
        let confirm = ConfirmDialog {
            title: "确认".to_owned(),
            message: "正文".to_owned(),
            confirm_label: Some(" 继续 ".to_owned()),
            cancel_label: Some(" 返回 ".to_owned()),
        };
        ops.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .confirm_result = true;
        assert!(
            interaction
                .confirm(&context, &confirm)
                .expect("确认请求应成功")
        );
        let notification = NotificationRequest {
            title: "标题".to_owned(),
            body: "正文".to_owned(),
        };
        interaction
            .notify(&context, &notification)
            .expect("通知请求应成功");
        let state = ops
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        assert_eq!(state.confirms, vec![confirm.clone()]);
        assert_eq!(state.notifications, vec![notification.clone()]);
        assert_eq!(state.modal_count_during_confirm, Some(1));
        drop(state);
        assert_eq!(super::super::modal::native_modal_count(), 0);

        ops.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .fail = true;
        let error = interaction
            .confirm(&context, &confirm)
            .expect_err("底层失败必须返回错误");
        assert_eq!(error.code, ErrorCode::Unavailable);
        assert!(!error.message.contains("正文"));
        assert_eq!(super::super::modal::native_modal_count(), 0);
        let error = interaction
            .notify(&context, &notification)
            .expect_err("底层失败必须返回错误");
        assert_eq!(error.code, ErrorCode::Unavailable);
        assert!(!error.message.contains("标题"));
    }

    /// 打开地址必须先按契约复核，非法地址不能到达系统启动器。
    #[test]
    fn open_url_validates_contract_and_maps_launcher_errors() {
        let (interaction, ops) = fake_interaction();
        let context = test_context();
        interaction
            .open_url(&context, "https://example.com/path?q=1")
            .expect("合法 HTTPS 地址应打开");
        let state = ops
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        assert_eq!(state.urls, vec!["https://example.com/path?q=1".to_owned()]);
        drop(state);

        for rejected in [
            "http://example.com/",
            "https://user@example.com/",
            "https://example.com:8443/",
            "https://localhost/",
            "file:///etc/passwd",
        ] {
            let error = interaction
                .open_url(&context, rejected)
                .expect_err("非法地址必须拒绝");
            assert_eq!(error.code, ErrorCode::InvalidRequest);
        }
        assert_eq!(
            ops.state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .urls
                .len(),
            1,
            "非法地址不能到达底层启动器"
        );

        ops.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .fail = true;
        let error = interaction
            .open_url(&context, "https://example.com/")
            .expect_err("启动器失败必须返回错误");
        assert_eq!(error.code, ErrorCode::Unavailable);
        assert!(!error.message.contains("example.com"));
    }

    /// 确认按钮标签与结果映射覆盖默认值、自定义值和同文按钮的保守处理。
    #[test]
    fn confirm_buttons_and_result_mapping_are_safe() {
        let default_request = ConfirmDialog {
            title: "T".to_owned(),
            message: "M".to_owned(),
            confirm_label: None,
            cancel_label: Some("   ".to_owned()),
        };
        assert_eq!(
            confirm_button_labels(&default_request),
            ("确定".to_owned(), "取消".to_owned())
        );
        assert!(confirm_result(
            "继续",
            "返回",
            rfd::MessageDialogResult::Custom("继续".to_owned())
        ));
        assert!(!confirm_result(
            "继续",
            "返回",
            rfd::MessageDialogResult::Custom("返回".to_owned())
        ));
        assert!(confirm_result("确定", "取消", rfd::MessageDialogResult::Ok));
        assert!(!confirm_result(
            "确定",
            "取消",
            rfd::MessageDialogResult::Cancel
        ));
        assert!(!confirm_result(
            "相同",
            "相同",
            rfd::MessageDialogResult::Custom("相同".to_owned())
        ));
    }

    /// 未接线的窗口动作与跨插件命令必须明确拒绝，不能伪装成功。
    #[test]
    fn unconnected_host_callbacks_are_explicitly_unsupported() {
        let (interaction, _ops) = fake_interaction();
        let context = test_context();
        assert_eq!(
            interaction
                .window_action(&context, WindowAction::Hide)
                .expect_err("窗口动作未接线")
                .code,
            ErrorCode::Unsupported
        );
        assert_eq!(
            interaction
                .invoke_command(&context, "target.plugin", "run")
                .expect_err("跨插件命令未接线")
                .code,
            ErrorCode::Unsupported
        );
        let mut invalid = test_context();
        invalid.command_id.clear();
        assert_eq!(
            interaction
                .open_url(&invalid, "https://example.com/")
                .expect_err("无效上下文必须拒绝")
                .code,
            ErrorCode::PermissionDenied
        );
    }

    /// 隔离适配器只开放进程内窗口/命令队列，系统对话框、通知与浏览器调用仍拒绝。
    #[test]
    fn isolated_dispatch_keeps_system_ops_unsupported() {
        let queue = Arc::new(InteractionDispatchQueue::new());
        let interaction = NativeInteraction::isolated_with_dispatch(queue);
        let context = test_context();
        let confirm = ConfirmDialog {
            title: "T".to_owned(),
            message: "M".to_owned(),
            confirm_label: None,
            cancel_label: None,
        };
        let notification = NotificationRequest {
            title: "T".to_owned(),
            body: "B".to_owned(),
        };
        assert_eq!(
            interaction
                .confirm(&context, &confirm)
                .expect_err("隔离确认必须拒绝")
                .code,
            ErrorCode::Unsupported
        );
        assert_eq!(
            interaction
                .notify(&context, &notification)
                .expect_err("隔离通知必须拒绝")
                .code,
            ErrorCode::Unsupported
        );
        assert_eq!(
            interaction
                .open_url(&context, "https://example.com/")
                .expect_err("隔离浏览器必须拒绝")
                .code,
            ErrorCode::Unsupported
        );
    }
}
