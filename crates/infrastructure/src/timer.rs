// @author kongweiguang

use std::future::Future;
use std::pin::Pin;
use std::task::{Context, Poll};
use std::time::Duration;

use runba_application::{BoxFuture, Timer};
use tokio::runtime::Handle;
use tokio::task::JoinHandle;

/// 使用共享 Tokio 运行时计时的端口实现。
///
/// 计时也提交到同一运行时，避免应用层 future 在别处被轮询时缺少 Tokio 上下文，
/// 同时保证退出时所有未完成的计时任务都由同一个运行时统一回收。
pub struct TokioTimer {
    handle: Handle,
}

impl TokioTimer {
    /// 保存共享运行时句柄；计时任务通过它派发而不是依赖当前线程的隐式上下文。
    pub fn new(handle: Handle) -> Self {
        Self { handle }
    }
}

/// 包装共享运行时上的 sleep 任务，并在 future 被丢弃时中止计时任务。
///
/// 应用层常用“结果或超时”竞争，正常完成后超时 future 会被丢弃；若计时任务继续
/// 睡到原时长，会留下无意义的常驻任务并拖慢运行时回收，因此在 Drop 中 abort。
struct SharedSleep {
    receiver: tokio::sync::oneshot::Receiver<()>,
    task: JoinHandle<()>,
}

impl Future for SharedSleep {
    type Output = ();

    /// 把底层一次性完成通道投影为计时 future；任务结束或运行时关闭都视为完成。
    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        let this = self.get_mut();
        match Pin::new(&mut this.receiver).poll(cx) {
            Poll::Ready(_) => Poll::Ready(()),
            Poll::Pending => Poll::Pending,
        }
    }
}

impl Drop for SharedSleep {
    /// 丢弃未完成的超时 future 时同步中止睡眠任务，避免遗留长时间运行的计时任务。
    fn drop(&mut self) {
        self.task.abort();
    }
}

impl Timer for TokioTimer {
    /// 在共享运行时上启动一次 sleep，并通过一次性通道把完成信号送回应用层。
    ///
    /// 如果运行时已关闭导致任务取消，future 直接完成，由上层取消/超时流程处理，
    /// 不在这里 panic 或阻塞退出。
    fn sleep(&self, duration: Duration) -> BoxFuture<'static, ()> {
        let handle = self.handle.clone();
        Box::pin(async move {
            let (sender, receiver) = tokio::sync::oneshot::channel();
            let task = handle.spawn(async move {
                tokio::time::sleep(duration).await;
                let _ = sender.send(());
            });
            SharedSleep { receiver, task }.await;
        })
    }
}
