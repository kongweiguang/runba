// @author kongweiguang

//! Runba 平台适配层。
//!
//! P04 只实现可验证的平台信息探测端口；单实例、托盘、全局唤起、快捷键冲突
//! 和屏幕定位属于 P05，将在本 crate 内按平台能力扩展，不改动应用层端口边界。

#![forbid(unsafe_code)]

use runba_application::{HostError, PlatformDescriptor, PlatformInfo};

/// 基于标准库常量报告当前编译目标平台；不读取用户目录或系统设置。
pub struct SystemPlatform;

impl SystemPlatform {
    /// 创建轻量平台适配器；探测只使用编译期常量，不需要打开系统句柄。
    pub fn new() -> Self {
        Self
    }
}

impl Default for SystemPlatform {
    /// 默认构造与 `new` 等价，方便组合根和后续注入保持简洁。
    fn default() -> Self {
        Self::new()
    }
}

impl PlatformInfo for SystemPlatform {
    /// 报告当前运行目标的 OS、架构和家族；后续平台能力通过独立端口或方法扩展，
    /// 这里保持无 I/O 以保证 `--version`/启动探测不会触碰用户数据或系统配置。
    fn describe(&self) -> Result<PlatformDescriptor, HostError> {
        Ok(PlatformDescriptor {
            os: std::env::consts::OS.to_owned(),
            arch: std::env::consts::ARCH.to_owned(),
            family: std::env::consts::FAMILY.to_owned(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 平台描述必须与编译常量一致且三项都非空，防止空探测结果被当作成功。
    #[test]
    fn platform_descriptor_matches_target_constants() {
        let descriptor = SystemPlatform::new().describe().expect("平台探测不应失败");
        assert_eq!(descriptor.os, std::env::consts::OS);
        assert_eq!(descriptor.arch, std::env::consts::ARCH);
        assert_eq!(descriptor.family, std::env::consts::FAMILY);
        assert!(!descriptor.os.is_empty());
        assert!(!descriptor.arch.is_empty());
        assert!(!descriptor.family.is_empty());
    }
}
