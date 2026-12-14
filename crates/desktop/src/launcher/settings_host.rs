// @author kongweiguang

//! P21 `SettingsHostPort` 桌面适配通道。
//!
//! P21 设置服务在工作线程中同步调用宿主端口；真实主题/窗口宽度/快捷键只能由
//! GPUI 主线程和平台会话应用。这里把应用/回读请求排入线程安全队列，由
//! `LauncherRuntime::tick` 在主线程实际应用并回传真实结果，端口方法阻塞等待
//! 应答并带超时，避免工作线程直接触碰 GPUI 实体或把“写入内存”误报成成功。
//! 退出时关闭通道，使仍在等待的工作线程立即得到可恢复错误而不是悬挂。

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{SyncSender, sync_channel};
use std::sync::{Mutex, MutexGuard};
use std::time::Duration;

use runba_settings_view::{
    HostReadback, PortError, SettingsHostPort, SettingsSection, SettingsState,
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

/// 桌面设置宿主适配器；实现 `SettingsHostPort` 并向主线程投递请求。
pub struct DesktopSettingsHost {
    queue: Mutex<VecDeque<SettingsHostRequest>>,
    closed: AtomicBool,
}

impl DesktopSettingsHost {
    /// 创建空请求队列；正式/隔离环境共用同一通道，不依赖系统设置 API。
    pub fn new() -> Self {
        Self {
            queue: Mutex::new(VecDeque::new()),
            closed: AtomicBool::new(false),
        }
    }

    /// 排空主线程待处理请求；每条请求的应答由调用方在主线程应用后发送。
    pub(crate) fn take_requests(&self) -> Vec<SettingsHostRequest> {
        let mut guard = self.lock_queue();
        guard.drain(..).collect()
    }

    /// 恢复/重建设置服务前丢弃旧视图遗留的排队请求，避免旧候选污染新会话。
    pub(crate) fn discard_pending(&self) {
        self.lock_queue().clear();
    }

    /// 标记通道关闭并丢弃排队请求，使等待方收到断开错误并回滚。
    pub(crate) fn close(&self) {
        self.closed.store(true, Ordering::SeqCst);
        self.lock_queue().clear();
    }

    /// 向主线程提交一次请求并等待结果；关闭/超时/断开均返回稳定端口错误。
    fn request(
        &self,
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
            guard.push_back(SettingsHostRequest {
                section,
                state,
                reply,
            });
        }
        match receiver.recv_timeout(HOST_REPLY_TIMEOUT) {
            Ok(result) => result,
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
                Err(PortError::new("host-timeout", "等待桌面主线程应用设置超时"))
            }
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
                Err(PortError::new("host-closed", "设置宿主通道已关闭"))
            }
        }
    }

    /// 统一处理锁中毒：端口请求队列不含敏感数据，仍保持可用避免 UI 永久卡死。
    fn lock_queue(&self) -> MutexGuard<'_, VecDeque<SettingsHostRequest>> {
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
    /// 把候选分组交给主线程应用并等待真实回读；不在此处直接改窗口或系统设置。
    fn apply_section(
        &self,
        section: SettingsSection,
        state: &SettingsState,
    ) -> Result<HostReadback, PortError> {
        self.request(section, Some(state.clone()))
    }

    /// 读取主线程当前实际生效的分组状态，供 P21 做独立回读校验与回滚比较。
    fn read_section(&self, section: SettingsSection) -> Result<HostReadback, PortError> {
        self.request(section, None)
    }
}
