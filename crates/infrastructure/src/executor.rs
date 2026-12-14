// @author kongweiguang

use std::sync::Arc;

use runba_application::{BoxFuture, HostError, TaskControl, TaskExecutor};
use tokio::runtime::Handle;
use tokio::sync::watch;
use tokio::task::AbortHandle;

/// 把应用层任务派发到组合根持有的共享 Tokio 运行时。
///
/// 该类型只保存调度句柄，不拥有运行时，因此任何模块都无法偷偷创建第二套
/// 执行器或在任务未清理前单独关闭运行时。
pub struct TokioExecutor {
    handle: Handle,
}

impl TokioExecutor {
    /// 注入共享运行时句柄；调用方必须保证运行时存活时间覆盖所有已提交任务。
    pub fn new(handle: Handle) -> Self {
        Self { handle }
    }
}

impl TaskExecutor for TokioExecutor {
    /// 通过共享句柄启动任务，并保留真实 `JoinHandle` 供等待真正停止。
    ///
    /// 单独启动一个监视任务等待 `JoinHandle` 完成并通过 watch 广播停止状态，
    /// 避免丢弃 JoinHandle 后把“已请求 abort”误当成“任务已终结”；
    /// 即使任务正在同步 poll 或阻塞，监视任务也只在其真正结束后才置位。
    fn spawn(
        &self,
        _name: &'static str,
        future: BoxFuture<'static, ()>,
    ) -> Result<Arc<dyn TaskControl>, HostError> {
        let join = self.handle.spawn(future);
        let abort = join.abort_handle();
        let (stopped_tx, stopped_rx) = watch::channel(false);
        self.handle.spawn(async move {
            let _ = join.await;
            let _ = stopped_tx.send(true);
        });
        Ok(Arc::new(TokioTaskControl {
            abort,
            stopped: stopped_rx,
        }))
    }
}

struct TokioTaskControl {
    abort: AbortHandle,
    stopped: watch::Receiver<bool>,
}

impl TaskControl for TokioTaskControl {
    /// Tokio 的 abort 可重复调用，对已完成任务是无害的幂等操作。
    fn cancel(&self) {
        self.abort.abort();
    }

    /// 等待监视任务报告原始任务真正结束。
    ///
    /// `watch::Receiver` 可以克隆多次等待；通道已关闭说明运行时和监视任务都已销毁，
    /// 此时不再有该任务继续运行的可能，按已停止处理以免等待悬空。
    fn wait_stopped(&self) -> BoxFuture<'static, ()> {
        let mut receiver = self.stopped.clone();
        Box::pin(async move {
            if *receiver.borrow() {
                return;
            }
            let _ = receiver.wait_for(|stopped| *stopped).await;
        })
    }
}
