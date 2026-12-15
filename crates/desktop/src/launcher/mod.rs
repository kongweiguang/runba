// @author kongweiguang

//! 真实启动器接线：P06 持久化、P07 索引/懒图标、P08 搜索取消与历史、P09 GPUI
//! 主窗口与 P05 平台会话在同一主线程/共享执行器上协作。
//!
//! 模块拆分：`state` 负责持久状态与真实数据转换；`backend` 负责后台任务/事件；
//! `runtime` 负责 GPUI 主线程循环与平台协调；`integration` 为 P12/P13/P16 留下
//! 独立插件接线点，默认不注册任何插件命令。

mod backend;
mod integration;
mod native_services;
mod panel;
mod plugins;
mod resources;
mod runtime;
mod settings_host;
mod state;
mod system;
#[cfg(unix)]
mod unix_platform;
mod update;

pub use integration::{
    HostAction, InstantCallback, NoPlugins, PluginCallCallback, PluginCallResult, PluginCommand,
    PluginIntegration,
};
pub use panel::{PanelHost, PanelOpenOptions};
pub use plugins::LivePlugins;
pub use runtime::{
    LauncherRunOutcome, LauncherRuntime, LauncherShutdown, LauncherStartOptions, LauncherTick,
    run_gui_session, run_gui_session_with_shortcut_priority,
};
pub use settings_host::DesktopSettingsHost;
pub use state::{
    LAUNCHER_SETTINGS_NAMESPACE, LAUNCHER_STATE_KEY, LauncherHistoryEvent, LauncherPersistedState,
    MAX_HISTORY_EVENTS, MAX_PINNED_ITEMS, MAX_RECENT_ITEMS, MAX_SUGGESTED_APPS,
    PERSISTED_STATE_VERSION,
};
pub use system::{DesktopSystemPort, SystemAction, TestSystemPort};
