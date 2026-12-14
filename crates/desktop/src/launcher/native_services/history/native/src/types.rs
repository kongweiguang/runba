// @author kongweiguang

//! 平台驱动与桌面历史服务之间的安全数据契约。
//!
//! 这些类型只承载受控快照，不包含窗口句柄所有权、插件权限或系统路径日志；
//! 所有字段都有明确上限，防止异常剪贴板数据在跨层传递时放大内存占用。

/// 平台驱动失败分类；映射到 v1 错误码，不携带剪贴板正文或系统路径。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NativeErrorKind {
    Unsupported,
    Unavailable,
    ResourceLimit,
}

/// 平台驱动错误；消息必须是稳定的通用原因，不得包含用户内容、文件路径或密钥。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NativeError {
    pub kind: NativeErrorKind,
    pub message: String,
}

impl NativeError {
    /// 构造带分类的干净错误，供上层统一映射为 v1 `unsupported`/`unavailable`。
    pub fn new(kind: NativeErrorKind, message: impl Into<String>) -> Self {
        Self {
            kind,
            message: message.into(),
        }
    }

    /// 构造当前平台明确不支持的错误，避免调用方把未实现能力当成已授权成功。
    pub fn unsupported(message: impl Into<String>) -> Self {
        Self::new(NativeErrorKind::Unsupported, message)
    }

    /// 构造系统暂不可用错误；不附带原始 Win32 错误文本，防止泄露环境细节。
    pub fn unavailable(message: impl Into<String>) -> Self {
        Self::new(NativeErrorKind::Unavailable, message)
    }
}

/// 采集上限；与 P20h 历史服务及界面配置范围保持一致，驱动层先拒绝超限内容，
/// 避免把超大正文或图片解码进宿主进程后再由服务层丢弃。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MonitorConfig {
    pub max_text_chars: usize,
    pub max_image_bytes: usize,
    pub max_image_dimension: u32,
    pub max_image_rgba_bytes: usize,
    pub max_files: usize,
    pub max_path_utf16: usize,
    pub max_files_total_bytes: u64,
}

impl Default for MonitorConfig {
    /// 默认值与 P20h 单条文本/图片上限及 P20 配置最大容量保持一致。
    fn default() -> Self {
        Self {
            max_text_chars: 65_536,
            max_image_bytes: 16 * 1024 * 1024,
            max_image_dimension: 8_192,
            max_image_rgba_bytes: 128 * 1024 * 1024,
            max_files: 100,
            max_path_utf16: 32_768,
            max_files_total_bytes: 1024 * 1024 * 1024,
        }
    }
}

/// 从系统剪贴板文件列表捕获的单个条目。
///
/// `path` 只供宿主内部把条目重新写回系统剪贴板；插件协议和历史列表只使用
/// `name`。文件大小来自只读元数据，不读取文件内容。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CapturedFile {
    pub name: String,
    pub path: std::path::PathBuf,
    pub size_bytes: u64,
}

/// 一次剪贴板变化的安全快照；图片以 PNG 字节或未压缩 RGBA 表达，由桌面安全层
/// 校验并编码为 PNG 后交给 P20h 服务。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CapturedContent {
    Text(String),
    Png {
        bytes: Vec<u8>,
    },
    Rgba {
        width: u32,
        height: u32,
        pixels: Vec<u8>,
    },
    Files(Vec<CapturedFile>),
}

/// 平台层观察到的一次剪贴板变化。
///
/// `sensitive=true` 时 `content` 必须为 `None`：一旦识别到排除格式，驱动在读取
/// 正文前就停止采集，避免把密码管理器内容复制进宿主内存。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NativeClipboardEvent {
    pub content: Option<CapturedContent>,
    pub source_app: Option<String>,
    pub sensitive: bool,
}

/// 系统电源事件；桌面层原样转发给 P20h，由服务层决定是否仍具授权。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NativePowerEvent {
    Suspend,
    Resume,
}

/// 平台驱动上报给桌面适配层的事件联合体。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MonitorEvent {
    Clipboard(NativeClipboardEvent),
    Power(NativePowerEvent),
}

/// 自动粘贴前捕获的明确前台交互目标。
///
/// 字段只用于再次核对目标未变化，不跨进程写入或回显；目标进程必须是当前用户
/// 交互桌面上的其他进程，不能是 Runba 自身或桌面壳窗口。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct InteractiveTarget {
    pub window: isize,
    pub process_id: u32,
    pub thread_id: u32,
}
