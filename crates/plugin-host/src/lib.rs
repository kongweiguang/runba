// @author kongweiguang

//! P14 宿主安装桥与桌面可复用宿主引擎（`runba-plugin-host`）。
//!
//! 本 crate 组合 P11 `PluginManager`、P12 `ScriptRuntime` 与 P13 `NshRuntime`：
//! - [`PluginHostEngine`] 在系统临时隔离根下打开真实 P11 管理器，并以组合生命周期
//!   同时接入脚本与 NSH 运行时，负责预检/显式确认/首次健康/失败回滚回执、命令路由与停止；
//! - [`serve_bridge`] 实现 `plugin-bridge --isolated-root <root>` 的 NDJSON 协议；
//! - [`validate_isolated_root`] 与引擎持有的排他文件锁拒绝非系统临时路径与并发写入。
//!
//! 本 crate 不实现第二套安装器或权限系统：所有安装事务、摘要复核、回滚、授权代次与
//! 权限记录均由 P11 管理器负责；脚本执行、即时入口与 NSH 实例分别委托给 P12/P13。
//! 默认不接入真实剪贴板、文件选择器、网络、通知或提权能力。

#![forbid(unsafe_code)]

mod bridge;
mod engine;
mod error;
mod isolated;
mod services;

pub use bridge::{
    BRIDGE_SUBCOMMAND, BridgeErrorBody, BridgeRequest, BridgeResponse, BridgeShutdownResult,
    parse_bridge_args, serve_bridge,
};
pub use engine::{
    CommandRequest, HostCleanupReport, PluginHostConfig, PluginHostEngine, RoutedCommand,
    build_v1_request, new_uuid,
};
pub use error::PluginHostError;
pub use isolated::{IsolatedRoot, IsolationLock, validate_isolated_root};
pub use services::{
    CLIPBOARD_PNG_MAX_BYTES, CLIPBOARD_PNG_MAX_PIXELS, CLIPBOARD_PNG_MAX_SIDE,
    ClipboardAutoPasteBackend, ClipboardBackend, ClipboardFile, ClipboardHistoryClock,
    ClipboardHistoryContent, ClipboardHistoryEvent, ClipboardHistoryEventSink,
    ClipboardHistoryEventSource, ClipboardHistoryHostConfig, ClipboardHistoryImage,
    ClipboardHistoryKeyService, ClipboardHistoryKeyStatus, ClipboardHistoryService, ClipboardImage,
    ClipboardSystemEvent, ConfirmDialog, DeclaredActionOutcome, HostAccessContext,
    HostServiceBindings, HostServiceStack, InteractionBackend, NetworkFetchRequest,
    NetworkFetchResponse, NetworkTransport, NotificationRequest, ResourceBackend, SaveTarget,
    SelectedResource, SystemClipboardHistoryClock, UnavailableClipboardHistoryKeyService,
    UnsupportedClipboardAutoPasteBackend, UnsupportedClipboardBackend,
    UnsupportedClipboardHistoryEventSource, UnsupportedInteractionBackend,
    UnsupportedResourceBackend, UreqNetworkTransport, WindowAction,
};

/// 当前 crate 版本，供验收与诊断记录真实构建产物。
pub const CRATE_VERSION: &str = env!("CARGO_PKG_VERSION");
