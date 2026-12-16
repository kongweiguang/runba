// @author kongweiguang

//! Runba 平台适配层。
//!
//! P04 的平台信息探测继续保留；P05 新增跨平台快捷键/定位/会话契约以及 Windows
//! 真实单实例、托盘、全局热键冲突改键、焦点恢复、屏幕定位和 IPC `runba toggle`。
//! Unix 实现位于 `unix` 子模块（由独立任务提供同一 `run_session` 签名）。
//! 平台层不读取正式配置、不写用户数据、不安装全局钩子或提升权限。

#![deny(unsafe_op_in_unsafe_fn)]

pub mod open_file;
pub mod placement;
pub mod session;
pub mod shortcut;
pub mod system;

#[cfg(unix)]
pub mod unix;

#[cfg(windows)]
pub mod windows;

use runba_application::{HostError, PlatformDescriptor, PlatformInfo};

pub use open_file::{
    MAX_OPEN_FILE_PATH_BYTES, MAX_PENDING_OPEN_FILES, MAX_SESSION_REQUEST_BYTES,
    validate_open_file_path, validate_open_file_path_text,
};
pub use placement::{
    DEFAULT_LOGICAL_HEIGHT, DEFAULT_LOGICAL_WIDTH, DisplayInfo, Rect, WindowPlacement,
    align_placement_to_visible_rect, center_rect_in_work_area, clamp_rect_to_work_area,
    compute_placement, dpi_scale, ensure_visible_on_work_area,
};
pub use session::{
    CleanupReport, DEFAULT_PROFILE, DEFAULT_SHORTCUT, FocusRestoreRecord, HotkeyState,
    HotkeyStatus, LauncherUi, RequestError, SessionConfig, SessionNotice, SessionRequest,
    SessionResponse, SessionStatus, StartOutcome, TrayStatus, profile_key, validate_profile,
};
pub use shortcut::{Shortcut, ShortcutKey, conflict_suggestions};
pub use system::{
    STARTUP_ENTRY_NAME, is_start_on_boot, set_start_on_boot, system_locale, system_prefers_dark,
    system_reduced_motion,
};

/// 统一平台会话入口：`command` 为 start/toggle/quit，`profile` 隔离实例，`shortcut`
/// 为默认全局唤起键。Unix 与 Windows 各自实现，桌面 CLI 与外部脚本只依赖此入口。
///
/// 平台不在此函数中写配置或安装登录项；返回错误文本说明原因和可恢复操作。
pub fn run_session(command: &str, profile: &str, shortcut: &str) -> Result<(), String> {
    #[cfg(windows)]
    {
        windows::run_session(command, profile, shortcut)
    }
    #[cfg(unix)]
    {
        unix::run_session(command, profile, shortcut)
    }
    #[cfg(not(any(windows, unix)))]
    {
        let _ = (command, profile, shortcut);
        Err("当前目标平台尚未实现平台会话能力".to_owned())
    }
}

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

    /// 非法命令和 profile 必须在平台入口立即拒绝，不能悄悄落入启动路径。
    #[test]
    fn run_session_rejects_invalid_arguments() {
        assert!(run_session("bogus", "default", "Alt+Space").is_err());
        assert!(run_session("toggle", "bad profile", "Alt+Space").is_err());
    }
}
