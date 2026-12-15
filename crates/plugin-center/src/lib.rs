// @author kongweiguang

//! Runba P16 插件中心：签名市场、离线缓存、安装确认、进度取消与独立 GPUI 窗口。
//!
//! 本 crate 只消费 P15 市场签名快照与 P11 安装事务：网络与解包都在阻塞线程完成，
//! UI 线程只渲染状态并转发用户意图。正式站点与公钥只在编译期由
//! `RUNBA_MARKET_URL` / `RUNBA_MARKET_PUBLIC_KEY` 成对内置，未配置时本地导入仍可用
//! 并明确提示；测试与验收通过 `MarketConfig::isolated_snapshot` 显式使用隔离快照，
//! 或注入本地临时 HTTPS 站点验证，均不能把测试信任写入正式默认配置。

#![forbid(unsafe_code)]

pub mod backend;
pub mod controller;
mod isolated_snapshot;
pub mod market;
pub mod model;
#[cfg(test)]
mod production_config;
pub mod theme;
pub mod view;
pub mod window;

pub use backend::{
    CenterError, InitialData, InstallMode, MarketStatusView, PluginCenterBackend,
    PluginCenterOptions, PreparedInstall, RefreshOutcome,
};
pub use controller::{
    CategoryInfo, LocalImportDispatchOutcome, LocalImportQueueOutcome, ManagementAction, NavCounts,
    PluginCenterController,
};
pub use market::{
    FetchError, FetchErrorKind, FetchOptions, HttpTransport, MarketConfig, MarketSourceKind,
    MarketTransport, ProductionMarket, ProductionMarketTrust, production_keyring,
    production_market_base_url, production_market_key_fingerprint, production_market_key_id_hex,
    production_market_trust,
};
pub use model::{
    CenterTab, ClearDataConfirmation, InstallStatus, JobKind, JobView, MAX_QUEUED_LOCAL_IMPORTS,
    Notice, NoticeAction, NoticeKind, PluginCenterEvent, PluginCenterState, PluginEntryView,
    QueuedLocalImport, RetentionEntry,
};
pub use theme::CenterTheme;
pub use view::{
    ACTION_BUTTON_HEIGHT, CLEAR_DATA_MODAL_HEIGHT, CLEAR_DATA_MODAL_WIDTH, DETAIL_ACTIONS_TOP,
    DETAIL_HERO_HEIGHT, DETAIL_PAD, LIST_HEAD_HEIGHT, LIST_ROW_HEIGHT, LIST_WIDTH,
    MODAL_FOOTER_PAD, MODAL_HEIGHT, MODAL_WIDTH, NAV_WIDTH, PluginCenterView,
    PluginCenterViewOptions, STATUS_BAR_HEIGHT, TOAST_HEIGHT, TOAST_MARGIN, TOAST_WIDTH,
    TOPBAR_HEIGHT,
};
pub use window::{open_plugin_center_window, plugin_center_window_options};

/// 验收示例与报告标记的 crate 版本。
pub const CRATE_VERSION: &str = env!("CARGO_PKG_VERSION");
