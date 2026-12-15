// @author kongweiguang

//! 平台会话的共享数据契约、IPC 行协议和 P09 协调接口。
//!
//! 这些类型不依赖 Win32 或 Unix API，桌面 CLI、P09 GPUI 适配器和平台实现
//! 都只通过这里交换状态、请求和通知；保持纯数据可避免界面层直接触碰平台句柄。

use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::open_file::{
    decode_open_file_path, encode_open_file_path, validate_open_file_path_text,
};
use crate::placement::{DEFAULT_LOGICAL_HEIGHT, DEFAULT_LOGICAL_WIDTH, Rect, WindowPlacement};

/// 默认实例配置名；正式、开发和测试通过 profile 隔离单实例、命名管道和状态查询。
pub const DEFAULT_PROFILE: &str = "default";
/// 界面设计约定的默认全局快捷键。
pub const DEFAULT_SHORTCUT: &str = "Alt+Space";

/// 平台会话启动配置；P09 可覆盖逻辑尺寸并传入产品版本，平台不读取配置文件。
#[derive(Debug, Clone, PartialEq)]
pub struct SessionConfig {
    pub profile: String,
    pub shortcut: String,
    pub show_on_start: bool,
    pub logical_width: f64,
    pub logical_height: f64,
    pub product_version: String,
}

impl SessionConfig {
    /// 使用给定 profile 与快捷键构造会话配置，其余字段取设计默认值。
    pub fn new(profile: impl Into<String>, shortcut: impl Into<String>) -> Self {
        Self {
            profile: profile.into(),
            shortcut: shortcut.into(),
            show_on_start: true,
            logical_width: DEFAULT_LOGICAL_WIDTH,
            logical_height: DEFAULT_LOGICAL_HEIGHT,
            product_version: env!("CARGO_PKG_VERSION").to_owned(),
        }
    }

    /// 校验所有字段后再进入平台初始化；在获取单实例锁和注册热键前失败，避免半初始化状态。
    pub fn validate(&self) -> Result<(), String> {
        validate_profile(&self.profile)?;
        let shortcut = crate::shortcut::Shortcut::parse(&self.shortcut)?;
        if shortcut.is_reserved() {
            return Err(format!(
                "快捷键 `{}` 被系统保留，请改用其他组合",
                shortcut.normalized()
            ));
        }
        if !self.logical_width.is_finite()
            || !self.logical_height.is_finite()
            || !(200.0..=4096.0).contains(&self.logical_width)
            || !(120.0..=4096.0).contains(&self.logical_height)
        {
            return Err("窗口逻辑尺寸必须在有限范围 200–4096 × 120–4096 内".to_owned());
        }
        if self.product_version.trim().is_empty() {
            return Err("产品版本号不能为空".to_owned());
        }
        Ok(())
    }
}

impl Default for SessionConfig {
    /// 默认配置供 `run_session` 和无 UI 测试使用，保持与正式入口一致的键值。
    fn default() -> Self {
        Self::new(DEFAULT_PROFILE, DEFAULT_SHORTCUT)
    }
}

/// 校验 profile 只含可安全嵌入命名对象的名字的字符。
///
/// 不自动修剪空白，防止调用方以为 `" dev "` 与 `"dev"` 共享实例；长度上限避免
/// 超长命名对象和日志噪音。profile 只影响实例隔离，不是文件路径。
pub fn validate_profile(profile: &str) -> Result<(), String> {
    if profile.is_empty() {
        return Err("profile 不能为空".to_owned());
    }
    if profile.len() > 64 {
        return Err("profile 长度不能超过 64 字节".to_owned());
    }
    if !profile
        .chars()
        .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '.' | '_' | '-'))
    {
        return Err(format!(
            "profile `{profile}` 只允许 ASCII 字母、数字、点、下划线和连字符"
        ));
    }
    Ok(())
}

/// 用固定 FNV-1a 64 生成 profile 的稳定短键，供 Win32 互斥量/管道名使用。
///
/// 不引入密码学哈希依赖；这里只用于避免把任意 profile 拼入内核对象名，碰撞由
/// 互斥量/管道实际打开结果兜底，不承担安全认证职责。
pub fn profile_key(profile: &str) -> String {
    let mut hash: u64 = 0xcbf29ce484222325;
    for byte in b"runba-profile:".iter().chain(profile.as_bytes()) {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x100000001b3);
    }
    format!("{hash:016x}")
}

/// 会话启动后 IPC 可识别的请求集合；`rebind` 携带待切换的快捷键原文。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SessionRequest {
    Ping,
    Status,
    Show,
    Hide,
    Toggle,
    Quit,
    Rebind(String),
    /// 打开单个本地 `.runba` 插件包并进入预检/确认；路径以十六进制编码传输。
    OpenFile(PathBuf),
}

impl SessionRequest {
    /// 构造已通过词法校验的打开插件包请求；实际文件存在性由客户端和接收端分别复核。
    pub fn open_file(path: impl AsRef<std::path::Path>) -> Result<Self, String> {
        let path = validate_open_file_path_text(path.as_ref())?;
        Ok(Self::OpenFile(path))
    }

    /// 把请求编码成单行文本；参数不经过 shell，换行被拒绝以保证一条连接一个请求。
    pub fn to_line(&self) -> String {
        match self {
            Self::Ping => "ping".to_owned(),
            Self::Status => "status".to_owned(),
            Self::Show => "show".to_owned(),
            Self::Hide => "hide".to_owned(),
            Self::Toggle => "toggle".to_owned(),
            Self::Quit => "quit".to_owned(),
            Self::Rebind(shortcut) => format!("rebind {shortcut}"),
            Self::OpenFile(path) => match encode_open_file_path(path) {
                Ok(encoded) => format!("open-file {encoded}"),
                Err(_) => "open-file invalid".to_owned(),
            },
        }
    }

    /// 解析本地受信客户端发来的单行请求；未知命令和多余字段一律拒绝，避免模糊路由。
    pub fn parse_line(line: &str) -> Result<Self, String> {
        let line = line.trim_end_matches(['\r', '\n']);
        let trimmed = line.trim();
        if trimmed.is_empty() {
            return Err("IPC 请求为空".to_owned());
        }
        if trimmed.contains('\n') || trimmed.contains('\r') {
            return Err("IPC 请求含换行符".to_owned());
        }
        let mut parts = trimmed.splitn(2, char::is_whitespace);
        let command = parts.next().unwrap_or_default();
        let rest = parts.next().map(str::trim).unwrap_or_default();
        match command {
            "ping" => {
                if rest.is_empty() {
                    Ok(Self::Ping)
                } else {
                    Err("ping 不接受参数".to_owned())
                }
            }
            "status" => {
                if rest.is_empty() {
                    Ok(Self::Status)
                } else {
                    Err("status 不接受参数".to_owned())
                }
            }
            "show" => {
                if rest.is_empty() {
                    Ok(Self::Show)
                } else {
                    Err("show 不接受参数".to_owned())
                }
            }
            "hide" => {
                if rest.is_empty() {
                    Ok(Self::Hide)
                } else {
                    Err("hide 不接受参数".to_owned())
                }
            }
            "toggle" => {
                if rest.is_empty() {
                    Ok(Self::Toggle)
                } else {
                    Err("toggle 不接受参数".to_owned())
                }
            }
            "quit" => {
                if rest.is_empty() {
                    Ok(Self::Quit)
                } else {
                    Err("quit 不接受参数".to_owned())
                }
            }
            "rebind" => {
                if rest.is_empty() {
                    Err("rebind 需要提供快捷键，例如 `rebind Ctrl+Alt+Space`".to_owned())
                } else {
                    Ok(Self::Rebind(rest.to_owned()))
                }
            }
            "open-file" => {
                if rest.is_empty() {
                    Err("open-file 需要提供插件包路径".to_owned())
                } else {
                    Ok(Self::OpenFile(decode_open_file_path(rest)?))
                }
            }
            other => Err(format!("未知 IPC 命令 `{other}`")),
        }
    }
}

/// 单条 IPC 响应；成功时可带最新状态，失败时保留面向用户的原因文本。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionResponse {
    pub ok: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub status: Option<SessionStatus>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

impl SessionResponse {
    /// 成功响应必须携带可回读状态，避免客户端只凭布尔值猜测切换结果。
    pub fn ok(status: SessionStatus) -> Self {
        Self {
            ok: true,
            status: Some(status),
            error: None,
        }
    }

    /// 失败响应只带错误原因，不伪造状态字段。
    pub fn error(message: impl Into<String>) -> Self {
        Self {
            ok: false,
            status: None,
            error: Some(message.into()),
        }
    }

    /// 编码为无换行的单行 JSON，适配逐行读取的命名管道协议。
    pub fn to_json_line(&self) -> Result<String, String> {
        serde_json::to_string(self).map_err(|error| format!("序列化 IPC 响应失败：{error}"))
    }

    /// 解析客户端收到的一行 JSON；拒绝空行和损坏响应，避免把错误响应误判成功。
    pub fn from_json_line(line: &str) -> Result<Self, String> {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            return Err("IPC 响应为空".to_owned());
        }
        serde_json::from_str(trimmed).map_err(|error| format!("解析 IPC 响应失败：{error}"))
    }
}

/// 全局热键状态枚举；值使用小写稳定串，P09 与外部脚本按此展示。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum HotkeyState {
    Active,
    Conflict,
    Unavailable,
    Inactive,
}

/// 热键注册结果与冲突恢复信息；冲突时 `suggestions` 提供可改键候选，
/// `fallback_entries` 由会话状态统一提供，保证托盘或 IPC 入口不被隐藏。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HotkeyStatus {
    pub requested: String,
    pub active: Option<String>,
    pub state: HotkeyState,
    pub reason: Option<String>,
    pub suggestions: Vec<String>,
}

impl HotkeyStatus {
    /// 初始未注册状态；用于启动阶段和重建状态快照，避免缺字段导致界面误判。
    pub fn inactive(requested: impl Into<String>) -> Self {
        Self {
            requested: requested.into(),
            active: None,
            state: HotkeyState::Inactive,
            reason: None,
            suggestions: Vec::new(),
        }
    }

    /// 注册成功状态；成功后不再展示旧冲突原因和建议。
    pub fn active(shortcut: impl Into<String>) -> Self {
        let shortcut = shortcut.into();
        Self {
            requested: shortcut.clone(),
            active: Some(shortcut),
            state: HotkeyState::Active,
            reason: None,
            suggestions: Vec::new(),
        }
    }
}

/// 托盘注册结果；私有桌面没有 Explorer 托盘时记录不可用原因，但会话继续运行。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TrayStatus {
    pub available: bool,
    pub reason: Option<String>,
}

impl TrayStatus {
    /// 托盘尚未尝试或已退出时的默认不可用状态。
    pub fn unavailable(reason: impl Into<String>) -> Self {
        Self {
            available: false,
            reason: Some(reason.into()),
        }
    }
}

/// 焦点恢复结果；只暴露是否尝试/成功和原因，不把窗口句柄发送到 IPC。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FocusRestoreRecord {
    pub attempted: bool,
    pub restored: bool,
    pub reason: Option<String>,
}

/// 退出清理实际观测结果，供测试和诊断确认每项系统资源是否被回收。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct CleanupReport {
    pub hotkey_unregistered: bool,
    pub tray_removed: bool,
    pub ui_closed: bool,
    pub host_window_destroyed: bool,
    pub ipc_stopped: bool,
    pub mutex_released: bool,
    pub focus_restored: Option<FocusRestoreRecord>,
}

/// 会话状态快照；IPC `status`、P09 界面和测试共用同一结构。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionStatus {
    pub running: bool,
    pub pid: u32,
    pub profile: String,
    pub version: String,
    pub visible: bool,
    pub shortcut: HotkeyStatus,
    pub tray: TrayStatus,
    pub fallback_entries: Vec<String>,
    pub last_placement: Option<WindowPlacement>,
    pub visible_rect: Option<Rect>,
    pub last_focus_restore: Option<FocusRestoreRecord>,
}

impl SessionStatus {
    /// 生成固定顺序的备用入口列表，冲突或托盘不可用时 UI 仍能引导用户唤出或退出。
    pub fn fallback_entries() -> Vec<String> {
        vec![
            "托盘菜单".to_owned(),
            "runba toggle".to_owned(),
            "runba rebind <快捷键>".to_owned(),
        ]
    }
}

/// 平台向上层 UI 发出的通知；P09 据此展示冲突改键提示或状态变化，不直接操作 Win32。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SessionNotice {
    HotkeyActive {
        shortcut: String,
    },
    HotkeyConflict {
        requested: String,
        reason: String,
        suggestions: Vec<String>,
        fallback_entries: Vec<String>,
    },
    HotkeyUnavailable {
        requested: String,
        reason: String,
        fallback_entries: Vec<String>,
    },
    TrayUnavailable {
        reason: String,
    },
}

/// P09 GPUI 挂载平台协调接口。
///
/// 实现方负责真实窗口的显示、隐藏、位置应用和通知呈现；平台只调用这些方法，
/// 不依赖 GPUI 类型，所以 P05 外壳、测试替身和后续 GPUI 窗口可共用同一会话逻辑。
pub trait LauncherUi {
    /// 显示并聚焦窗口；平台已在调用前捕获先前前台窗口，用于隐藏时恢复。
    fn show(&self, placement: &WindowPlacement) -> Result<(), String>;

    /// 隐藏窗口但不销毁；平台随后负责把焦点还给先前窗口。
    fn hide(&self) -> Result<(), String>;

    /// 屏幕布局或缩放变化时只更新位置/尺寸，不主动抢焦点。
    fn relocate(&self, placement: &WindowPlacement) -> Result<(), String>;

    /// 查询真实窗口可见性，状态报告不依赖平台侧的猜测值。
    fn is_visible(&self) -> bool;

    /// 返回当前可见窗口的物理矩形；测试可由此核对实际窗口没有越出工作区。
    fn visible_rect(&self) -> Option<Rect> {
        None
    }

    /// 接收热键/托盘状态通知；实现方应尽快返回，不能阻塞平台泵消息。
    fn on_notice(&self, _notice: &SessionNotice) {}

    /// 会话退出时释放窗口资源；必须幂等，平台可能因错误路径再次调用。
    fn close(&self) {}
}

/// 平台启动结果：真正运行到退出，或单实例检测到已有进程后把显示请求转发过去。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StartOutcome {
    Ran {
        status: SessionStatus,
        cleanup: CleanupReport,
    },
    Forwarded {
        status: SessionStatus,
    },
}

/// 客户端请求错误；区分“没有运行实例”和传输/协议错误，便于 `quit` 幂等而 `toggle` 报错。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RequestError {
    NotRunning,
    InvalidArgument(String),
    Transport(String),
    Protocol(String),
    Rejected(String),
}

impl std::fmt::Display for RequestError {
    /// 输出中文原因并保留底层细节，CLI 直接展示而不吞掉管道/协议故障。
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NotRunning => formatter.write_str("没有找到运行中的 Runba 实例"),
            Self::InvalidArgument(message) => write!(formatter, "请求参数无效：{message}"),
            Self::Transport(message) => write!(formatter, "与 Runba 实例通信失败：{message}"),
            Self::Protocol(message) => write!(formatter, "Runba 实例返回了无效响应：{message}"),
            Self::Rejected(message) => write!(formatter, "Runba 实例拒绝了请求：{message}"),
        }
    }
}

impl std::error::Error for RequestError {}

#[cfg(test)]
mod tests {
    use super::*;

    /// profile 校验和稳定键必须可复现，并拒绝可能影响命名对象或日志的字符。
    #[test]
    fn profile_validation_and_stable_keys() {
        assert!(validate_profile("default").is_ok());
        assert!(validate_profile("dev_test-1.0").is_ok());
        for bad in ["", " dev", "a b", "a/b", "中文", "a\n"] {
            assert!(validate_profile(bad).is_err(), "应拒绝 {bad:?}");
        }
        let long = "a".repeat(65);
        assert!(validate_profile(&long).is_err());
        assert_eq!(profile_key("default"), profile_key("default"));
        assert_ne!(profile_key("default"), profile_key("test"));
        assert_eq!(profile_key("default").len(), 16);
        assert!(
            profile_key("default")
                .chars()
                .all(|ch| ch.is_ascii_hexdigit())
        );
    }

    /// 请求编解码必须一一对应，非法命令与多余参数不能静默通过。
    #[test]
    fn request_lines_roundtrip_and_reject_invalid() {
        let open_path = if cfg!(windows) {
            r"C:\tmp\中文 空格.runba"
        } else {
            "/tmp/中文 空格.runba"
        };
        for request in [
            SessionRequest::Ping,
            SessionRequest::Status,
            SessionRequest::Show,
            SessionRequest::Hide,
            SessionRequest::Toggle,
            SessionRequest::Quit,
            SessionRequest::Rebind("Ctrl+Alt+Space".to_owned()),
            SessionRequest::open_file(open_path).expect("合法打开路径"),
        ] {
            let line = request.to_line();
            assert_eq!(SessionRequest::parse_line(&line).unwrap(), request);
        }
        for bad in [
            "",
            " ",
            "status extra",
            "quit now",
            "rebind",
            "rebind   ",
            "unknown",
            "toggle\nquit",
            "open-file",
            "open-file ",
            "open-file invalid",
            "open-file 00",
        ] {
            assert!(SessionRequest::parse_line(bad).is_err(), "应拒绝 {bad:?}");
        }
    }

    /// 响应 JSON 必须单行且区分成功/失败，损坏响应不得被当作成功。
    #[test]
    fn response_serde_roundtrip() {
        let mut config = SessionConfig::default();
        assert!(config.validate().is_ok());
        config.shortcut = "Win+L".to_owned();
        assert!(config.validate().is_err());
        let status = SessionStatus {
            running: true,
            pid: 1234,
            profile: "default".to_owned(),
            version: "1.0.0".to_owned(),
            visible: false,
            shortcut: HotkeyStatus::inactive("Alt+Space"),
            tray: TrayStatus::unavailable("无托盘"),
            fallback_entries: SessionStatus::fallback_entries(),
            last_placement: None,
            visible_rect: None,
            last_focus_restore: None,
        };
        let response = SessionResponse::ok(status);
        let line = response.to_json_line().unwrap();
        assert!(!line.contains('\n'));
        assert_eq!(SessionResponse::from_json_line(&line).unwrap(), response);
        let failed = SessionResponse::error("原因");
        assert!(!failed.ok);
        assert!(SessionResponse::from_json_line("not-json").is_err());
        assert!(SessionResponse::from_json_line("").is_err());
    }

    /// 备用入口列表必须包含托盘和 IPC toggle，确保冲突时存在可用恢复路径。
    #[test]
    fn fallback_entries_cover_tray_and_ipc() {
        let entries = SessionStatus::fallback_entries();
        assert!(entries.iter().any(|item| item == "托盘菜单"));
        assert!(entries.iter().any(|item| item == "runba toggle"));
    }
}
