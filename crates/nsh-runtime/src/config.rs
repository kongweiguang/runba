// @author kongweiguang

//! 运行时配置与内存执行限额。
//!
//! 所有嵌入插件的 VM 都从有限内存与加载/单次调用预算起步，避免插件死循环或
//! 无限分配拖住宿主；配置在构造运行时校验，非法 0 限额或空宿主版本直接拒绝。

use std::time::Duration;

use nsh_engine::Limits;

use crate::error::{NshError, NshErrorKind};

/// 传给 NSH 引擎的资源限额；与 NSH `Limits` 一一对应但保持独立可测配置。
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct NshVmConfig {
    /// QuickJS 堆上限（字节，必须 > 0；0 在 NSH 表示无限制，运行时拒绝）。
    pub memory_bytes: usize,
    /// 解释器栈上限（字节）。
    pub stack_bytes: usize,
    /// 加载 Bundle 的时间预算。
    pub load_budget: Duration,
    /// 单次事件/定时器/绑定回调执行预算。
    pub call_budget: Duration,
    /// 单次提交允许的变更数量上限。
    pub max_op_values: usize,
    /// 单次 canvas 绘制操作上限。
    pub max_canvas_ops: usize,
    /// 同时保留的节点上限。
    pub max_nodes: usize,
}

impl Default for NshVmConfig {
    /// 采用 NSH 嵌入默认（256 MiB 堆、10 秒加载、2 秒单次调用），但保留显式数值。
    fn default() -> Self {
        let defaults = Limits::default();
        Self {
            memory_bytes: defaults.memory_bytes,
            stack_bytes: defaults.stack_bytes,
            load_budget: defaults.load_budget,
            call_budget: defaults.call_budget,
            max_op_values: defaults.max_op_values,
            max_canvas_ops: defaults.max_canvas_ops,
            max_nodes: defaults.max_nodes,
        }
    }
}

impl NshVmConfig {
    /// 校验限额有限且非零；NSH 的 0 表示无限制，不符合嵌入插件约束。
    pub fn validate(&self) -> Result<(), NshError> {
        if self.memory_bytes == 0
            || self.stack_bytes == 0
            || self.max_op_values == 0
            || self.max_canvas_ops == 0
            || self.max_nodes == 0
        {
            return Err(NshError::new(
                NshErrorKind::InvalidConfig,
                "VM 内存、栈与节点/操作上限必须大于 0",
            ));
        }
        if self.load_budget.is_zero() || self.call_budget.is_zero() {
            return Err(NshError::new(
                NshErrorKind::InvalidConfig,
                "VM 加载与单次调用预算必须大于 0",
            ));
        }
        if self.load_budget == Duration::MAX || self.call_budget == Duration::MAX {
            return Err(NshError::new(
                NshErrorKind::InvalidConfig,
                "VM 加载与单次调用预算不能为无限值",
            ));
        }
        if self.stack_bytes > Limits::default().stack_bytes {
            return Err(NshError::new(
                NshErrorKind::InvalidConfig,
                "VM 栈上限不能超过 NSH 引擎线程安全上限",
            ));
        }
        Ok(())
    }

    /// 转成 NSH 引擎原生 `Limits`；每个实例加载时传入，运行中不可放宽。
    pub fn to_limits(&self) -> Limits {
        Limits {
            memory_bytes: self.memory_bytes,
            stack_bytes: self.stack_bytes,
            load_budget: self.load_budget,
            call_budget: self.call_budget,
            max_op_values: self.max_op_values,
            max_canvas_ops: self.max_canvas_ops,
            max_nodes: self.max_nodes,
        }
    }
}

/// 运行时配置；保留隐藏保留期、安全模式阈值和宿主元数据，不保存任何用户数据。
#[derive(Debug, Clone, PartialEq)]
pub struct NshRuntimeConfig {
    pub vm: NshVmConfig,
    /// 隐藏后保留 JS 状态的时间；超过后由 sweep 回收并拒绝旧实例回调。
    pub hidden_retention: Duration,
    /// 内存压力下允许保留的最大隐藏实例数，超出按最近使用淘汰最旧项。
    pub max_hidden_instances: usize,
    /// 单个入口 JS 读取上限（字节）。
    pub max_bundle_bytes: u64,
    /// 连续致命加载/VM 停止错误达到该次数进入安全模式，需显式恢复。
    pub safe_mode_threshold: u32,
    /// `app.info` 回报的宿主版本。
    pub host_version: String,
    /// `platform.info` 回报的语言列表。
    pub locales: Vec<String>,
    /// 致命加载错误且存在上次成功源码时，是否自动回退一次。
    pub fallback_to_last_good: bool,
}

impl Default for NshRuntimeConfig {
    /// 默认隐藏保留 5 分钟、最多 8 个隐藏实例、连续 2 次致命错误进入安全模式。
    /// 独立运行时沿用工作区版本，让 app.info 与插件安装预检保持一致。
    fn default() -> Self {
        Self {
            vm: NshVmConfig::default(),
            hidden_retention: Duration::from_secs(300),
            max_hidden_instances: 8,
            max_bundle_bytes: 8 * 1024 * 1024,
            safe_mode_threshold: 2,
            host_version: env!("CARGO_PKG_VERSION").to_owned(),
            locales: vec!["zh-Hans".to_owned(), "en".to_owned()],
            fallback_to_last_good: true,
        }
    }
}

impl NshRuntimeConfig {
    /// 校验全部配置约束；不可用配置在运行时构造阶段直接拒绝。
    pub fn validate(&self) -> Result<(), NshError> {
        self.vm.validate()?;
        if self.hidden_retention.is_zero() {
            return Err(NshError::new(
                NshErrorKind::InvalidConfig,
                "隐藏保留期必须大于 0",
            ));
        }
        if self.max_hidden_instances == 0 {
            return Err(NshError::new(
                NshErrorKind::InvalidConfig,
                "最大隐藏实例数必须大于 0",
            ));
        }
        if self.max_bundle_bytes == 0 {
            return Err(NshError::new(
                NshErrorKind::InvalidConfig,
                "入口 JS 最大字节数必须大于 0",
            ));
        }
        if self.safe_mode_threshold == 0 {
            return Err(NshError::new(
                NshErrorKind::InvalidConfig,
                "安全模式阈值必须大于 0",
            ));
        }
        if self.host_version.trim().is_empty() || self.host_version.len() > 64 {
            return Err(NshError::new(
                NshErrorKind::InvalidConfig,
                "宿主版本必须为 1–64 字符",
            ));
        }
        if self.locales.is_empty() || self.locales.len() > 32 {
            return Err(NshError::new(
                NshErrorKind::InvalidConfig,
                "宿主语言列表必须为 1–32 项",
            ));
        }
        Ok(())
    }

    /// 把入口上限转成策略模块使用的限额结构，保持单一配置来源。
    pub fn descriptor_limits(&self) -> crate::policy::DescriptorLimits {
        crate::policy::DescriptorLimits {
            max_bundle_bytes: self.max_bundle_bytes,
        }
    }
}
