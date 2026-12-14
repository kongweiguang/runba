// @author kongweiguang

use std::collections::BTreeMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};
use std::time::Duration;

use futures::channel::oneshot;
use futures::future::{Either, join_all, select};
use runba_domain::{Generation, GenerationTracker, HostPhase, transition};

use crate::ports::{BoxFuture, HostPorts, PlatformDescriptor, TaskControl, Timer};
use crate::task::{RequestId, RequestTicket, TaskHandle};
use crate::{CancelToken, HostError};

/// 默认有界等待任务真正停止的上界。取消/超时后必须给执行器有限时间收敛，
/// 既不能在 UI 线程阻塞等待，也不能在任务仍运行时提前清理共享资源。
const DEFAULT_TASK_STOP_TIMEOUT: Duration = Duration::from_secs(1);

type CleanupFuture = Box<dyn FnMut() -> Result<(), HostError> + Send + 'static>;

struct CleanupEntry {
    name: &'static str,
    hook: CleanupFuture,
}

struct ActiveTask {
    name: &'static str,
    cancel: CancelToken,
    control: Arc<dyn TaskControl>,
}

/// 启动结果：记录真实探测到的平台和插件代次，供 smoke 报告和测试核对。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StartupReport {
    pub platform: PlatformDescriptor,
    pub plugin_generation: Generation,
    pub host_generation: Generation,
}

/// 退出报告：只有所有任务真正停止且清理全部成功后才进入 `Stopped` 并返回该报告。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShutdownReport {
    pub phase: HostPhase,
    pub already_stopped: bool,
    pub cancelled_tasks: usize,
    pub cleanup_executed: Vec<&'static str>,
}

/// 在轮询工作 future 前先检查取消令牌的包装器。
///
/// 已请求取消时绝不触发工作的首次轮询，避免副作用在取消后仍被执行；
/// 工作同步 poll 期间到达取消时也会丢弃其返回值并统一报告取消，且保留取消 future
/// 的唤醒注册以支持重复轮询，不依赖 select 对参数顺序的未定义偏好。
async fn run_cancellable<T>(
    mut work: BoxFuture<'static, Result<T, HostError>>,
    cancel: CancelToken,
    name: &'static str,
) -> Result<T, HostError> {
    let mut cancelled = cancel.cancelled();
    std::future::poll_fn(move |cx: &mut Context<'_>| {
        if cancel.is_cancelled() {
            return Poll::Ready(Err(HostError::cancelled(
                "task",
                format!("任务 {name} 在开始或完成前被取消"),
            )));
        }
        match work.as_mut().poll(cx) {
            Poll::Ready(result) => {
                if cancel.is_cancelled() {
                    Poll::Ready(Err(HostError::cancelled(
                        "task",
                        format!("任务 {name} 在完成前被取消"),
                    )))
                } else {
                    Poll::Ready(result)
                }
            }
            Poll::Pending => match Pin::new(&mut cancelled).poll(cx) {
                Poll::Ready(()) => Poll::Ready(Err(HostError::cancelled(
                    "task",
                    format!("任务 {name} 在完成前被取消"),
                ))),
                Poll::Pending => Poll::Pending,
            },
        }
    })
    .await
}

/// 通过注入的计时端口在有界时间内等待执行器确认任务真正停止。
///
/// 等待完全是异步 future 竞争，不调用阻塞睡眠，因此不会卡住 UI 或事件循环线程；
/// 返回 false 代表上界内尚未停止，调用方必须保留活动任务并拒绝宣称清理完成。
async fn wait_control_stopped(
    control: Arc<dyn TaskControl>,
    timer: Arc<dyn Timer>,
    timeout: Duration,
) -> bool {
    let stopped = control.wait_stopped();
    let deadline = timer.sleep(timeout);
    matches!(select(stopped, deadline).await, Either::Left(((), _)))
}

/// 应用层宿主编排器：不创建运行时、不直接做平台/磁盘 I/O，只通过端口协调生命周期与任务。
pub struct AppHost {
    ports: HostPorts,
    phase: HostPhase,
    generation: GenerationTracker,
    next_request_id: u64,
    plugin_generation: Option<Generation>,
    platform: Option<PlatformDescriptor>,
    cleanup: Vec<CleanupEntry>,
    active_tasks: BTreeMap<u64, ActiveTask>,
    task_stop_timeout: Duration,
}

impl AppHost {
    /// 从注入的端口创建处于启动阶段的宿主；此时尚未激活插件或执行清理。
    pub fn new(ports: HostPorts) -> Self {
        Self {
            ports,
            phase: HostPhase::Starting,
            generation: GenerationTracker::new(),
            next_request_id: 0,
            plugin_generation: None,
            platform: None,
            cleanup: Vec::new(),
            active_tasks: BTreeMap::new(),
            task_stop_timeout: DEFAULT_TASK_STOP_TIMEOUT,
        }
    }

    /// 调整等待任务真正停止的上界；测试和后续界面可据此配置退出的有界等待窗口。
    pub fn set_task_stop_timeout(&mut self, timeout: Duration) {
        self.task_stop_timeout = timeout;
    }

    /// 注册退出清理动作；按后进先出执行，允许在启动完成前注册目录等资源清理。
    ///
    /// 钩子使用 `FnMut` 而不是 `FnOnce`，因为失败钩子必须保留并允许下一次退出重试；
    /// 成功钩子会立即移出栈，不会在重试时重复执行。
    pub fn register_cleanup<F>(&mut self, name: &'static str, hook: F) -> Result<(), HostError>
    where
        F: FnMut() -> Result<(), HostError> + Send + 'static,
    {
        if name.trim().is_empty() {
            return Err(HostError::invalid_request("host", "清理钩子名称不能为空"));
        }
        if matches!(self.phase, HostPhase::Stopping | HostPhase::Stopped) {
            return Err(HostError::lifecycle(
                "host",
                "停止或已停止阶段不允许再注册清理动作",
            ));
        }
        self.cleanup.push(CleanupEntry {
            name,
            hook: Box::new(hook),
        });
        Ok(())
    }

    /// 探测平台并激活插件运行时，成功后才进入运行阶段。
    ///
    /// 失败时保持启动阶段，由调用方统一走 `shutdown` 执行已注册清理，
    /// 避免启动失败路径绕过资源回收。
    pub fn start(&mut self) -> Result<StartupReport, HostError> {
        if self.phase != HostPhase::Starting {
            return Err(HostError::lifecycle(
                "host",
                format!("宿主处于 {} 阶段，不能重复启动", self.phase),
            ));
        }
        let platform = self.ports.platform.describe()?;
        if platform.os.trim().is_empty()
            || platform.arch.trim().is_empty()
            || platform.family.trim().is_empty()
        {
            return Err(HostError::port(
                "platform",
                "平台探测结果缺少 os、arch 或 family",
            ));
        }
        let plugin_generation = self.ports.plugins.activate()?;
        let plugins = self.ports.plugins.clone();
        self.cleanup.push(CleanupEntry {
            name: "plugin-runtime",
            hook: Box::new(move || {
                let _ = plugins.deactivate()?;
                Ok(())
            }),
        });
        self.plugin_generation = Some(plugin_generation);
        self.platform = Some(platform.clone());
        self.phase = transition(self.phase, HostPhase::Running)?;
        Ok(StartupReport {
            platform,
            plugin_generation,
            host_generation: self.generation.current(),
        })
    }

    /// 提交异步任务并绑定当前宿主代次；任务未运行在运行阶段时直接拒绝。
    pub fn submit<T, F>(&mut self, name: &'static str, work: F) -> Result<TaskHandle<T>, HostError>
    where
        T: Send + 'static,
        F: Future<Output = Result<T, HostError>> + Send + 'static,
    {
        if self.phase != HostPhase::Running {
            return Err(HostError::lifecycle(
                "host",
                format!("宿主处于 {} 阶段，不能提交任务", self.phase),
            ));
        }
        if name.trim().is_empty() {
            return Err(HostError::invalid_request("task", "任务名称不能为空"));
        }
        let next_raw = self
            .next_request_id
            .checked_add(1)
            .ok_or_else(|| HostError::lifecycle("host", "请求序号已耗尽"))?;
        let request_id =
            RequestId::new(next_raw).ok_or_else(|| HostError::lifecycle("host", "请求序号无效"))?;
        self.next_request_id = next_raw;

        let ticket = RequestTicket::new(request_id, self.generation.current());
        let cancel = CancelToken::new();
        let cancel_for_task = cancel.clone();
        let (sender, receiver) = oneshot::channel();
        let work: BoxFuture<'static, Result<T, HostError>> = Box::pin(work);
        let guarded = run_cancellable(work, cancel_for_task, name);
        let wrapped = async move {
            let outcome = guarded.await;
            let _ = sender.send(outcome);
        };
        let control = self.ports.executor.spawn(name, Box::pin(wrapped))?;
        self.active_tasks.insert(
            next_raw,
            ActiveTask {
                name,
                cancel: cancel.clone(),
                control: control.clone(),
            },
        );
        Ok(TaskHandle {
            ticket,
            name,
            cancel,
            control,
            receiver,
        })
    }

    /// 等待任务完成并施加超时，同时丢弃过期代次结果。
    ///
    /// 结果、超时或通道关闭后都先通过执行器真实停止句柄与计时端口做有界异步等待，
    /// 任务未真正停止时保留在活动任务表并返回 `TaskStopTimedOut`，避免调用方误以为
    /// 资源已可安全回收；确认停止后才移除活动任务并交付结果/取消/超时错误。
    pub async fn await_task<T>(
        &mut self,
        handle: TaskHandle<T>,
        timeout: Duration,
    ) -> Result<T, HostError> {
        let TaskHandle {
            ticket,
            name,
            cancel,
            control,
            receiver,
        } = handle;
        let request_id = ticket.request_id().get();
        if !self.active_tasks.contains_key(&request_id) {
            return Err(HostError::invalid_request(
                "host",
                "任务不属于当前宿主或已经被处理",
            ));
        }

        let timer = self.ports.timer.clone();
        let timeout_future = timer.sleep(timeout);
        enum WaitOutcome<T> {
            Result(Result<T, HostError>),
            CancelledChannel,
            TimedOut,
        }
        let outcome = match select(receiver, timeout_future).await {
            Either::Left((Ok(result), _)) => WaitOutcome::Result(result),
            Either::Left((Err(_closed), _)) => WaitOutcome::CancelledChannel,
            Either::Right(((), _)) => {
                cancel.cancel();
                control.cancel();
                WaitOutcome::TimedOut
            }
        };
        let stop_timeout = self.task_stop_timeout;
        let stopped = wait_control_stopped(control, self.ports.timer.clone(), stop_timeout).await;
        if !stopped {
            return Err(HostError::timed_out(
                "task",
                format!("任务 {name} 在 {stop_timeout:?} 内未真正停止，仍保留为活动任务"),
            ));
        }
        self.active_tasks.remove(&request_id);
        match outcome {
            WaitOutcome::TimedOut => Err(HostError::timed_out(
                "task",
                format!("任务 {name} 超过 {timeout:?} 未完成"),
            )),
            WaitOutcome::CancelledChannel => Err(HostError::cancelled(
                "task",
                format!("任务 {name} 的返回通道在执行器中止后关闭"),
            )),
            WaitOutcome::Result(result) => {
                if !self.generation.is_current(ticket.generation()) {
                    return Err(HostError::stale_task(
                        "task",
                        format!(
                            "任务 {name} 属于旧代次 {}，当前代次为 {}，结果已丢弃",
                            ticket.generation().get(),
                            self.generation.current().get()
                        ),
                    ));
                }
                result
            }
        }
    }

    /// 推进宿主代次使所有旧任务结果失效；供实例替换或过期查询场景使用。
    pub fn advance_generation(&mut self) -> Result<Generation, HostError> {
        if self.phase != HostPhase::Running {
            return Err(HostError::lifecycle(
                "host",
                format!("宿主处于 {} 阶段，不能推进代次", self.phase),
            ));
        }
        Ok(self.generation.supersede()?)
    }

    /// 有序退出：取消活动任务并等待其真正停止、按后进先出执行清理，最后进入已停止阶段。
    ///
    /// 等待通过 `TaskControl::wait_stopped` 与 `Timer` 异步竞争，有界且不阻塞 UI 线程；
    /// 只要仍有任务未停或任一清理钩子失败，就停留在 `Stopping` 并返回错误，不宣称清理成功。
    /// 失败钩子保留在栈中供下一次退出重试，成功钩子已移除而不会重复执行；只有全部完成后
    /// 才转换到 `Stopped`，之后重复调用返回 `already_stopped` 且不触碰资源。
    pub async fn shutdown(&mut self) -> Result<ShutdownReport, HostError> {
        if self.phase == HostPhase::Stopped {
            return Ok(ShutdownReport {
                phase: HostPhase::Stopped,
                already_stopped: true,
                cancelled_tasks: 0,
                cleanup_executed: Vec::new(),
            });
        }
        if matches!(self.phase, HostPhase::Starting | HostPhase::Running) {
            self.phase = transition(self.phase, HostPhase::Stopping)?;
        }

        let cancelled_tasks = self.active_tasks.len();
        for task in self.active_tasks.values() {
            task.cancel.cancel();
            task.control.cancel();
        }
        if !self.active_tasks.is_empty() {
            let waits: Vec<BoxFuture<'static, ()>> = self
                .active_tasks
                .values()
                .map(|task| task.control.wait_stopped())
                .collect();
            let wait_all: BoxFuture<'static, Vec<()>> = Box::pin(join_all(waits));
            let deadline = self.ports.timer.clone().sleep(self.task_stop_timeout);
            let all_stopped = matches!(select(wait_all, deadline).await, Either::Left((_, _)));
            if !all_stopped {
                let names = self
                    .active_tasks
                    .values()
                    .map(|task| task.name)
                    .collect::<Vec<_>>()
                    .join("、");
                return Err(HostError::shutdown(
                    "host",
                    format!(
                        "仍有活动任务未在 {:?} 内真正停止，未执行清理：{names}",
                        self.task_stop_timeout
                    ),
                ));
            }
            self.active_tasks.clear();
        }

        let mut cleanup_executed = Vec::new();
        let mut failures = Vec::new();
        let mut failed_entries = Vec::new();
        while let Some(mut entry) = self.cleanup.pop() {
            cleanup_executed.push(entry.name);
            match (entry.hook)() {
                Ok(()) => {}
                Err(error) => {
                    failures.push(format!("{}: {error}", entry.name));
                    failed_entries.push(entry);
                }
            }
        }
        for entry in failed_entries.into_iter().rev() {
            self.cleanup.push(entry);
        }
        if !failures.is_empty() {
            return Err(HostError::shutdown(
                "host",
                format!(
                    "退出清理有 {} 项失败（已继续执行其余钩子，失败项保留待重试）：{}",
                    failures.len(),
                    failures.join("；")
                ),
            ));
        }
        self.phase = transition(self.phase, HostPhase::Stopped)?;
        Ok(ShutdownReport {
            phase: self.phase,
            already_stopped: false,
            cancelled_tasks,
            cleanup_executed,
        })
    }

    /// 当前生命周期阶段，供 CLI、UI 和验收核对实际状态。
    pub fn phase(&self) -> HostPhase {
        self.phase
    }

    /// 当前宿主代次快照；仅用于诊断和展示，结果接收仍以任务票据为准。
    pub fn generation(&self) -> Generation {
        self.generation.current()
    }

    /// 启动时激活的插件实例代次；未成功启动时为 None。
    pub fn plugin_generation(&self) -> Option<Generation> {
        self.plugin_generation
    }

    /// 最近一次成功启动探测到的平台信息。
    pub fn platform(&self) -> Option<&PlatformDescriptor> {
        self.platform.as_ref()
    }

    /// 当前仍在活动任务表中的任务数，用于核对退出取消覆盖范围。
    pub fn active_task_count(&self) -> usize {
        self.active_tasks.len()
    }
}
