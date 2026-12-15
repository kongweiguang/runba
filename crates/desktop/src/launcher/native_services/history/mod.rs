// @author kongweiguang

//! P20k 剪贴板历史桌面原生后端。
//!
//! 本目录实现 P20h 冻结端口的生产适配器：系统事件源、系统凭据保护与认证加密、
//! 受控自动粘贴。构造、关闭和普通搜索不会读取剪贴板或发送输入；事件源只在 P20h
//! 用户单独授权启用后启动，P20h 停用/撤权/关闭时同步停止，睡眠/唤醒事件由服务层
//! 复核授权。Win32 FFI、Linux X11 选择事件与 macOS Pasteboard 调用都位于独立辅助
//! crate `native/`，桌面主 crate 继续保持 `#![forbid(unsafe_code)]`。
//!
//! 自动粘贴额外要求桌面运行时在启动器取得前台前调用
//! [`capture_previous_paste_target`] 捕获原前台目标，并在真正发送按键前通过
//! [`PasteHandoffQueue`] 请求主线程隐藏启动器、等待窗口移除并复核原目标仍是当前
//! 明确前台；未捕获、目标失效、前台切换、超时或取消时返回错误并退回复制，不向
//! 不确定窗口投递。`LauncherRuntime` 在主线程负责显示前捕获、隐藏后跨 tick 复核、
//! 回执与失败恢复，本模块提供原子面、交接队列与可独立测试的主线程协调器。
//!
//! 接入前先读 [P20 宿主契约](../../../../../../docs/P20.md)；桌面组合根只在
//! `Development`/`Production` 注入 [`system_history_config_with_handoff`]，
//! `StorageEnvironment::Test` 与 CLI 隔离环境继续使用
//! `ClipboardHistoryHostConfig::default()` 的显式拒绝端口。

mod auto_paste;
mod event_source;
mod handoff;
mod key_service;

use std::sync::Arc;

use runba_clipboard_native::InteractiveTarget;
use runba_plugin_host::{ClipboardHistoryHostConfig, SystemClipboardHistoryClock};

// 主线程 `LauncherRuntime`、自动粘贴后端与测试共用的交接端口与取消原因。
#[cfg(test)]
pub(crate) use handoff::REJECT_CANCELLED;
pub use handoff::{PasteHandoff, PasteHandoffQueue};
pub(crate) use handoff::{PasteHandoffController, PasteHandoffHost};

use auto_paste::NativeClipboardAutoPasteBackend;
use event_source::NativeClipboardHistoryEventSource;
use key_service::NativeClipboardHistoryKeyService;

/// 单条文本历史最大字符数，与 P20h `MAX_TEXT_CHARS` 和 v1 payload 上限保持一致。
const MAX_TEXT_CHARS: usize = 65_536;
/// 单条图片最大压缩字节数，与 P17k 剪贴板图片写入上限和 P20h 保持一致。
const MAX_IMAGE_BYTES: usize = 16 * 1024 * 1024;
/// 图片最大边长；超过即跳过，防止解码和转码耗尽宿主内存。
const MAX_IMAGE_DIMENSION: u32 = 8_192;
/// 解码后 RGBA 最大字节数；与 P17k 图片解码分配上限保持一致。
const MAX_IMAGE_RGBA_BYTES: usize = 128 * 1024 * 1024;
/// 单次文件列表最大条目数，防止恶意/极端剪贴板内容放大元数据。
const MAX_FILES: usize = 100;
/// 单个文件路径允许的最大 UTF-16 长度，防止异常长路径占满内存。
const MAX_PATH_UTF16: usize = 32_768;
/// 单次文件列表元数据总大小上限，与 P20h 配置允许的 `maxBytes` 最大范围一致。
const MAX_FILES_TOTAL_BYTES: u64 = 1024 * 1024 * 1024;

/// 构造生产桌面剪贴板历史端口配置。
///
/// 只允许在非隔离存储环境注入：事件源构造不启动监听，密钥服务构造不访问凭据库，
/// 自动粘贴构造不查询前台窗口或发送按键；真正的系统动作仍由 P20h 授权状态驱动。
/// Windows 使用原前台捕获目标，Linux X11 与 macOS 使用受控事件源；Wayland 或无
/// 可用显示服务在启用时明确返回 unsupported 并回滚配置。测试通过
/// `ClipboardHistoryHostConfig::default()` 或各适配器的 `with_*` 替身注入。
pub fn system_history_config() -> ClipboardHistoryHostConfig {
    ClipboardHistoryHostConfig {
        event_source: Arc::new(NativeClipboardHistoryEventSource::new()),
        key_service: Arc::new(NativeClipboardHistoryKeyService::new()),
        auto_paste: Arc::new(NativeClipboardAutoPasteBackend::new()),
        clock: Arc::new(SystemClipboardHistoryClock),
    }
}

/// 构造注入主线程安全交接队列的生产桌面剪贴板历史配置。
///
/// 交接队列由 `LivePlugins` 持有并注入主循环唤醒回调；自动粘贴在拿到主线程
/// “已隐藏且目标前台匹配”的回执前绝不发送按键。构造阶段同样不查询前台或启动监听。
pub fn system_history_config_with_handoff(
    handoff: Arc<dyn PasteHandoff>,
) -> ClipboardHistoryHostConfig {
    ClipboardHistoryHostConfig {
        event_source: Arc::new(NativeClipboardHistoryEventSource::new()),
        key_service: Arc::new(NativeClipboardHistoryKeyService::new()),
        auto_paste: Arc::new(NativeClipboardAutoPasteBackend::with_handoff(handoff)),
        clock: Arc::new(SystemClipboardHistoryClock),
    }
}

/// 供桌面运行时在启动器取得前台前捕获原交互窗口目标。
///
/// 运行时在主线程显示启动器前调用；未捕获或捕获到自身/桌面壳时保持不可用并退回复制，
/// 禁止向不确定窗口投递。
pub fn capture_previous_paste_target() -> bool {
    auto_paste::capture_previous_paste_target()
}

/// 清除宿主捕获的原前台目标，避免启动器隐藏或退出后复用过期窗口。
pub fn clear_previous_paste_target() {
    auto_paste::clear_previous_paste_target();
}

/// 只读复核目标仍是明确的交互窗口；供主线程隐藏后复核使用，不发送输入。
pub fn paste_target_is_valid(target: InteractiveTarget) -> bool {
    auto_paste::paste_target_is_valid(target)
}

/// 只读复核目标就是当前明确前台窗口；主线程仅在返回 true 时确认交接回执。
pub fn paste_target_is_foreground(target: InteractiveTarget) -> bool {
    auto_paste::paste_target_is_foreground(target)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 系统配置构造只装配惰性适配器，不启动监听、密钥访问或前台输入。
    #[test]
    fn system_config_constructs_without_io() {
        let config = system_history_config();
        let debug = format!("{config:?}");
        assert!(debug.contains("ClipboardHistoryHostConfig"));
    }

    /// 注入交接队列只装配惰性适配器；未捕获目标时自动粘贴保持不可用，不触碰真实前台。
    #[test]
    fn system_config_with_handoff_is_lazy_and_denies_without_captured_target() {
        let config = system_history_config_with_handoff(Arc::new(PasteHandoffQueue::new()));
        let debug = format!("{config:?}");
        assert!(debug.contains("ClipboardHistoryHostConfig"));
        assert!(!config.auto_paste.available());
    }
}
