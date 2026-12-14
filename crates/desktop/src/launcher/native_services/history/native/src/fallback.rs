// @author kongweiguang

//! 非 Windows 平台的明确回退。
//!
//! 当前阶段只在 Windows 接入正式监听与自动粘贴。macOS 与 Linux 若仅用轮询或
//! Shell 模拟会带来权限、Wayland 兼容和误粘贴风险，因此这里返回稳定
//! `unsupported`，让 P20h 保持默认关闭并在 `paste` 时退回复制，而不是假装成功。

use std::sync::Arc;

use crate::types::{InteractiveTarget, MonitorConfig, MonitorEvent, NativeError};

/// 非 Windows 占位监听器：构造不启动线程，`start` 明确拒绝，`stop` 幂等。
pub struct ClipboardMonitor {
    _config: MonitorConfig,
}

impl ClipboardMonitor {
    /// 保存配置但不执行任何系统调用；构造阶段不读取剪贴板。
    pub fn new(config: MonitorConfig) -> Self {
        Self { _config: config }
    }

    /// 当前平台未接入受控事件源，明确返回 unsupported 供 P20h 回滚启用状态。
    pub fn start(
        &self,
        _callback: Arc<dyn Fn(MonitorEvent) + Send + Sync>,
    ) -> Result<(), NativeError> {
        Err(NativeError::unsupported(
            "当前平台尚未接入剪贴板历史系统事件源",
        ))
    }

    /// 未启动时停止为幂等成功，保持宿主清理流程稳定。
    pub fn stop(&self) -> Result<(), NativeError> {
        Ok(())
    }

    /// 非 Windows 占位实现从不处于运行状态。
    pub fn is_running(&self) -> bool {
        false
    }
}

/// 非 Windows 没有可验证的前台交互目标，自动粘贴不可用。
pub fn foreground_interactive_target() -> Option<InteractiveTarget> {
    None
}

/// 非 Windows 明确拒绝发送输入，让历史服务退回复制回执。
pub fn send_paste_to(_target: InteractiveTarget) -> Result<(), NativeError> {
    Err(NativeError::unsupported("当前平台尚未接入受控自动粘贴"))
}
