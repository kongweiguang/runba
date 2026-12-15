// @author kongweiguang

//! 宿主集成线程到启动器主窗口的受控 UI 更新队列。
//!
//! 桌面组合根里的剪贴板工作线程完成后只能把纯数据放回主线程；本模块提供进程级、
//! 单实例启动器使用的**有界会话队列**：每个 `LivePlugins` 生命周期绑定一个
//! `HostUiSession`，退出/恢复/重新初始化结束旧会话并清空队列，旧线程持有的会话令牌
//! 无法再投递。队列容量固定，溢出时丢弃最旧项；被隐藏的启动器由驱动清空队列并取消
//! 待应用粘贴，避免过时或敏感内容在重新显示/重新键入后落到新上下文。

use std::collections::VecDeque;
use std::sync::{Mutex, MutexGuard, OnceLock};

use crate::model::{ActionFeedback, LauncherContext, UpdateCheckState};

/// 队列最多保留的宿主 UI 更新数；防止窗口隐藏或主线程忙时无限堆积。
pub const MAX_HOST_UI_UPDATES: usize = 16;

/// 一次 LivePlugins 生命周期的 UI 投递令牌；只用于队列隔离，不含用户数据。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct HostUiSession(u64);

/// 宿主线程排给启动器主窗口的一次性更新。
///
/// 粘贴结果携带视图发起的请求令牌；主视图只接受与当前待粘贴令牌完全匹配的结果，
/// 旧请求已入队而新请求已发出、重新键入或隐藏后的响应都整组丢弃。
#[derive(Clone, Debug, PartialEq)]
pub enum HostUiUpdate {
    /// 用户显式粘贴成功；上下文与撤销反馈必须同时接受或同时丢弃。
    PasteSucceeded {
        token: u64,
        context: LauncherContext,
        feedback: ActionFeedback,
    },
    /// 粘贴为空/失败；仅匹配当前待粘贴令牌时展示，避免旧错误覆盖新请求/输入。
    PasteFailed {
        token: u64,
        feedback: ActionFeedback,
    },
    /// 复制/快捷键等非粘贴动作反馈。
    Feedback(ActionFeedback),
    /// 手动更新检查的可信终态与可选反馈；菜单提示点只由 `Available` 驱动。
    UpdateCheck {
        state: UpdateCheckState,
        feedback: Option<ActionFeedback>,
    },
}

/// 全局会话状态：活动令牌与有界队列在同一把锁下更新，保证结束会话与迟到投递不会交错。
struct HostUiHub {
    next_session: u64,
    active_session: u64,
    queue: VecDeque<HostUiUpdate>,
}

/// 进程内单实例队列；启动器主窗口是唯一消费者。
fn hub() -> &'static Mutex<HostUiHub> {
    static HUB: OnceLock<Mutex<HostUiHub>> = OnceLock::new();
    HUB.get_or_init(|| {
        Mutex::new(HostUiHub {
            next_session: 0,
            active_session: 0,
            queue: VecDeque::new(),
        })
    })
}

/// 锁中毒时仍取回内部状态，避免一次异常让后续反馈永久不可见。
fn lock_hub() -> MutexGuard<'static, HostUiHub> {
    hub()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// 开始新的宿主 UI 会话并清空旧队列；返回的令牌交给该生命周期内的后台任务使用。
pub fn begin_host_ui_session() -> HostUiSession {
    let mut hub = lock_hub();
    hub.next_session = hub.next_session.wrapping_add(1).max(1);
    hub.active_session = hub.next_session;
    hub.queue.clear();
    HostUiSession(hub.next_session)
}

/// 结束指定会话；仅当它仍为当前会话时清空队列，重复调用或旧会话调用无副作用。
pub fn end_host_ui_session(session: HostUiSession) {
    let mut hub = lock_hub();
    if hub.active_session == session.0 {
        hub.active_session = 0;
        hub.queue.clear();
    }
}

/// 会话是否仍为当前活动会话；后台任务执行实际剪贴板操作前先核对，避免退出/恢复后副作用。
pub fn is_host_ui_session_active(session: HostUiSession) -> bool {
    lock_hub().active_session == session.0
}

/// 投递一次 UI 更新；会话已结束返回 false，队列满时丢弃最旧项保持有界并保留最新结果。
pub fn push_host_ui_update(session: HostUiSession, update: HostUiUpdate) -> bool {
    let mut hub = lock_hub();
    if hub.active_session != session.0 {
        return false;
    }
    if hub.queue.len() >= MAX_HOST_UI_UPDATES {
        hub.queue.pop_front();
    }
    hub.queue.push_back(update);
    true
}

/// 主线程排空当前活动会话的全部更新，保持入队顺序。
pub fn take_host_ui_updates() -> Vec<HostUiUpdate> {
    lock_hub().queue.drain(..).collect()
}

/// 当前待消费更新数量；仅供自动化在不让主循环 tick 时确认旧响应已入队，不暴露内容。
pub fn pending_host_ui_count() -> usize {
    lock_hub().queue.len()
}

/// 丢弃尚未消费的更新但保留活动会话；驱动隐藏窗口/测试收尾时调用。
pub fn clear_host_ui_updates() {
    lock_hub().queue.clear();
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{FeedbackAction, FeedbackKind};

    /// 测试用反馈；只包含固定文案，不携带真实剪贴板内容。
    fn sample_feedback(title: &str) -> ActionFeedback {
        ActionFeedback {
            kind: FeedbackKind::Success,
            title: title.to_owned(),
            detail: None,
            action: Some(FeedbackAction::UndoPaste),
        }
    }

    /// 结束会话/切换会话必须清空旧队列并拒绝旧令牌；队列容量有界且保留最新反馈。
    #[test]
    fn session_switch_and_queue_bound_reject_stale_updates() {
        let old = begin_host_ui_session();
        assert!(push_host_ui_update(
            old,
            HostUiUpdate::Feedback(sample_feedback("old"))
        ));
        assert!(is_host_ui_session_active(old));

        let new = begin_host_ui_session();
        assert!(!is_host_ui_session_active(old));
        assert!(!push_host_ui_update(
            old,
            HostUiUpdate::Feedback(sample_feedback("stale"))
        ));
        assert!(take_host_ui_updates().is_empty());

        for index in 0..(MAX_HOST_UI_UPDATES + 3) {
            assert!(push_host_ui_update(
                new,
                HostUiUpdate::Feedback(sample_feedback(&format!("item-{index}")))
            ));
        }
        let updates = take_host_ui_updates();
        assert_eq!(updates.len(), MAX_HOST_UI_UPDATES);
        assert!(matches!(
            updates.first(),
            Some(HostUiUpdate::Feedback(feedback)) if feedback.title == "item-3"
        ));
        assert!(matches!(
            updates.last(),
            Some(HostUiUpdate::Feedback(feedback))
                if feedback.title == format!("item-{}", MAX_HOST_UI_UPDATES + 2)
        ));

        assert!(push_host_ui_update(
            new,
            HostUiUpdate::UpdateCheck {
                state: UpdateCheckState::Available,
                feedback: Some(sample_feedback("update")),
            }
        ));
        assert!(matches!(
            take_host_ui_updates().last(),
            Some(HostUiUpdate::UpdateCheck {
                state: UpdateCheckState::Available,
                feedback: Some(feedback),
            }) if feedback.title == "update"
        ));

        end_host_ui_session(new);
        assert!(!is_host_ui_session_active(new));
        assert!(!push_host_ui_update(
            new,
            HostUiUpdate::Feedback(sample_feedback("after-end"))
        ));
        assert!(take_host_ui_updates().is_empty());
    }
}
