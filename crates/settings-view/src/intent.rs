// @author kongweiguang

//! 启动器菜单“设置独立快捷键…”到设置窗口的跨线程意图队列。
//!
//! 桌面组合根无法直接持有 GPUI 设置窗口实体，且 P22c 期间运行时主线程文件不在本任务
//! 修改范围；这里用进程级单实例队列传递稳定的条目 ID，由设置窗口在创建/激活时立即消费，
//! 并在打开期间定时轮询后续请求。队列只保存条目 ID，不含查询、剪贴板内容或敏感数据。

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, MutexGuard, OnceLock};

/// 一次独立快捷键设置意图；`item_id` 是启动器稳定条目 ID（可能带 `user:` 前缀）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ShortcutSetupRequest {
    pub item_id: String,
}

/// 进程内待处理队列；单实例桌面只存在一个设置窗口，避免引入额外窗口路由状态。
fn queue() -> &'static Mutex<VecDeque<ShortcutSetupRequest>> {
    static QUEUE: OnceLock<Mutex<VecDeque<ShortcutSetupRequest>>> = OnceLock::new();
    QUEUE.get_or_init(|| Mutex::new(VecDeque::new()))
}

/// 锁中毒时仍返回队列，保证一次异常不会让快捷键入口永久失效。
fn lock_queue() -> MutexGuard<'static, VecDeque<ShortcutSetupRequest>> {
    queue()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// 请求设置窗口定位到某个条目的独立快捷键；只保留最近 8 条不同请求，防止无窗口时无限堆积。
pub fn request_shortcut_setup(item_id: impl Into<String>) {
    let item_id = item_id.into();
    let item_id = item_id.trim();
    if item_id.is_empty() {
        return;
    }
    let mut guard = lock_queue();
    if guard.back().is_some_and(|last| last.item_id == item_id) {
        return;
    }
    guard.push_back(ShortcutSetupRequest {
        item_id: item_id.to_owned(),
    });
    while guard.len() > 8 {
        guard.pop_front();
    }
}

/// 是否仍有待处理请求；供设置视图轮询在消费前先让可见窗口完成一帧渲染，
/// 避免刚关闭但尚未释放的旧设置实体抢走新窗口的菜单意图。
pub fn has_pending_shortcut_setup_requests() -> bool {
    !lock_queue().is_empty()
}

/// 取出全部待处理快捷键请求；设置视图在主线程消费并立即应用可见页面定位。
pub fn take_shortcut_setup_requests() -> Vec<ShortcutSetupRequest> {
    lock_queue().drain(..).collect()
}

/// 进程级置前标志；重复菜单请求合并为一次激活，旧窗口不渲染时不会误消费。
static FOCUS_PENDING: OnceLock<AtomicBool> = OnceLock::new();

/// 返回置前标志单例；首次调用时初始化为 false。
fn focus_pending() -> &'static AtomicBool {
    FOCUS_PENDING.get_or_init(|| AtomicBool::new(false))
}

/// 请求已存在的设置窗口置前并恢复焦点；普通“设置”入口与快捷键意图共用。
pub fn request_settings_window_focus() {
    focus_pending().store(true, Ordering::SeqCst);
}

/// 是否有待处理的设置窗口置前请求；设置视图在主线程消费或触发重绘前核对。
pub fn has_pending_settings_window_focus_request() -> bool {
    focus_pending().load(Ordering::SeqCst)
}

/// 取走一次置前请求；重复请求合并为一次激活，不堆积队列。
pub fn take_settings_window_focus_request() -> bool {
    focus_pending().swap(false, Ordering::SeqCst)
}

/// 丢弃待处理请求；新窗口创建或测试清理时调用，避免旧会话意图串入。
pub fn clear_shortcut_setup_requests() {
    lock_queue().clear();
    let _ = take_settings_window_focus_request();
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 连续重复请求同一 ID 只保留一条，队列上限保持有界且按先后顺序出队。
    #[test]
    fn shortcut_setup_queue_dedupes_tail_and_stays_bounded() {
        clear_shortcut_setup_requests();
        request_shortcut_setup("user:custom:1");
        request_shortcut_setup("user:custom:1");
        assert!(has_pending_shortcut_setup_requests());
        assert_eq!(
            take_shortcut_setup_requests(),
            vec![ShortcutSetupRequest {
                item_id: "user:custom:1".to_owned()
            }]
        );
        assert!(!has_pending_shortcut_setup_requests());
        for index in 0..10 {
            request_shortcut_setup(format!("app:{index}"));
        }
        let requests = take_shortcut_setup_requests();
        assert_eq!(requests.len(), 8);
        assert_eq!(requests.first().map(|r| r.item_id.as_str()), Some("app:2"));
        assert_eq!(requests.last().map(|r| r.item_id.as_str()), Some("app:9"));
    }
}
