// @author kongweiguang

use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll, Waker};

/// 应用层协作式取消令牌，基于 std 原语实现，不依赖 Tokio。
///
/// 这样应用层编排在任意执行器上都能观察取消；具体执行器仍会收到 abort 作为兜底。
#[derive(Debug, Clone, Default)]
pub struct CancelToken {
    inner: Arc<CancelState>,
}

#[derive(Debug, Default)]
struct CancelState {
    cancelled: AtomicBool,
    wakers: Mutex<Vec<Waker>>,
}

impl CancelToken {
    /// 创建未取消的令牌；同一业务任务通过克隆共享取消状态。
    pub fn new() -> Self {
        Self::default()
    }

    /// 标记取消并唤醒所有等待者；仅第一次调用返回 true，方便统计实际取消次数。
    pub fn cancel(&self) -> bool {
        if self.inner.cancelled.swap(true, Ordering::AcqRel) {
            return false;
        }
        let wakers = match self.inner.wakers.lock() {
            Ok(mut guard) => std::mem::take(&mut *guard),
            Err(poisoned) => std::mem::take(&mut *poisoned.into_inner()),
        };
        for waker in wakers {
            waker.wake();
        }
        true
    }

    /// 读取取消状态；轮询任务时可在提交结果前快速检查。
    pub fn is_cancelled(&self) -> bool {
        self.inner.cancelled.load(Ordering::Acquire)
    }

    /// 返回可 await 的取消信号，供应用层与任务 future 竞争。
    pub fn cancelled(&self) -> CancelFuture {
        CancelFuture {
            token: self.clone(),
        }
    }
}

/// `CancelToken::cancelled` 返回的 future；取消后立即就绪，否则等待一次唤醒。
#[derive(Debug, Clone)]
pub struct CancelFuture {
    token: CancelToken,
}

impl Future for CancelFuture {
    type Output = ();

    /// 轮询时先查标志再登记唤醒者，并在持有锁后二次检查，
    /// 防止取消线程在“检查之后、登记之前”完成而造成永久漏唤醒。
    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        if self.token.is_cancelled() {
            return Poll::Ready(());
        }
        let mut wakers = match self.token.inner.wakers.lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        };
        if self.token.is_cancelled() {
            return Poll::Ready(());
        }
        // 长任务可能被多次轮询，重复登记同一 waker 会让取消列表不断膨胀；
        // 对等价 waker 只保留一份，同时仍支持多个独立等待者。
        if !wakers.iter().any(|waker| waker.will_wake(cx.waker())) {
            wakers.push(cx.waker().clone());
        }
        Poll::Pending
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    /// 验证重复取消幂等，且取消后返回的 future 可以直接就绪。
    #[test]
    fn cancel_is_idempotent_and_ready_after_cancel() {
        let token = CancelToken::new();
        assert!(!token.is_cancelled());
        assert!(token.cancel());
        assert!(!token.cancel());
        assert!(token.is_cancelled());
        futures::executor::block_on(token.cancelled());
    }

    /// 验证跨线程取消会唤醒阻塞在取消 future 上的等待者，避免退出卡死。
    #[test]
    fn cancel_wakes_waiter_on_another_thread() {
        let token = CancelToken::new();
        let trigger = token.clone();
        let handle = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(10));
            trigger.cancel()
        });
        futures::executor::block_on(token.cancelled());
        assert!(handle.join().expect("取消线程应正常结束"));
        assert!(token.is_cancelled());
    }
}
