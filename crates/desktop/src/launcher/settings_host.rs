// @author kongweiguang

//! P21 `SettingsHostPort` 桌面适配通道。
//!
//! P21 设置服务在工作线程中同步调用宿主端口；真实主题/窗口宽度/快捷键只能由
//! GPUI 主线程和平台会话应用。这里把应用/回读请求排入线程安全队列，由
//! `LauncherRuntime::tick` 在主线程实际应用并回传真实结果，端口方法阻塞等待
//! 应答并带超时，避免工作线程直接触碰 GPUI 实体或把“写入内存”误报成成功。
//! 退出时关闭通道，使仍在等待的工作线程立即得到可恢复错误而不是悬挂。

use std::collections::{BTreeSet, VecDeque};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{SyncSender, sync_channel};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use runba_settings_view::{
    HostReadback, HostSessionId, PortError, SettingsHostPort, SettingsSection, SettingsState,
};

/// 端口等待主线程应用的最大时间；超过视为宿主不可用，触发 P21 事务回滚。
const HOST_REPLY_TIMEOUT: Duration = Duration::from_secs(15);

/// 一条由设置工作线程发起、等待主线程处理的请求。
///
/// `state` 为 `Some` 表示应用该完整候选状态并回读；为 `None` 表示只读当前
/// 宿主实际生效状态。应答走一次性同步通道，仅主线程发送一次。
pub(crate) struct SettingsHostRequest {
    pub(crate) section: SettingsSection,
    pub(crate) state: Option<SettingsState>,
    pub(crate) reply: SyncSender<Result<HostReadback, PortError>>,
}

/// 宿主队列内部状态：请求携带设置会话令牌，关闭旧会话/恢复时一次清掉对应请求。
struct HostQueueState {
    next_session: u64,
    active_sessions: BTreeSet<u64>,
    queue: VecDeque<(HostSessionId, SettingsHostRequest)>,
}

/// 桌面设置宿主适配器；实现 `SettingsHostPort` 并向主线程投递请求。
pub struct DesktopSettingsHost {
    queue: Mutex<HostQueueState>,
    wake: Mutex<Option<Arc<dyn Fn() + Send + Sync>>>,
    closed: AtomicBool,
}

impl DesktopSettingsHost {
    /// 创建空请求队列；正式/隔离环境共用同一通道，不依赖系统设置 API。
    pub fn new() -> Self {
        Self {
            queue: Mutex::new(HostQueueState {
                next_session: 0,
                active_sessions: BTreeSet::new(),
                queue: VecDeque::new(),
            }),
            wake: Mutex::new(None),
            closed: AtomicBool::new(false),
        }
    }

    /// 安装主循环唤醒回调，使设置工作线程的请求无需等待兜底轮询。
    pub(crate) fn set_wake_notifier(&self, wake: Arc<dyn Fn() + Send + Sync>) {
        *self
            .wake
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(wake);
    }

    /// 排空主线程待处理请求；只交付仍属于活动会话的请求，旧会话条目直接丢弃。
    pub(crate) fn take_requests(&self) -> Vec<SettingsHostRequest> {
        let mut guard = self.lock_queue();
        let active = guard.active_sessions.clone();
        let mut requests = Vec::new();
        while let Some((session, request)) = guard.queue.pop_front() {
            if session.0 == 0 || active.contains(&session.0) {
                requests.push(request);
            }
        }
        requests
    }

    /// 恢复前收起全部旧会话与排队请求；旧 worker 之后的请求按会话失效拒绝，不污染新状态。
    pub(crate) fn discard_pending(&self) {
        let mut guard = self.lock_queue();
        guard.queue.clear();
        guard.active_sessions.clear();
    }

    /// 标记通道关闭并丢弃排队请求，使等待方收到断开错误并回滚。
    pub(crate) fn close(&self) {
        self.closed.store(true, Ordering::SeqCst);
        let mut guard = self.lock_queue();
        guard.queue.clear();
        guard.active_sessions.clear();
    }

    /// 向主线程提交一次请求并等待结果；关闭/会话失效/超时/断开均返回稳定端口错误。
    fn request(
        &self,
        session: HostSessionId,
        section: SettingsSection,
        state: Option<SettingsState>,
    ) -> Result<HostReadback, PortError> {
        if self.closed.load(Ordering::SeqCst) {
            return Err(PortError::new("host-closed", "设置宿主通道已关闭"));
        }
        let (reply, receiver) = sync_channel(1);
        {
            let mut guard = self.lock_queue();
            if self.closed.load(Ordering::SeqCst) {
                return Err(PortError::new("host-closed", "设置宿主通道已关闭"));
            }
            if session.0 != 0 && !guard.active_sessions.contains(&session.0) {
                return Err(PortError::new(
                    "host-session-closed",
                    "设置会话已关闭，旧请求已拒绝",
                ));
            }
            guard.queue.push_back((
                session,
                SettingsHostRequest {
                    section,
                    state,
                    reply,
                },
            ));
        }
        let wake = self
            .wake
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone();
        if let Some(wake) = wake {
            wake();
        }
        match receiver.recv_timeout(HOST_REPLY_TIMEOUT) {
            Ok(result) => result,
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
                Err(PortError::new("host-timeout", "等待桌面主线程应用设置超时"))
            }
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => Err(PortError::new(
                "host-session-closed",
                "设置会话已关闭，操作已取消",
            )),
        }
    }

    /// 统一处理锁中毒：端口请求队列不含敏感数据，仍保持可用避免 UI 永久卡死。
    fn lock_queue(&self) -> MutexGuard<'_, HostQueueState> {
        self.queue
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}

impl Default for DesktopSettingsHost {
    /// 默认创建空通道，与 `new` 保持一致以支持默认构造。
    fn default() -> Self {
        Self::new()
    }
}

impl SettingsHostPort for DesktopSettingsHost {
    /// 分配新的宿主会话令牌，供每个设置窗口/服务代次隔离排队请求。
    fn open_session(&self) -> HostSessionId {
        let mut guard = self.lock_queue();
        if self.closed.load(Ordering::SeqCst) {
            return HostSessionId(0);
        }
        guard.next_session = guard.next_session.wrapping_add(1).max(1);
        let id = guard.next_session;
        guard.active_sessions.insert(id);
        HostSessionId(id)
    }

    /// 关闭指定会话：立即丢弃其排队请求并唤醒等待线程，后续请求直接拒绝。
    fn close_session(&self, session: HostSessionId) {
        let mut guard = self.lock_queue();
        guard.active_sessions.remove(&session.0);
        let active = guard.active_sessions.clone();
        guard.queue.retain(|(queued, _)| {
            queued.0 == 0 || (queued.0 != session.0 && active.contains(&queued.0))
        });
    }

    /// 把候选分组交给主线程应用并等待真实回读；不在此处直接改窗口或系统设置。
    fn apply_section(
        &self,
        section: SettingsSection,
        state: &SettingsState,
    ) -> Result<HostReadback, PortError> {
        self.request(HostSessionId(0), section, Some(state.clone()))
    }

    /// 读取主线程当前实际生效的分组状态，供 P21 做独立回读校验与回滚比较。
    fn read_section(&self, section: SettingsSection) -> Result<HostReadback, PortError> {
        self.request(HostSessionId(0), section, None)
    }

    /// 带会话令牌的应用入口：旧会话/恢复前请求在入队前即拒绝。
    fn apply_section_for(
        &self,
        session: HostSessionId,
        section: SettingsSection,
        state: &SettingsState,
    ) -> Result<HostReadback, PortError> {
        self.request(session, section, Some(state.clone()))
    }

    /// 带会话令牌的回读入口：旧会话请求不会进入主线程队列。
    fn read_section_for(
        &self,
        session: HostSessionId,
        section: SettingsSection,
    ) -> Result<HostReadback, PortError> {
        self.request(session, section, None)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, Instant};

    /// 有界等待请求进入桌面主线程队列，避免实现缺陷导致测试无限等待。
    fn wait_queued(host: &DesktopSettingsHost, count: usize) -> bool {
        let deadline = Instant::now() + Duration::from_secs(2);
        while Instant::now() < deadline {
            if host.lock_queue().queue.len() >= count {
                return true;
            }
            std::thread::sleep(Duration::from_millis(2));
        }
        false
    }

    /// 关闭旧会话/恢复丢弃排队请求会让等待线程立即收到会话关闭错误，后续请求不再入队。
    #[test]
    fn closed_session_and_discard_reject_queued_requests_without_touching_new_session() {
        let host = Arc::new(DesktopSettingsHost::new());
        let state = SettingsState::default();
        let old = host.open_session();
        let (tx, rx) = std::sync::mpsc::channel();
        let worker_host = Arc::clone(&host);
        let worker_state = state.clone();
        std::thread::spawn(move || {
            let result =
                worker_host.apply_section_for(old, SettingsSection::General, &worker_state);
            let _ = tx.send(result.map(|_| ()));
        });
        assert!(wait_queued(&host, 1), "旧请求应进入队列");
        host.close_session(old);
        let queued_result = rx
            .recv_timeout(Duration::from_secs(2))
            .expect("关闭会话应唤醒等待方");
        assert_eq!(
            queued_result.expect_err("旧会话请求必须失败").code(),
            "host-session-closed"
        );
        assert!(host.take_requests().is_empty());
        assert_eq!(
            host.read_section_for(old, SettingsSection::General)
                .expect_err("旧会话后续请求必须拒绝")
                .code(),
            "host-session-closed"
        );

        let fresh = host.open_session();
        let (tx2, rx2) = std::sync::mpsc::channel();
        let worker_host = Arc::clone(&host);
        let worker_state = state.clone();
        std::thread::spawn(move || {
            let result =
                worker_host.apply_section_for(fresh, SettingsSection::General, &worker_state);
            let _ = tx2.send(result.map(|_| ()));
        });
        assert!(wait_queued(&host, 1));
        let requests = host.take_requests();
        assert_eq!(requests.len(), 1);
        let request = requests.into_iter().next().expect("请求");
        let _ = request
            .reply
            .send(Ok(HostReadback::General(state.general.clone())));
        assert!(
            rx2.recv_timeout(Duration::from_secs(2))
                .expect("新会话应答")
                .is_ok()
        );

        host.discard_pending();
        assert_eq!(
            host.read_section_for(fresh, SettingsSection::General)
                .expect_err("discard 后旧会话必须拒绝")
                .code(),
            "host-session-closed"
        );
        let after_restore = host.open_session();
        assert_ne!(after_restore.0, 0);
        assert_eq!(after_restore.0, fresh.0 + 1);
    }
}
