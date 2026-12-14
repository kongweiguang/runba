// @author kongweiguang

//! Runba 插件运行时入口。
//!
//! P04 只实现运行时所有权、激活/停用幂等和实例代次检查，为 P12 脚本工作进程
//! 与 P13 NSH 实例提供统一生命周期边界；不在本阶段实现插件执行、沙箱或权限系统。

#![forbid(unsafe_code)]

use std::sync::{Mutex, MutexGuard};

use runba_application::{Generation, HostError, PluginRuntime};

struct RuntimeState {
    active: bool,
    activated_once: bool,
    generation: Generation,
}

/// 插件运行时所有权与代次守卫。
///
/// 通过互斥状态保证激活/停用和回调代次判定是原子的；后续真实运行时资源
/// 应挂在这里的激活/停用路径上，而不是另建一套生命周期判断。
pub struct RuntimeOwner {
    state: Mutex<RuntimeState>,
}

impl RuntimeOwner {
    /// 创建未激活的运行时守卫，初始代次为 1 但只有激活后才接受回调。
    pub fn new() -> Self {
        Self {
            state: Mutex::new(RuntimeState {
                active: false,
                activated_once: false,
                generation: Generation::FIRST,
            }),
        }
    }

    /// 获取状态锁并把中毒错误转换成显式端口错误，避免 panic 或静默继续使用不确定状态。
    fn lock(&self) -> Result<MutexGuard<'_, RuntimeState>, HostError> {
        self.state.lock().map_err(|_| {
            HostError::port("plugin-runtime", "插件运行时状态锁已损坏，无法确认实例代次")
        })
    }
}

impl Default for RuntimeOwner {
    /// 与 `new` 一致，方便组合根用默认构造初始化。
    fn default() -> Self {
        Self::new()
    }
}

impl PluginRuntime for RuntimeOwner {
    /// 激活运行时并在重新激活时推进代次。
    ///
    /// 推进发生在第二次及以后激活，使上一实例的所有迟到回调与新实例代次不同；
    /// 重复激活直接报生命周期错误，避免覆盖仍在使用的状态。
    fn activate(&self) -> Result<Generation, HostError> {
        let mut state = self.lock()?;
        if state.active {
            return Err(HostError::lifecycle(
                "plugin-runtime",
                "插件运行时已处于激活状态，不能重复激活",
            ));
        }
        if state.activated_once {
            state.generation = state
                .generation
                .next()
                .map_err(|error| HostError::lifecycle("plugin-runtime", error.to_string()))?;
        }
        state.active = true;
        state.activated_once = true;
        Ok(state.generation)
    }

    /// 停用运行时并切断旧代次回调；重复调用返回 false 以支持退出钩子幂等重入。
    fn deactivate(&self) -> Result<bool, HostError> {
        let mut state = self.lock()?;
        if !state.active {
            return Ok(false);
        }
        state.active = false;
        Ok(true)
    }

    /// 仅当运行时激活且代次完全匹配时接受回调；锁损坏时保守拒绝。
    fn accepts_callback(&self, generation: Generation) -> bool {
        match self.lock() {
            Ok(state) => state.active && state.generation == generation,
            Err(_) => false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 验证激活、停用、重复停用以及重新激活后的代次递增和旧回调拒绝。
    #[test]
    fn activation_rotates_generation_and_rejects_stale_callbacks() {
        let owner = RuntimeOwner::new();
        assert!(!owner.accepts_callback(Generation::FIRST));
        let first = owner.activate().expect("首次激活成功");
        assert_eq!(first, Generation::FIRST);
        assert!(owner.accepts_callback(first));
        assert!(owner.activate().is_err());

        assert!(owner.deactivate().expect("首次停用成功"));
        assert!(!owner.deactivate().expect("重复停用成功且无操作"));
        assert!(!owner.accepts_callback(first));

        let second = owner.activate().expect("重新激活成功");
        assert_ne!(second, first);
        assert!(!owner.accepts_callback(first));
        assert!(owner.accepts_callback(second));
    }
}
