// @author kongweiguang

//! Runba P21 设置与个性化（`runba-settings-view`）。
//!
//! 本 crate 提供真实 P06 SQLite 设置仓库、配置校验与应用/回滚、导入导出、热键冲突
//! 记忆与平台端口、目录/命令/网址/模板配置、隐私清理、插件权限与开发者模式、开机
//! 启动端口，以及独立可调整的 GPUI 设置窗口。界面只渲染状态并转发意图，不在 UI
//! 线程执行 SQLite、插件事务或平台操作；通过事件与端口交由桌面组合根接线。
//!
//! 主要接线入口：
//! - [`SettingsService`]：阻塞服务 API，供后台线程调用；含分组事务、导入导出、
//!   隐私清除、真实 P11 权限授权/撤销与数据清理、P06 备份/恢复入口；
//! - [`SettingsHostPort`]/[`MemoryHostPort`]：桌面真实适配器实现应用与回读端口，
//!   内存端口仅用于测试/隔离示例，不修改系统开机项；
//! - [`SettingsView`]/[`SettingsViewEvent`]/[`open_settings_window`]：GPUI 设置窗口，
//!   通过事件通知宿主关闭、应用结果、权限变化与完整数据库恢复请求；
//! - [`SettingsState`]/[`SettingsExport`]：带版本与 SHA-256 摘要的配置模型，不含
//!   插件权限字段，导入无法提升 P11 授权。

#![forbid(unsafe_code)]

pub mod error;
pub mod i18n;
pub mod intent;
pub mod model;
pub mod ports;
pub mod service;
pub mod theme;
pub mod view;
pub mod window;

pub use error::{RollbackStatus, SettingsError, SettingsErrorKind};
pub use i18n::{Lang, resolve_language, tr};
pub use intent::{
    ShortcutSetupRequest, clear_shortcut_setup_requests, has_pending_settings_window_focus_request,
    has_pending_shortcut_setup_requests, request_settings_window_focus, request_shortcut_setup,
    take_settings_window_focus_request, take_shortcut_setup_requests,
};
pub use model::{
    AliasBinding, AppearanceSettings, CommandTarget, CustomAction, CustomEntry, CustomSettings,
    FontSize, GeneralSettings, IconDensity, ItemShortcut, LAUNCHER_STATE_KEY, LanguageSetting,
    MotionSetting, PluginSettings, PrivacySettings, SETTINGS_EXPORT_FORMAT, SETTINGS_KEY,
    SETTINGS_NAMESPACE, SETTINGS_SCHEMA_VERSION, SearchSettings, SectionValue, SettingsExport,
    SettingsSection, SettingsState, ShortcutConflict, ShortcutSettings, ThemeSetting, WindowWidth,
    build_export_json, encode_query_component, expand_command_args, expand_text_template,
    next_custom_entry_id, normalize_command_targets, parse_command_args, parse_export_json,
    search_command_targets, sha256_hex, shortcut_from_key_parts, state_digest, validate_state,
    web_search_url,
};
pub use ports::{
    HostReadback, HostSessionId, MemoryHostPort, PortError, SettingsHostPort, ShortcutReadback,
};
pub use service::{
    AliasSync, ApplyOutcome, ConfigOutcome, ExportedFile, HistoryClearReport, PermissionRowView,
    PluginCommandDebug, PluginDataClearReport, PluginPermissionOutcome, PluginPermissionView,
    SettingsEvent, SettingsHostEffect, SettingsInitial, SettingsService,
    apply_alias_sync_to_settings, block_on_handle, recover_database_with_backup,
    reset_database_preserving, restore_database_backup,
};
pub use view::{
    ADD_BUTTON_WIDTH, BANNER_GAP, BANNER_HEIGHT, BUTTON_HEIGHT, CAPTURE_BUTTON_WIDTH,
    CLEAR_HISTORY_BUTTON_WIDTH, COMMAND_FORM_ACTION_HEIGHT, COMMAND_TAB_GAP, COMMAND_TAB_HEIGHT,
    COMMAND_TAB_WIDTH, CONFIG_BACKUP_HEADER_HEIGHT, CONFIG_BACKUP_LIST_HEADER_HEIGHT,
    CONFIG_BACKUP_ROW_HEIGHT, CONFIG_PATH_INPUT_WIDTH, CONFLICT_CARD_HEIGHT, CONTENT_PAD_X,
    CONTENT_TOP, CommandTab, FieldId, INPUT_HEIGHT, INPUT_WIDTH, ITEM_ID_INPUT_WIDTH,
    ITEM_SHORTCUT_INPUT_WIDTH, LIST_ROW_HEIGHT, NAV_WIDTH, NoticeKind, PAGE_HEADER_HEIGHT,
    PERMISSION_ROW_HEIGHT, PLUGIN_HEADER_HEIGHT, PREVIEW_CARD_HEIGHT, ROW_HEIGHT, ROW_PAD_X,
    SECTION_GAP, SEGMENT_OPTION_WIDTH, SEGMENT_PADDING, SHORTCUT_INPUT_WIDTH, SMALL_BUTTON_WIDTH,
    SUGGESTION_CHIP_WIDTH, SettingsNotice, SettingsPage, SettingsView, SettingsViewEvent,
    SettingsViewOptions, ShortcutCaptureKind, TARGET_PICKER_FOOTER_HEIGHT,
    TARGET_PICKER_HEADER_HEIGHT, TARGET_PICKER_HEIGHT, TARGET_PICKER_ROW_HEIGHT,
    TARGET_PICKER_SEARCH_HEIGHT, TARGET_PICKER_WIDTH, TOGGLE_HEIGHT, TOGGLE_WIDTH, TOPBAR_HEIGHT,
    TargetPickerKind,
};
pub use window::{open_settings_window, settings_window_options};

/// 验收示例与报告标注的 crate 版本。
pub const CRATE_VERSION: &str = env!("CARGO_PKG_VERSION");
