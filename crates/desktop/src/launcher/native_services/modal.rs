// @author kongweiguang

//! 原生模态对话框活动计数。
//!
//! rfd 确认/文件选择/保存/更新对话框在后台线程同步阻塞显示期间会触发启动器窗口
//! 失焦；主窗口必须知道当前存在原生模态，避免把对话框当成普通失焦而隐藏父窗口。
//! 计数用 RAII 守卫维护，取消、错误和 panic 展开都会在离开作用域时归还，避免计数
//! 泄漏导致启动器永久不再自动隐藏。该模块只记录进程内布尔/计数，不涉及任何用户数据。

use std::sync::atomic::{AtomicUsize, Ordering};

/// 当前正在显示的原生模态对话框数量；支持嵌套（例如更新流程中确认框叠加）。
static ACTIVE_MODALS: AtomicUsize = AtomicUsize::new(0);

/// 进入一次原生模态显示；返回的守卫必须存活到对话框返回或展开退出。
pub(crate) struct NativeModalGuard {
    _private: (),
}

/// 登记一个原生模态对话框并返回 RAII 守卫。
///
/// 计数先于实际 rfd 调用递增，确保窗口失焦事件到达主线程时能观察到模态已开始；
/// 守卫放在同步调用最外层，任何 `?` 提前返回或 panic 都会执行 `Drop` 归还计数。
pub(crate) fn enter_native_modal() -> NativeModalGuard {
    ACTIVE_MODALS.fetch_add(1, Ordering::SeqCst);
    NativeModalGuard { _private: () }
}

impl Drop for NativeModalGuard {
    /// 退出原生模态时饱和递减计数，重复释放或异常顺序也不会下溢。
    fn drop(&mut self) {
        let _ = ACTIVE_MODALS.try_update(Ordering::SeqCst, Ordering::SeqCst, |count| {
            Some(count.saturating_sub(1))
        });
    }
}

/// 当前是否有原生模态对话框正在显示；供主窗口失焦抑制查询。
pub(crate) fn native_modal_active() -> bool {
    ACTIVE_MODALS.load(Ordering::SeqCst) > 0
}

#[cfg(test)]
pub(crate) fn native_modal_count() -> usize {
    ACTIVE_MODALS.load(Ordering::SeqCst)
}

/// 串行化涉及全局模态计数的单元测试，避免并行用例互相看到对方的活动计数。
#[cfg(test)]
pub(crate) fn modal_test_lock() -> std::sync::MutexGuard<'static, ()> {
    static LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
    LOCK.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 嵌套模态按作用域递减；取消/错误路径的提前返回和 panic 展开都必须归零。
    #[test]
    fn modal_guard_counts_nested_and_recovers_after_panic() {
        let _serial = modal_test_lock();
        assert!(!native_modal_active());
        {
            let _outer = enter_native_modal();
            assert!(native_modal_active());
            {
                let _inner = enter_native_modal();
                assert_eq!(native_modal_count(), 2);
            }
            assert_eq!(native_modal_count(), 1);
        }
        assert_eq!(native_modal_count(), 0);

        let panicked = std::panic::catch_unwind(|| {
            let _modal = enter_native_modal();
            panic!("模拟对话框异常");
        });
        assert!(panicked.is_err());
        assert!(!native_modal_active());
        assert_eq!(native_modal_count(), 0);
    }
}
