// @author kongweiguang

use std::sync::Arc;

use futures::channel::oneshot;
use runba_domain::Generation;

use crate::ports::TaskControl;
use crate::{CancelToken, HostError};

/// 应用层内部请求序号；从 1 单调递增，不直接作为协议 UUID 对外暴露。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct RequestId(u64);

impl RequestId {
    /// 构造请求序号；0 保留给无效状态，调用方只应通过 AppHost 分配。
    pub fn new(raw: u64) -> Option<Self> {
        (raw != 0).then_some(Self(raw))
    }

    /// 读取原始值，供诊断和活动任务表索引使用。
    pub fn get(self) -> u64 {
        self.0
    }
}

/// 任务票据：把请求序号和提交时宿主代次绑定，结果返回后据此判断是否过期。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RequestTicket {
    request_id: RequestId,
    generation: Generation,
}

impl RequestTicket {
    /// 由 AppHost 在提交任务时生成，外部模块不需要也不能伪造票据。
    pub(crate) fn new(request_id: RequestId, generation: Generation) -> Self {
        Self {
            request_id,
            generation,
        }
    }

    /// 返回请求序号，便于把结果与原始请求关联。
    pub fn request_id(self) -> RequestId {
        self.request_id
    }

    /// 返回提交时的宿主代次；结果完成时必须与当前代次完全一致才可交付。
    pub fn generation(self) -> Generation {
        self.generation
    }
}

/// 已提交任务的调用方句柄：包含结果接收端、取消令牌和执行器控制句柄。
pub struct TaskHandle<T> {
    pub(crate) ticket: RequestTicket,
    pub(crate) name: &'static str,
    pub(crate) cancel: CancelToken,
    pub(crate) control: Arc<dyn TaskControl>,
    pub(crate) receiver: oneshot::Receiver<Result<T, HostError>>,
}

impl<T> std::fmt::Debug for TaskHandle<T> {
    /// 仅输出票据和任务名，避免要求 T: Debug 或展开不可调试的执行器句柄。
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TaskHandle")
            .field("ticket", &self.ticket)
            .field("name", &self.name)
            .finish_non_exhaustive()
    }
}

impl<T> TaskHandle<T> {
    /// 读取票据；调用方可在任务完成前保存代次，用来核对结果归属。
    pub fn ticket(&self) -> RequestTicket {
        self.ticket
    }

    /// 显式取消任务：先触发协作式取消令牌，再调用执行器 abort。
    ///
    /// 两条路径都允许重复调用；同时保留令牌是为了让独立执行器/测试也能观察取消，
    /// abort 则保证不配合轮询的任务不会拖住退出。
    pub fn cancel(&self) {
        self.cancel.cancel();
        self.control.cancel();
    }
}
