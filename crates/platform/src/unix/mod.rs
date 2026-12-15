// @author kongweiguang

//! P05 Unix 平台适配：macOS、Linux X11 与 Wayland。
//!
//! 单实例锁、用户/profile 隔离的 Unix 套接字 IPC、屏幕定位、焦点辅助和
//! 快捷键冲突预检保留；P05v 新增 macOS Carbon 全局热键 + AppKit 状态菜单、
//! X11 `XGrabKey` 全局热键 + StatusNotifierItem 托盘、Wayland `GlobalShortcuts`
//! Portal 注册及手动绑定降级。原生事件统一进入 `SessionUi` 显隐/退出流程，
//! 不另建第二套窗口状态。
//!
//! 平台专用依赖（x11rb/ksni/ashpd/async-io/tray-icon/objc2-app-kit）需要 Pi A
//! 按 `docs/P05-unix.md` 的清单片段集成；本任务未改 Cargo 清单或锁。
//!
//! 上层接线：
//! - `crates/platform/src/lib.rs` 已声明 `#[cfg(unix)] pub mod unix;` 并转发
//!   根 `run_session`；P09 使用 [`run_session_with_ui`] 或
//!   [`run_session_with_ui_options`] 注入 [`SessionUi`] 代理。
//! - macOS 状态项与 Carbon 热键必须在主线程初始化；其他平台无此限制。
//! - CLI 将子命令 `start`、`toggle`、`quit` 与 profile、快捷键字符串传入
//!   [`run_session`]；`start` 阻塞运行会话并默认显示，重复 `start` 转发
//!   `show` 后返回，`toggle` 无实例报错，`quit` 无实例幂等成功。
//! - [`run_session`] 的无窗口模式仍只维护逻辑可见状态，但原生热键/托盘事件
//!   会真实驱动同一个会话循环；真实窗口由 P09 注入 [`SessionUi`] 后显示。

mod desktop;
mod ipc;
mod menu;
mod native;
#[cfg(target_os = "linux")]
mod native_linux;
#[cfg(target_os = "macos")]
mod native_macos;
mod paths;
pub(crate) mod process;
mod session;
mod shortcut;
mod wake;

pub use desktop::{
    DEFAULT_WINDOW_HEIGHT, DEFAULT_WINDOW_WIDTH, DesktopSession, FocusTarget, MonitorInfo,
    WindowPlacement, capture_focus, compute_window_placement, restore_focus,
};
pub use menu::{MenuAction, MenuEntry, menu_entries};
pub use session::{SessionOptions, SessionUi, UnixSession, UnixSessionPoll, UnixSessionStart};
pub use shortcut::{PortalStatus, ShortcutStatus, shortcut_status};

/// 安装系统文件打开事件入口（macOS Finder `odoc` Apple Event）；其他 Unix 为空操作。
pub fn prepare_open_file_events() -> Result<(), String> {
    native::prepare_open_file_events()
}

/// 向已有 Unix 实例转发单个绝对 `.runba` 路径；无实例时返回可识别的未运行错误。
pub fn request_open_file(profile: &str, path: &std::path::Path) -> Result<(), String> {
    session::forward_open_file(profile, path)
}

/// 查询 Unix 运行实例状态快照，复用与 Windows 相同的 JSON 字段。
pub fn request_status(profile: &str) -> Result<crate::SessionStatus, String> {
    session::request_status(profile)
}

/// 请求 Unix 运行实例事务式改绑全局快捷键并返回状态快照。
pub fn request_rebind(profile: &str, shortcut: &str) -> Result<crate::SessionStatus, String> {
    session::request_rebind(profile, shortcut)
}

/// Unix 会话统一入口：`start` 启动单实例会话，`toggle` 切换显隐，`quit` 结束会话。
///
/// 这里固定走无窗口的 [`session::HeadlessUi`]，只验证并维护会话可见状态、
/// IPC 与平台辅助能力；真实 GPUI 窗口由 P09 调用 [`run_session_with_ui`] 接线。
/// `toggle` / `quit` 返回成功仅表示会话已受理并回执，不代表目标窗口已完成渲染。
pub fn run_session(command: &str, profile: &str, shortcut: &str) -> Result<(), String> {
    session::execute(
        command,
        profile,
        shortcut,
        SessionOptions::default(),
        session::HeadlessUi::new(),
    )
}

/// 带 UI 代理的会话入口，供 P09 将平台事件桥接到 GPUI 主线程。
///
/// `show` / `hide` / `update_menu` / `quit` 在平台会话线程调用，代理实现应
/// 立即入队而不是阻塞等待界面线程，否则会拖慢 `toggle` 的 IPC 回执。平台层
/// 默认会在显示前捕获前台应用、隐藏后恢复焦点；若代理自行管理焦点，可让
/// [`SessionUi::manages_focus`] 返回 `false`。默认启动即显示，需要登录自启
/// 隐藏时使用 [`run_session_with_ui_options`] 并设 `show_on_start = false`。
pub fn run_session_with_ui<U: SessionUi>(
    command: &str,
    profile: &str,
    shortcut: &str,
    ui: U,
) -> Result<(), String> {
    run_session_with_ui_options(command, profile, shortcut, SessionOptions::default(), ui)
}

/// 无窗口入口的显隐选项版本，供后续 CLI 路由 `--hidden` 或验收脚本选择初始隐藏。
pub fn run_session_with_options(
    command: &str,
    profile: &str,
    shortcut: &str,
    options: SessionOptions,
) -> Result<(), String> {
    session::execute(
        command,
        profile,
        shortcut,
        options,
        session::HeadlessUi::new(),
    )
}

/// 带显隐启动选项的 UI 代理入口；语义与 [`run_session_with_ui`] 相同。
pub fn run_session_with_ui_options<U: SessionUi>(
    command: &str,
    profile: &str,
    shortcut: &str,
    options: SessionOptions,
    ui: U,
) -> Result<(), String> {
    session::execute(command, profile, shortcut, options, ui)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 未知命令必须给出可操作错误，不能悄悄启动或退出会话。
    #[test]
    fn rejects_unknown_command_and_invalid_profile() {
        let error = run_session("show", "default", "Alt+Space").expect_err("未知命令应失败");
        assert!(error.contains("可用命令为 start / toggle / quit"));
        assert!(run_session("start", "bad profile", "Alt+Space").is_err());
        assert!(run_session("toggle", "", "Alt+Space").is_err());
    }

    /// 没有活动实例时客户端必须返回明确错误，而不是创建残留目录或假装成功。
    #[test]
    fn client_without_session_reports_missing_session() {
        let base = std::env::temp_dir().join(format!(
            "runba-p05u-mod-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .expect("系统时间应有效")
                .as_nanos()
        ));
        std::fs::create_dir_all(&base).expect("创建临时目录");
        let uid = paths::current_uid().expect("读取 UID");
        let paths = paths::for_base(&base, "default", uid, true).expect("准备隔离路径");
        let error = session::client_with_paths(&paths, "toggle").expect_err("无会话应失败");
        assert!(error.contains("没有运行中的 Runba 会话"), "{error}");
        let _ = std::fs::remove_dir_all(base);
    }
}
