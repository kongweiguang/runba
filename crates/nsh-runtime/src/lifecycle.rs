// @author kongweiguang

//! P11 `PluginLifecycle` 适配器。
//!
//! 管理器在操作锁内同步调用停止/健康钩子；本适配器只做线程安全的状态切换与
//! 静态健康检查，不打开 GPUI 窗口。停止钩子同步关闭实例 HostChannel 处理器并清空
//! 订阅，返回前旧实例回调已被拒绝，满足 P11 的撤权/禁用/卸载即时生效要求。

use std::sync::{Arc, RwLock};

use runba_plugin_manager::{
    LifecycleError, PluginLifecycle, RegisteredCommand, RuntimeDescriptor, StopReason,
};

use crate::core::NshRuntime;
use crate::policy::validate_activation_static;
use crate::stop::NshStopReason;

/// 可先注入管理器、后挂载运行时的生命周期端口；允许组合根在管理器打开后再接运行时。
#[derive(Clone, Default)]
pub struct NshLifecycle {
    runtime: Arc<RwLock<Option<NshRuntime>>>,
}

impl NshLifecycle {
    /// 创建尚未挂载运行时的端口；安装前的健康检查仍执行静态路径/JS 校验。
    pub fn new() -> Self {
        Self::default()
    }

    /// 挂载从同一管理器解析描述符的运行时；之后所有停止回调立即作用于实例。
    pub fn attach(&self, runtime: NshRuntime) {
        *self
            .runtime
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(runtime);
    }

    /// 读取当前挂载的运行时副本；尚未挂载返回 None。
    pub fn runtime(&self) -> Option<NshRuntime> {
        self.runtime
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }
}

impl PluginLifecycle for NshLifecycle {
    /// 停止插件全部实例并关闭其 HostChannel；即使运行时尚未挂载也视为无实例可停。
    fn stop_instance(&self, plugin_id: &str, reason: StopReason) -> Result<(), LifecycleError> {
        if let Some(runtime) = self.runtime() {
            let stopped = runtime.stop_plugin(plugin_id, NshStopReason::from(reason));
            if stopped.is_empty() {
                // 没有实例是合法状态（尚未打开面板或已停止），不阻断 P11 的事务。
            }
        }
        Ok(())
    }

    /// 首次激活健康检查：在后台线程只做描述符/入口静态检查，不启动 GPUI 窗口。
    fn check_health(&self, activation: &RuntimeDescriptor) -> Result<(), LifecycleError> {
        validate_activation_static(activation)
            .map_err(|error| LifecycleError::new(format!("NSH 激活预检失败：{error}")))
    }

    /// 命令集合变化由宿主搜索索引消费；运行时无需额外动作。
    fn commands_changed(&self, _commands: &[RegisteredCommand]) {}
}
