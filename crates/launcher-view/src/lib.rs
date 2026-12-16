// @author kongweiguang

//! Runba P09 主窗口视图库：`runba-launcher-view`。
//!
//! 本 crate 提供独立可运行的 GPUI 原生启动器界面与纯 Rust 状态机，供 P10 接入真实数据与动作执行，
//! 并通过 `adapter` 模块适配 P05 的 `LauncherUi`。视图不读取应用索引、插件目录或系统剪贴板，
//! 不启动进程、不联网；所有可执行意图通过 `LauncherEvent` 交给宿主。
//!
//! 主要入口：
//! - [`LauncherController`]：无 GPUI 依赖的状态机与布局计算，可直接在单元测试中驱动；
//! - [`LauncherView`]：GPUI 实体，绘制图标网格、搜索、菜单、上下文标签与错误卡，接入输入法；
//! - [`LauncherData`]、[`SearchOutcome`]、[`LauncherEvent`]：宿主数据与事件契约；
//! - [`sample`]：只在演示和测试使用的原型样例与 P03 v1 契约 `k` 搜索样本；
//! - [`adapter`]：P05 `LauncherUi` 非阻塞桥接与 GPUI 窗口驱动。

#![deny(unsafe_code)]

pub mod adapter;
pub mod controller;
pub mod host_ui;
pub mod icons;
pub mod layout;
pub mod model;
#[allow(unsafe_code)]
pub mod platform_glass;
pub mod sample;
pub mod theme;
pub mod view;
pub mod window;

pub use controller::{
    GroupKind, KeyChord, LauncherController, LauncherLayout, LauncherOptions, MoveDirection, RectF,
    TextField,
};
pub use host_ui::{
    HostUiSession, HostUiUpdate, MAX_HOST_UI_UPDATES, begin_host_ui_session, clear_host_ui_updates,
    end_host_ui_session, is_host_ui_session_active, pending_host_ui_count, push_host_ui_update,
    take_host_ui_updates,
};
pub use model::{
    ActionFeedback, BrandMenuAction, ContextKind, FeedbackAction, FeedbackKind, IconSpec,
    InstantResult, ItemKind, ItemMenuAction, ItemSource, LaunchError, LauncherContext,
    LauncherData, LauncherEvent, LauncherItem, MAX_ALIAS_BYTES, PanelState, SearchHit,
    SearchOutcome, TextHighlight, UpdateCheckState, normalize_alias_input,
};
pub use theme::{LanguageKind, ThemeKind, ThemePalette};
pub use view::{FrameInfo, FrameObserver, LauncherView};
pub use window::wait_for_window_frame;

/// P09 视图版本号，用于验收报告与截图清单标注。
pub const CRATE_VERSION: &str = env!("CARGO_PKG_VERSION");
