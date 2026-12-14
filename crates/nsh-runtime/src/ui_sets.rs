// @author kongweiguang

//! 主仓真实 NSH 启动路径的 UI 集注册。
//!
//! `nsh-platform-gpui` 默认只给 JavaScript 引擎提供 `nsh/base` 的 core 部分；官方 TSX
//! 插件会导入 Toast/ToastStack/Select/Editor 等完整组件，因此运行时必须在任何
//! `AppView` 创建前把完整的 `nsh_base::registry()` 放入进程级 UI 集。该注册是进程全局
//! 状态，多个线程/多个窗口可能并发打开面板，故用互斥状态串行化初始化；同时提供
//! `register_nsh_ui_set` 合并宿主额外集，避免直接覆盖其它已注册 UI 集或破坏
//! test-support 构建路径。宿主自定义 UI 集应通过本模块登记，而不是在初始化后直接
//! 调用会替换整个列表的底层 setter。

use std::sync::{LazyLock, Mutex, OnceLock};

use nsh_core::element::Registry;

/// 已登记状态：`extras` 是宿主通过本模块追加的其它 UI 集；`applied` 表示已经调用过
/// 底层 setter，后续面板打开不重复覆盖宿主后来调整过的注册。
struct UiSetsState {
    extras: Vec<Registry>,
    applied: bool,
}

static UI_SETS_STATE: LazyLock<Mutex<UiSetsState>> = LazyLock::new(|| {
    Mutex::new(UiSetsState {
        extras: Vec::new(),
        applied: false,
    })
});

static FULL_BASE_REGISTRY: OnceLock<Registry> = OnceLock::new();

/// 返回完整 `nsh_base::registry()` 的缓存副本；只构建一次，避免每个窗口重复注册组件。
fn full_base_registry() -> Registry {
    FULL_BASE_REGISTRY.get_or_init(nsh_base::registry).clone()
}

/// 组合完整 base 集与宿主额外集；顺序固定为 base 在前，保证同名导出行为稳定。
fn merged_sets(extras: &[Registry]) -> Vec<Registry> {
    let mut sets = Vec::with_capacity(1 + extras.len());
    sets.push(full_base_registry());
    sets.extend(extras.iter().cloned());
    sets
}

/// 把合并后的集合交给 nsh-platform-gpui 的进程级 setter；调用方必须持有状态锁。
fn apply_locked(state: &mut UiSetsState) {
    nsh_platform_gpui::set_ui_sets(merged_sets(&state.extras));
    state.applied = true;
}

/// 确保完整 `nsh_base::registry()` 已安装到真实 NSH 启动公共路径。
///
/// 线程安全且幂等：第一次调用在互斥锁内完成注册，之后并发窗口打开只检查状态，不会
/// 覆盖其它已登记集。必须由 `NshRuntime::open_instance` 与 `AppView` 创建前调用。
pub fn ensure_nsh_ui_sets() {
    let mut state = UI_SETS_STATE
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if !state.applied {
        apply_locked(&mut state);
    }
}

/// 登记宿主额外 UI 集，并与完整 `nsh_base::registry()` 一起合并应用。
///
/// 传入 `nsh/base` 自身会被忽略，避免重复注册同名组件；同一 specifier 的额外集替换
/// 旧登记，保持宿主更新语义；未命名的集合原样追加。若 base 已应用则立即重装合并列表，
/// 因此其它已注册集不会因后续初始化被清空。
pub fn register_nsh_ui_set(registry: Registry) {
    if registry.specifier() == Some(nsh_base::SPECIFIER) {
        return;
    }
    let mut state = UI_SETS_STATE
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if let Some(specifier) = registry.specifier() {
        if let Some(existing) = state
            .extras
            .iter_mut()
            .find(|set| set.specifier() == Some(specifier))
        {
            *existing = registry;
        } else {
            state.extras.push(registry);
        }
    } else {
        state.extras.push(registry);
    }
    if state.applied {
        apply_locked(&mut state);
    }
}

/// 返回当前配置的 UI 集快照（完整 base 在前，额外集在后），供宿主检查与测试断言。
pub fn configured_nsh_ui_sets() -> Vec<Registry> {
    let state = UI_SETS_STATE
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    merged_sets(&state.extras)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 合并顺序必须固定为完整 base 在前、额外集在后，且传入 base 本身不重复。
    #[test]
    fn merged_sets_keep_full_base_and_extras() {
        let before = configured_nsh_ui_sets();
        assert!(!before.is_empty());
        assert_eq!(before[0].specifier(), Some(nsh_base::SPECIFIER));
        let extra = Registry::ui_set("runba.test.extra");
        register_nsh_ui_set(extra);
        register_nsh_ui_set(nsh_base::registry());
        let after = configured_nsh_ui_sets();
        assert_eq!(after[0].specifier(), Some(nsh_base::SPECIFIER));
        assert!(
            after
                .iter()
                .skip(1)
                .any(|set| set.specifier() == Some("runba.test.extra")),
            "额外注册集必须保留在合并列表"
        );
    }

    /// 多线程同时初始化/登记 UI 集时，完整 base 与额外集都必须稳定保留且无竞态丢失。
    #[test]
    fn concurrent_ensure_keeps_base_and_extras() {
        register_nsh_ui_set(Registry::ui_set("runba.test.concurrent"));
        let barrier = std::sync::Arc::new(std::sync::Barrier::new(8));
        let handles: Vec<_> = (0..8)
            .map(|_| {
                let barrier = barrier.clone();
                std::thread::spawn(move || {
                    barrier.wait();
                    ensure_nsh_ui_sets();
                    configured_nsh_ui_sets()
                })
            })
            .collect();
        for handle in handles {
            let sets = handle.join().expect("并发初始化线程不应 panic");
            assert_eq!(
                sets.first().and_then(|set| set.specifier()),
                Some("nsh/base")
            );
            assert!(
                sets.iter()
                    .any(|set| set.specifier() == Some("runba.test.concurrent")),
                "并发初始化不得丢失其它已登记 UI 集"
            );
        }
    }
}
