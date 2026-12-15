// @author kongweiguang

//! P25c4/P25c5 自动粘贴主线程交接队列与主循环协调器。
//!
//! 后台插件引擎线程在调用平台发送按键前，必须先把“隐藏启动器并校验原前台目标”
//! 的请求交给 GPUI 主线程，并等待主线程真正完成隐藏与前台匹配后的回执；主线程
//! 本身不等待后台线程，也不在隐藏请求的同一 tick 内提前确认。本模块提供有界
//! 队列、请求/许可/完成事件以及可独立测试的主循环协调器，不直接读取窗口、改变
//! 焦点或发送输入；实际隐藏、显示与前台复核由 `LauncherRuntime` 通过
//! [`PasteHandoffHost`] 提供。
//!
//! 安全约束：
//! - `prepare` 可能被后台命令线程阻塞，但最多等待队列超时；主线程的
//!   `take_request`、`confirm`、`reject`、`cancel_all` 与唤醒回调都不会阻塞；
//! - 主线程未确认、目标失效、焦点不匹配、超时、取消或队列关闭时都返回
//!   `unavailable`，由 P20h 历史服务退回复制，绝不继续尝试发送 Ctrl+V；
//! - 确认返回的 [`PasteHandoffPermit`] 携带取消代次；撤权/退出调用 `cancel_all`
//!   后，后台在发送按键前仍可观察到许可已取消，避免迟到误投；
//! - 完成事件携带请求 ID，主线程只处理当前已确认请求，迟到完成不会误改新请求状态；
//! - 所有等待中的请求在超时、取消或退出时都会被移除并唤醒等待者；
//! - 本模块的错误与完成事件不包含窗口句柄、进程标识、路径或剪贴板正文。

use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, SyncSender};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use runba_clipboard_native::InteractiveTarget;
use runba_contracts::ErrorCode;
use runba_nsh_runtime::{HostServiceError, HostServiceResult};

/// 自动粘贴交接默认等待上限：覆盖隐藏窗口与至少一个 GPUI 帧，但保持有界。
pub const DEFAULT_PASTE_HANDOFF_TIMEOUT: Duration = Duration::from_millis(1_200);
/// 主线程确认后等待后台发送/收尾完成事件的默认上限；超时恢复启动器并取消许可。
pub const DEFAULT_PASTE_HANDOFF_COMPLETION_TIMEOUT: Duration = Duration::from_millis(1_500);
/// 待主线程处理的交接请求上限，防止异常插件反复触发堆积内存。
const MAX_PENDING_HANDOFFS: usize = 8;
/// 尚未被主线程取走的完成事件上限；旧事件按时间丢弃，避免无限增长。
const MAX_COMPLETIONS: usize = 8;

/// 主线程交接超时的统一原因，供请求超时与运行时收尾共用。
pub const REJECT_TIMEOUT: &str = "主线程粘贴交接超时，已取消并退回复制";
/// 撤权、退出或运行时取消交接时的统一原因。
pub const REJECT_CANCELLED: &str = "粘贴交接已取消，已退回复制";
/// 主线程隐藏启动器失败时的统一原因。
pub const REJECT_HIDE_FAILED: &str = "隐藏启动器失败，已退回复制";
/// 隐藏后复核原目标窗口已失效时的统一原因。
pub const REJECT_TARGET_INVALID: &str = "原自动粘贴目标已失效或不再明确，已退回复制";
/// 隐藏后原目标未恢复为明确前台窗口时的统一原因。
pub const REJECT_FOCUS_MISMATCH: &str = "原粘贴目标未恢复前台，已退回复制";
/// 队列已满时的统一原因；直接失败退回复制，不阻塞等待线程。
pub const REJECT_QUEUE_FULL: &str = "粘贴交接队列已满，已退回复制";
/// 队列或回执通道已关闭时的统一原因。
pub const REJECT_DISCONNECTED: &str = "粘贴交接队列已关闭，已退回复制";

/// 后台自动粘贴适配器看到的交接端口：只处理主线程回执与完成通知。
///
/// `prepare` 由后台线程调用，允许有界阻塞等待主线程确认，成功时返回带取消代次的
/// 许可；`finish` 凭许可投递完成事件，不阻塞调用方；`cancel_pending` 默认无操作，
/// 供历史服务在撤权/退出时收尾。
pub trait PasteHandoff: Send + Sync {
    /// 请求主线程隐藏启动器并核对原前台目标；只有确认回执成功后才返回许可。
    fn prepare(&self, target: InteractiveTarget) -> HostServiceResult<PasteHandoffPermit>;

    /// 记录一次已确认粘贴尝试的最终结果，主线程据此决定是否恢复启动器显示。
    fn finish(&self, permit: PasteHandoffPermit, success: bool);

    /// 取消所有尚未完成的主线程交接与已确认许可；默认无操作。
    fn cancel_pending(&self) {}
}

/// 主线程确认后返回给后台的许可；用于发送前复核撤权/退出取消与关联完成事件。
///
/// 许可不包含窗口或用户内容；`is_cancelled` 只读取队列取消代次，调用方必须在
/// 真正发送按键前检查，发现已取消时立即退回复制而不是继续投递。
pub struct PasteHandoffPermit {
    inner: Option<Arc<QueueInner>>,
    request_id: u64,
    epoch: u64,
    cancelled: bool,
}

impl std::fmt::Debug for PasteHandoffPermit {
    /// 只输出请求 ID 与取消状态，不暴露队列内部或窗口标识。
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("PasteHandoffPermit")
            .field("request_id", &self.request_id)
            .field("cancelled", &self.is_cancelled())
            .finish()
    }
}

impl PasteHandoffPermit {
    /// 返回本许可关联的请求 ID，供完成事件与主线程当前请求核对。
    pub fn request_id(&self) -> u64 {
        self.request_id
    }

    /// 判断许可是否已被撤权、退出或主线程超时取消；判断只做短暂内存锁读取。
    pub fn is_cancelled(&self) -> bool {
        if self.cancelled {
            return true;
        }
        self.inner
            .as_ref()
            .is_some_and(|inner| inner.lock_state().cancel_epoch != self.epoch)
    }

    /// 构造不绑定队列的测试许可，供测试替身验证完成事件与取消分支。
    #[cfg(test)]
    pub(crate) fn synthetic(request_id: u64) -> Self {
        Self {
            inner: None,
            request_id,
            epoch: 0,
            cancelled: false,
        }
    }

    /// 构造已取消的测试许可，确定性地验证后台发送前取消检查。
    #[cfg(test)]
    pub(crate) fn synthetic_cancelled(request_id: u64) -> Self {
        Self {
            inner: None,
            request_id,
            epoch: 0,
            cancelled: true,
        }
    }
}

/// 主线程交接完成事件；携带请求 ID 与成功与否，不暴露窗口或进程标识。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PasteHandoffCompletion {
    /// 与主线程确认的请求 ID 对应；迟到/旧请求完成事件会被主线程忽略。
    pub request_id: u64,
    /// `true` 表示按键已成功发送；`false` 表示失败或已退回复制，主线程可按需恢复界面。
    pub success: bool,
}

/// 主线程从队列中取出的交接请求；必须由同一主线程调用 `confirm` 或 `reject` 收尾。
///
/// 请求被直接丢弃时 `Drop` 也会向等待中的后台线程发送取消错误，避免因运行时
/// 忘记处理而悬挂到超时；`confirm`/`reject` 只尝试非阻塞发送一次回执。
pub struct PasteHandoffRequest {
    inner: Arc<QueueInner>,
    id: u64,
    target: InteractiveTarget,
    deadline: Instant,
    epoch: u64,
    cancelled: Arc<AtomicBool>,
    reply: Option<SyncSender<HostServiceResult<PasteHandoffPermit>>>,
}

impl std::fmt::Debug for PasteHandoffRequest {
    /// 只输出请求 ID 与取消/过期状态，不输出窗口句柄或进程标识。
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("PasteHandoffRequest")
            .field("id", &self.id)
            .field("cancelled_or_expired", &self.is_cancelled_or_expired())
            .finish()
    }
}

impl PasteHandoffRequest {
    /// 返回请求的唯一 ID；主线程据此把完成事件关联到当前请求。
    pub fn id(&self) -> u64 {
        self.id
    }

    /// 返回请求要核对的原前台交互目标；仅供主线程做只读有效性/前台匹配检查。
    pub fn target(&self) -> InteractiveTarget {
        self.target
    }

    /// 判断请求是否已超过主线程处理时限。
    pub fn is_expired(&self) -> bool {
        Instant::now() >= self.deadline
    }

    /// 判断请求是否已被超时、取消或撤权标记为不可确认。
    pub fn is_cancelled_or_expired(&self) -> bool {
        self.cancelled.load(Ordering::SeqCst) || self.is_expired()
    }

    /// 主线程在隐藏窗口并确认目标仍是当前明确前台后发送成功回执与许可。
    ///
    /// 返回 `false` 表示回执未送达或请求已取消/过期（已取消时不会返回许可）；
    /// 调用方必须按交接失败处理并恢复启动器，而不能继续等待或发送输入。
    pub fn confirm(mut self) -> bool {
        let now = Instant::now();
        let decision = {
            // 在队列状态锁内同时检查取消标记/代次与校验时限，保证与 cancel_all 的
            // 取消递增有确定先后关系；锁只覆盖内存状态，不调用外部回调。
            let mut state = self.inner.lock_state();
            let expired = now >= self.deadline;
            if self.cancelled.load(Ordering::SeqCst) || state.cancel_epoch != self.epoch || expired
            {
                self.cancelled.store(true, Ordering::SeqCst);
                state.active.remove(&self.id);
                Err(if expired {
                    REJECT_TIMEOUT
                } else {
                    REJECT_CANCELLED
                })
            } else {
                state.active.remove(&self.id);
                Ok(PasteHandoffPermit {
                    inner: Some(Arc::clone(&self.inner)),
                    request_id: self.id,
                    epoch: self.epoch,
                    cancelled: false,
                })
            }
        };
        match decision {
            Ok(permit) => self
                .reply
                .take()
                .is_some_and(|reply| reply.try_send(Ok(permit)).is_ok()),
            Err(reason) => {
                if let Some(reply) = self.reply.take() {
                    let _ = reply.try_send(Err(unavailable(reason)));
                }
                false
            }
        }
    }

    /// 主线程在隐藏失败、目标失效、焦点不匹配或主动取消时回绝本次交接。
    ///
    /// 只接受静态原因，避免把窗口句柄或用户内容拼进错误消息；返回是否成功送达。
    pub fn reject(mut self, reason: &'static str) -> bool {
        let sent = self
            .reply
            .take()
            .is_some_and(|reply| reply.try_send(Err(unavailable(reason))).is_ok());
        self.inner.complete(self.id);
        sent
    }
}

impl Drop for PasteHandoffRequest {
    /// 运行时直接丢弃请求时也要唤醒后台线程，避免等待方悬挂到超时。
    fn drop(&mut self) {
        if let Some(reply) = self.reply.take() {
            let reason = if self.is_expired() {
                REJECT_TIMEOUT
            } else {
                REJECT_CANCELLED
            };
            let _ = reply.try_send(Err(unavailable(reason)));
        }
        self.inner.complete(self.id);
    }
}

type WakeNotifier = Arc<dyn Fn() + Send + Sync>;
type HandoffReply = SyncSender<HostServiceResult<PasteHandoffPermit>>;

struct PendingHandoff {
    id: u64,
    target: InteractiveTarget,
    deadline: Instant,
    epoch: u64,
    cancelled: Arc<AtomicBool>,
    reply: HandoffReply,
}

struct QueueInner {
    state: Mutex<QueueState>,
    wake: Mutex<Option<WakeNotifier>>,
    timeout: Duration,
}

struct QueueState {
    next_id: u64,
    /// 取消代次：每次 cancel_all 递增，使已确认但尚未发送的许可立即失效。
    cancel_epoch: u64,
    pending: VecDeque<PendingHandoff>,
    /// 已被主线程取走但尚未 confirm/reject/Drop 的请求取消令牌，供 cancel_all 标记。
    active: HashMap<u64, Arc<AtomicBool>>,
    completions: VecDeque<PasteHandoffCompletion>,
}

impl Default for QueueState {
    /// 请求 ID 从 1 开始，空队列不预分配，确保构造不触发系统 I/O。
    fn default() -> Self {
        Self {
            next_id: 1,
            cancel_epoch: 0,
            pending: VecDeque::new(),
            active: HashMap::new(),
            completions: VecDeque::new(),
        }
    }
}

impl QueueInner {
    /// 获取队列状态锁；状态仅含内存队列，锁中毒时仍恢复内部状态避免永久失效。
    fn lock_state(&self) -> MutexGuard<'_, QueueState> {
        self.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// 请求已结束（确认、回绝或丢弃）时移除活动登记；幂等删除避免重复收尾出错。
    fn complete(&self, id: u64) {
        self.lock_state().active.remove(&id);
    }
}

/// 原前台自动粘贴安全交接队列；可克隆共享，生产由 `LivePlugins` 持有并注入历史配置。
#[derive(Clone)]
pub struct PasteHandoffQueue {
    inner: Arc<QueueInner>,
}

impl std::fmt::Debug for PasteHandoffQueue {
    /// 只输出实现类型名，不暴露队列内目标或等待线程信息。
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("PasteHandoffQueue")
    }
}

impl PasteHandoffQueue {
    /// 构造使用默认超时的队列；构造阶段不查询前台、不发送输入、不创建线程。
    pub fn new() -> Self {
        Self {
            inner: Arc::new(QueueInner {
                state: Mutex::new(QueueState::default()),
                wake: Mutex::new(None),
                timeout: DEFAULT_PASTE_HANDOFF_TIMEOUT,
            }),
        }
    }

    /// 构造指定超时的队列，供单元测试加速超时/取消收尾验证。
    #[cfg(test)]
    pub(crate) fn with_timeout(timeout: Duration) -> Self {
        Self {
            inner: Arc::new(QueueInner {
                state: Mutex::new(QueueState::default()),
                wake: Mutex::new(None),
                timeout,
            }),
        }
    }

    /// 安装桌面主循环唤醒回调；只保留最后一个回调，不捕获窗口或用户内容。
    pub fn set_wake_notifier(&self, wake: Arc<dyn Fn() + Send + Sync>) {
        *self
            .inner
            .wake
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(wake);
    }

    /// 锁外调用唤醒回调，避免主循环回调重入队列时持有锁导致死锁。
    fn notify_wake(&self) {
        let wake = self
            .inner
            .wake
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone();
        if let Some(wake) = wake {
            wake();
        }
    }

    /// 主线程取出最早待处理的交接请求；无请求或均已过期/取消时返回 `None`。
    ///
    /// 该函数只做短暂内存锁操作，可在 GPUI tick 中安全调用；过期项会立即回绝并
    /// 唤醒等待线程，不会让主线程等待后台线程。
    pub fn take_request(&self) -> Option<PasteHandoffRequest> {
        let now = Instant::now();
        let pending = {
            let mut state = self.inner.lock_state();
            prune_pending(&mut state, now);
            let mut found = None;
            while let Some(pending) = state.pending.pop_front() {
                if pending.cancelled.load(Ordering::SeqCst) || now >= pending.deadline {
                    pending.cancelled.store(true, Ordering::SeqCst);
                    let _ = pending.reply.try_send(Err(unavailable(REJECT_TIMEOUT)));
                    state.active.remove(&pending.id);
                    continue;
                }
                state
                    .active
                    .insert(pending.id, Arc::clone(&pending.cancelled));
                found = Some(pending);
                break;
            }
            found
        }?;
        let PendingHandoff {
            id,
            target,
            deadline,
            epoch,
            cancelled,
            reply,
        } = pending;
        Some(PasteHandoffRequest {
            inner: Arc::clone(&self.inner),
            id,
            target,
            deadline,
            epoch,
            cancelled,
            reply: Some(reply),
        })
    }

    /// 主线程取出一条完成事件；无完成事件返回 `None`，不阻塞。
    #[cfg(test)]
    pub(crate) fn take_completion(&self) -> Option<PasteHandoffCompletion> {
        self.inner.lock_state().completions.pop_front()
    }

    /// 主线程一次性取出全部完成事件，便于单次 tick 内收尾多个迟到完成。
    pub fn drain_completions(&self) -> Vec<PasteHandoffCompletion> {
        let mut state = self.inner.lock_state();
        state.completions.drain(..).collect()
    }

    /// 取消所有等待中、已被主线程取走以及已确认尚未发送的交接许可。
    ///
    /// 每次调用递增取消代次，使已确认但尚未发送的许可立即失效；待处理/已取走请求
    /// 被标记取消并由等待方或主线程收尾。已被主线程取走的请求需要主循环醒来观察
    /// 取消并恢复界面；等待线程由通道唤醒。
    pub fn cancel_all(&self) {
        let had_work = {
            let mut state = self.inner.lock_state();
            let had_work = !state.pending.is_empty() || !state.active.is_empty();
            // 即使没有待处理/活动请求，也可能存在已确认许可，必须递增代次使其失效。
            state.cancel_epoch = state.cancel_epoch.wrapping_add(1);
            while let Some(pending) = state.pending.pop_front() {
                pending.cancelled.store(true, Ordering::SeqCst);
                let _ = pending.reply.try_send(Err(unavailable(REJECT_CANCELLED)));
                state.active.remove(&pending.id);
            }
            for cancelled in state.active.values() {
                cancelled.store(true, Ordering::SeqCst);
            }
            had_work
        };
        if had_work {
            self.notify_wake();
        }
    }

    /// 清除尚未消费的完成事件；用于退出/恢复重建前丢弃旧生命周期事件。
    pub fn clear_completions(&self) {
        self.inner.lock_state().completions.clear();
    }

    /// 返回当前待处理请求数；会顺带清理过期请求，不读取窗口或发送输入。
    #[cfg(test)]
    pub(crate) fn pending_count(&self) -> usize {
        let mut state = self.inner.lock_state();
        prune_pending(&mut state, Instant::now());
        state.pending.len()
    }

    /// 后台线程向队列投递请求并有界等待主线程回执；调用方不得在 GPUI 主线程调用。
    fn prepare_blocking(&self, target: InteractiveTarget) -> HostServiceResult<PasteHandoffPermit> {
        let (reply, receiver): (
            HandoffReply,
            Receiver<HostServiceResult<PasteHandoffPermit>>,
        ) = mpsc::sync_channel(1);
        let cancelled = Arc::new(AtomicBool::new(false));
        let now = Instant::now();
        let deadline = now.checked_add(self.inner.timeout).unwrap_or(now);
        let id = {
            let mut state = self.inner.lock_state();
            prune_pending(&mut state, now);
            if state.pending.len() >= MAX_PENDING_HANDOFFS {
                return Err(unavailable(REJECT_QUEUE_FULL));
            }
            let id = state.next_id;
            state.next_id = state.next_id.wrapping_add(1);
            if state.next_id == 0 {
                state.next_id = 1;
            }
            let epoch = state.cancel_epoch;
            state.pending.push_back(PendingHandoff {
                id,
                target,
                deadline,
                epoch,
                cancelled: Arc::clone(&cancelled),
                reply,
            });
            id
        };
        self.notify_wake();
        match receiver.recv_timeout(self.inner.timeout) {
            Ok(result) => result,
            Err(RecvTimeoutError::Timeout) => {
                self.fail_unfinished(id, &cancelled, REJECT_TIMEOUT);
                Err(unavailable(REJECT_TIMEOUT))
            }
            Err(RecvTimeoutError::Disconnected) => {
                self.fail_unfinished(id, &cancelled, REJECT_DISCONNECTED);
                Err(unavailable(REJECT_DISCONNECTED))
            }
        }
    }

    /// 等待线程超时或回执通道断开后清理待处理/活动登记并标记取消，避免悬挂或泄漏。
    fn fail_unfinished(&self, id: u64, cancelled: &Arc<AtomicBool>, reason: &'static str) {
        cancelled.store(true, Ordering::SeqCst);
        let mut state = self.inner.lock_state();
        if let Some(index) = state.pending.iter().position(|pending| pending.id == id)
            && let Some(pending) = state.pending.remove(index)
        {
            pending.cancelled.store(true, Ordering::SeqCst);
            let _ = pending.reply.try_send(Err(unavailable(reason)));
        }
        state.active.remove(&id);
    }

    /// 记录后台粘贴尝试的最终结果；只保留有限条完成事件并唤醒主循环。
    fn record_finish(&self, request_id: u64, success: bool) {
        {
            let mut state = self.inner.lock_state();
            if state.completions.len() >= MAX_COMPLETIONS {
                state.completions.pop_front();
            }
            state.completions.push_back(PasteHandoffCompletion {
                request_id,
                success,
            });
        }
        self.notify_wake();
    }
}

impl Default for PasteHandoffQueue {
    /// 默认使用生产超时，便于组合根直接持有队列而不依赖外部初始化。
    fn default() -> Self {
        Self::new()
    }
}

impl PasteHandoff for PasteHandoffQueue {
    /// 后台请求进入队列后等待主线程隐藏并核对目标的回执，成功返回关联许可。
    fn prepare(&self, target: InteractiveTarget) -> HostServiceResult<PasteHandoffPermit> {
        self.prepare_blocking(target)
    }

    /// 记录已确认粘贴尝试最终结果，携带请求 ID 供主线程关联当前请求。
    fn finish(&self, permit: PasteHandoffPermit, success: bool) {
        self.record_finish(permit.request_id(), success);
    }

    /// 撤权或退出时取消所有未完成交接与许可，确保等待线程可立即收尾。
    fn cancel_pending(&self) {
        self.cancel_all();
    }
}

/// 主线程交接执行宿主端口；生产由 `LauncherRuntime` 实现，测试注入内存替身验证顺序。
pub(crate) trait PasteHandoffHost {
    /// 在主线程请求隐藏启动器窗口；不得阻塞等待后台命令或输入线程。
    fn hide_launcher(&mut self) -> Result<(), String>;

    /// 交接失败时在主线程恢复启动器窗口；不得在此路径重新捕获粘贴目标。
    fn show_launcher(&mut self);

    /// 只读查询启动器真实窗口当前是否存在，不触发窗口创建。
    fn launcher_window_present(&self) -> bool;

    /// 只读校验原目标窗口仍明确可用，不改变焦点或发送输入。
    fn target_is_valid(&self, target: InteractiveTarget) -> bool;

    /// 只读校验原目标就是当前明确前台窗口，不改变焦点或发送输入。
    fn target_is_foreground(&self, target: InteractiveTarget) -> bool;

    /// 清除宿主捕获的原粘贴目标，防止失败/完成后旧目标被复用。
    fn clear_target(&mut self);
}

/// 主线程正在处理的交接阶段；同一时刻只允许一个交接，其他请求留在有界队列等待。
enum ActiveHandoff {
    /// 已 hide 请求窗口，等待后续 tick 确认窗口已移除并复核目标。
    AwaitingHide {
        request: PasteHandoffRequest,
        request_id: u64,
        target: InteractiveTarget,
        hide_tick: u64,
        hid_launcher: bool,
    },
    /// 已确认回执，等待后台发送并投递完成事件；期间保留捕获目标。
    AwaitingCompletion {
        request_id: u64,
        hid_launcher: bool,
        deadline: Instant,
    },
}

/// 主线程交接协调器：每次 tick 非阻塞轮询队列，隐藏后至少等待下一 tick 才确认。
pub(crate) struct PasteHandoffController {
    queue: Arc<PasteHandoffQueue>,
    active: Option<ActiveHandoff>,
    completion_timeout: Duration,
}

impl PasteHandoffController {
    /// 构造主线程协调器；不取请求、不隐藏窗口、不查询前台，构造阶段无系统副作用。
    pub(crate) fn new(queue: Arc<PasteHandoffQueue>) -> Self {
        Self {
            queue,
            active: None,
            completion_timeout: DEFAULT_PASTE_HANDOFF_COMPLETION_TIMEOUT,
        }
    }

    /// 构造短完成超时的测试协调器，用于确定性验证许可取消与失败恢复。
    #[cfg(test)]
    pub(crate) fn with_completion_timeout(
        queue: Arc<PasteHandoffQueue>,
        completion_timeout: Duration,
    ) -> Self {
        Self {
            queue,
            active: None,
            completion_timeout,
        }
    }

    /// 当前是否存在进行中的交接（隐藏等待或已确认等待完成），供主循环门控目标捕获。
    pub(crate) fn is_active(&self) -> bool {
        self.active.is_some()
    }

    /// 返回主循环为推进交接状态应安排的下一次唤醒等待时间。
    ///
    /// 隐藏等待阶段必须尽快跨到下一 tick 复核窗口移除/目标（最多 16ms 轮询，受请求
    /// 截止时间约束）；已确认等待后台完成阶段只需在完成超时截止点唤醒，后台正常
    /// finish 仍通过队列唤醒回调立即通知。无活动交接返回 None 保持 300 秒空闲兜底。
    pub(crate) fn next_wakeup_timeout(&self) -> Option<Duration> {
        match &self.active {
            None => None,
            Some(ActiveHandoff::AwaitingHide { request, .. }) => {
                let remaining = request.deadline.saturating_duration_since(Instant::now());
                Some(Duration::from_millis(16).min(remaining))
            }
            Some(ActiveHandoff::AwaitingCompletion { deadline, .. }) => {
                Some(deadline.saturating_duration_since(Instant::now()))
            }
        }
    }

    /// 在 `driver.tick` 之前处理：完成收尾或非阻塞取出新请求并请求主线程隐藏。
    ///
    /// 新请求只隐藏窗口并记录 tick，本 tick 内绝不确认回执；确认由后续 tick 的
    /// [`Self::after_driver_tick`] 在窗口真正移除后执行。
    pub(crate) fn before_driver_tick(&mut self, host: &mut dyn PasteHandoffHost, tick: u64) {
        if self.active.is_some() {
            self.handle_completions(host);
            self.handle_completion_timeout(host);
            self.handle_cancelled_awaiting_hide(host);
            return;
        }
        let Some(request) = self.queue.take_request() else {
            return;
        };
        if request.is_cancelled_or_expired() {
            let reason = if request.is_expired() {
                REJECT_TIMEOUT
            } else {
                REJECT_CANCELLED
            };
            let _ = request.reject(reason);
            host.clear_target();
            return;
        }
        let request_id = request.id();
        let target = request.target();
        let hid_launcher = host.launcher_window_present();
        match host.hide_launcher() {
            Ok(()) => {
                self.active = Some(ActiveHandoff::AwaitingHide {
                    request,
                    request_id,
                    target,
                    hide_tick: tick,
                    hid_launcher,
                });
            }
            Err(_) => {
                let _ = request.reject(REJECT_HIDE_FAILED);
                host.clear_target();
            }
        }
    }

    /// 在 `driver.tick` 之后推进：处理完成事件/超时，并在隐藏后的后续 tick 确认或回绝。
    pub(crate) fn after_driver_tick(&mut self, host: &mut dyn PasteHandoffHost, tick: u64) {
        self.handle_completions(host);
        self.handle_completion_timeout(host);
        self.handle_cancelled_awaiting_hide(host);
        let Some(active) = self.active.take() else {
            return;
        };
        match active {
            ActiveHandoff::AwaitingCompletion {
                request_id,
                hid_launcher,
                deadline,
            } => {
                self.active = Some(ActiveHandoff::AwaitingCompletion {
                    request_id,
                    hid_launcher,
                    deadline,
                });
            }
            ActiveHandoff::AwaitingHide {
                request,
                request_id,
                target,
                hide_tick,
                hid_launcher,
            } => {
                // 隐藏请求与确认必须跨至少一个 tick，且必须等 GPUI 驱动真实移除窗口。
                if tick <= hide_tick || host.launcher_window_present() {
                    self.active = Some(ActiveHandoff::AwaitingHide {
                        request,
                        request_id,
                        target,
                        hide_tick,
                        hid_launcher,
                    });
                    return;
                }
                if !host.target_is_valid(target) {
                    let _ = request.reject(REJECT_TARGET_INVALID);
                    self.clear_and_restore(host, hid_launcher);
                    return;
                }
                if !host.target_is_foreground(target) {
                    let _ = request.reject(REJECT_FOCUS_MISMATCH);
                    self.clear_and_restore(host, hid_launcher);
                    return;
                }
                if request.confirm() {
                    self.active = Some(ActiveHandoff::AwaitingCompletion {
                        request_id,
                        hid_launcher,
                        deadline: Instant::now() + self.completion_timeout,
                    });
                } else {
                    self.clear_and_restore(host, hid_launcher);
                }
            }
        }
    }

    /// 权限撤销/禁用等继续运行场景：取消全部交接并在确实隐藏过启动器时恢复显示。
    pub(crate) fn cancel_and_restore(&mut self, host: &mut dyn PasteHandoffHost) {
        self.cancel_inner(host, true);
    }

    /// 退出/数据库恢复场景：取消全部交接并唤醒等待线程，但不再重新显示启动器。
    pub(crate) fn shutdown(&mut self, host: &mut dyn PasteHandoffHost) {
        self.cancel_inner(host, false);
    }

    /// 公共收尾：递增取消代次使已确认许可失效，回绝未确认请求并清理目标/完成事件。
    fn cancel_inner(&mut self, host: &mut dyn PasteHandoffHost, restore_launcher: bool) {
        self.queue.cancel_all();
        self.queue.clear_completions();
        match self.active.take() {
            Some(ActiveHandoff::AwaitingHide {
                request,
                hid_launcher,
                ..
            }) => {
                let _ = request.reject(REJECT_CANCELLED);
                host.clear_target();
                if restore_launcher && hid_launcher {
                    host.show_launcher();
                }
            }
            Some(ActiveHandoff::AwaitingCompletion { hid_launcher, .. }) => {
                host.clear_target();
                if restore_launcher && hid_launcher {
                    host.show_launcher();
                }
            }
            None => host.clear_target(),
        }
    }

    /// 处理当前 tick 到达的完成事件；只匹配当前已确认请求 ID，迟到/旧事件直接忽略。
    fn handle_completions(&mut self, host: &mut dyn PasteHandoffHost) {
        for completion in self.queue.drain_completions() {
            let matches = self.active.as_ref().is_some_and(|active| {
                matches!(
                    active,
                    ActiveHandoff::AwaitingCompletion { request_id, .. }
                        if *request_id == completion.request_id
                )
            });
            if !matches {
                continue;
            }
            if let Some(ActiveHandoff::AwaitingCompletion { hid_launcher, .. }) = self.active.take()
            {
                host.clear_target();
                if !completion.success && hid_launcher {
                    host.show_launcher();
                }
            }
        }
    }

    /// 等待后台完成事件超时：取消所有许可、清目标并恢复被交接隐藏的启动器。
    fn handle_completion_timeout(&mut self, host: &mut dyn PasteHandoffHost) {
        let expired = self.active.as_ref().is_some_and(|active| {
            matches!(
                active,
                ActiveHandoff::AwaitingCompletion { deadline, .. } if Instant::now() >= *deadline
            )
        });
        if !expired {
            return;
        }
        if let Some(ActiveHandoff::AwaitingCompletion { hid_launcher, .. }) = self.active.take() {
            self.queue.cancel_all();
            host.clear_target();
            if hid_launcher {
                host.show_launcher();
            }
        }
    }

    /// 撤权/退出/超时在隐藏等待阶段取消请求时，立即回绝等待线程并恢复启动器。
    fn handle_cancelled_awaiting_hide(&mut self, host: &mut dyn PasteHandoffHost) {
        let cancelled = self.active.as_ref().is_some_and(|active| match active {
            ActiveHandoff::AwaitingHide { request, .. } => request.is_cancelled_or_expired(),
            ActiveHandoff::AwaitingCompletion { .. } => false,
        });
        if !cancelled {
            return;
        }
        if let Some(ActiveHandoff::AwaitingHide {
            request,
            hid_launcher,
            ..
        }) = self.active.take()
        {
            let reason = if request.is_expired() {
                REJECT_TIMEOUT
            } else {
                REJECT_CANCELLED
            };
            let _ = request.reject(reason);
            self.clear_and_restore(host, hid_launcher);
        }
    }

    /// 失败收尾：先清捕获目标，再按需恢复启动器，避免恢复路径误复用旧目标。
    fn clear_and_restore(&self, host: &mut dyn PasteHandoffHost, hid_launcher: bool) {
        host.clear_target();
        if hid_launcher {
            host.show_launcher();
        }
    }
}

/// 移除过期或已取消的待处理请求并立即回绝等待线程；只持有状态锁期间调用 `try_send`。
fn prune_pending(state: &mut QueueState, now: Instant) {
    let mut index = 0;
    while index < state.pending.len() {
        let expired = {
            let pending = &state.pending[index];
            pending.cancelled.load(Ordering::SeqCst) || now >= pending.deadline
        };
        if expired {
            if let Some(pending) = state.pending.remove(index) {
                pending.cancelled.store(true, Ordering::SeqCst);
                let _ = pending.reply.try_send(Err(unavailable(REJECT_TIMEOUT)));
                state.active.remove(&pending.id);
            }
        } else {
            index += 1;
        }
    }
}

/// 构造统一的 `unavailable` 错误，只使用静态中文原因，不包含窗口或用户内容。
fn unavailable(reason: &'static str) -> HostServiceError {
    HostServiceError::new(ErrorCode::Unavailable, reason)
}

#[cfg(test)]
mod tests {
    use std::sync::Barrier;
    use std::thread;

    use super::*;

    /// 构造内存交互目标编号，仅用于队列与回执测试，不触碰真实窗口。
    fn test_target() -> InteractiveTarget {
        InteractiveTarget {
            window: 101,
            process_id: 202,
            thread_id: 303,
        }
    }

    /// 安装测试唤醒通道并返回接收端，用来等待队列唤醒主循环而不依赖固定睡眠。
    fn wake_channel(queue: &PasteHandoffQueue) -> Receiver<()> {
        let (wake_tx, wake_rx) = mpsc::channel();
        queue.set_wake_notifier(Arc::new(move || {
            let _ = wake_tx.send(());
        }));
        wake_rx
    }

    /// 队列必须等主线程真正取出并确认后才返回许可，完成事件携带同一请求 ID。
    #[test]
    fn main_thread_confirmation_gates_waiter_and_finish_records_request_id() {
        let queue = PasteHandoffQueue::with_timeout(Duration::from_millis(1_000));
        let wake_rx = wake_channel(&queue);
        let worker_queue = queue.clone();
        let worker = thread::spawn(move || PasteHandoff::prepare(&worker_queue, test_target()));

        wake_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("投递交接请求应唤醒主线程");
        assert!(
            !worker.is_finished(),
            "主线程确认前后台线程不得返回并继续发送按键"
        );
        let request = queue.take_request().expect("应有待处理交接请求");
        let request_id = request.id();
        assert_eq!(request.target(), test_target());
        assert!(!request.is_cancelled_or_expired());
        assert!(request.confirm(), "主线程确认应送达回执");
        let permit = worker
            .join()
            .expect("等待后台线程")
            .expect("确认后 prepare 应成功并返回许可");
        assert_eq!(permit.request_id(), request_id);
        assert!(!permit.is_cancelled());
        assert!(queue.take_completion().is_none());

        PasteHandoff::finish(&queue, permit, true);
        let completion = queue.take_completion().expect("finish 应记录完成事件");
        assert_eq!(
            completion,
            PasteHandoffCompletion {
                request_id,
                success: true
            }
        );
        wake_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("finish 应唤醒主线程");
        assert_eq!(queue.pending_count(), 0);
    }

    /// 主线程回绝（如前台切换）必须让等待线程得到 unavailable，且不产生完成事件。
    #[test]
    fn main_thread_rejection_maps_to_unavailable_without_permit() {
        let queue = PasteHandoffQueue::with_timeout(Duration::from_millis(1_000));
        let wake_rx = wake_channel(&queue);
        let worker_queue = queue.clone();
        let worker = thread::spawn(move || PasteHandoff::prepare(&worker_queue, test_target()));
        wake_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("投递交接请求应唤醒主线程");
        let request = queue.take_request().expect("应有待处理交接请求");
        assert!(request.reject(REJECT_FOCUS_MISMATCH));
        let error = worker
            .join()
            .expect("等待后台线程")
            .expect_err("主线程回绝必须失败");
        assert_eq!(error.code, ErrorCode::Unavailable);
        assert_eq!(error.message, REJECT_FOCUS_MISMATCH);
        assert!(queue.take_completion().is_none());
    }

    /// 已被主线程取走的请求超时后也须标记取消、清理活动登记且不能迟到确认。
    #[test]
    fn taken_request_times_out_and_late_confirmation_is_rejected() {
        let queue = PasteHandoffQueue::with_timeout(Duration::from_millis(200));
        let wake_rx = wake_channel(&queue);
        let worker_queue = queue.clone();
        let worker = thread::spawn(move || PasteHandoff::prepare(&worker_queue, test_target()));
        wake_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("投递交接请求应唤醒主线程");
        let request = queue.take_request().expect("应有待处理交接请求");
        let error = worker
            .join()
            .expect("等待后台线程")
            .expect_err("超时必须失败");
        assert_eq!(error.code, ErrorCode::Unavailable);
        assert_eq!(error.message, REJECT_TIMEOUT);
        assert!(request.is_cancelled_or_expired());
        assert!(!request.confirm(), "超时后迟到确认必须失败，不能放行发送");
        assert_eq!(queue.pending_count(), 0);
    }

    /// 主线程尚未取走时超时也必须自动移除待处理项，避免主线程日后取出过期请求。
    #[test]
    fn pending_request_timeout_removes_entry_without_main_thread() {
        let queue = PasteHandoffQueue::with_timeout(Duration::from_millis(120));
        let wake_rx = wake_channel(&queue);
        let worker_queue = queue.clone();
        let worker = thread::spawn(move || PasteHandoff::prepare(&worker_queue, test_target()));
        wake_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("投递交接请求应唤醒主线程");
        let error = worker
            .join()
            .expect("等待后台线程")
            .expect_err("无人确认必须超时失败");
        assert_eq!(error.code, ErrorCode::Unavailable);
        assert_eq!(error.message, REJECT_TIMEOUT);
        assert_eq!(queue.pending_count(), 0);
        assert!(
            queue.take_request().is_none(),
            "超时请求不得被主线程迟到取出"
        );
    }

    /// 撤权/退出取消必须同时收尾已取走与仍在排队的请求，不能让线程悬挂。
    #[test]
    fn cancel_all_reclaims_taken_and_pending_requests() {
        let queue = PasteHandoffQueue::with_timeout(Duration::from_millis(1_000));
        let wake_rx = wake_channel(&queue);
        let worker_queue = queue.clone();
        let worker = thread::spawn(move || PasteHandoff::prepare(&worker_queue, test_target()));
        wake_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("投递交接请求应唤醒主线程");
        let request = queue.take_request().expect("应有待处理交接请求");
        queue.cancel_all();
        assert!(request.is_cancelled_or_expired());
        assert!(!request.confirm(), "取消后的请求不得迟到确认");
        let error = worker
            .join()
            .expect("等待后台线程")
            .expect_err("取消必须唤醒等待线程");
        assert_eq!(error.code, ErrorCode::Unavailable);
        assert_eq!(error.message, REJECT_CANCELLED);
        assert_eq!(queue.pending_count(), 0);

        let wake_rx = wake_channel(&queue);
        let worker_queue = queue.clone();
        let worker = thread::spawn(move || PasteHandoff::prepare(&worker_queue, test_target()));
        wake_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("新请求应再次唤醒主线程");
        queue.cancel_all();
        let error = worker
            .join()
            .expect("等待后台线程")
            .expect_err("待处理请求取消也必须唤醒等待线程");
        assert_eq!(error.code, ErrorCode::Unavailable);
        assert_eq!(error.message, REJECT_CANCELLED);
        assert_eq!(queue.pending_count(), 0);
    }

    /// 确认后撤权/退出必须递增取消代次，使已返回后台的许可在发送前观察到取消。
    #[test]
    fn cancel_after_confirmation_invalidates_issued_permit() {
        let queue = PasteHandoffQueue::with_timeout(Duration::from_millis(1_000));
        let wake_rx = wake_channel(&queue);
        let worker_queue = queue.clone();
        let (permit_tx, permit_rx) = mpsc::channel();
        let (cancel_tx, cancel_rx) = mpsc::channel();
        let worker = thread::spawn(move || {
            let permit = PasteHandoff::prepare(&worker_queue, test_target())?;
            let before = permit.is_cancelled();
            let _ = permit_tx.send(());
            let _ = cancel_rx.recv_timeout(Duration::from_secs(2));
            let after = permit.is_cancelled();
            PasteHandoff::finish(&worker_queue, permit, false);
            Ok::<_, HostServiceError>((before, after))
        });
        wake_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("投递交接请求应唤醒主线程");
        let request = queue.take_request().expect("应有待处理交接请求");
        let request_id = request.id();
        assert!(request.confirm());
        permit_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("确认后后台应收到许可");
        queue.cancel_all();
        cancel_tx.send(()).expect("通知后台检查取消");
        let (before, after) = worker
            .join()
            .expect("等待后台线程")
            .expect("后台应成功收到许可");
        assert!(!before, "确认时许可尚未取消");
        assert!(after, "撤权/退出后许可必须立即失效");
        assert_eq!(
            queue.take_completion(),
            Some(PasteHandoffCompletion {
                request_id,
                success: false
            })
        );
    }

    /// 队列满时新请求立即失败，不阻塞调用线程也不挤掉已有等待者。
    #[test]
    fn full_queue_rejects_immediately_and_drains_on_timeout() {
        let queue = PasteHandoffQueue::with_timeout(Duration::from_millis(300));
        let barrier = Arc::new(Barrier::new(MAX_PENDING_HANDOFFS + 2));
        let mut workers = Vec::new();
        for _ in 0..=MAX_PENDING_HANDOFFS {
            let worker_queue = queue.clone();
            let worker_barrier = Arc::clone(&barrier);
            workers.push(thread::spawn(move || {
                worker_barrier.wait();
                PasteHandoff::prepare(&worker_queue, test_target())
            }));
        }
        barrier.wait();
        let mut errors = Vec::new();
        for worker in workers {
            errors.push(
                worker
                    .join()
                    .expect("等待后台线程")
                    .expect_err("无人确认应超时或队列满失败"),
            );
        }
        let full = errors
            .iter()
            .filter(|error| error.message == REJECT_QUEUE_FULL)
            .count();
        let timeout = errors
            .iter()
            .filter(|error| error.message == REJECT_TIMEOUT)
            .count();
        assert_eq!(full, 1, "应恰有一个请求因队列满立即失败");
        assert_eq!(timeout, MAX_PENDING_HANDOFFS, "其余请求应超时收尾");
        assert_eq!(queue.pending_count(), 0);
    }

    /// 内存主线程宿主替身：记录 hide/show/target/clear 顺序，不触碰真实窗口或前台。
    struct FakeHandoffHost {
        window_present: bool,
        hide_result: Result<(), String>,
        hide_removes_window: bool,
        target_valid: bool,
        target_foreground: bool,
        events: Vec<&'static str>,
    }

    impl FakeHandoffHost {
        /// 创建默认窗口存在、隐藏成功且立即移除窗口、目标无效的替身。
        fn new() -> Self {
            Self {
                window_present: true,
                hide_result: Ok(()),
                hide_removes_window: true,
                target_valid: false,
                target_foreground: false,
                events: Vec::new(),
            }
        }
    }

    impl PasteHandoffHost for FakeHandoffHost {
        /// 记录 hide；按配置成功移除窗口或保留窗口，模拟窗口驱动实际帧延迟。
        fn hide_launcher(&mut self) -> Result<(), String> {
            self.events.push("hide");
            if let Err(error) = &self.hide_result {
                return Err(error.clone());
            }
            if self.hide_removes_window {
                self.window_present = false;
            }
            Ok(())
        }

        /// 记录 show 并恢复窗口存在状态；不捕获新目标。
        fn show_launcher(&mut self) {
            self.events.push("show");
            self.window_present = true;
        }

        /// 返回当前测试窗口存在状态；只读方法不修改事件记录。
        fn launcher_window_present(&self) -> bool {
            self.window_present
        }

        /// 返回预置目标有效性；只读方法不修改事件记录。
        fn target_is_valid(&self, _target: InteractiveTarget) -> bool {
            self.target_valid
        }

        /// 返回预置前台匹配结果；只读方法不修改事件记录。
        fn target_is_foreground(&self, _target: InteractiveTarget) -> bool {
            self.target_foreground
        }

        /// 记录清目标，确保失败/取消路径不会留下旧目标。
        fn clear_target(&mut self) {
            self.events.push("clear_target");
        }
    }

    /// 启动一个后台 prepare 线程并等其唤醒主线程，返回线程、请求队列与唤醒接收端。
    fn spawn_prepare(
        queue: &PasteHandoffQueue,
    ) -> (
        thread::JoinHandle<HostServiceResult<PasteHandoffPermit>>,
        Receiver<()>,
    ) {
        let wake_rx = wake_channel(queue);
        let worker_queue = queue.clone();
        let worker = thread::spawn(move || PasteHandoff::prepare(&worker_queue, test_target()));
        wake_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("后台 prepare 应唤醒主线程");
        (worker, wake_rx)
    }

    /// 主循环必须等隐藏后的下一 tick 与窗口移除，并在目标无效时回绝且恢复启动器。
    #[test]
    fn controller_rejects_invalid_target_after_hide_and_restores_launcher() {
        let queue = PasteHandoffQueue::with_timeout(Duration::from_millis(1_000));
        let (worker, _wake_rx) = spawn_prepare(&queue);
        let mut controller = PasteHandoffController::new(Arc::new(queue.clone()));
        let mut host = FakeHandoffHost::new();

        controller.before_driver_tick(&mut host, 1);
        assert!(controller.is_active(), "请求应进入隐藏等待阶段");
        assert_eq!(host.events, vec!["hide"]);
        assert!(!host.window_present, "hide 已请求移除窗口");
        assert!(!worker.is_finished(), "本 tick 不得提前确认回执");

        controller.after_driver_tick(&mut host, 1);
        assert!(
            !worker.is_finished(),
            "隐藏请求同一 tick 不得确认回执，必须等下一 tick"
        );

        controller.after_driver_tick(&mut host, 2);
        assert!(!controller.is_active());
        assert_eq!(host.events, vec!["hide", "clear_target", "show"]);
        assert!(host.window_present, "失败退回复制时必须恢复启动器显示");
        let error = worker
            .join()
            .expect("等待后台线程")
            .expect_err("无效目标必须回绝交接");
        assert_eq!(error.code, ErrorCode::Unavailable);
        assert_eq!(error.message, REJECT_TARGET_INVALID);
    }

    /// 主循环必须等待窗口真正移除，目标有效且前台匹配后才确认并等待完成事件。
    #[test]
    fn controller_waits_for_window_removal_then_confirms_and_handles_success() {
        let queue = PasteHandoffQueue::with_timeout(Duration::from_millis(1_000));
        let (worker, _wake_rx) = spawn_prepare(&queue);
        let mut controller = PasteHandoffController::new(Arc::new(queue.clone()));
        let mut host = FakeHandoffHost::new();
        host.hide_removes_window = false;
        host.target_valid = true;
        host.target_foreground = true;

        controller.before_driver_tick(&mut host, 1);
        controller.after_driver_tick(&mut host, 1);
        assert!(controller.is_active());
        assert!(!worker.is_finished(), "窗口仍在时不得确认回执");

        // 窗口驱动在后续 tick 真正移除窗口后，下一轮检查才确认回执。
        controller.after_driver_tick(&mut host, 2);
        assert!(!worker.is_finished(), "窗口第一次仍存在时不得确认回执");
        host.window_present = false;
        controller.after_driver_tick(&mut host, 3);
        assert!(controller.is_active(), "确认后应等待后台完成事件");
        let permit = worker
            .join()
            .expect("等待后台线程")
            .expect("目标有效且前台匹配后应返回许可");
        assert!(!permit.is_cancelled());
        assert_eq!(host.events, vec!["hide"], "成功前不得恢复显示");

        PasteHandoff::finish(&queue, permit, true);
        controller.after_driver_tick(&mut host, 4);
        assert!(!controller.is_active());
        assert_eq!(host.events, vec!["hide", "clear_target"]);
        assert!(!host.window_present, "成功粘贴后保持启动器隐藏");
        assert_eq!(queue.take_completion(), None, "完成事件已由主循环消费");
    }

    /// 隐藏后前台不匹配必须回绝、清目标并恢复启动器显示。
    #[test]
    fn controller_rejects_focus_mismatch_and_restores_launcher() {
        let queue = PasteHandoffQueue::with_timeout(Duration::from_millis(1_000));
        let (worker, _wake_rx) = spawn_prepare(&queue);
        let mut controller = PasteHandoffController::new(Arc::new(queue.clone()));
        let mut host = FakeHandoffHost::new();
        host.target_valid = true;
        host.target_foreground = false;

        controller.before_driver_tick(&mut host, 1);
        controller.after_driver_tick(&mut host, 2);
        assert!(!controller.is_active());
        assert_eq!(host.events, vec!["hide", "clear_target", "show"]);
        let error = worker
            .join()
            .expect("等待后台线程")
            .expect_err("前台切换必须回绝");
        assert_eq!(error.message, REJECT_FOCUS_MISMATCH);
    }

    /// 主线程隐藏失败时立即回绝不等待下一 tick，也不恢复显示或尝试发送。
    #[test]
    fn controller_hide_failure_rejects_without_restore() {
        let queue = PasteHandoffQueue::with_timeout(Duration::from_millis(1_000));
        let (worker, _wake_rx) = spawn_prepare(&queue);
        let mut controller = PasteHandoffController::new(Arc::new(queue));
        let mut host = FakeHandoffHost::new();
        host.hide_result = Err("private desktop hide failed".to_owned());

        controller.before_driver_tick(&mut host, 1);
        assert!(!controller.is_active());
        assert_eq!(host.events, vec!["hide", "clear_target"]);
        let error = worker
            .join()
            .expect("等待后台线程")
            .expect_err("隐藏失败必须回绝");
        assert_eq!(error.message, REJECT_HIDE_FAILED);
    }

    /// 隐藏等待期间超时也必须回绝等待线程、清理目标并恢复启动器。
    #[test]
    fn controller_timeout_during_hide_restores_launcher() {
        let queue = PasteHandoffQueue::with_timeout(Duration::from_millis(120));
        let (worker, _wake_rx) = spawn_prepare(&queue);
        let mut controller = PasteHandoffController::new(Arc::new(queue));
        let mut host = FakeHandoffHost::new();

        controller.before_driver_tick(&mut host, 1);
        thread::sleep(Duration::from_millis(180));
        controller.after_driver_tick(&mut host, 2);
        assert!(!controller.is_active());
        assert_eq!(host.events, vec!["hide", "clear_target", "show"]);
        let error = worker
            .join()
            .expect("等待后台线程")
            .expect_err("超时必须回绝");
        assert_eq!(error.message, REJECT_TIMEOUT);
    }

    /// 后台完成事件失败时必须清理目标并恢复启动器。
    #[test]
    fn controller_completion_failure_restores_launcher() {
        let queue = PasteHandoffQueue::with_timeout(Duration::from_millis(1_000));
        let (worker, _wake_rx) = spawn_prepare(&queue);
        let mut controller = PasteHandoffController::new(Arc::new(queue.clone()));
        let mut host = FakeHandoffHost::new();
        host.target_valid = true;
        host.target_foreground = true;

        controller.before_driver_tick(&mut host, 1);
        controller.after_driver_tick(&mut host, 2);
        let permit = worker
            .join()
            .expect("等待后台线程")
            .expect("确认后应返回许可");
        PasteHandoff::finish(&queue, permit, false);
        controller.after_driver_tick(&mut host, 3);
        assert!(!controller.is_active());
        assert_eq!(host.events, vec!["hide", "clear_target", "show"]);
        assert!(host.window_present);
    }

    /// 迟到/旧请求的完成事件不得影响当前请求，也不得误恢复或提前结束等待。
    #[test]
    fn controller_ignores_stale_completion_for_current_request() {
        let queue = PasteHandoffQueue::with_timeout(Duration::from_millis(1_000));
        let (worker, _wake_rx) = spawn_prepare(&queue);
        let mut controller = PasteHandoffController::new(Arc::new(queue.clone()));
        let mut host = FakeHandoffHost::new();
        host.target_valid = true;
        host.target_foreground = true;
        controller.before_driver_tick(&mut host, 1);
        controller.after_driver_tick(&mut host, 2);
        let permit = worker
            .join()
            .expect("等待后台线程")
            .expect("确认后应返回许可");
        let request_id = permit.request_id();

        PasteHandoff::finish(
            &queue,
            PasteHandoffPermit::synthetic(request_id + 99),
            false,
        );
        controller.after_driver_tick(&mut host, 3);
        assert!(controller.is_active(), "旧完成事件不得结束当前等待");
        assert_eq!(host.events, vec!["hide"]);

        PasteHandoff::finish(&queue, permit, true);
        controller.after_driver_tick(&mut host, 4);
        assert!(!controller.is_active());
        assert_eq!(host.events, vec!["hide", "clear_target"]);
        assert!(!host.window_present);
    }

    /// 确认后后台未按时完成时必须取消许可、清目标并恢复启动器，迟到完成不再影响状态。
    #[test]
    fn controller_completion_timeout_cancels_permit_and_restores_once() {
        let queue = PasteHandoffQueue::with_timeout(Duration::from_millis(1_000));
        let (worker, _wake_rx) = spawn_prepare(&queue);
        let mut controller = PasteHandoffController::with_completion_timeout(
            Arc::new(queue.clone()),
            Duration::from_millis(60),
        );
        let mut host = FakeHandoffHost::new();
        host.target_valid = true;
        host.target_foreground = true;
        controller.before_driver_tick(&mut host, 1);
        controller.after_driver_tick(&mut host, 2);
        let permit = worker
            .join()
            .expect("等待后台线程")
            .expect("确认后应返回许可");
        assert!(!permit.is_cancelled());
        thread::sleep(Duration::from_millis(100));

        controller.after_driver_tick(&mut host, 3);
        assert!(!controller.is_active());
        assert!(permit.is_cancelled(), "完成超时必须取消已确认许可");
        assert_eq!(host.events, vec!["hide", "clear_target", "show"]);
        assert!(host.window_present);

        // 迟到完成事件属于已清理请求，不得再次触发恢复或改变界面状态。
        PasteHandoff::finish(&queue, permit, false);
        controller.after_driver_tick(&mut host, 4);
        assert_eq!(host.events, vec!["hide", "clear_target", "show"]);
    }

    /// 主循环等待时限必须覆盖隐藏下一 tick 与完成超时截止点，空闲时保持无活动。
    #[test]
    fn controller_exposes_bounded_wakeup_timeout_for_active_handoff() {
        let queue = PasteHandoffQueue::with_timeout(Duration::from_millis(1_000));
        let (worker, _wake_rx) = spawn_prepare(&queue);
        let mut controller = PasteHandoffController::with_completion_timeout(
            Arc::new(queue.clone()),
            Duration::from_millis(800),
        );
        let mut host = FakeHandoffHost::new();
        host.target_valid = true;
        host.target_foreground = true;
        assert!(controller.next_wakeup_timeout().is_none());

        controller.before_driver_tick(&mut host, 1);
        let hide_wait = controller
            .next_wakeup_timeout()
            .expect("隐藏等待必须安排下一 tick 唤醒");
        assert!(
            hide_wait <= Duration::from_millis(16) && hide_wait > Duration::ZERO,
            "隐藏等待应短于一个帧间隔并受请求截止时间约束：{hide_wait:?}"
        );

        controller.after_driver_tick(&mut host, 2);
        let permit = worker
            .join()
            .expect("等待后台线程")
            .expect("隐藏成功后应确认并返回许可");
        let completion_wait = controller
            .next_wakeup_timeout()
            .expect("已确认交接必须安排完成超时唤醒");
        assert!(
            completion_wait <= Duration::from_millis(800),
            "完成等待不得超过配置的完成超时：{completion_wait:?}"
        );
        PasteHandoff::finish(&queue, permit, true);
        controller.after_driver_tick(&mut host, 3);
        assert!(!controller.is_active());
        assert!(
            controller.next_wakeup_timeout().is_none(),
            "交接收尾后应恢复空闲兜底"
        );
    }

    /// 撤权取消应回绝隐藏等待线程并恢复启动器；退出收尾只清理目标不抢回显示。
    #[test]
    fn controller_cancel_and_restore_and_shutdown_reclaim_requests() {
        let queue = PasteHandoffQueue::with_timeout(Duration::from_millis(1_000));
        let (worker, _wake_rx) = spawn_prepare(&queue);
        let mut controller = PasteHandoffController::new(Arc::new(queue.clone()));
        let mut host = FakeHandoffHost::new();
        controller.before_driver_tick(&mut host, 1);
        controller.cancel_and_restore(&mut host);
        assert!(!controller.is_active());
        assert_eq!(host.events, vec!["hide", "clear_target", "show"]);
        let error = worker
            .join()
            .expect("等待后台线程")
            .expect_err("撤权取消必须回绝");
        assert_eq!(error.message, REJECT_CANCELLED);

        let (worker, _wake_rx) = spawn_prepare(&queue);
        let mut host = FakeHandoffHost::new();
        controller.before_driver_tick(&mut host, 2);
        controller.shutdown(&mut host);
        assert!(!controller.is_active());
        assert_eq!(host.events, vec!["hide", "clear_target"]);
        assert!(!host.window_present, "退出收尾不应重新显示启动器");
        let error = worker
            .join()
            .expect("等待后台线程")
            .expect_err("退出取消必须唤醒等待线程");
        assert_eq!(error.message, REJECT_CANCELLED);
    }
}
