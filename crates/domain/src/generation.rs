// @author kongweiguang

use std::fmt;

/// 非零单调代次。协议里的 generation 从 1 开始，0 保留为“无代次”，
/// 因此领域类型拒绝构造 0，避免未初始化状态与第一个实例混在一起。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Generation(u64);

impl Generation {
    /// 第一个有效代次；所有新会话和实例从它开始。
    pub const FIRST: Self = Self(1);

    /// 仅接受非零原始值；返回 `None` 让调用方显式处理非法输入，
    /// 而不是悄悄把 0 映射成 1 掩盖协议错误。
    pub fn new(raw: u64) -> Option<Self> {
        (raw != 0).then_some(Self(raw))
    }

    /// 暴露原始值供协议信封和诊断使用；领域规则内部仍以类型区分代次。
    pub fn get(self) -> u64 {
        self.0
    }

    /// 递增到下一有效代次，溢出时返回错误而不是回绕。
    /// 回绕会让旧实例的迟到回调重新匹配当前代次，属于不可接受的静默失效。
    pub fn next(self) -> Result<Self, GenerationError> {
        self.0
            .checked_add(1)
            .map(Self)
            .ok_or(GenerationError::Overflow)
    }
}

/// 代次递增失败的显式原因；只表达可预期的整数上界，不携带 I/O 或运行时信息。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GenerationError {
    Overflow,
}

impl fmt::Display for GenerationError {
    /// 输出稳定中文说明，供应用层包装成带组件上下文的错误。
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Overflow => f.write_str("代次已达到 u64 上界，无法继续递增"),
        }
    }
}

impl std::error::Error for GenerationError {}

/// 记录当前活代次；新跟踪器从 `Generation::FIRST` 开始，只前进不回退。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GenerationTracker {
    current: Generation,
}

impl GenerationTracker {
    /// 创建处于第一个有效代次的跟踪器，供宿主和插件运行时各自持有独立代次。
    pub fn new() -> Self {
        Self {
            current: Generation::FIRST,
        }
    }

    /// 读取当前代次；调用方只应把它当快照，后续判断仍要通过 `is_current`。
    pub fn current(&self) -> Generation {
        self.current
    }

    /// 推进代次使旧代次立即失效；失败时保持原值，便于调用方安全中止升级流程。
    pub fn supersede(&mut self) -> Result<Generation, GenerationError> {
        self.current = self.current.next()?;
        Ok(self.current)
    }

    /// 仅当代次完全相等时接受结果；不做大小比较，避免跳跃代次被误判为仍有效。
    pub fn is_current(&self, generation: Generation) -> bool {
        self.current == generation
    }
}

impl Default for GenerationTracker {
    /// 默认值与 `new` 一致，避免测试或组件初始化时出现无代次状态。
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 验证 0 被拒绝且首个有效代次可以从 1 正常递增。
    #[test]
    fn generation_starts_at_one_and_rejects_zero() {
        assert_eq!(Generation::new(0), None);
        let first = Generation::new(1).expect("1 是有效代次");
        assert_eq!(first, Generation::FIRST);
        assert_eq!(first.next().expect("1 可递增").get(), 2);
    }

    /// 验证上界溢出返回错误而不是回绕到 1，保护旧回调拒绝规则。
    #[test]
    fn generation_overflow_is_reported() {
        let max = Generation::new(u64::MAX).expect("max 是有效非零值");
        assert_eq!(max.next(), Err(GenerationError::Overflow));
    }

    /// 验证跟踪器只接受当前代次，推进后旧代次立即失效。
    #[test]
    fn tracker_rejects_superseded_generation() {
        let mut tracker = GenerationTracker::new();
        let old = tracker.current();
        let new = tracker.supersede().expect("递增成功");
        assert_ne!(old, new);
        assert!(!tracker.is_current(old));
        assert!(tracker.is_current(new));
    }
}
