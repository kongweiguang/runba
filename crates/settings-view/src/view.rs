// @author kongweiguang

//! P21 独立 GPUI 设置窗口：左侧分组导航、右侧可滚动设置卡片与实时预览。
//!
//! UI 线程只绘制状态并转发意图；所有持久化、宿主应用、回读、回滚、插件权限和
//! 导入导出都在独立工作线程调用 `SettingsService`，经标准通道回传后再更新实体。
//! 输入框复用 P09 `TextField` 的 UTF-8 边界与输入法组合逻辑，当前活动字段独占
//! GPUI 输入处理器，避免多个输入框同时抢输入法事件。

use std::cell::Cell;
use std::collections::BTreeMap;
use std::ops::Range;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::time::Duration;

use gpui_kit::{
    AnyElement, Bounds, ClickEvent, ClipboardEntry, ClipboardItem, ClipboardReadError, Context,
    ElementInputHandler, EntityInputHandler, EventEmitter, FocusHandle, ImageSource,
    InteractiveElement, IntoElement, KeyDownEvent, MouseButton, MouseDownEvent, ParentElement,
    Pixels, Render, SharedString, StatefulInteractiveElement, Styled, TextAlign, TextRun,
    UTF16Selection, UnderlineStyle, Window, canvas, div, fill, img, linear_color_stop,
    linear_gradient, point, px, rgba,
};
use runba_infrastructure::BackupInfo;
use runba_launcher_view::controller::TextField;
use runba_launcher_view::icons::cached_icon_image;
use runba_launcher_view::theme::ThemePalette;

use crate::error::{RollbackStatus, SettingsError};
use crate::i18n::{Lang, resolve_language, tr};
use crate::intent::{
    ShortcutSetupRequest, has_pending_settings_window_focus_request,
    has_pending_shortcut_setup_requests, take_settings_window_focus_request,
    take_shortcut_setup_requests,
};
use crate::model::{
    AliasBinding, CommandTarget, CustomAction, CustomEntry, FontSize, IconDensity, LanguageSetting,
    MotionSetting, SearchSettings, SettingsSection, SettingsState, ShortcutConflict, ThemeSetting,
    WindowWidth, expand_text_template, normalize_command_targets, parse_command_args,
    search_command_targets, shortcut_from_key_parts, web_search_url,
};
use crate::service::{
    ApplyOutcome, ConfigOutcome, ExportedFile, HistoryClearReport, PluginDataClearReport,
    PluginPermissionOutcome, PluginPermissionView, SettingsEvent, SettingsInitial, SettingsService,
};
use crate::theme::{display_font, mono_font, mono_icon, palette_for, resolve_theme, ui_font};

/// 顶栏高度，与插件中心保持同一视觉节奏。
pub const TOPBAR_HEIGHT: f32 = 58.0;
/// 左侧分组导航宽度。
pub const NAV_WIDTH: f32 = 212.0;
/// 内容区左右内距。
pub const CONTENT_PAD_X: f32 = 28.0;
/// 内容区顶部内距。
pub const CONTENT_TOP: f32 = 20.0;
/// 页面标题/说明固定高度，保证卡片顶部坐标可复现。
pub const PAGE_HEADER_HEIGHT: f32 = 64.0;
/// 卡片之间间距。
pub const SECTION_GAP: f32 = 14.0;
/// 设置行固定高度。
pub const ROW_HEIGHT: f32 = 62.0;
/// 设置行左右内距。
pub const ROW_PAD_X: f32 = 18.0;
/// 分段控件单选项宽度。
pub const SEGMENT_OPTION_WIDTH: f32 = 68.0;
/// 分段控件底槽内距。
pub const SEGMENT_PADDING: f32 = 2.0;
/// 开关宽度/高度。
pub const TOGGLE_WIDTH: f32 = 40.0;
pub const TOGGLE_HEIGHT: f32 = 22.0;
/// 文本输入框高度。
pub const INPUT_HEIGHT: f32 = 32.0;
/// 表单文本输入框宽度。
pub const INPUT_WIDTH: f32 = 360.0;
/// 快捷键改键行输入框宽度。
pub const SHORTCUT_INPUT_WIDTH: f32 = 200.0;
/// 独立快捷键行两个输入框宽度。
pub const ITEM_ID_INPUT_WIDTH: f32 = 220.0;
pub const ITEM_SHORTCUT_INPUT_WIDTH: f32 = 180.0;
/// 常规按钮高度与小按钮宽度。
pub const BUTTON_HEIGHT: f32 = 32.0;
pub const SMALL_BUTTON_WIDTH: f32 = 64.0;
pub const ADD_BUTTON_WIDTH: f32 = 88.0;
/// 自定义命令二级页签尺寸。
pub const COMMAND_TAB_WIDTH: f32 = 84.0;
pub const COMMAND_TAB_HEIGHT: f32 = 30.0;
pub const COMMAND_TAB_GAP: f32 = 6.0;
/// 自定义表单动作行高度。
pub const COMMAND_FORM_ACTION_HEIGHT: f32 = 52.0;
/// 冲突卡片高度与候选按钮宽度。
pub const CONFLICT_CARD_HEIGHT: f32 = 88.0;
pub const SUGGESTION_CHIP_WIDTH: f32 = 150.0;
/// 列表行高度。
pub const LIST_ROW_HEIGHT: f32 = 46.0;
/// 提示条高度与间距。
pub const BANNER_HEIGHT: f32 = 50.0;
pub const BANNER_GAP: f32 = 12.0;
/// 外观预览卡片高度。
pub const PREVIEW_CARD_HEIGHT: f32 = 218.0;
/// 插件卡片标题行与权限行高度。
pub const PLUGIN_HEADER_HEIGHT: f32 = 56.0;
pub const PERMISSION_ROW_HEIGHT: f32 = 60.0;
/// 配置备份列表行高度与备份头部行高度。
pub const CONFIG_BACKUP_HEADER_HEIGHT: f32 = 72.0;
pub const CONFIG_BACKUP_LIST_HEADER_HEIGHT: f32 = 32.0;
pub const CONFIG_BACKUP_ROW_HEIGHT: f32 = 42.0;
/// 导出/导入行输入框宽度（按钮旁）。
pub const CONFIG_PATH_INPUT_WIDTH: f32 = 300.0;
/// 清除历史按钮宽度。
pub const CLEAR_HISTORY_BUTTON_WIDTH: f32 = 96.0;
/// 录入组合键按钮宽度。
pub const CAPTURE_BUTTON_WIDTH: f32 = 64.0;
/// 名称候选选择弹层尺寸与行高；验收点击坐标与此共用。
pub const TARGET_PICKER_WIDTH: f32 = 620.0;
pub const TARGET_PICKER_HEIGHT: f32 = 460.0;
pub const TARGET_PICKER_HEADER_HEIGHT: f32 = 54.0;
pub const TARGET_PICKER_SEARCH_HEIGHT: f32 = 56.0;
pub const TARGET_PICKER_ROW_HEIGHT: f32 = 52.0;
pub const TARGET_PICKER_FOOTER_HEIGHT: f32 = 32.0;
/// 外观预览使用的八个示例图标与名称，全部来自 P09 已验收资产。
const PREVIEW_ITEMS: [(&str, &str); 8] = [
    ("zed", "Zed"),
    ("kerminal", "Kerminal"),
    ("calculator", "计算稿纸"),
    ("chrome", "Chrome"),
    ("vscode", "VS Code"),
    ("wechat", "微信"),
    ("obsidian", "Obsidian"),
    ("notes", "快速笔记"),
];

/// 左侧导航页面；顺序即原型与设置分类顺序。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum SettingsPage {
    General,
    Appearance,
    Shortcuts,
    Search,
    Commands,
    Plugins,
    Privacy,
    Config,
}

impl SettingsPage {
    /// 全部页面按固定顺序排列，导航与测试坐标共用这一份顺序。
    pub const ALL: [Self; 8] = [
        Self::General,
        Self::Appearance,
        Self::Shortcuts,
        Self::Search,
        Self::Commands,
        Self::Plugins,
        Self::Privacy,
        Self::Config,
    ];

    /// 稳定页面键，供事件/诊断引用。
    pub fn as_str(self) -> &'static str {
        match self {
            Self::General => "general",
            Self::Appearance => "appearance",
            Self::Shortcuts => "shortcuts",
            Self::Search => "search",
            Self::Commands => "commands",
            Self::Plugins => "plugins",
            Self::Privacy => "privacy",
            Self::Config => "config",
        }
    }

    /// 导航线性图标名。
    pub fn icon(self) -> &'static str {
        match self {
            Self::General => "settings",
            Self::Appearance => "sliders",
            Self::Shortcuts => "keyboard",
            Self::Search => "search",
            Self::Commands => "command",
            Self::Plugins => "plugin",
            Self::Privacy => "shield",
            Self::Config => "backup",
        }
    }

    /// 导航与页头标题的 i18n 键。
    pub fn title_key(self) -> &'static str {
        match self {
            Self::General => "nav.general",
            Self::Appearance => "nav.appearance",
            Self::Shortcuts => "nav.shortcuts",
            Self::Search => "nav.search",
            Self::Commands => "nav.commands",
            Self::Plugins => "nav.plugins",
            Self::Privacy => "nav.privacy",
            Self::Config => "nav.config",
        }
    }

    /// 页面副标题说明的 i18n 键。
    pub fn desc_key(self) -> &'static str {
        match self {
            Self::General => "page.general.desc",
            Self::Appearance => "page.appearance.desc",
            Self::Shortcuts => "page.shortcuts.desc",
            Self::Search => "page.search.desc",
            Self::Commands => "page.commands.desc",
            Self::Plugins => "page.plugins.desc",
            Self::Privacy => "page.privacy.desc",
            Self::Config => "page.config.desc",
        }
    }
}

/// 自定义命令页的二级分类页签。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum CommandTab {
    WebSearch,
    Folder,
    Template,
    Command,
    Alias,
}

impl CommandTab {
    /// 五个页签按原型与需求顺序固定排列，坐标测试与渲染一致。
    pub const ALL: [Self; 5] = [
        Self::WebSearch,
        Self::Folder,
        Self::Template,
        Self::Command,
        Self::Alias,
    ];

    /// 页签文案的 i18n 键。
    pub fn title_key(self) -> &'static str {
        match self {
            Self::WebSearch => "commands.tab.web",
            Self::Folder => "commands.tab.folder",
            Self::Template => "commands.tab.template",
            Self::Command => "commands.tab.command",
            Self::Alias => "commands.tab.alias",
        }
    }
}

/// 设置页文本输入字段 ID；所有字段共享一个 GPUI 焦点句柄但各自保存 TextField。
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum FieldId {
    GlobalShortcut,
    ItemId,
    ItemShortcut,
    IndexDir,
    IgnorePattern,
    CustomName,
    CustomKeyword,
    CustomPrimary,
    CustomSecondary,
    ExportPath,
    ImportPath,
    ShortcutTargetSearch,
    AliasTargetSearch,
}

impl FieldId {
    /// 全部文本字段列表，初始化时一次性建立独立 TextField。
    pub const ALL: [Self; 13] = [
        Self::GlobalShortcut,
        Self::ItemId,
        Self::ItemShortcut,
        Self::IndexDir,
        Self::IgnorePattern,
        Self::CustomName,
        Self::CustomKeyword,
        Self::CustomPrimary,
        Self::CustomSecondary,
        Self::ExportPath,
        Self::ImportPath,
        Self::ShortcutTargetSearch,
        Self::AliasTargetSearch,
    ];
}

/// 直接按键录入的目标字段；Esc 取消，录入成功后只改草稿或触发对应事务。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ShortcutCaptureKind {
    Global,
    Item,
}

impl ShortcutCaptureKind {
    /// 当前录入写入的文本字段，供手动编辑与快捷键录入共享同一缓冲。
    pub fn field_id(self) -> FieldId {
        match self {
            Self::Global => FieldId::GlobalShortcut,
            Self::Item => FieldId::ItemShortcut,
        }
    }
}

/// 名称候选选择弹层的用途；快捷键与别名共用同一搜索/选择界面。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum TargetPickerKind {
    Shortcut,
    Alias,
}

impl TargetPickerKind {
    /// 弹层标题的 i18n 键。
    pub fn title_key(self) -> &'static str {
        match self {
            Self::Shortcut => "target_picker.shortcut.title",
            Self::Alias => "target_picker.alias.title",
        }
    }

    /// 弹层搜索框使用的字段 ID，分别保存便于关闭后清理草稿。
    pub fn search_field(self) -> FieldId {
        match self {
            Self::Shortcut => FieldId::ShortcutTargetSearch,
            Self::Alias => FieldId::AliasTargetSearch,
        }
    }

    /// 选中后写入的兼容字段：仍使用旧 ItemId/CustomName 键以保持调用兼容。
    pub fn target_field(self) -> FieldId {
        match self {
            Self::Shortcut => FieldId::ItemId,
            Self::Alias => FieldId::CustomName,
        }
    }

    /// 稳定前缀，用于按钮/弹层元素 ID。
    pub fn id_prefix(self) -> &'static str {
        match self {
            Self::Shortcut => "shortcut",
            Self::Alias => "alias",
        }
    }
}

/// 提示条类型；视图与验收共享避免按颜色猜状态。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum NoticeKind {
    Info,
    Success,
    Warning,
    Error,
}

/// 内容顶部提示条；包含标题与单行/两行可读原因。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SettingsNotice {
    pub kind: NoticeKind,
    pub title: String,
    pub message: String,
}

/// 视图创建选项；系统主题和系统语言必须由宿主显式注入，视图不自行读取系统设置。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SettingsViewOptions {
    pub system_dark: bool,
    pub system_locale: String,
}

impl Default for SettingsViewOptions {
    /// 默认按浅色系统与简体中文解析，真实宿主应传入当前系统解析结果。
    fn default() -> Self {
        Self {
            system_dark: false,
            system_locale: "zh-CN".to_owned(),
        }
    }
}

/// 视图向桌面宿主发出的事件；宿主据此关闭窗口、监听配置变化或执行完整数据库恢复。
#[derive(Clone, Debug, PartialEq)]
pub enum SettingsViewEvent {
    BackRequested,
    CloseRequested,
    Applied(ApplyOutcome),
    ApplyFailed {
        section: SettingsSection,
        error: SettingsError,
    },
    HistoryCleared(HistoryClearReport),
    PluginPermissionsChanged(PluginPermissionOutcome),
    PluginDataCleared(PluginDataClearReport),
    ConfigExported(ExportedFile),
    ConfigImported(ConfigOutcome),
    DefaultsRestored(ConfigOutcome),
    BackupCreated(BackupInfo),
    RestoreBackupRequested {
        backup_path: PathBuf,
    },
    PluginsRefreshed,
}

/// 搜索输入框光标位置，供 IME 候选窗定位。
#[derive(Clone, Copy, Debug, Default)]
struct FieldMetrics {
    caret_x: f32,
    y: f32,
    height: f32,
}

/// 成功应用后需要清空哪些表单字段，避免密码式残留或重复提交。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ClearFields {
    None,
    ItemShortcut,
    IndexDir,
    IgnorePattern,
    CustomForm,
}

/// 显式粘贴失败类别：只决定固定提示，不携带剪贴板正文或底层平台错误文本。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ClipboardPasteIssue {
    Empty,
    Unsupported,
    Unavailable,
    Denied,
}

impl ClipboardPasteIssue {
    /// 将平台异步读取错误收敛为固定类别，避免底层错误文本或剪贴板内容进入界面反馈。
    fn from_read_error(error: ClipboardReadError) -> Self {
        match error {
            ClipboardReadError::Unavailable => Self::Unavailable,
            ClipboardReadError::Denied(_) => Self::Denied,
            ClipboardReadError::UnsupportedContent => Self::Unsupported,
        }
    }
}

/// 后台线程回传消息；每条消息都是一次工作线程任务的终态。
enum WorkerMessage {
    Applied {
        section: SettingsSection,
        result: Result<ApplyOutcome, SettingsError>,
        clear: ClearFields,
    },
    Plugins(Result<Vec<PluginPermissionView>, SettingsError>),
    Permission {
        plugin_id: String,
        result: Result<PluginPermissionOutcome, SettingsError>,
    },
    HistoryCleared(Result<HistoryClearReport, SettingsError>),
    PluginDataCleared(Result<PluginDataClearReport, SettingsError>),
    Exported {
        path: PathBuf,
        result: Result<ExportedFile, SettingsError>,
    },
    Imported {
        result: Result<ConfigOutcome, SettingsError>,
        defaults: bool,
        backups: Option<Vec<BackupInfo>>,
    },
    Backups(Result<Vec<BackupInfo>, SettingsError>),
    BackupCreated {
        result: Result<BackupInfo, SettingsError>,
        backups: Option<Vec<BackupInfo>>,
    },
}

/// 设置窗口 GPUI 实体；控制器状态由自身字段承载，所有阻塞操作交工作线程。
pub struct SettingsView {
    /// 当前窗口独立服务会话；关闭/恢复时取出并关闭，释放此视图持有的 SQLite 连接。
    service: Option<SettingsService>,
    state: SettingsState,
    page: SettingsPage,
    command_tab: CommandTab,
    options: SettingsViewOptions,
    plugins: Vec<PluginPermissionView>,
    backups: Vec<BackupInfo>,
    notice: Option<SettingsNotice>,
    conflict: Option<ShortcutConflict>,
    last_history_clear: Option<HistoryClearReport>,
    load_error: Option<SettingsError>,
    fields: BTreeMap<FieldId, TextField>,
    active_field: Option<FieldId>,
    /// 显式粘贴请求代次；按键、焦点或弹层变化后使尚未完成的异步剪贴板结果失效。
    paste_generation: u64,
    focus_handle: FocusHandle,
    field_metrics: Rc<Cell<FieldMetrics>>,
    busy: bool,
    command_targets: Vec<CommandTarget>,
    target_picker: Option<TargetPickerKind>,
    picker_highlight: usize,
    capture: Option<ShortcutCaptureKind>,
    shortcut_intent_watch_started: bool,
    render_generation: u64,
    last_intent_render_generation: u64,
    session_closed: bool,
    activate_requested: bool,
    _activation_subscription: Option<gpui_kit::Subscription>,
}

impl EventEmitter<SettingsViewEvent> for SettingsView {}

impl SettingsView {
    /// 用后台准备好的初始快照创建视图；构造期间不执行磁盘、SQLite 或 P11 查询。
    pub fn new(
        service: SettingsService,
        initial: SettingsInitial,
        options: SettingsViewOptions,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut fields = BTreeMap::new();
        for field in FieldId::ALL {
            fields.insert(field, TextField::default());
        }
        let mut backups = initial.backups;
        sort_backups(&mut backups);
        // 每个窗口分叉独立会话：旧窗口关闭只失效自己的宿主通道，新窗口不会与旧 worker 共享会话。
        let service = service.fork_session();
        Self {
            service: Some(service),
            state: initial.state,
            page: SettingsPage::General,
            command_tab: CommandTab::WebSearch,
            options,
            plugins: initial.plugins,
            backups,
            notice: None,
            conflict: None,
            last_history_clear: None,
            load_error: initial.load_error,
            fields,
            active_field: None,
            paste_generation: 0,
            focus_handle: cx.focus_handle(),
            field_metrics: Rc::new(Cell::new(FieldMetrics::default())),
            busy: false,
            command_targets: Vec::new(),
            target_picker: None,
            picker_highlight: 0,
            capture: None,
            shortcut_intent_watch_started: false,
            render_generation: 0,
            last_intent_render_generation: 0,
            session_closed: false,
            activate_requested: false,
            _activation_subscription: None,
        }
    }

    /// 关闭当前窗口服务会话并释放视图持有的服务句柄；不阻塞等待后台线程（由共享生命周期收尾）。
    fn close_service_session(&mut self) {
        self.session_closed = true;
        if let Some(service) = self.service.take() {
            service.close_session();
        }
    }

    /// 发射关闭/返回事件前先结束本窗口会话，防止旧任务在窗口销毁后继续写入。
    fn emit_close_event(&mut self, event: SettingsViewEvent, cx: &mut Context<Self>) {
        self.close_service_session();
        cx.emit(event);
    }

    /// 宿主在已有设置窗口再次收到打开/快捷键意图时调用：消费最近意图并置前聚焦。
    ///
    /// 运行时会隐藏启动器并把现有窗口激活到前台；耗时的快捷键定位由视图轮询/消费路径
    /// 统一写入目标字段，调用方无需在运行时复制设置状态机；不阻塞 UI。
    pub fn activate_from_host(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.invalidate_pending_paste();
        let _ = take_settings_window_focus_request();
        self.apply_pending_shortcut_setup_requests(cx);
        self.activate_requested = false;
        window.activate_window();
        window.focus(&self.focus_handle, cx);
        window.invalidate_character_coordinates();
        cx.notify();
    }

    /// 附着窗口后聚焦根焦点句柄，并在窗口重新激活时恢复输入焦点与光标坐标。
    pub fn attach_window(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.invalidate_pending_paste();
        window.focus(&self.focus_handle, cx);
        let _ = take_settings_window_focus_request();
        self.apply_pending_shortcut_setup_requests(cx);
        self.start_shortcut_intent_watch(cx);
        self._activation_subscription =
            Some(cx.observe_window_activation(window, |this, window, cx| {
                if window.is_window_active() {
                    window.focus(&this.focus_handle, cx);
                    window.invalidate_character_coordinates();
                    let _ = take_settings_window_focus_request();
                    this.apply_pending_shortcut_setup_requests(cx);
                    cx.notify();
                }
            }));
        cx.notify();
    }

    /// 消费主窗口菜单排入的“设置独立快捷键”意图；窗口新建或已打开时都统一定位到快捷键页。
    fn apply_pending_shortcut_setup_requests(&mut self, cx: &mut Context<Self>) -> bool {
        let requests = take_shortcut_setup_requests();
        if requests.is_empty() {
            return false;
        }
        for request in requests {
            self.apply_shortcut_setup_request(request, cx);
        }
        true
    }

    /// 将单个意图落到可见控件状态：选中快捷键页、写入稳定条目 ID 并聚焦快捷键录入框。
    fn apply_shortcut_setup_request(
        &mut self,
        request: ShortcutSetupRequest,
        cx: &mut Context<Self>,
    ) {
        let raw = request.item_id.trim();
        let target_id = raw.strip_prefix("user:").unwrap_or(raw);
        if target_id.is_empty() {
            return;
        }
        self.select_page(SettingsPage::Shortcuts, cx);
        self.target_picker = None;
        self.capture = None;
        self.conflict = None;
        self.picker_highlight = 0;
        // 复用名称候选选择的字段写入路径，保持“按名称选择后录入”的现有设置数据形状。
        self.choose_target(TargetPickerKind::Shortcut, target_id, None, cx);
        let lang = self.resolved_language();
        let existing = self
            .state
            .shortcut
            .item_shortcuts
            .iter()
            .find(|item| item.item_id == target_id)
            .map(|item| item.shortcut.clone());
        let (title, message) = match (lang, existing) {
            (Lang::ZhCn, Some(shortcut)) => (
                "独立快捷键",
                format!("该条目已绑定 {shortcut}；可在下方列表移除后重新添加，或改选其他条目。"),
            ),
            (Lang::ZhCn, None) => (
                "独立快捷键",
                "已选中条目。请点击“录入”按组合键或手动填写快捷键，然后点击“添加”；Esc 可取消。"
                    .to_owned(),
            ),
            (Lang::EnUs, Some(shortcut)) => (
                "Item shortcut",
                format!(
                    "This item is bound to {shortcut}. Remove it below before adding another combination."
                ),
            ),
            (Lang::EnUs, None) => (
                "Item shortcut",
                "Target selected. Record or type a shortcut, then choose Add; press Esc to cancel."
                    .to_owned(),
            ),
        };
        self.notice = Some(SettingsNotice {
            kind: NoticeKind::Info,
            title: title.to_owned(),
            message,
        });
        self.activate_requested = true;
        cx.notify();
    }

    /// 消费待处理置前请求并标记下一次渲染激活窗口；已移除旧视图不再绘制，不会误抢焦点。
    fn apply_pending_window_focus(&mut self, cx: &mut Context<Self>) -> bool {
        if take_settings_window_focus_request() {
            self.activate_requested = true;
            cx.notify();
            true
        } else {
            false
        }
    }

    /// 打开期间定时检查后续菜单意图，使已存在的设置窗口也能响应“设置独立快捷键”入口。
    fn start_shortcut_intent_watch(&mut self, cx: &mut Context<Self>) {
        if self.shortcut_intent_watch_started {
            return;
        }
        self.shortcut_intent_watch_started = true;
        cx.spawn(async move |weak, cx| {
            loop {
                cx.background_executor()
                    .timer(Duration::from_millis(60))
                    .await;
                if weak
                    .update(cx, |view, cx| {
                        let pending_focus = has_pending_settings_window_focus_request();
                        if !has_pending_shortcut_setup_requests() && !pending_focus {
                            view.last_intent_render_generation = view.render_generation;
                            return;
                        }
                        if view.render_generation == view.last_intent_render_generation {
                            // 先请求当前仍可见的窗口完成一帧；已移除的旧设置视图不再绘制，
                            // 下轮仍不前进便不会消费，保证新打开的窗口能接管菜单意图。
                            cx.notify();
                            return;
                        }
                        view.last_intent_render_generation = view.render_generation;
                        view.apply_pending_shortcut_setup_requests(cx);
                        view.apply_pending_window_focus(cx);
                    })
                    .is_err()
                {
                    break;
                }
            }
        })
        .detach();
    }

    /// 只读服务句柄，供宿主在无窗口时复用配置/权限 API；会话关闭后访问属于调用方编程错误。
    pub fn service(&self) -> &SettingsService {
        self.service
            .as_ref()
            .expect("设置窗口会话已关闭，无法再访问设置服务")
    }

    /// 当前已回读确认的设置快照。
    pub fn state(&self) -> &SettingsState {
        &self.state
    }

    /// 当前分组页面。
    pub fn page(&self) -> SettingsPage {
        self.page
    }

    /// 当前自定义命令页签。
    pub fn command_tab(&self) -> CommandTab {
        self.command_tab
    }

    /// 当前已回读的插件权限列表。
    pub fn plugins(&self) -> &[PluginPermissionView] {
        &self.plugins
    }

    /// 当前数据库备份列表（按创建时间倒序）。
    pub fn backups(&self) -> &[BackupInfo] {
        &self.backups
    }

    /// 当前提示条；初始加载与操作反馈都可从状态直接断言。
    pub fn notice(&self) -> Option<&SettingsNotice> {
        self.notice.as_ref()
    }

    /// 初始加载错误；显示默认值时保留原因供界面恢复操作。
    pub fn load_error(&self) -> Option<&SettingsError> {
        self.load_error.as_ref()
    }

    /// 最近一次快捷键冲突详情；成功改键或离开快捷键页后清空。
    pub fn conflict(&self) -> Option<&ShortcutConflict> {
        self.conflict.as_ref()
    }

    /// 最近一次清除历史的回执，供隐私页展示清除数量与备份位置。
    pub fn last_history_clear(&self) -> Option<&HistoryClearReport> {
        self.last_history_clear.as_ref()
    }

    /// 是否有后台任务进行中；期间拒绝新的写入动作避免并发乱序。
    pub fn busy(&self) -> bool {
        self.busy
    }

    /// 内容顶部当前是否显示提示条，验收坐标计算与渲染共用这一判断。
    pub fn banner_visible(&self) -> bool {
        self.notice.is_some() || self.load_error.is_some()
    }

    /// 当前解析后的实际渲染语言。
    pub fn resolved_language(&self) -> Lang {
        resolve_language(self.state.general.language, &self.options.system_locale)
    }

    /// 当前解析后的实际主题。
    pub fn resolved_theme(&self) -> runba_launcher_view::theme::ThemeKind {
        resolve_theme(self.state.appearance.theme, self.options.system_dark)
    }

    /// 当前动效在注入的系统减弱动效状态下的实际开关。
    pub fn motion_effective(&self) -> bool {
        self.state.appearance.motion.enabled(false)
    }

    /// 读取文本字段当前内容，供宿主预填或验收断言。
    pub fn field_text(&self, field: FieldId) -> &str {
        self.fields.get(&field).map(TextField::text).unwrap_or("")
    }

    /// 当前获得逻辑焦点的输入字段；菜单入口定位后验收可据此确认录入框已就绪。
    pub fn focused_field(&self) -> Option<FieldId> {
        self.active_field
    }

    /// 程序化设置字段内容（例如宿主预填导入/导出路径），仍走同一 TextField 缓冲。
    pub fn set_field_text(&mut self, field: FieldId, text: &str, cx: &mut Context<Self>) {
        self.invalidate_pending_paste();
        if let Some(input) = self.fields.get_mut(&field) {
            input.set_text(text);
            self.field_metrics.set(FieldMetrics::default());
        }
        cx.notify();
    }

    /// 桌面传入名称候选（应用、插件命令、自定义条目等），供快捷键与别名按名称选择。
    ///
    /// 候选只影响界面选择与显示，不改变 `ItemShortcut`/`AliasBinding` 持久化结构；
    /// 兼容旧调用方直接向 `ItemId`/`CustomName` 字段写入内部 ID。重复投递的候选
    /// 按 ID 去重并保留第一次出现的名称，避免列表跳动。
    pub fn set_command_targets(&mut self, targets: Vec<CommandTarget>, cx: &mut Context<Self>) {
        self.command_targets = normalize_command_targets(targets);
        self.picker_highlight = 0;
        cx.notify();
    }

    /// 返回桌面最近一次传入的规范化候选；自定义条目会在渲染时额外合并。
    pub fn command_targets(&self) -> &[CommandTarget] {
        &self.command_targets
    }

    /// 返回当前可供选择的全部名称候选：桌面候选优先，其后追加自定义条目。
    pub fn available_targets(&self) -> Vec<CommandTarget> {
        let mut targets = normalize_command_targets(self.command_targets.clone());
        let mut seen: std::collections::BTreeSet<String> =
            targets.iter().map(|target| target.id.clone()).collect();
        let source = match self.resolved_language() {
            Lang::ZhCn => "自定义命令",
            Lang::EnUs => "Custom entry",
        };
        for entry in &self.state.custom.entries {
            if seen.insert(entry.id.clone()) {
                targets.push(
                    CommandTarget::new(entry.id.clone(), entry.name.clone())
                        .with_source(source)
                        .with_keywords(&[entry.keyword.as_str()]),
                );
            }
        }
        targets
    }

    /// 按名称/关键词/ID 过滤候选；空查询返回全部候选，供选择弹层与宿主复用。
    pub fn search_targets(&self, query: &str) -> Vec<CommandTarget> {
        search_command_targets(&self.available_targets(), query)
    }

    /// 把内部 ID 转为可展示名称；候选缺失时回退原 ID，保证旧数据仍可见。
    pub fn target_name(&self, target_id: &str) -> String {
        self.available_targets()
            .into_iter()
            .find(|target| target.id == target_id)
            .map(|target| target.name)
            .unwrap_or_else(|| target_id.to_owned())
    }

    /// 返回候选来源标签；未知 ID 返回 None，由界面回退通用“条目”。
    pub fn target_source(&self, target_id: &str) -> Option<String> {
        self.available_targets()
            .into_iter()
            .find(|target| target.id == target_id)
            .map(|target| {
                if target.source.is_empty() {
                    match self.resolved_language() {
                        Lang::ZhCn => "条目".to_owned(),
                        Lang::EnUs => "Item".to_owned(),
                    }
                } else {
                    target.source
                }
            })
    }

    /// 打开独立快捷键的条目选择弹层，自动聚焦搜索框并清空上次搜索词。
    pub fn open_shortcut_target_picker(&mut self, cx: &mut Context<Self>) {
        self.open_target_picker(TargetPickerKind::Shortcut, cx);
    }

    /// 打开别名的条目选择弹层，自动聚焦搜索框并清空上次搜索词。
    pub fn open_alias_target_picker(&mut self, cx: &mut Context<Self>) {
        self.open_target_picker(TargetPickerKind::Alias, cx);
    }

    /// 关闭名称选择弹层并清理搜索草稿；Esc 与关闭按钮共用。
    pub fn close_target_picker(&mut self, cx: &mut Context<Self>) {
        self.invalidate_pending_paste();
        if let Some(kind) = self.target_picker.take() {
            if self.active_field == Some(kind.search_field()) {
                self.active_field = None;
            }
            if let Some(input) = self.fields.get_mut(&kind.search_field()) {
                input.clear();
            }
        }
        self.picker_highlight = 0;
        cx.notify();
    }

    /// 当前打开的候选弹层用途，供宿主与验收断言。
    pub fn active_target_picker(&self) -> Option<TargetPickerKind> {
        self.target_picker
    }

    /// 程序化选择独立快捷键条目；与弹层点击共用同一字段写入路径。
    pub fn select_shortcut_target(&mut self, target_id: &str, cx: &mut Context<Self>) {
        self.choose_target(TargetPickerKind::Shortcut, target_id, None, cx);
    }

    /// 程序化选择别名条目；与弹层点击共用同一字段写入路径。
    pub fn select_alias_target(&mut self, target_id: &str, cx: &mut Context<Self>) {
        self.choose_target(TargetPickerKind::Alias, target_id, None, cx);
    }

    /// 开始直接按组合键录入（全局或独立快捷键）；录入时清空活动文本焦点。
    pub fn begin_shortcut_capture(&mut self, kind: ShortcutCaptureKind, cx: &mut Context<Self>) {
        self.invalidate_pending_paste();
        self.target_picker = None;
        self.capture = Some(kind);
        self.active_field = None;
        if self
            .notice
            .as_ref()
            .is_some_and(|notice| notice.title == "invalid-input")
        {
            self.notice = None;
        }
        cx.notify();
    }

    /// 取消组合键录入并保留原草稿；Esc 与再次点击录入按钮共用。
    pub fn cancel_shortcut_capture(&mut self, cx: &mut Context<Self>) {
        self.invalidate_pending_paste();
        self.capture = None;
        if self
            .notice
            .as_ref()
            .is_some_and(|notice| notice.title == "invalid-input")
        {
            self.notice = None;
        }
        cx.notify();
    }

    /// 当前是否正处于组合键录入状态。
    pub fn active_shortcut_capture(&self) -> Option<ShortcutCaptureKind> {
        self.capture
    }

    /// 切换全局快捷键录入状态。
    fn toggle_global_capture(&mut self, cx: &mut Context<Self>) {
        if self.capture == Some(ShortcutCaptureKind::Global) {
            self.cancel_shortcut_capture(cx);
        } else {
            self.begin_shortcut_capture(ShortcutCaptureKind::Global, cx);
        }
    }

    /// 切换独立快捷键录入状态。
    fn toggle_item_capture(&mut self, cx: &mut Context<Self>) {
        if self.capture == Some(ShortcutCaptureKind::Item) {
            self.cancel_shortcut_capture(cx);
        } else {
            self.begin_shortcut_capture(ShortcutCaptureKind::Item, cx);
        }
    }

    /// 打开名称候选弹层：优先关闭快捷键录入并清空搜索草稿与高亮索引。
    fn open_target_picker(&mut self, kind: TargetPickerKind, cx: &mut Context<Self>) {
        self.invalidate_pending_paste();
        self.capture = None;
        self.target_picker = Some(kind);
        self.picker_highlight = 0;
        let field = kind.search_field();
        if let Some(input) = self.fields.get_mut(&field) {
            input.clear();
        }
        self.active_field = Some(field);
        cx.notify();
    }

    /// 选择候选项：写入兼容字段、关闭弹层并把焦点移到下一输入框（快捷键/别名）。
    fn choose_target(
        &mut self,
        kind: TargetPickerKind,
        target_id: &str,
        window: Option<&mut Window>,
        cx: &mut Context<Self>,
    ) {
        self.invalidate_pending_paste();
        if let Some(input) = self.fields.get_mut(&kind.target_field()) {
            input.set_text(target_id);
        }
        if let Some(input) = self.fields.get_mut(&kind.search_field()) {
            input.clear();
        }
        self.target_picker = None;
        self.picker_highlight = 0;
        let next_field = match kind {
            TargetPickerKind::Shortcut => FieldId::ItemShortcut,
            TargetPickerKind::Alias => FieldId::CustomKeyword,
        };
        self.active_field = Some(next_field);
        if let Some(window) = window {
            window.focus(&self.focus_handle, cx);
            window.invalidate_character_coordinates();
        }
        cx.notify();
    }

    /// 当前弹层过滤后的候选列表；搜索词为空时展示全部候选。
    fn picker_matches(&self) -> Vec<CommandTarget> {
        let Some(kind) = self.target_picker else {
            return Vec::new();
        };
        self.search_targets(self.field_text(kind.search_field()))
    }

    /// 上下移动候选高亮并在列表边界内夹紧，不触发任何配置写入。
    fn move_picker_highlight(&mut self, delta: isize) {
        let len = self.picker_matches().len();
        if len == 0 {
            self.picker_highlight = 0;
            return;
        }
        let current = self.picker_highlight.min(len - 1) as isize;
        let next = (current + delta).clamp(0, len as isize - 1);
        self.picker_highlight = next as usize;
    }

    /// Enter 确认当前高亮的候选；无匹配时保持弹层打开并等待用户清空搜索。
    fn confirm_picker_highlight(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(kind) = self.target_picker else {
            return;
        };
        let matches = self.picker_matches();
        if matches.is_empty() {
            return;
        }
        let index = self.picker_highlight.min(matches.len() - 1);
        let target_id = matches[index].id.clone();
        self.choose_target(kind, &target_id, Some(window), cx);
    }

    /// 切换页面并清除活动字段、名称弹层、录入态与快捷键冲突提示，避免旧状态混入新页面。
    pub fn select_page(&mut self, page: SettingsPage, cx: &mut Context<Self>) {
        self.invalidate_pending_paste();
        if self.page != page {
            self.page = page;
            self.active_field = None;
            self.target_picker = None;
            self.picker_highlight = 0;
            self.capture = None;
            for field in [FieldId::ShortcutTargetSearch, FieldId::AliasTargetSearch] {
                if let Some(input) = self.fields.get_mut(&field) {
                    input.clear();
                }
            }
            if page != SettingsPage::Shortcuts {
                self.conflict = None;
            }
            cx.notify();
        }
    }

    /// 切换自定义命令页签并清空表单字段，避免把上一种类型的输入误当新类型提交。
    pub fn select_command_tab(&mut self, tab: CommandTab, cx: &mut Context<Self>) {
        self.invalidate_pending_paste();
        if self.command_tab != tab {
            self.command_tab = tab;
            self.active_field = None;
            self.target_picker = None;
            self.picker_highlight = 0;
            if let Some(input) = self.fields.get_mut(&FieldId::AliasTargetSearch) {
                input.clear();
            }
            for field in [
                FieldId::CustomName,
                FieldId::CustomKeyword,
                FieldId::CustomPrimary,
                FieldId::CustomSecondary,
            ] {
                if let Some(input) = self.fields.get_mut(&field) {
                    input.clear();
                }
            }
            cx.notify();
        }
    }

    /// 关闭当前提示条，便于宿主或验收在截图前清理临时反馈。
    pub fn dismiss_notice(&mut self, cx: &mut Context<Self>) {
        self.notice = None;
        self.load_error = None;
        cx.notify();
    }

    /// 程序化聚焦某个输入字段，供输入法定位与验收点击失败时的兜底路径。
    pub fn focus_field(&mut self, field: FieldId, window: &mut Window, cx: &mut Context<Self>) {
        self.invalidate_pending_paste();
        self.active_field = Some(field);
        window.focus(&self.focus_handle, cx);
        window.invalidate_character_coordinates();
        cx.notify();
    }

    /// 应用界面语言并等待服务回读确认。
    pub fn apply_language(&mut self, language: LanguageSetting, cx: &mut Context<Self>) {
        self.spawn_apply(
            SettingsSection::General,
            ClearFields::None,
            cx,
            move |service| service.set_language(language),
        );
    }

    /// 切换并应用开机启动意图；真实系统登录项只由宿主端口处理。
    pub fn set_start_on_boot(&mut self, enabled: bool, cx: &mut Context<Self>) {
        self.spawn_apply(
            SettingsSection::General,
            ClearFields::None,
            cx,
            move |service| service.set_start_on_boot(enabled),
        );
    }

    /// 切换开机启动意图的相反值。
    pub fn toggle_start_on_boot(&mut self, cx: &mut Context<Self>) {
        let enabled = !self.state.general.start_on_boot;
        self.set_start_on_boot(enabled, cx);
    }

    /// 应用外观主题。
    pub fn apply_theme(&mut self, theme: ThemeSetting, cx: &mut Context<Self>) {
        self.spawn_apply(
            SettingsSection::Appearance,
            ClearFields::None,
            cx,
            move |service| service.set_theme(theme),
        );
    }

    /// 应用字号档位。
    pub fn apply_font_size(&mut self, size: FontSize, cx: &mut Context<Self>) {
        self.spawn_apply(
            SettingsSection::Appearance,
            ClearFields::None,
            cx,
            move |service| service.set_font_size(size),
        );
    }

    /// 应用图标密度档位。
    pub fn apply_icon_density(&mut self, density: IconDensity, cx: &mut Context<Self>) {
        self.spawn_apply(
            SettingsSection::Appearance,
            ClearFields::None,
            cx,
            move |service| service.set_icon_density(density),
        );
    }

    /// 应用主窗口宽度档位。
    pub fn apply_window_width(&mut self, width: WindowWidth, cx: &mut Context<Self>) {
        self.spawn_apply(
            SettingsSection::Appearance,
            ClearFields::None,
            cx,
            move |service| service.set_window_width(width),
        );
    }

    /// 应用动效档位。
    pub fn apply_motion(&mut self, motion: MotionSetting, cx: &mut Context<Self>) {
        self.spawn_apply(
            SettingsSection::Appearance,
            ClearFields::None,
            cx,
            move |service| service.set_motion(motion),
        );
    }

    /// 按输入框内容改绑全局快捷键；冲突时服务回滚并返回候选。
    pub fn rebind_global_shortcut(&mut self, cx: &mut Context<Self>) {
        let input = self.field_text(FieldId::GlobalShortcut).to_owned();
        self.set_global_shortcut(&input, cx);
    }

    /// 直接尝试改绑指定全局快捷键（候选点击与程序化调用共用）。
    pub fn set_global_shortcut(&mut self, shortcut: &str, cx: &mut Context<Self>) {
        let shortcut = shortcut.to_owned();
        self.spawn_apply(
            SettingsSection::Shortcut,
            ClearFields::None,
            cx,
            move |service| service.set_global_shortcut(&shortcut),
        );
    }

    /// 从独立快捷键行两个输入框添加条目快捷键。
    pub fn add_item_shortcut_from_fields(&mut self, cx: &mut Context<Self>) {
        let item_id = self.field_text(FieldId::ItemId).to_owned();
        let shortcut = self.field_text(FieldId::ItemShortcut).to_owned();
        self.spawn_apply(
            SettingsSection::Shortcut,
            ClearFields::ItemShortcut,
            cx,
            move |service| service.add_item_shortcut(&item_id, &shortcut),
        );
    }

    /// 移除指定条目的独立快捷键。
    pub fn remove_item_shortcut(&mut self, item_id: &str, cx: &mut Context<Self>) {
        let item_id = item_id.to_owned();
        self.spawn_apply(
            SettingsSection::Shortcut,
            ClearFields::None,
            cx,
            move |service| service.remove_item_shortcut(&item_id),
        );
    }

    /// 从索引目录输入框添加额外扫描目录。
    pub fn add_index_directory_from_field(&mut self, cx: &mut Context<Self>) {
        let path = self.field_text(FieldId::IndexDir).to_owned();
        self.spawn_apply(
            SettingsSection::Search,
            ClearFields::IndexDir,
            cx,
            move |service| service.add_index_directory(&path),
        );
    }

    /// 移除一个索引目录。
    pub fn remove_index_directory(&mut self, path: &str, cx: &mut Context<Self>) {
        let path = path.to_owned();
        self.spawn_apply(
            SettingsSection::Search,
            ClearFields::None,
            cx,
            move |service| service.remove_index_directory(&path),
        );
    }

    /// 从忽略输入框添加忽略模式。
    pub fn add_ignore_pattern_from_field(&mut self, cx: &mut Context<Self>) {
        let pattern = self.field_text(FieldId::IgnorePattern).to_owned();
        self.spawn_apply(
            SettingsSection::Search,
            ClearFields::IgnorePattern,
            cx,
            move |service| service.add_ignore_pattern(&pattern),
        );
    }

    /// 移除一个忽略模式。
    pub fn remove_ignore_pattern(&mut self, pattern: &str, cx: &mut Context<Self>) {
        let pattern = pattern.to_owned();
        self.spawn_apply(
            SettingsSection::Search,
            ClearFields::None,
            cx,
            move |service| service.remove_ignore_pattern(&pattern),
        );
    }

    /// 从当前自定义命令页签表单构造条目或别名并提交服务；参数解析失败就地提示。
    pub fn add_custom_from_form(&mut self, cx: &mut Context<Self>) {
        let name = self.field_text(FieldId::CustomName).to_owned();
        let keyword = self.field_text(FieldId::CustomKeyword).to_owned();
        let primary = self.field_text(FieldId::CustomPrimary).to_owned();
        let secondary = self.field_text(FieldId::CustomSecondary).to_owned();
        match self.command_tab {
            CommandTab::Alias => {
                self.spawn_apply(
                    SettingsSection::Custom,
                    ClearFields::CustomForm,
                    cx,
                    move |service| service.upsert_alias(&name, &keyword),
                );
            }
            CommandTab::WebSearch => {
                let entry = CustomEntry {
                    id: String::new(),
                    name,
                    keyword,
                    enabled: true,
                    action: CustomAction::WebSearch {
                        url_template: primary,
                    },
                };
                self.spawn_apply(
                    SettingsSection::Custom,
                    ClearFields::CustomForm,
                    cx,
                    move |service| service.add_custom_entry(entry),
                );
            }
            CommandTab::Folder => {
                let entry = CustomEntry {
                    id: String::new(),
                    name,
                    keyword,
                    enabled: true,
                    action: CustomAction::Folder { path: primary },
                };
                self.spawn_apply(
                    SettingsSection::Custom,
                    ClearFields::CustomForm,
                    cx,
                    move |service| service.add_custom_entry(entry),
                );
            }
            CommandTab::Template => {
                let entry = CustomEntry {
                    id: String::new(),
                    name,
                    keyword,
                    enabled: true,
                    action: CustomAction::TextTemplate { content: primary },
                };
                self.spawn_apply(
                    SettingsSection::Custom,
                    ClearFields::CustomForm,
                    cx,
                    move |service| service.add_custom_entry(entry),
                );
            }
            CommandTab::Command => {
                let args = match parse_command_args(&secondary) {
                    Ok(args) => args,
                    Err(error) => {
                        self.show_local_error(error, cx);
                        return;
                    }
                };
                let entry = CustomEntry {
                    id: String::new(),
                    name,
                    keyword,
                    enabled: true,
                    action: CustomAction::Command {
                        program: primary,
                        args,
                    },
                };
                self.spawn_apply(
                    SettingsSection::Custom,
                    ClearFields::CustomForm,
                    cx,
                    move |service| service.add_custom_entry(entry),
                );
            }
        }
    }

    /// 移除指定自定义条目。
    pub fn remove_custom_entry(&mut self, id: &str, cx: &mut Context<Self>) {
        let id = id.to_owned();
        self.spawn_apply(
            SettingsSection::Custom,
            ClearFields::None,
            cx,
            move |service| service.remove_custom_entry(&id),
        );
    }

    /// 移除条目别名。
    pub fn remove_alias(&mut self, item_id: &str, cx: &mut Context<Self>) {
        let item_id = item_id.to_owned();
        self.spawn_apply(
            SettingsSection::Custom,
            ClearFields::None,
            cx,
            move |service| service.remove_alias(&item_id),
        );
    }

    /// 切换搜索历史保留策略。
    pub fn toggle_keep_search_history(&mut self, cx: &mut Context<Self>) {
        let enabled = !self.state.privacy.keep_search_history;
        self.set_keep_search_history(enabled, cx);
    }

    /// 设置搜索历史保留策略。
    pub fn set_keep_search_history(&mut self, enabled: bool, cx: &mut Context<Self>) {
        self.spawn_apply(
            SettingsSection::Privacy,
            ClearFields::None,
            cx,
            move |service| service.set_keep_search_history(enabled),
        );
    }

    /// 清除 P10 最近使用与搜索历史，保留别名和固定项。
    pub fn clear_search_history(&mut self, cx: &mut Context<Self>) {
        self.spawn_worker(cx, move |service| {
            WorkerMessage::HistoryCleared(service.clear_search_history())
        });
    }

    /// 切换开发者模式；与插件权限授权互不影响。
    pub fn toggle_developer_mode(&mut self, cx: &mut Context<Self>) {
        let enabled = !self.state.plugins.developer_mode;
        self.set_developer_mode(enabled, cx);
    }

    /// 设置开发者模式。
    pub fn set_developer_mode(&mut self, enabled: bool, cx: &mut Context<Self>) {
        self.spawn_apply(
            SettingsSection::Plugins,
            ClearFields::None,
            cx,
            move |service| service.set_developer_mode(enabled),
        );
    }

    /// 通过 P11 赋予插件一个运行时权限或恢复被撤销权限。
    pub fn grant_permission(&mut self, plugin_id: &str, permission: &str, cx: &mut Context<Self>) {
        let plugin_id = plugin_id.to_owned();
        let permission = permission.to_owned();
        let plugin_for_msg = plugin_id.clone();
        self.spawn_worker(cx, move |service| WorkerMessage::Permission {
            plugin_id: plugin_for_msg,
            result: service.grant_permission(&plugin_id, &permission),
        });
    }

    /// 通过 P11 撤销插件权限并回读确认。
    pub fn revoke_permission(&mut self, plugin_id: &str, permission: &str, cx: &mut Context<Self>) {
        let plugin_id = plugin_id.to_owned();
        let permission = permission.to_owned();
        let plugin_for_msg = plugin_id.clone();
        self.spawn_worker(cx, move |service| WorkerMessage::Permission {
            plugin_id: plugin_for_msg,
            result: service.revoke_permission(&plugin_id, &permission),
        });
    }

    /// 清除非活动插件的独立数据目录与 P06 插件命名空间。
    pub fn clear_plugin_data(&mut self, plugin_id: &str, cx: &mut Context<Self>) {
        let plugin_id = plugin_id.to_owned();
        self.spawn_worker(cx, move |service| {
            WorkerMessage::PluginDataCleared(service.clear_plugin_data(&plugin_id))
        });
    }

    /// 重新读取真实 P11 插件权限列表。
    pub fn refresh_plugins(&mut self, cx: &mut Context<Self>) {
        self.spawn_worker(cx, move |service| {
            WorkerMessage::Plugins(service.list_plugins())
        });
    }

    /// 重新读取 P06 备份列表。
    pub fn refresh_backups(&mut self, cx: &mut Context<Self>) {
        self.spawn_worker(cx, move |service| {
            WorkerMessage::Backups(service.list_backups())
        });
    }

    /// 按导出路径输入框写出配置文件。
    pub fn export_config_from_field(&mut self, cx: &mut Context<Self>) {
        let path = PathBuf::from(self.field_text(FieldId::ExportPath).trim());
        if path.as_os_str().is_empty() {
            self.show_local_error(
                SettingsError::invalid("config.export.path", "导出路径不能为空"),
                cx,
            );
            return;
        }
        let path_for_msg = path.clone();
        self.spawn_worker(cx, move |service| WorkerMessage::Exported {
            path: path_for_msg,
            result: service.export_to_file(&path),
        });
    }

    /// 按导入路径输入框导入配置并刷新备份列表。
    pub fn import_config_from_field(&mut self, cx: &mut Context<Self>) {
        let path = PathBuf::from(self.field_text(FieldId::ImportPath).trim());
        if path.as_os_str().is_empty() {
            self.show_local_error(
                SettingsError::invalid("config.import.path", "导入路径不能为空"),
                cx,
            );
            return;
        }
        self.spawn_worker(cx, move |service| {
            let result = service.import_from_file(&path);
            let backups = service.list_backups().ok();
            WorkerMessage::Imported {
                result,
                defaults: false,
                backups,
            }
        });
    }

    /// 从文本导入配置（宿主菜单/测试可用），并回读备份列表。
    pub fn import_config_text(&mut self, text: String, cx: &mut Context<Self>) {
        self.spawn_worker(cx, move |service| {
            let result = service.import_json(&text);
            let backups = service.list_backups().ok();
            WorkerMessage::Imported {
                result,
                defaults: false,
                backups,
            }
        });
    }

    /// 恢复全部默认设置并创建备份。
    pub fn restore_defaults(&mut self, cx: &mut Context<Self>) {
        self.spawn_worker(cx, move |service| {
            let result = service.restore_defaults();
            let backups = service.list_backups().ok();
            WorkerMessage::Imported {
                result,
                defaults: true,
                backups,
            }
        });
    }

    /// 手动创建数据库备份并刷新列表。
    pub fn create_backup(&mut self, cx: &mut Context<Self>) {
        self.spawn_worker(cx, move |service| {
            let result = service.create_backup("manual");
            let backups = service.list_backups().ok();
            WorkerMessage::BackupCreated { result, backups }
        });
    }

    /// 请求宿主在释放活动存储句柄后执行完整数据库备份恢复；视图不直接替换活动数据库。
    ///
    /// 有后台任务时不发起恢复并在界面给出可读提示；无任务时先关闭本窗口服务会话并释放
    /// 视图句柄，随后宿主在后台等待旧线程结束再替换数据库，避免旧任务跨恢复写回。
    pub fn request_restore_backup(&mut self, backup_path: PathBuf, cx: &mut Context<Self>) {
        if self.busy {
            let lang = self.resolved_language();
            let (title, message) = match lang {
                Lang::ZhCn => (
                    "暂不能恢复备份",
                    "请等待当前设置操作完成后再恢复备份，避免旧任务覆盖恢复结果。",
                ),
                Lang::EnUs => (
                    "Cannot restore yet",
                    "Wait for the current settings operation to finish before restoring a backup.",
                ),
            };
            self.notice = Some(SettingsNotice {
                kind: NoticeKind::Warning,
                title: title.to_owned(),
                message: message.to_owned(),
            });
            cx.notify();
            return;
        }
        self.close_service_session();
        cx.emit(SettingsViewEvent::RestoreBackupRequested { backup_path });
    }

    /// 在后台线程执行应用操作；完成后经通道回传终态，UI 线程不等待 SQLite 或端口。
    fn spawn_apply<F>(
        &mut self,
        section: SettingsSection,
        clear: ClearFields,
        cx: &mut Context<Self>,
        operation: F,
    ) where
        F: FnOnce(SettingsService) -> Result<ApplyOutcome, SettingsError> + Send + 'static,
    {
        self.spawn_worker(cx, move |service| {
            let result = operation(service);
            WorkerMessage::Applied {
                section,
                result,
                clear,
            }
        });
    }

    /// 启动一个工作线程并创建单次轮询通道；已有任务时拒绝新任务以防并发写乱序。
    fn spawn_worker<F>(&mut self, cx: &mut Context<Self>, work: F)
    where
        F: FnOnce(SettingsService) -> WorkerMessage + Send + 'static,
    {
        if self.busy || self.session_closed {
            return;
        }
        let Some(service) = self.service.as_ref().cloned() else {
            return;
        };
        let Some(lease) = service.worker_lease() else {
            return;
        };
        self.busy = true;
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            // service 被 work 消费并在闭包返回时释放，随后发送结果，最后归还 worker 租约。
            let message = work(service);
            let _ = tx.send(message);
            drop(lease);
        });
        self.poll_worker(rx, cx);
        cx.notify();
    }

    /// 在 GPUI 主线程定时轮询工作线程通道，收到终态后应用并恢复空闲。
    fn poll_worker(&mut self, rx: Receiver<WorkerMessage>, cx: &mut Context<Self>) {
        cx.spawn(async move |weak, cx| {
            loop {
                cx.background_executor()
                    .timer(Duration::from_millis(15))
                    .await;
                match rx.try_recv() {
                    Ok(message) => {
                        let _ = weak.update(cx, |view, cx| {
                            view.busy = false;
                            if !view.session_closed {
                                view.apply_worker_message(message, cx);
                            }
                        });
                        break;
                    }
                    Err(TryRecvError::Empty) => continue,
                    Err(TryRecvError::Disconnected) => {
                        let _ = weak.update(cx, |view, cx| {
                            view.busy = false;
                            cx.notify();
                        });
                        break;
                    }
                }
            }
        })
        .detach();
    }

    /// 应用工作线程终态消息，更新状态、提示、冲突卡片与桌面事件。
    fn apply_worker_message(&mut self, message: WorkerMessage, cx: &mut Context<Self>) {
        self.busy = false;
        match message {
            WorkerMessage::Applied {
                section,
                result,
                clear,
            } => match result {
                Ok(outcome) => {
                    let lang = resolve_language(
                        outcome.state.general.language,
                        &self.options.system_locale,
                    );
                    self.state = outcome.state.clone();
                    self.load_error = None;
                    if section == SettingsSection::Shortcut {
                        self.conflict = None;
                        // 成功改绑后让输入框回显已生效的全局键，避免冲突草稿与徽标不一致。
                        let global = outcome.state.shortcut.global.clone();
                        if let Some(input) = self.fields.get_mut(&FieldId::GlobalShortcut) {
                            input.set_text(&global);
                        }
                    }
                    self.clear_fields(clear);
                    self.notice = Some(SettingsNotice {
                        kind: NoticeKind::Success,
                        title: tr(lang, "common.applied").to_owned(),
                        message: format_section_applied(lang, section),
                    });
                    cx.emit(SettingsViewEvent::Applied(outcome));
                }
                Err(error) => {
                    if section == SettingsSection::Shortcut {
                        self.conflict = error.conflict().cloned();
                    }
                    let lang = self.resolved_language();
                    if self.conflict.is_none() {
                        self.notice = Some(SettingsNotice {
                            kind: NoticeKind::Error,
                            title: error.code().to_owned(),
                            message: describe_error(lang, &error),
                        });
                    } else {
                        self.notice = None;
                    }
                    cx.emit(SettingsViewEvent::ApplyFailed { section, error });
                }
            },
            WorkerMessage::Plugins(result) => match result {
                Ok(plugins) => {
                    self.plugins = plugins;
                    cx.emit(SettingsViewEvent::PluginsRefreshed);
                }
                Err(error) => {
                    let lang = self.resolved_language();
                    self.notice = Some(SettingsNotice {
                        kind: NoticeKind::Error,
                        title: error.code().to_owned(),
                        message: describe_error(lang, &error),
                    });
                }
            },
            WorkerMessage::Permission { plugin_id, result } => match result {
                Ok(outcome) => {
                    let lang = self.resolved_language();
                    self.plugins = outcome.plugins.clone();
                    self.notice = Some(SettingsNotice {
                        kind: NoticeKind::Success,
                        title: tr(lang, "common.applied").to_owned(),
                        message: format_permission_applied(lang, &outcome),
                    });
                    cx.emit(SettingsViewEvent::PluginPermissionsChanged(outcome));
                }
                Err(error) => {
                    let lang = self.resolved_language();
                    self.notice = Some(SettingsNotice {
                        kind: NoticeKind::Error,
                        title: error.code().to_owned(),
                        message: describe_error(lang, &error),
                    });
                    cx.emit(SettingsViewEvent::ApplyFailed {
                        section: SettingsSection::Plugins,
                        error,
                    });
                    let _ = plugin_id;
                    // P11 撤销可能已持久化但停止实例失败，出错后刷新权威插件列表。
                    self.refresh_plugins_after_failure(cx);
                }
            },
            WorkerMessage::HistoryCleared(result) => match result {
                Ok(report) => {
                    let lang = self.resolved_language();
                    self.last_history_clear = Some(report.clone());
                    self.notice = Some(SettingsNotice {
                        kind: NoticeKind::Success,
                        title: tr(lang, "common.applied").to_owned(),
                        message: format_history_clear(lang, &report),
                    });
                    cx.emit(SettingsViewEvent::HistoryCleared(report));
                }
                Err(error) => {
                    let lang = self.resolved_language();
                    self.notice = Some(SettingsNotice {
                        kind: NoticeKind::Error,
                        title: error.code().to_owned(),
                        message: describe_error(lang, &error),
                    });
                }
            },
            WorkerMessage::PluginDataCleared(result) => match result {
                Ok(report) => {
                    let lang = self.resolved_language();
                    self.notice = Some(SettingsNotice {
                        kind: NoticeKind::Success,
                        title: tr(lang, "common.applied").to_owned(),
                        message: format_plugin_data_cleared(lang, &report),
                    });
                    cx.emit(SettingsViewEvent::PluginDataCleared(report));
                    self.refresh_plugins_after_failure(cx);
                }
                Err(error) => {
                    let lang = self.resolved_language();
                    self.notice = Some(SettingsNotice {
                        kind: NoticeKind::Error,
                        title: error.code().to_owned(),
                        message: describe_error(lang, &error),
                    });
                }
            },
            WorkerMessage::Exported { path, result } => match result {
                Ok(file) => {
                    let lang = self.resolved_language();
                    self.notice = Some(SettingsNotice {
                        kind: NoticeKind::Success,
                        title: tr(lang, "common.applied").to_owned(),
                        message: format!("{} · {}…", path.display(), &file.sha256[..12]),
                    });
                    cx.emit(SettingsViewEvent::ConfigExported(file));
                }
                Err(error) => {
                    let lang = self.resolved_language();
                    self.notice = Some(SettingsNotice {
                        kind: NoticeKind::Error,
                        title: error.code().to_owned(),
                        message: describe_error(lang, &error),
                    });
                }
            },
            WorkerMessage::Imported {
                result,
                defaults,
                backups,
            } => {
                if let Some(backups) = backups {
                    self.backups = backups;
                    sort_backups(&mut self.backups);
                }
                match result {
                    Ok(outcome) => {
                        let lang = resolve_language(
                            outcome.state.general.language,
                            &self.options.system_locale,
                        );
                        self.state = outcome.state.clone();
                        self.load_error = None;
                        self.conflict = None;
                        let global = outcome.state.shortcut.global.clone();
                        if let Some(input) = self.fields.get_mut(&FieldId::GlobalShortcut) {
                            input.set_text(&global);
                        }
                        self.notice = Some(SettingsNotice {
                            kind: NoticeKind::Success,
                            title: tr(lang, "common.applied").to_owned(),
                            message: format_config_outcome(lang, &outcome),
                        });
                        if defaults {
                            cx.emit(SettingsViewEvent::DefaultsRestored(outcome));
                        } else {
                            cx.emit(SettingsViewEvent::ConfigImported(outcome));
                        }
                    }
                    Err(error) => {
                        let lang = self.resolved_language();
                        self.notice = Some(SettingsNotice {
                            kind: NoticeKind::Error,
                            title: error.code().to_owned(),
                            message: describe_error(lang, &error),
                        });
                        cx.emit(SettingsViewEvent::ApplyFailed {
                            section: SettingsSection::Custom,
                            error,
                        });
                    }
                }
            }
            WorkerMessage::Backups(result) => match result {
                Ok(mut backups) => {
                    sort_backups(&mut backups);
                    self.backups = backups;
                }
                Err(error) => {
                    let lang = self.resolved_language();
                    self.notice = Some(SettingsNotice {
                        kind: NoticeKind::Error,
                        title: error.code().to_owned(),
                        message: describe_error(lang, &error),
                    });
                }
            },
            WorkerMessage::BackupCreated { result, backups } => {
                if let Some(mut list) = backups {
                    sort_backups(&mut list);
                    self.backups = list;
                }
                match result {
                    Ok(info) => {
                        let lang = self.resolved_language();
                        self.notice = Some(SettingsNotice {
                            kind: NoticeKind::Success,
                            title: tr(lang, "common.applied").to_owned(),
                            message: info.file_name.clone(),
                        });
                        cx.emit(SettingsViewEvent::BackupCreated(info));
                    }
                    Err(error) => {
                        let lang = self.resolved_language();
                        self.notice = Some(SettingsNotice {
                            kind: NoticeKind::Error,
                            title: error.code().to_owned(),
                            message: describe_error(lang, &error),
                        });
                    }
                }
            }
        }
        cx.notify();
    }

    /// 在失败收尾后触发插件列表刷新，避免 P11 已持久化撤销却显示旧状态。
    fn refresh_plugins_after_failure(&mut self, cx: &mut Context<Self>) {
        if self.busy || self.session_closed {
            return;
        }
        let Some(service) = self.service.as_ref().cloned() else {
            return;
        };
        let Some(lease) = service.worker_lease() else {
            return;
        };
        self.busy = true;
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            let _ = tx.send(WorkerMessage::Plugins(service.list_plugins()));
            drop(service);
            drop(lease);
        });
        self.poll_worker(rx, cx);
    }

    /// 清空表单字段内容；仅在服务确认成功后调用，避免失败时丢失用户输入。
    fn clear_fields(&mut self, clear: ClearFields) {
        let fields: &[FieldId] = match clear {
            ClearFields::None => &[],
            ClearFields::ItemShortcut => &[FieldId::ItemId, FieldId::ItemShortcut],
            ClearFields::IndexDir => &[FieldId::IndexDir],
            ClearFields::IgnorePattern => &[FieldId::IgnorePattern],
            ClearFields::CustomForm => &[
                FieldId::CustomName,
                FieldId::CustomKeyword,
                FieldId::CustomPrimary,
                FieldId::CustomSecondary,
            ],
        };
        for field in fields {
            if let Some(input) = self.fields.get_mut(field) {
                input.clear();
            }
        }
    }

    /// 显示本地校验错误（参数解析失败等），不启动后台任务也不改动配置。
    fn show_local_error(&mut self, error: SettingsError, cx: &mut Context<Self>) {
        let lang = self.resolved_language();
        self.notice = Some(SettingsNotice {
            kind: NoticeKind::Error,
            title: error.code().to_owned(),
            message: describe_error(lang, &error),
        });
        cx.emit(SettingsViewEvent::ApplyFailed {
            section: self.page_section(),
            error,
        });
        cx.notify();
    }

    /// 当前页面对应的设置分组，仅用于本地动作错误的事件归类。
    fn page_section(&self) -> SettingsSection {
        match self.page {
            SettingsPage::General => SettingsSection::General,
            SettingsPage::Appearance => SettingsSection::Appearance,
            SettingsPage::Shortcuts => SettingsSection::Shortcut,
            SettingsPage::Search => SettingsSection::Search,
            SettingsPage::Commands => SettingsSection::Custom,
            SettingsPage::Plugins => SettingsSection::Plugins,
            SettingsPage::Privacy => SettingsSection::Privacy,
            SettingsPage::Config => SettingsSection::General,
        }
    }

    /// 使尚未完成的异步剪贴板读取失效；任何按键、焦点切换或文本编辑都会改变目标选区。
    fn invalidate_pending_paste(&mut self) {
        self.paste_generation = self.paste_generation.wrapping_add(1);
    }

    /// 将剪贴板纯文本写入活动字段当前选区；组合态或空文本保持原样。
    ///
    /// 复用 `TextField::replace_text_in_range` 清洗换行/控制字符并替换选区，
    /// 不把正文写入日志、提示或持久化，避免剪贴板内容通过反馈或历史外泄。
    fn apply_paste_text_to_field(
        &mut self,
        field: FieldId,
        text: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if text.is_empty() || self.active_field != Some(field) {
            return false;
        }
        let Some(input) = self.fields.get_mut(&field) else {
            return false;
        };
        if input.is_composing() {
            return false;
        }
        let outcome = input.replace_text_in_range(None, text);
        if outcome.text_changed
            && matches!(
                field,
                FieldId::ShortcutTargetSearch | FieldId::AliasTargetSearch
            )
        {
            self.picker_highlight = 0;
        }
        if outcome.text_changed || outcome.composition_ended || outcome.caret_moved {
            window.invalidate_character_coordinates();
            cx.notify();
        }
        true
    }

    /// 处理一次显式剪贴板项：只提取纯文本或文件路径，非文本内容给出固定警告。
    fn paste_clipboard_item(
        &mut self,
        field: FieldId,
        item: &ClipboardItem,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(text) = clipboard_item_plain_text(item) else {
            self.report_paste_issue(ClipboardPasteIssue::Unsupported, cx);
            return false;
        };
        if text.is_empty() {
            self.report_paste_issue(ClipboardPasteIssue::Empty, cx);
            return false;
        }
        self.apply_paste_text_to_field(field, &text, window, cx)
    }

    /// 用户显式 Ctrl/⌘+V 时读取剪贴板；同步读取为空时回退异步读取，并丢弃过期响应。
    fn request_clipboard_paste(
        &mut self,
        field: FieldId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        self.invalidate_pending_paste();
        let generation = self.paste_generation;
        if let Some(item) = cx.read_from_clipboard() {
            self.paste_clipboard_item(field, &item, window, cx);
            return true;
        }
        let read = cx.read_from_clipboard_async();
        cx.spawn_in(window, async move |view, cx| {
            let result = read.await;
            let _ = cx.update(|window, app| {
                let _ = view.update(app, |view, cx| {
                    if view.paste_generation != generation || view.active_field != Some(field) {
                        return;
                    }
                    if view.fields.get(&field).is_some_and(TextField::is_composing) {
                        return;
                    }
                    match result {
                        Ok(Some(item)) => {
                            view.paste_clipboard_item(field, &item, window, cx);
                        }
                        Ok(None) => view.report_paste_issue(ClipboardPasteIssue::Empty, cx),
                        Err(error) => {
                            view.report_paste_issue(ClipboardPasteIssue::from_read_error(error), cx)
                        }
                    }
                });
            });
        })
        .detach();
        true
    }

    /// 显示不含剪贴板正文的空内容/读取失败反馈；调用方已保证输入和选区不被修改。
    fn report_paste_issue(&mut self, issue: ClipboardPasteIssue, cx: &mut Context<Self>) {
        let (kind, title, message) = match (self.resolved_language(), issue) {
            (Lang::ZhCn, ClipboardPasteIssue::Empty) => (
                NoticeKind::Warning,
                "剪贴板没有可粘贴的文本",
                "输入框和选区保持不变，可复制文本后再次按 Ctrl/⌘+V 重试，或手动输入。",
            ),
            (Lang::EnUs, ClipboardPasteIssue::Empty) => (
                NoticeKind::Warning,
                "Clipboard has no text to paste",
                "The field and selection are unchanged. Copy text and try Ctrl/⌘+V again, or type manually.",
            ),
            (Lang::ZhCn, ClipboardPasteIssue::Unsupported) => (
                NoticeKind::Warning,
                "剪贴板内容不是文本",
                "当前仅支持粘贴纯文本，输入框和选区保持不变。",
            ),
            (Lang::EnUs, ClipboardPasteIssue::Unsupported) => (
                NoticeKind::Warning,
                "Clipboard content is not text",
                "Only plain text can be pasted here; the field and selection are unchanged.",
            ),
            (Lang::ZhCn, ClipboardPasteIssue::Unavailable) => (
                NoticeKind::Error,
                "无法读取剪贴板",
                "当前环境无法访问剪贴板，输入框和选区保持不变，可手动输入或稍后重试。",
            ),
            (Lang::EnUs, ClipboardPasteIssue::Unavailable) => (
                NoticeKind::Error,
                "Clipboard unavailable",
                "The clipboard cannot be read here. The field and selection are unchanged; type manually or retry later.",
            ),
            (Lang::ZhCn, ClipboardPasteIssue::Denied) => (
                NoticeKind::Error,
                "剪贴板访问被拒绝",
                "未读取剪贴板内容，输入框和选区保持不变；请允许访问或改为手动输入。",
            ),
            (Lang::EnUs, ClipboardPasteIssue::Denied) => (
                NoticeKind::Error,
                "Clipboard access denied",
                "Clipboard content was not read. The field and selection are unchanged; grant access or type manually.",
            ),
        };
        self.notice = Some(SettingsNotice {
            kind,
            title: title.to_owned(),
            message: message.to_owned(),
        });
        cx.notify();
    }

    /// 键盘处理：组合键录入优先拦截（Esc 取消）；弹层用方向键/Enter 选择；
    /// 之后才是活动字段编辑与页面级 Esc 返回，避免录入组合被输入框吞掉。
    /// 输入法组合期间候选键与 Ctrl/⌘+V 均交给平台输入法，不切换候选或结束组合。
    fn on_key_down(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let key = event.keystroke.key.as_str();
        let key_lower = key.to_ascii_lowercase();
        let modifiers = event.keystroke.modifiers;
        self.invalidate_pending_paste();
        let composing = self
            .active_field
            .is_some_and(|field| self.fields.get(&field).is_some_and(TextField::is_composing));
        if let Some(capture) = self.capture {
            if key_lower == "escape" {
                self.cancel_shortcut_capture(cx);
                cx.stop_propagation();
                cx.notify();
                return;
            }
            if is_modifier_only_key(&key_lower) {
                cx.stop_propagation();
                return;
            }
            match shortcut_from_key_parts(
                key,
                modifiers.control,
                modifiers.alt,
                modifiers.shift,
                modifiers.platform,
            ) {
                Ok(shortcut) => {
                    self.capture = None;
                    if self
                        .notice
                        .as_ref()
                        .is_some_and(|notice| notice.title == "invalid-input")
                    {
                        self.notice = None;
                    }
                    if let Some(input) = self.fields.get_mut(&capture.field_id()) {
                        input.set_text(&shortcut);
                        input.move_end(false);
                    }
                    if capture == ShortcutCaptureKind::Global {
                        cx.stop_propagation();
                        self.rebind_global_shortcut(cx);
                        window.invalidate_character_coordinates();
                        cx.notify();
                        return;
                    }
                    self.active_field = Some(FieldId::ItemShortcut);
                    window.focus(&self.focus_handle, cx);
                    window.invalidate_character_coordinates();
                    cx.stop_propagation();
                    cx.notify();
                    return;
                }
                Err(reason) => {
                    // 保持录入状态便于直接重试；Esc 仍可取消并清除这条草稿错误。
                    self.notice = Some(SettingsNotice {
                        kind: NoticeKind::Error,
                        title: "invalid-input".to_owned(),
                        message: reason,
                    });
                    cx.stop_propagation();
                    cx.notify();
                    return;
                }
            }
        }
        if self.target_picker.is_some() && !composing {
            match key_lower.as_str() {
                "escape" => {
                    self.close_target_picker(cx);
                    cx.stop_propagation();
                    cx.notify();
                    return;
                }
                "down" => {
                    self.move_picker_highlight(1);
                    cx.stop_propagation();
                    cx.notify();
                    return;
                }
                "up" => {
                    self.move_picker_highlight(-1);
                    cx.stop_propagation();
                    cx.notify();
                    return;
                }
                "enter" => {
                    self.confirm_picker_highlight(window, cx);
                    cx.stop_propagation();
                    cx.notify();
                    return;
                }
                _ => {}
            }
        }
        let Some(active) = self.active_field else {
            if key_lower == "escape" {
                self.emit_close_event(SettingsViewEvent::BackRequested, cx);
                cx.stop_propagation();
                cx.notify();
            }
            return;
        };
        let mut handled = true;
        let mut changed = false;
        let mut enter = false;
        match key_lower.as_str() {
            "escape" if !composing => {
                self.active_field = None;
            }
            "enter" if !composing => {
                enter = true;
            }
            "backspace" if !composing => {
                if let Some(field) = self.fields.get_mut(&active) {
                    changed = field.backspace();
                }
            }
            "delete" if !composing => {
                if let Some(field) = self.fields.get_mut(&active) {
                    changed = field.delete_forward();
                }
            }
            "left" if !composing => {
                if let Some(field) = self.fields.get_mut(&active) {
                    changed = field.move_left(modifiers.shift);
                }
            }
            "right" if !composing => {
                if let Some(field) = self.fields.get_mut(&active) {
                    changed = field.move_right(modifiers.shift);
                }
            }
            "home" if !composing => {
                if let Some(field) = self.fields.get_mut(&active) {
                    field.move_home(modifiers.shift);
                    changed = true;
                }
            }
            "end" if !composing => {
                if let Some(field) = self.fields.get_mut(&active) {
                    field.move_end(modifiers.shift);
                    changed = true;
                }
            }
            "a" if !composing && modifiers.control => {
                if let Some(field) = self.fields.get_mut(&active) {
                    field.select_all();
                    changed = true;
                }
            }
            "v" if !composing && is_paste_shortcut(&key_lower, modifiers) => {
                self.request_clipboard_paste(active, window, cx);
            }
            _ => handled = false,
        }
        if changed
            && matches!(
                active,
                FieldId::ShortcutTargetSearch | FieldId::AliasTargetSearch
            )
        {
            self.picker_highlight = 0;
        }
        if enter {
            match active {
                FieldId::GlobalShortcut => self.rebind_global_shortcut(cx),
                FieldId::IndexDir => self.add_index_directory_from_field(cx),
                FieldId::IgnorePattern => self.add_ignore_pattern_from_field(cx),
                FieldId::ItemShortcut => self.add_item_shortcut_from_fields(cx),
                _ => {}
            }
        }
        if changed {
            window.invalidate_character_coordinates();
        }
        if handled || enter {
            cx.stop_propagation();
            cx.notify();
        }
    }

    /// 构造根视图：顶栏 + 左侧导航 + 右侧滚动内容；始终保持透明圆角窗口内的实色底。
    fn build_root(&self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let palette = palette_for(self.state.appearance.theme, self.options.system_dark);
        let lang = self.resolved_language();
        let viewport = window.viewport_size();
        let viewport_width = viewport.width.as_f32();
        let viewport_height = viewport.height.as_f32();
        div()
            .id("runba-settings-root")
            .size_full()
            .relative()
            .flex()
            .flex_col()
            .overflow_hidden()
            .bg(linear_gradient(
                180.0,
                linear_color_stop(palette.win_top, 0.0),
                linear_color_stop(palette.win_bottom, 1.0),
            ))
            .font(ui_font(450.0))
            .text_color(palette.text)
            .track_focus(&self.focus_handle)
            .key_context("runba-settings")
            .on_key_down(cx.listener(Self::on_key_down))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _event: &MouseDownEvent, window, cx| {
                    window.focus(&this.focus_handle, cx);
                    cx.notify();
                }),
            )
            .child(self.build_topbar(palette, lang, cx))
            .child(
                div()
                    .flex()
                    .flex_1()
                    .min_h(px(0.0))
                    .w_full()
                    .child(self.build_nav(palette, lang, cx))
                    .child(self.build_content(viewport_width, palette, lang, cx)),
            )
            .children(self.build_target_picker_overlay(
                viewport_width,
                viewport_height,
                palette,
                lang,
                cx,
            ))
            .into_any_element()
    }

    /// 顶栏：返回、标题/页面副标题与关闭按钮，保持原型 58px 高度。
    fn build_topbar(
        &self,
        palette: ThemePalette,
        lang: Lang,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let subtitle = format!(
            "{} · {}",
            tr(lang, self.page.title_key()),
            tr(lang, "app.local_config")
        );
        div()
            .flex_none()
            .h(px(TOPBAR_HEIGHT))
            .px(px(16.0))
            .flex()
            .items_center()
            .gap(px(10.0))
            .border_b_1()
            .border_color(palette.line)
            .child(
                div()
                    .id("settings-back")
                    .size(px(28.0))
                    .rounded(px(7.0))
                    .flex()
                    .items_center()
                    .justify_center()
                    .cursor_pointer()
                    .hover(move |style| style.bg(palette.hover))
                    .on_click(cx.listener(|this, _event: &ClickEvent, _window, cx| {
                        this.emit_close_event(SettingsViewEvent::BackRequested, cx);
                    }))
                    .child(mono_icon("arrow-left", 16.0, palette.muted)),
            )
            .child(
                div()
                    .font(display_font(610.0))
                    .text_size(px(15.0))
                    .text_color(palette.text)
                    .child(tr(lang, "app.title")),
            )
            .child(
                div()
                    .font(ui_font(420.0))
                    .text_size(px(11.0))
                    .text_color(palette.faint)
                    .child(subtitle),
            )
            .child(div().flex_1())
            .child(if self.busy {
                div()
                    .font(ui_font(450.0))
                    .text_size(px(10.5))
                    .text_color(palette.muted)
                    .child(tr(lang, "common.working"))
                    .into_any_element()
            } else {
                div().into_any_element()
            })
            .child(
                div()
                    .id("settings-close")
                    .size(px(28.0))
                    .rounded(px(7.0))
                    .flex()
                    .items_center()
                    .justify_center()
                    .cursor_pointer()
                    .hover(move |style| style.bg(palette.hover))
                    .on_click(cx.listener(|this, _event: &ClickEvent, _window, cx| {
                        this.emit_close_event(SettingsViewEvent::CloseRequested, cx);
                    }))
                    .child(mono_icon("close", 16.0, palette.muted)),
            )
            .into_any_element()
    }

    /// 左侧导航：八个分组、选中态与本地保存说明脚注。
    fn build_nav(&self, palette: ThemePalette, lang: Lang, cx: &mut Context<Self>) -> AnyElement {
        let mut nav = div()
            .flex_none()
            .w(px(NAV_WIDTH))
            .h_full()
            .border_r_1()
            .border_color(palette.line)
            .flex()
            .flex_col()
            .py(px(12.0))
            .px(px(10.0));
        for page in SettingsPage::ALL {
            let active = self.page == page;
            let mut item = div()
                .id(SharedString::from(format!(
                    "settings-nav-{}",
                    page.as_str()
                )))
                .h(px(36.0))
                .w_full()
                .mb(px(4.0))
                .px(px(11.0))
                .rounded(px(9.0))
                .flex()
                .items_center()
                .gap(px(10.0))
                .cursor_pointer();
            if active {
                item = item
                    .bg(palette.sel)
                    .border_1()
                    .border_color(palette.sel_border)
                    .text_color(palette.text);
            } else {
                item = item
                    .text_color(palette.muted)
                    .hover(move |style| style.bg(palette.hover));
            }
            nav = nav.child(
                item.on_click(cx.listener(move |this, _event: &ClickEvent, _window, cx| {
                    this.select_page(page, cx);
                }))
                .child(mono_icon(
                    page.icon(),
                    16.0,
                    if active {
                        palette.accent
                    } else {
                        palette.muted
                    },
                ))
                .child(
                    div()
                        .font(ui_font(if active { 560.0 } else { 460.0 }))
                        .text_size(px(12.5))
                        .child(tr(lang, page.title_key())),
                ),
            );
        }
        nav = nav.child(div().flex_1()).child(
            div()
                .mx(px(4.0))
                .pt(px(12.0))
                .border_t_1()
                .border_color(palette.line)
                .flex()
                .items_start()
                .gap(px(6.0))
                .child(mono_icon("lock", 13.0, palette.faint))
                .child(
                    div()
                        .font(ui_font(420.0))
                        .text_size(px(10.0))
                        .line_height(px(15.0))
                        .text_color(palette.muted)
                        .child(tr(lang, "nav.footer")),
                ),
        );
        nav.into_any_element()
    }

    /// 右侧内容区：固定页头、提示条、可滚动页面卡片与底部留白。
    fn build_content(
        &self,
        viewport_width: f32,
        palette: ThemePalette,
        lang: Lang,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let header = div()
            .flex_none()
            .h(px(PAGE_HEADER_HEIGHT))
            .flex()
            .flex_col()
            .justify_center()
            .gap(px(4.0))
            .child(
                div()
                    .font(display_font(610.0))
                    .text_size(px(21.0))
                    .text_color(palette.text)
                    .child(tr(lang, self.page.title_key())),
            )
            .child(
                div()
                    .font(ui_font(420.0))
                    .text_size(px(11.5))
                    .line_height(px(16.0))
                    .text_color(palette.muted)
                    .child(tr(lang, self.page.desc_key())),
            )
            .into_any_element();
        let mut banner: Option<AnyElement> = None;
        if let Some(notice) = &self.notice {
            banner = Some(self.build_banner(
                notice.kind,
                &notice.title,
                &notice.message,
                true,
                palette,
                cx,
            ));
        } else if let Some(error) = &self.load_error {
            banner = Some(self.build_banner(
                NoticeKind::Error,
                tr(lang, "common.load_error"),
                &describe_error(lang, error),
                false,
                palette,
                cx,
            ));
        }
        let has_banner = banner.is_some();
        let body = self.build_page(viewport_width, palette, lang, cx);
        let content = div()
            .id("settings-scroll")
            .flex_1()
            .min_w(px(0.0))
            .h_full()
            .overflow_y_scroll()
            .px(px(CONTENT_PAD_X))
            .pt(px(CONTENT_TOP))
            .child(header)
            .children(banner)
            .child(if has_banner {
                div().mt(px(BANNER_GAP)).into_any_element()
            } else {
                div().into_any_element()
            })
            .child(body)
            .child(div().h(px(24.0)));
        div()
            .flex()
            .flex_1()
            .min_w(px(0.0))
            .h_full()
            .overflow_hidden()
            .child(content)
            .into_any_element()
    }

    /// 生成顶部提示条：成功/错误/警告/信息使用统一高度与就地关闭按钮。
    fn build_banner(
        &self,
        kind: NoticeKind,
        title: &str,
        message: &str,
        dismissible: bool,
        palette: ThemePalette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let (icon, color, border) = match kind {
            NoticeKind::Info => ("info", palette.accent, palette.accent_line),
            NoticeKind::Success => ("check", palette.success, palette.line_strong),
            NoticeKind::Warning => ("warning", palette.warning, palette.danger_border),
            NoticeKind::Error => ("alert", palette.danger, palette.danger_border),
        };
        let mut root = div()
            .flex_none()
            .w_full()
            .h(px(BANNER_HEIGHT))
            .mt(px(0.0))
            .px(px(14.0))
            .rounded(px(10.0))
            .border_1()
            .border_color(border)
            .bg(match kind {
                NoticeKind::Error => palette.danger_soft,
                NoticeKind::Warning => rgba(0xFFC46B12).into(),
                _ => palette.card,
            })
            .flex()
            .items_center()
            .gap(px(10.0))
            .child(mono_icon(icon, 16.0, color))
            .child(
                div()
                    .flex_1()
                    .min_w(px(0.0))
                    .flex()
                    .flex_col()
                    .gap(px(2.0))
                    .child(
                        div()
                            .font(ui_font(570.0))
                            .text_size(px(11.5))
                            .text_color(palette.text)
                            .whitespace_nowrap()
                            .overflow_hidden()
                            .text_ellipsis()
                            .child(title.to_owned()),
                    )
                    .child(
                        div()
                            .font(ui_font(420.0))
                            .text_size(px(10.0))
                            .line_height(px(14.0))
                            .text_color(palette.muted)
                            .whitespace_nowrap()
                            .overflow_hidden()
                            .text_ellipsis()
                            .child(message.to_owned()),
                    ),
            );
        if dismissible {
            root = root.child(
                div()
                    .id("settings-banner-dismiss")
                    .size(px(24.0))
                    .rounded(px(6.0))
                    .flex()
                    .items_center()
                    .justify_center()
                    .cursor_pointer()
                    .hover(move |style| style.bg(palette.hover))
                    .on_click(cx.listener(|this, _event: &ClickEvent, _window, cx| {
                        this.dismiss_notice(cx);
                    }))
                    .child(mono_icon("close", 12.0, palette.muted)),
            );
        }
        root.into_any_element()
    }

    /// 名称候选选择弹层：居中卡片、搜索框、可滚动候选列表与上下键/Enter/Esc 提示。
    fn build_target_picker_overlay(
        &self,
        viewport_width: f32,
        viewport_height: f32,
        palette: ThemePalette,
        lang: Lang,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let kind = self.target_picker?;
        let matches = self.picker_matches();
        let highlight = self.picker_highlight.min(matches.len().saturating_sub(1));
        let mut rows: Vec<AnyElement> = Vec::new();
        if matches.is_empty() {
            rows.push(
                div()
                    .w_full()
                    .py(px(46.0))
                    .px(px(20.0))
                    .flex()
                    .items_center()
                    .justify_center()
                    .font(ui_font(440.0))
                    .text_size(px(11.0))
                    .line_height(px(17.0))
                    .text_color(palette.muted)
                    .child(tr(lang, "target_picker.empty"))
                    .into_any_element(),
            );
        } else {
            for (index, target) in matches.iter().enumerate() {
                let selected = index == highlight;
                let target_id = target.id.clone();
                let source = if target.source.is_empty() {
                    tr(lang, "target_picker.source.unknown").to_owned()
                } else {
                    target.source.clone()
                };
                let mut row = div()
                    .id(SharedString::from(format!("target-picker-row-{index}")))
                    .w_full()
                    .h(px(TARGET_PICKER_ROW_HEIGHT))
                    .px(px(12.0))
                    .rounded(px(9.0))
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(10.0))
                    .cursor_pointer();
                if selected {
                    row = row
                        .bg(palette.sel)
                        .border_1()
                        .border_color(palette.accent_line);
                } else {
                    row = row.hover(move |style| style.bg(palette.hover));
                }
                rows.push(
                    row.on_click(cx.listener(move |this, _event: &ClickEvent, window, cx| {
                        this.choose_target(kind, &target_id, Some(window), cx);
                    }))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(10.0))
                            .min_w(px(0.0))
                            .child(mono_icon(
                                target_icon(target),
                                16.0,
                                if selected {
                                    palette.accent
                                } else {
                                    palette.muted
                                },
                            ))
                            .child(
                                div()
                                    .flex()
                                    .flex_col()
                                    .gap(px(2.0))
                                    .min_w(px(0.0))
                                    .child(
                                        div()
                                            .font(ui_font(560.0))
                                            .text_size(px(12.0))
                                            .text_color(palette.text)
                                            .whitespace_nowrap()
                                            .overflow_hidden()
                                            .text_ellipsis()
                                            .child(target.name.clone()),
                                    )
                                    .child(
                                        div()
                                            .font(mono_font(420.0))
                                            .text_size(px(9.5))
                                            .text_color(palette.faint)
                                            .whitespace_nowrap()
                                            .overflow_hidden()
                                            .text_ellipsis()
                                            .child(format!("{source} · {}", target.id)),
                                    ),
                            ),
                    )
                    .child(mono_icon("chevron-right", 14.0, palette.faint))
                    .into_any_element(),
                );
            }
        }
        let available_count = self.available_targets().len();
        let card = div()
            .id("target-picker-card")
            .w(px(TARGET_PICKER_WIDTH))
            .h(px(TARGET_PICKER_HEIGHT))
            .rounded(px(14.0))
            .border_1()
            .border_color(palette.line_strong)
            .bg(palette.popover)
            .overflow_hidden()
            .flex()
            .flex_col()
            .child(
                div()
                    .flex_none()
                    .h(px(TARGET_PICKER_HEADER_HEIGHT))
                    .px(px(20.0))
                    .flex()
                    .items_center()
                    .justify_between()
                    .border_b_1()
                    .border_color(palette.line)
                    .child(
                        div()
                            .font(display_font(600.0))
                            .text_size(px(14.0))
                            .text_color(palette.text)
                            .child(tr(lang, kind.title_key())),
                    )
                    .child(
                        div()
                            .id("target-picker-close")
                            .size(px(26.0))
                            .rounded(px(6.0))
                            .flex()
                            .items_center()
                            .justify_center()
                            .cursor_pointer()
                            .hover(move |style| style.bg(palette.hover))
                            .on_click(cx.listener(|this, _event: &ClickEvent, _window, cx| {
                                this.close_target_picker(cx);
                            }))
                            .child(mono_icon("close", 14.0, palette.muted)),
                    ),
            )
            .child(
                div()
                    .flex_none()
                    .h(px(TARGET_PICKER_SEARCH_HEIGHT))
                    .px(px(20.0))
                    .flex()
                    .items_center()
                    .child(self.build_input(
                        kind.search_field(),
                        tr(lang, "target_picker.search.placeholder"),
                        TARGET_PICKER_WIDTH - 40.0,
                        palette,
                        cx,
                    )),
            )
            .child(
                div()
                    .id("target-picker-list")
                    .flex_1()
                    .min_h(px(0.0))
                    .overflow_y_scroll()
                    .px(px(12.0))
                    .children(rows),
            )
            .child(
                div()
                    .flex_none()
                    .h(px(TARGET_PICKER_FOOTER_HEIGHT))
                    .px(px(20.0))
                    .flex()
                    .items_center()
                    .justify_between()
                    .border_t_1()
                    .border_color(palette.line)
                    .child(
                        div()
                            .font(ui_font(420.0))
                            .text_size(px(9.5))
                            .text_color(palette.faint)
                            .child(tr(lang, "target_picker.hint")),
                    )
                    .child(
                        div()
                            .font(ui_font(430.0))
                            .text_size(px(9.5))
                            .text_color(palette.faint)
                            .child(format!("{}/{}", matches.len(), available_count)),
                    ),
            );
        let _ = (viewport_width, viewport_height);
        Some(
            div()
                .id("target-picker-backdrop")
                .absolute()
                .top(px(0.0))
                .left(px(0.0))
                .right(px(0.0))
                .bottom(px(0.0))
                .bg(rgba(0x07080B8C))
                .flex()
                .items_center()
                .justify_center()
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|_this, _event: &MouseDownEvent, _window, cx| {
                        cx.stop_propagation();
                    }),
                )
                .child(card)
                .into_any_element(),
        )
    }

    /// 名称选择控件：显示已选条目名称（或按名称搜索占位），点击打开选择弹层。
    fn build_target_selector(
        &self,
        field: FieldId,
        kind: TargetPickerKind,
        placeholder: &str,
        width: f32,
        palette: ThemePalette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let selected_id = self.field_text(field).trim().to_owned();
        let is_empty = selected_id.is_empty();
        let display = if is_empty {
            placeholder.to_owned()
        } else {
            self.target_name(&selected_id)
        };
        let open = self.target_picker == Some(kind);
        div()
            .id(SharedString::from(format!(
                "target-selector-{}",
                kind.id_prefix()
            )))
            .flex_none()
            .w(px(width))
            .h(px(INPUT_HEIGHT))
            .rounded(px(8.0))
            .border_1()
            .border_color(if open {
                palette.accent_line
            } else {
                palette.line
            })
            .bg(if open {
                palette.card_strong
            } else {
                palette.card
            })
            .px(px(10.0))
            .flex()
            .items_center()
            .justify_between()
            .gap(px(8.0))
            .cursor_pointer()
            .hover(move |style| style.bg(palette.hover))
            .on_click(cx.listener(move |this, _event: &ClickEvent, _window, cx| {
                this.open_target_picker(kind, cx);
            }))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(7.0))
                    .min_w(px(0.0))
                    .child(mono_icon(
                        if is_empty { "search" } else { "check" },
                        13.0,
                        if is_empty {
                            palette.faint
                        } else {
                            palette.accent
                        },
                    ))
                    .child(
                        div()
                            .min_w(px(0.0))
                            .font(ui_font(if is_empty { 430.0 } else { 500.0 }))
                            .text_size(px(11.5))
                            .text_color(if is_empty {
                                palette.placeholder
                            } else {
                                palette.text
                            })
                            .whitespace_nowrap()
                            .overflow_hidden()
                            .text_ellipsis()
                            .child(display),
                    ),
            )
            .child(mono_icon("chevron-down", 13.0, palette.muted))
            .into_any_element()
    }

    /// 根据当前页面构建卡片列表；所有页面共享统一卡片、行与控件样式。
    fn build_page(
        &self,
        viewport_width: f32,
        palette: ThemePalette,
        lang: Lang,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let cards: Vec<AnyElement> = match self.page {
            SettingsPage::General => self.build_general_page(palette, lang, cx),
            SettingsPage::Appearance => {
                self.build_appearance_page(viewport_width, palette, lang, cx)
            }
            SettingsPage::Shortcuts => self.build_shortcuts_page(palette, lang, cx),
            SettingsPage::Search => self.build_search_page(palette, lang, cx),
            SettingsPage::Commands => self.build_commands_page(palette, lang, cx),
            SettingsPage::Plugins => self.build_plugins_page(palette, lang, cx),
            SettingsPage::Privacy => self.build_privacy_page(palette, lang, cx),
            SettingsPage::Config => self.build_config_page(palette, lang, cx),
        };
        div()
            .flex()
            .flex_col()
            .w_full()
            .gap(px(SECTION_GAP))
            .children(cards)
            .into_any_element()
    }

    /// 通用页：语言分段、开机启动开关与本地存储说明。
    fn build_general_page(
        &self,
        palette: ThemePalette,
        lang: Lang,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let language_control = self.segmented(
            "general-language",
            vec![
                (
                    LanguageSetting::System,
                    tr(lang, "general.language.system").to_owned(),
                ),
                (
                    LanguageSetting::ZhCn,
                    tr(lang, "general.language.zh").to_owned(),
                ),
                (
                    LanguageSetting::EnUs,
                    tr(lang, "general.language.en").to_owned(),
                ),
            ],
            self.state.general.language,
            palette,
            cx,
            SettingsView::apply_language,
        );
        let startup_control = self.toggle(
            "general-startup",
            self.state.general.start_on_boot,
            palette,
            cx,
            SettingsView::toggle_start_on_boot,
        );
        let card_one = self
            .card(palette)
            .child(self.row(
                palette,
                false,
                tr(lang, "general.language"),
                tr(lang, "general.language.desc"),
                language_control,
                self.font_scale(),
            ))
            .child(self.row(
                palette,
                true,
                tr(lang, "general.startup"),
                tr(lang, "general.startup.desc"),
                startup_control,
                self.font_scale(),
            ))
            .into_any_element();
        let scale = self.font_scale();
        let info = self
            .card(palette)
            .child(
                div()
                    .p(px(18.0))
                    .flex()
                    .flex_col()
                    .gap(px(8.0))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(8.0))
                            .child(mono_icon("info", 15.0, palette.accent))
                            .child(
                                div()
                                    .font(ui_font(590.0))
                                    .text_size(px(12.0 * scale))
                                    .text_color(palette.text)
                                    .child(tr(lang, "general.local.title")),
                            ),
                    )
                    .child(
                        div()
                            .font(ui_font(420.0))
                            .text_size(px(10.5 * scale))
                            .line_height(px(16.0 * scale))
                            .text_color(palette.muted)
                            .child(tr(lang, "general.local.desc")),
                    )
                    .child(
                        div()
                            .font(ui_font(440.0))
                            .text_size(px(10.0 * scale))
                            .text_color(palette.faint)
                            .child(format!(
                                "{} · v{}",
                                tr(lang, "general.version"),
                                crate::CRATE_VERSION
                            )),
                    ),
            )
            .into_any_element();
        vec![card_one, info]
    }

    /// 外观页：主题/字号/密度/宽度/动效五行卡片与实时首页预览卡片。
    fn build_appearance_page(
        &self,
        viewport_width: f32,
        palette: ThemePalette,
        lang: Lang,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let appearance = &self.state.appearance;
        let theme_control = self.segmented(
            "appearance-theme",
            vec![
                (
                    ThemeSetting::System,
                    tr(lang, "appearance.theme.system").to_owned(),
                ),
                (
                    ThemeSetting::Light,
                    tr(lang, "appearance.theme.light").to_owned(),
                ),
                (
                    ThemeSetting::Dark,
                    tr(lang, "appearance.theme.dark").to_owned(),
                ),
            ],
            appearance.theme,
            palette,
            cx,
            SettingsView::apply_theme,
        );
        let font_control = self.segmented(
            "appearance-font",
            vec![
                (
                    FontSize::Compact,
                    tr(lang, "appearance.font.compact").to_owned(),
                ),
                (
                    FontSize::Standard,
                    tr(lang, "appearance.font.standard").to_owned(),
                ),
                (
                    FontSize::Large,
                    tr(lang, "appearance.font.large").to_owned(),
                ),
            ],
            appearance.font_size,
            palette,
            cx,
            SettingsView::apply_font_size,
        );
        let density_control = self.segmented(
            "appearance-density",
            vec![
                (
                    IconDensity::Auto,
                    tr(lang, "appearance.density.auto").to_owned(),
                ),
                (
                    IconDensity::Six,
                    tr(lang, "appearance.density.six").to_owned(),
                ),
                (
                    IconDensity::Eight,
                    tr(lang, "appearance.density.eight").to_owned(),
                ),
            ],
            appearance.icon_density,
            palette,
            cx,
            SettingsView::apply_icon_density,
        );
        let width_control = self.segmented(
            "appearance-width",
            vec![
                (
                    WindowWidth::Standard,
                    tr(lang, "appearance.width.standard").to_owned(),
                ),
                (
                    WindowWidth::Compact,
                    tr(lang, "appearance.width.compact").to_owned(),
                ),
            ],
            appearance.window_width,
            palette,
            cx,
            SettingsView::apply_window_width,
        );
        let motion_control = self.segmented(
            "appearance-motion",
            vec![
                (
                    MotionSetting::System,
                    tr(lang, "appearance.motion.system").to_owned(),
                ),
                (
                    MotionSetting::Always,
                    tr(lang, "appearance.motion.always").to_owned(),
                ),
                (
                    MotionSetting::Reduced,
                    tr(lang, "appearance.motion.reduced").to_owned(),
                ),
            ],
            appearance.motion,
            palette,
            cx,
            SettingsView::apply_motion,
        );
        let scale = self.font_scale();
        let card_one = self
            .card(palette)
            .child(self.row(
                palette,
                false,
                tr(lang, "appearance.theme"),
                tr(lang, "appearance.theme.desc"),
                theme_control,
                scale,
            ))
            .child(self.row(
                palette,
                false,
                tr(lang, "appearance.font"),
                tr(lang, "appearance.font.desc"),
                font_control,
                scale,
            ))
            .child(self.row(
                palette,
                false,
                tr(lang, "appearance.density"),
                tr(lang, "appearance.density.desc"),
                density_control,
                scale,
            ))
            .child(self.row(
                palette,
                false,
                tr(lang, "appearance.width"),
                tr(lang, "appearance.width.desc"),
                width_control,
                scale,
            ))
            .child(self.row(
                palette,
                true,
                tr(lang, "appearance.motion"),
                tr(lang, "appearance.motion.desc"),
                motion_control,
                scale,
            ))
            .into_any_element();
        let preview_available =
            (viewport_width - NAV_WIDTH - CONTENT_PAD_X * 2.0 - ROW_PAD_X * 2.0).max(320.0);
        let preview_width = appearance.window_width.pixels().min(preview_available);
        let columns = appearance.icon_density.columns(appearance.window_width);
        let preview_card = self
            .card(palette)
            .child(
                div()
                    .p(px(16.0))
                    .flex()
                    .flex_col()
                    .gap(px(10.0))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .child(
                                div()
                                    .font(ui_font(590.0))
                                    .text_size(px(11.5 * scale))
                                    .text_color(palette.text)
                                    .child(tr(lang, "appearance.preview.title")),
                            )
                            .child(
                                div()
                                    .font(ui_font(430.0))
                                    .text_size(px(10.0 * scale))
                                    .text_color(palette.faint)
                                    .child(tr(lang, "appearance.preview.desc")),
                            ),
                    )
                    .child(
                        div()
                            .w_full()
                            .h(px(152.0))
                            .flex()
                            .justify_center()
                            .child(self.build_preview(preview_width, columns, palette, lang)),
                    ),
            )
            .into_any_element();
        vec![card_one, preview_card]
    }

    /// 首页预览：按当前主题、宽度、列数与字号绘制输入行和一排图标格。
    fn build_preview(
        &self,
        width: f32,
        columns: usize,
        palette: ThemePalette,
        lang: Lang,
    ) -> AnyElement {
        let scale = self.font_scale();
        let padding = 14.0;
        let gap = 6.0;
        let cols = columns.clamp(4, 8);
        let cell_width =
            ((width - padding * 2.0 - gap * (cols as f32 - 1.0)) / cols as f32).max(40.0);
        let mut grid = div().flex().items_start().gap(px(gap)).px(px(padding));
        for index in 0..cols {
            let (icon_key, label) = PREVIEW_ITEMS[index.min(PREVIEW_ITEMS.len() - 1)];
            let image = cached_icon_image(icon_key);
            let mut tile = div()
                .w(px(cell_width))
                .h(px(78.0))
                .rounded(px(10.0))
                .flex()
                .flex_col()
                .items_center()
                .justify_center()
                .gap(px(6.0));
            if index == 0 {
                tile = tile.bg(palette.sel);
            }
            grid = grid.child(
                tile.child(
                    img(ImageSource::Image(image))
                        .w(px(34.0))
                        .h(px(34.0))
                        .flex_none(),
                )
                .child(
                    div()
                        .font(ui_font(490.0))
                        .text_size(px(9.5 * scale))
                        .text_color(if index == 0 {
                            palette.text
                        } else {
                            palette.text2
                        })
                        .child(label),
                ),
            );
        }
        div()
            .w(px(width))
            .h(px(152.0))
            .rounded(px(12.0))
            .border_1()
            .border_color(
                if palette.kind == runba_launcher_view::theme::ThemeKind::Dark {
                    palette.line_strong
                } else {
                    palette.line
                },
            )
            .bg(linear_gradient(
                180.0,
                linear_color_stop(palette.win_top, 0.0),
                linear_color_stop(palette.win_bottom, 1.0),
            ))
            .overflow_hidden()
            .flex()
            .flex_col()
            .child(
                div()
                    .h(px(52.0))
                    .flex()
                    .items_center()
                    .gap(px(7.0))
                    .px(px(16.0))
                    .child(
                        div()
                            .w(px(2.0))
                            .h(px(17.0))
                            .rounded(px(1.0))
                            .bg(palette.accent),
                    )
                    .child(
                        div()
                            .font(ui_font(430.0))
                            .text_size(px(12.5 * scale))
                            .text_color(palette.placeholder)
                            .child(tr(lang, "appearance.preview.placeholder")),
                    ),
            )
            .child(div().h(px(1.0)).w_full().bg(palette.line))
            .child(div().pt(px(10.0)).child(grid))
            .into_any_element()
    }

    /// 快捷键页：当前全局键、改键输入、冲突候选卡片与独立快捷键列表。
    fn build_shortcuts_page(
        &self,
        palette: ThemePalette,
        lang: Lang,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let scale = self.font_scale();
        let active_badge = div()
            .h(px(28.0))
            .px(px(11.0))
            .rounded(px(7.0))
            .border_1()
            .border_color(palette.accent_line)
            .bg(palette.accent_soft)
            .flex()
            .items_center()
            .gap(px(6.0))
            .child(mono_icon("keyboard", 14.0, palette.accent))
            .child(
                div()
                    .font(ui_font(580.0))
                    .text_size(px(11.5 * scale))
                    .text_color(palette.accent)
                    .child(self.state.shortcut.global.clone()),
            )
            .into_any_element();
        let capturing_global = self.capture == Some(ShortcutCaptureKind::Global);
        let global_placeholder = if capturing_global {
            tr(lang, "shortcuts.capture.placeholder")
        } else {
            tr(lang, "shortcuts.new.placeholder")
        };
        let rebind_controls = div()
            .flex()
            .items_center()
            .gap(px(8.0))
            .child(self.build_input(
                FieldId::GlobalShortcut,
                global_placeholder,
                SHORTCUT_INPUT_WIDTH,
                palette,
                cx,
            ))
            .child(self.button(
                "shortcut-capture",
                if capturing_global {
                    tr(lang, "shortcuts.recording")
                } else {
                    tr(lang, "shortcuts.record")
                },
                CAPTURE_BUTTON_WIDTH,
                palette,
                if capturing_global {
                    ButtonKind::Primary
                } else {
                    ButtonKind::Secondary
                },
                cx,
                SettingsView::toggle_global_capture,
            ))
            .child(self.button(
                "shortcut-rebind",
                tr(lang, "shortcuts.apply"),
                SMALL_BUTTON_WIDTH,
                palette,
                ButtonKind::Primary,
                cx,
                SettingsView::rebind_global_shortcut,
            ))
            .into_any_element();
        let mut cards = vec![
            self.card(palette)
                .child(self.row(
                    palette,
                    false,
                    tr(lang, "shortcuts.global"),
                    tr(lang, "shortcuts.global.desc"),
                    active_badge,
                    scale,
                ))
                .child(self.row(
                    palette,
                    true,
                    tr(lang, "shortcuts.new"),
                    tr(lang, "shortcuts.new.desc"),
                    rebind_controls,
                    scale,
                ))
                .into_any_element(),
        ];
        if let Some(conflict) = &self.conflict {
            let chips = conflict
                .suggestions
                .iter()
                .take(3)
                .enumerate()
                .map(|(index, suggestion)| {
                    let suggestion = suggestion.clone();
                    self.button_owned(
                        format!("shortcut-suggestion-{index}"),
                        suggestion.clone(),
                        SUGGESTION_CHIP_WIDTH,
                        palette,
                        ButtonKind::Secondary,
                        cx,
                        move |this, cx| this.set_global_shortcut(&suggestion, cx),
                    )
                })
                .collect::<Vec<_>>();
            cards.push(
                div()
                    .id("shortcut-conflict-card")
                    .w_full()
                    .h(px(CONFLICT_CARD_HEIGHT))
                    .rounded(px(14.0))
                    .border_1()
                    .border_color(palette.danger_border)
                    .bg(palette.danger_soft)
                    .px(px(ROW_PAD_X))
                    .pt(px(12.0))
                    .flex()
                    .flex_col()
                    .gap(px(7.0))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(8.0))
                            .child(mono_icon("warning", 15.0, palette.warning))
                            .child(
                                div()
                                    .font(ui_font(590.0))
                                    .text_size(px(11.5 * scale))
                                    .text_color(palette.text)
                                    .child(format!(
                                        "{} · {} → {}",
                                        tr(lang, "shortcuts.conflict.title"),
                                        conflict.requested,
                                        conflict.active
                                    )),
                            )
                            .child(
                                div()
                                    .font(ui_font(420.0))
                                    .text_size(px(10.0 * scale))
                                    .text_color(palette.muted)
                                    .child(tr(lang, "shortcuts.conflict.desc")),
                            ),
                    )
                    .child(div().flex().items_center().gap(px(8.0)).children(chips))
                    .into_any_element(),
            );
        }
        let capturing_item = self.capture == Some(ShortcutCaptureKind::Item);
        let target_selector = self.build_target_selector(
            FieldId::ItemId,
            TargetPickerKind::Shortcut,
            tr(lang, "shortcuts.target.placeholder"),
            INPUT_WIDTH,
            palette,
            cx,
        );
        let item_shortcut_input = self.build_input(
            FieldId::ItemShortcut,
            if capturing_item {
                tr(lang, "shortcuts.capture.placeholder")
            } else {
                tr(lang, "shortcuts.item.shortcut")
            },
            SHORTCUT_INPUT_WIDTH,
            palette,
            cx,
        );
        let item_controls = div()
            .flex()
            .items_center()
            .gap(px(8.0))
            .child(item_shortcut_input)
            .child(self.button(
                "shortcut-item-capture",
                if capturing_item {
                    tr(lang, "shortcuts.recording")
                } else {
                    tr(lang, "shortcuts.record")
                },
                CAPTURE_BUTTON_WIDTH,
                palette,
                if capturing_item {
                    ButtonKind::Primary
                } else {
                    ButtonKind::Secondary
                },
                cx,
                SettingsView::toggle_item_capture,
            ))
            .child(self.button(
                "shortcut-item-add",
                tr(lang, "shortcuts.add"),
                SMALL_BUTTON_WIDTH,
                palette,
                ButtonKind::Primary,
                cx,
                SettingsView::add_item_shortcut_from_fields,
            ))
            .into_any_element();
        let items_empty = self.state.shortcut.item_shortcuts.is_empty();
        let mut items_card = self
            .card(palette)
            .child(self.row(
                palette,
                false,
                tr(lang, "shortcuts.item.title"),
                tr(lang, "shortcuts.item.desc"),
                target_selector,
                scale,
            ))
            .child(self.row(
                palette,
                items_empty,
                tr(lang, "shortcuts.shortcut.label"),
                tr(lang, "shortcuts.shortcut.desc"),
                item_controls,
                scale,
            ));
        if items_empty {
            items_card =
                items_card.child(self.list_empty_row(tr(lang, "shortcuts.empty"), palette, scale));
        } else {
            for (index, item) in self.state.shortcut.item_shortcuts.iter().enumerate() {
                let item_id = item.item_id.clone();
                let display_name = self.target_name(&item.item_id);
                let source = self
                    .target_source(&item.item_id)
                    .unwrap_or_else(|| tr(lang, "target_picker.source.unknown").to_owned());
                let last = index + 1 == self.state.shortcut.item_shortcuts.len();
                items_card = items_card.child(
                    div()
                        .w_full()
                        .h(px(LIST_ROW_HEIGHT))
                        .px(px(ROW_PAD_X))
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap(px(12.0))
                        .when_style(!last, palette, |style| {
                            style.border_b_1().border_color(palette.line)
                        })
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap(px(10.0))
                                .min_w(px(0.0))
                                .child(mono_icon("keyboard", 14.0, palette.muted))
                                .child(
                                    div()
                                        .flex()
                                        .flex_col()
                                        .gap(px(1.0))
                                        .min_w(px(0.0))
                                        .child(
                                            div()
                                                .font(ui_font(560.0))
                                                .text_size(px(11.5))
                                                .text_color(palette.text)
                                                .whitespace_nowrap()
                                                .overflow_hidden()
                                                .text_ellipsis()
                                                .child(display_name),
                                        )
                                        .child(
                                            div()
                                                .font(ui_font(420.0))
                                                .text_size(px(9.5))
                                                .text_color(palette.muted)
                                                .child(source),
                                        ),
                                )
                                .child(
                                    div()
                                        .h(px(24.0))
                                        .px(px(8.0))
                                        .rounded(px(6.0))
                                        .bg(palette.card_strong)
                                        .flex()
                                        .items_center()
                                        .font(ui_font(540.0))
                                        .text_size(px(10.5))
                                        .text_color(palette.accent)
                                        .child(item.shortcut.clone()),
                                ),
                        )
                        .child(self.button_owned(
                            format!("shortcut-item-remove-{index}"),
                            tr(lang, "shortcuts.remove").to_owned(),
                            56.0,
                            palette,
                            ButtonKind::Secondary,
                            cx,
                            move |this, cx| this.remove_item_shortcut(&item_id, cx),
                        )),
                );
            }
        }
        cards.push(items_card.into_any_element());
        cards
    }

    /// 搜索页：额外索引目录与忽略列表两组卡片，各自支持输入添加与逐行移除。
    fn build_search_page(
        &self,
        palette: ThemePalette,
        lang: Lang,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let scale = self.font_scale();
        let index_controls = div()
            .flex()
            .items_center()
            .gap(px(8.0))
            .child(self.build_input(
                FieldId::IndexDir,
                tr(lang, "search.index.placeholder"),
                INPUT_WIDTH,
                palette,
                cx,
            ))
            .child(self.button(
                "search-index-add",
                tr(lang, "search.index.add"),
                ADD_BUTTON_WIDTH,
                palette,
                ButtonKind::Primary,
                cx,
                SettingsView::add_index_directory_from_field,
            ))
            .into_any_element();
        let mut index_card = self.card(palette).child(self.row(
            palette,
            self.state.search.index_directories.is_empty(),
            tr(lang, "search.index.title"),
            tr(lang, "search.index.desc"),
            index_controls,
            scale,
        ));
        if self.state.search.index_directories.is_empty() {
            index_card = index_card.child(self.list_empty_row(
                tr(lang, "search.index.empty"),
                palette,
                scale,
            ));
        } else {
            for (index, path) in self.state.search.index_directories.iter().enumerate() {
                let path_for_remove = path.clone();
                let last = index + 1 == self.state.search.index_directories.len();
                index_card = index_card.child(
                    div()
                        .w_full()
                        .h(px(LIST_ROW_HEIGHT))
                        .px(px(ROW_PAD_X))
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap(px(12.0))
                        .when_style(!last, palette, |style| {
                            style.border_b_1().border_color(palette.line)
                        })
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap(px(9.0))
                                .min_w(px(0.0))
                                .child(mono_icon("folder", 14.0, palette.muted))
                                .child(
                                    div()
                                        .font(ui_font(450.0))
                                        .text_size(px(11.0))
                                        .text_color(palette.text2)
                                        .whitespace_nowrap()
                                        .overflow_hidden()
                                        .text_ellipsis()
                                        .child(path.clone()),
                                ),
                        )
                        .child(self.button_owned(
                            format!("search-index-remove-{index}"),
                            tr(lang, "shortcuts.remove").to_owned(),
                            56.0,
                            palette,
                            ButtonKind::Secondary,
                            cx,
                            move |this, cx| this.remove_index_directory(&path_for_remove, cx),
                        )),
                );
            }
        }
        let ignore_controls = div()
            .flex()
            .items_center()
            .gap(px(8.0))
            .child(self.build_input(
                FieldId::IgnorePattern,
                tr(lang, "search.ignore.placeholder"),
                INPUT_WIDTH,
                palette,
                cx,
            ))
            .child(self.button(
                "search-ignore-add",
                tr(lang, "search.ignore.add"),
                ADD_BUTTON_WIDTH,
                palette,
                ButtonKind::Primary,
                cx,
                SettingsView::add_ignore_pattern_from_field,
            ))
            .into_any_element();
        let mut ignore_card = self.card(palette).child(self.row(
            palette,
            self.state.search.ignore_patterns.is_empty(),
            tr(lang, "search.ignore.title"),
            tr(lang, "search.ignore.desc"),
            ignore_controls,
            scale,
        ));
        if self.state.search.ignore_patterns.is_empty() {
            ignore_card = ignore_card.child(self.list_empty_row(
                tr(lang, "search.ignore.empty"),
                palette,
                scale,
            ));
        } else {
            for (index, pattern) in self.state.search.ignore_patterns.iter().enumerate() {
                let pattern_for_remove = pattern.clone();
                let last = index + 1 == self.state.search.ignore_patterns.len();
                ignore_card = ignore_card.child(
                    div()
                        .w_full()
                        .h(px(LIST_ROW_HEIGHT))
                        .px(px(ROW_PAD_X))
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap(px(12.0))
                        .when_style(!last, palette, |style| {
                            style.border_b_1().border_color(palette.line)
                        })
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap(px(9.0))
                                .min_w(px(0.0))
                                .child(mono_icon("sliders", 14.0, palette.muted))
                                .child(
                                    div()
                                        .font(mono_font(500.0))
                                        .text_size(px(11.0))
                                        .text_color(palette.text2)
                                        .child(pattern.clone()),
                                ),
                        )
                        .child(self.button_owned(
                            format!("search-ignore-remove-{index}"),
                            tr(lang, "shortcuts.remove").to_owned(),
                            56.0,
                            palette,
                            ButtonKind::Secondary,
                            cx,
                            move |this, cx| this.remove_ignore_pattern(&pattern_for_remove, cx),
                        )),
                );
            }
        }
        vec![
            index_card.into_any_element(),
            ignore_card.into_any_element(),
        ]
    }

    /// 自定义命令页：二级页签、对应表单卡片和已添加列表。
    fn build_commands_page(
        &self,
        palette: ThemePalette,
        lang: Lang,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let scale = self.font_scale();
        let mut tabs = div().flex().items_center().gap(px(COMMAND_TAB_GAP));
        for tab in CommandTab::ALL {
            let active = self.command_tab == tab;
            let mut item = div()
                .id(SharedString::from(format!(
                    "commands-tab-{}",
                    tab.title_key()
                )))
                .w(px(COMMAND_TAB_WIDTH))
                .h(px(COMMAND_TAB_HEIGHT))
                .rounded(px(8.0))
                .border_1()
                .border_color(if active {
                    palette.line_strong
                } else {
                    palette.line
                })
                .bg(if active {
                    palette.sel
                } else {
                    palette.card_strong
                })
                .flex()
                .items_center()
                .justify_center()
                .cursor_pointer()
                .font(ui_font(if active { 570.0 } else { 450.0 }))
                .text_size(px(11.0 * scale))
                .text_color(if active { palette.text } else { palette.muted });
            if !active {
                item = item.hover(move |style| style.bg(palette.hover));
            }
            tabs = tabs.child(
                item.on_click(cx.listener(move |this, _event: &ClickEvent, _window, cx| {
                    this.select_command_tab(tab, cx);
                }))
                .child(tr(lang, tab.title_key())),
            );
        }
        let mut form = self.card(palette);
        let input_width = INPUT_WIDTH;
        if self.command_tab == CommandTab::Alias {
            let target_control = self.build_target_selector(
                FieldId::CustomName,
                TargetPickerKind::Alias,
                tr(lang, "commands.target.placeholder"),
                input_width,
                palette,
                cx,
            );
            let target_label = div()
                .flex()
                .flex_col()
                .gap(px(3.0))
                .min_w(px(0.0))
                .child(
                    div()
                        .font(ui_font(550.0))
                        .text_size(px(12.0 * scale))
                        .text_color(palette.text)
                        .child(tr(lang, "commands.target.label")),
                )
                .child(
                    div()
                        .font(ui_font(420.0))
                        .text_size(px(10.0 * scale))
                        .line_height(px(14.0 * scale))
                        .text_color(palette.muted)
                        .child(tr(lang, "commands.target.desc")),
                );
            form = form
                .child(
                    div()
                        .w_full()
                        .h(px(ROW_HEIGHT))
                        .px(px(ROW_PAD_X))
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap(px(16.0))
                        .border_b_1()
                        .border_color(palette.line)
                        .child(target_label)
                        .child(target_control),
                )
                .child(self.form_row_last(
                    palette,
                    tr(lang, "commands.alias"),
                    FieldId::CustomKeyword,
                    tr(lang, "commands.alias.placeholder"),
                    input_width,
                    cx,
                ));
        } else {
            let (primary_label, primary_placeholder, secondary) = match self.command_tab {
                CommandTab::WebSearch => (
                    tr(lang, "commands.url"),
                    tr(lang, "commands.url.placeholder"),
                    None,
                ),
                CommandTab::Folder => (
                    tr(lang, "commands.path"),
                    tr(lang, "commands.path.placeholder"),
                    None,
                ),
                CommandTab::Template => (tr(lang, "commands.template"), "你好，{query}", None),
                CommandTab::Command => (
                    tr(lang, "commands.program"),
                    "C:\\Tools\\tool.exe",
                    Some(tr(lang, "commands.args")),
                ),
                CommandTab::Alias => unreachable!("alias handled above"),
            };
            form = form
                .child(self.form_row(
                    palette,
                    tr(lang, "commands.name"),
                    FieldId::CustomName,
                    tr(lang, "commands.name.placeholder"),
                    input_width,
                    cx,
                ))
                .child(self.form_row(
                    palette,
                    tr(lang, "commands.keyword"),
                    FieldId::CustomKeyword,
                    tr(lang, "commands.keyword.placeholder"),
                    input_width,
                    cx,
                ));
            form = form.child(self.form_row(
                palette,
                primary_label,
                FieldId::CustomPrimary,
                primary_placeholder,
                input_width,
                cx,
            ));
            if let Some(label) = secondary {
                form = form.child(self.form_row(
                    palette,
                    label,
                    FieldId::CustomSecondary,
                    "--query {query}",
                    input_width,
                    cx,
                ));
            }
        }
        let add_button = self.button(
            "commands-add",
            if self.command_tab == CommandTab::Alias {
                tr(lang, "commands.add.alias")
            } else {
                tr(lang, "commands.add")
            },
            ADD_BUTTON_WIDTH,
            palette,
            ButtonKind::Primary,
            cx,
            SettingsView::add_custom_from_form,
        );
        form = form.child(
            div()
                .w_full()
                .h(px(COMMAND_FORM_ACTION_HEIGHT))
                .px(px(ROW_PAD_X))
                .flex()
                .items_center()
                .justify_end()
                .child(add_button),
        );
        let mut list = self.card(palette);
        let mut row_count = 0usize;
        match self.command_tab {
            CommandTab::Alias => {
                if self.state.custom.aliases.is_empty() {
                    list = list.child(self.list_empty_row(
                        tr(lang, "commands.aliases.empty"),
                        palette,
                        scale,
                    ));
                } else {
                    for binding in &self.state.custom.aliases {
                        row_count += 1;
                        let item_id = binding.item_id.clone();
                        let row_key = format!("alias-{}", binding.item_id);
                        let display_name = self.target_name(&binding.item_id);
                        let detail = format!("{} · {}", tr(lang, "commands.alias"), binding.alias);
                        let last = row_count == self.state.custom.aliases.len();
                        list = list.child(self.command_list_row(
                            palette,
                            &row_key,
                            "tag",
                            &display_name,
                            &detail,
                            last,
                            cx,
                            move |this, cx| this.remove_alias(&item_id, cx),
                        ));
                    }
                }
            }
            _ => {
                let entries: Vec<&CustomEntry> = self
                    .state
                    .custom
                    .entries
                    .iter()
                    .filter(|entry| entry_matches_tab(entry, self.command_tab))
                    .collect();
                if entries.is_empty() {
                    list =
                        list.child(self.list_empty_row(tr(lang, "commands.empty"), palette, scale));
                } else {
                    for entry in entries {
                        row_count += 1;
                        let id = entry.id.clone();
                        let (icon, detail) = entry_summary(entry);
                        let last = row_count
                            == self
                                .state
                                .custom
                                .entries
                                .iter()
                                .filter(|item| entry_matches_tab(item, self.command_tab))
                                .count();
                        let row_key = format!("entry-{}", entry.id);
                        list = list.child(self.command_list_row(
                            palette,
                            &row_key,
                            icon,
                            &format!("{} · {}", entry.name, entry.keyword),
                            &detail,
                            last,
                            cx,
                            move |this, cx| this.remove_custom_entry(&id, cx),
                        ));
                    }
                }
            }
        }
        vec![
            div()
                .w_full()
                .h(px(COMMAND_TAB_HEIGHT))
                .flex()
                .items_center()
                .child(tabs)
                .into_any_element(),
            form.into_any_element(),
            list.into_any_element(),
        ]
    }

    /// 自定义表单的一行：左侧标签，右侧固定宽度输入框。
    fn form_row(
        &self,
        palette: ThemePalette,
        label: &str,
        field: FieldId,
        placeholder: &str,
        width: f32,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let scale = self.font_scale();
        div()
            .w_full()
            .h(px(ROW_HEIGHT))
            .px(px(ROW_PAD_X))
            .flex()
            .items_center()
            .justify_between()
            .gap(px(16.0))
            .border_b_1()
            .border_color(palette.line)
            .child(
                div()
                    .font(ui_font(550.0))
                    .text_size(px(12.0 * scale))
                    .text_color(palette.text)
                    .child(label.to_owned()),
            )
            .child(self.build_input(field, placeholder, width, palette, cx))
            .into_any_element()
    }

    /// 自定义表单最后一行：保留无底部分割线版本避免与动作行出现双线。
    fn form_row_last(
        &self,
        palette: ThemePalette,
        label: &str,
        field: FieldId,
        placeholder: &str,
        width: f32,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let scale = self.font_scale();
        div()
            .w_full()
            .h(px(ROW_HEIGHT))
            .px(px(ROW_PAD_X))
            .flex()
            .items_center()
            .justify_between()
            .gap(px(16.0))
            .child(
                div()
                    .font(ui_font(550.0))
                    .text_size(px(12.0 * scale))
                    .text_color(palette.text)
                    .child(label.to_owned()),
            )
            .child(self.build_input(field, placeholder, width, palette, cx))
            .into_any_element()
    }

    /// 自定义已添加列表行：图标、名称/触发词、详情摘要与移除按钮。
    /// 参数对应行内容与回调，保持扁平便于各列表复用同一渲染结构。
    #[allow(clippy::too_many_arguments)]
    fn command_list_row<F>(
        &self,
        palette: ThemePalette,
        row_key: &str,
        icon: &str,
        title: &str,
        detail: &str,
        last: bool,
        cx: &mut Context<Self>,
        on_remove: F,
    ) -> AnyElement
    where
        F: Fn(&mut SettingsView, &mut Context<SettingsView>) + 'static,
    {
        let mut row = div()
            .w_full()
            .h(px(LIST_ROW_HEIGHT))
            .px(px(ROW_PAD_X))
            .flex()
            .items_center()
            .justify_between()
            .gap(px(12.0));
        if !last {
            row = row.border_b_1().border_color(palette.line);
        }
        row.child(
            div()
                .flex()
                .items_center()
                .gap(px(9.0))
                .min_w(px(0.0))
                .child(mono_icon(icon, 14.0, palette.muted))
                .child(
                    div()
                        .font(ui_font(540.0))
                        .text_size(px(11.0))
                        .text_color(palette.text)
                        .whitespace_nowrap()
                        .overflow_hidden()
                        .text_ellipsis()
                        .child(title.to_owned()),
                )
                .child(
                    div()
                        .font(ui_font(420.0))
                        .text_size(px(10.0))
                        .text_color(palette.muted)
                        .whitespace_nowrap()
                        .overflow_hidden()
                        .text_ellipsis()
                        .child(detail.to_owned()),
                ),
        )
        .child(self.button_owned(
            SharedString::from(format!("row-remove-{row_key}")),
            tr(self.resolved_language(), "shortcuts.remove").to_owned(),
            56.0,
            palette,
            ButtonKind::Secondary,
            cx,
            on_remove,
        ))
        .into_any_element()
    }

    /// 插件页：开发者模式、真实 P11 插件权限列表与数据清除入口。
    fn build_plugins_page(
        &self,
        palette: ThemePalette,
        lang: Lang,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let scale = self.font_scale();
        let dev_toggle = self.toggle(
            "plugins-developer-mode",
            self.state.plugins.developer_mode,
            palette,
            cx,
            SettingsView::toggle_developer_mode,
        );
        let mut cards = vec![
            self.card(palette)
                .child(self.row(
                    palette,
                    true,
                    tr(lang, "plugins.dev_mode"),
                    tr(lang, "plugins.dev_mode.desc"),
                    dev_toggle,
                    scale,
                ))
                .into_any_element(),
        ];
        cards.push(
            self.card(palette)
                .child(
                    div()
                        .h(px(PLUGIN_HEADER_HEIGHT))
                        .px(px(ROW_PAD_X))
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap(px(12.0))
                        .child(
                            div()
                                .flex()
                                .flex_col()
                                .gap(px(2.0))
                                .child(
                                    div()
                                        .font(ui_font(590.0))
                                        .text_size(px(12.0 * scale))
                                        .text_color(palette.text)
                                        .child(tr(lang, "plugins.permissions")),
                                )
                                .child(
                                    div()
                                        .font(ui_font(420.0))
                                        .text_size(px(10.0 * scale))
                                        .text_color(palette.muted)
                                        .child(tr(lang, "plugins.permissions.desc")),
                                ),
                        )
                        .child(
                            div()
                                .font(ui_font(440.0))
                                .text_size(px(10.0 * scale))
                                .text_color(palette.faint)
                                .child(format!("{}", self.plugins.len())),
                        ),
                )
                .into_any_element(),
        );
        if self.plugins.is_empty() {
            cards.push(
                self.card(palette)
                    .child(
                        div()
                            .px(px(ROW_PAD_X))
                            .py(px(18.0))
                            .font(ui_font(440.0))
                            .text_size(px(11.0 * scale))
                            .text_color(palette.muted)
                            .child(tr(lang, "plugins.none")),
                    )
                    .into_any_element(),
            );
            return cards;
        }
        for (plugin_index, plugin) in self.plugins.iter().enumerate() {
            let plugin_id = plugin.plugin_id.clone();
            let mut card = self.card(palette).child(
                div()
                    .h(px(PLUGIN_HEADER_HEIGHT))
                    .px(px(ROW_PAD_X))
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(12.0))
                    .border_b_1()
                    .border_color(palette.line)
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(2.0))
                            .min_w(px(0.0))
                            .child(
                                div()
                                    .font(ui_font(590.0))
                                    .text_size(px(12.5 * scale))
                                    .text_color(palette.text)
                                    .whitespace_nowrap()
                                    .overflow_hidden()
                                    .text_ellipsis()
                                    .child(format!("{} · v{}", plugin.name, plugin.version)),
                            )
                            .child(
                                div()
                                    .font(ui_font(430.0))
                                    .text_size(px(10.0 * scale))
                                    .text_color(palette.muted)
                                    .child(format!(
                                        "{} · {} {} · {} {}",
                                        plugin_id,
                                        tr(lang, "plugins.state"),
                                        plugin.state_label(),
                                        tr(lang, "plugins.epoch"),
                                        plugin.epoch
                                    )),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(8.0))
                            .child(
                                div()
                                    .h(px(24.0))
                                    .px(px(8.0))
                                    .rounded(px(6.0))
                                    .bg(if plugin.effective {
                                        palette.accent_soft
                                    } else {
                                        palette.card_strong
                                    })
                                    .flex()
                                    .items_center()
                                    .font(ui_font(540.0))
                                    .text_size(px(10.0 * scale))
                                    .text_color(if plugin.effective {
                                        palette.accent
                                    } else {
                                        palette.muted
                                    })
                                    .child(if plugin.effective {
                                        tr(lang, "plugins.effective")
                                    } else {
                                        tr(lang, "plugins.not_effective")
                                    }),
                            )
                            .children(if plugin.can_clear_data() {
                                Some(self.button_owned(
                                    format!("plugin-clear-data-{plugin_index}"),
                                    tr(lang, "plugins.clear_data").to_owned(),
                                    84.0,
                                    palette,
                                    ButtonKind::Secondary,
                                    cx,
                                    move |this, cx| this.clear_plugin_data(&plugin_id, cx),
                                ))
                            } else {
                                None
                            }),
                    ),
            );
            for (perm_index, row) in plugin.permissions.iter().enumerate() {
                let last = perm_index + 1 == plugin.permissions.len();
                let mut perm_row = div()
                    .w_full()
                    .h(px(PERMISSION_ROW_HEIGHT))
                    .px(px(ROW_PAD_X))
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(14.0));
                if !last {
                    perm_row = perm_row.border_b_1().border_color(palette.line);
                }
                let status = if row.revoked {
                    tr(lang, "plugins.revoked")
                } else if row.effective {
                    tr(lang, "plugins.effective")
                } else {
                    tr(lang, "plugins.not_effective")
                };
                let action = if row.effective {
                    self.button_owned(
                        format!("plugin-permission-revoke-{plugin_index}-{perm_index}"),
                        tr(lang, "plugins.revoke").to_owned(),
                        SMALL_BUTTON_WIDTH,
                        palette,
                        ButtonKind::Secondary,
                        cx,
                        {
                            let plugin_id = plugin.plugin_id.clone();
                            let permission = row.permission.clone();
                            move |this, cx| this.revoke_permission(&plugin_id, &permission, cx)
                        },
                    )
                } else {
                    self.button_owned(
                        format!("plugin-permission-grant-{plugin_index}-{perm_index}"),
                        tr(lang, "plugins.grant").to_owned(),
                        SMALL_BUTTON_WIDTH,
                        palette,
                        ButtonKind::Primary,
                        cx,
                        {
                            let plugin_id = plugin.plugin_id.clone();
                            let permission = row.permission.clone();
                            move |this, cx| this.grant_permission(&plugin_id, &permission, cx)
                        },
                    )
                };
                card = card.child(
                    perm_row
                        .child(
                            div()
                                .flex()
                                .flex_col()
                                .gap(px(3.0))
                                .min_w(px(0.0))
                                .child(
                                    div()
                                        .font(ui_font(560.0))
                                        .text_size(px(11.5 * scale))
                                        .text_color(palette.text)
                                        .child(row.permission.clone()),
                                )
                                .child(
                                    div()
                                        .font(ui_font(420.0))
                                        .text_size(px(10.0 * scale))
                                        .line_height(px(14.0 * scale))
                                        .text_color(palette.muted)
                                        .line_clamp(2)
                                        .child(row.description.clone()),
                                ),
                        )
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap(px(10.0))
                                .child(
                                    div()
                                        .font(ui_font(450.0))
                                        .text_size(px(10.0 * scale))
                                        .text_color(if row.effective {
                                            palette.success
                                        } else if row.revoked {
                                            palette.danger
                                        } else {
                                            palette.muted
                                        })
                                        .child(status),
                                )
                                .child(action),
                        ),
                );
            }
            if self.state.plugins.developer_mode {
                // 只读调试区块放在权限行之后，不移动已有权限按钮坐标；
                // 仅展示现有清单/授权诊断摘要，不提供任何回写或授权入口。
                let effective_scope: Vec<String> = plugin
                    .permissions
                    .iter()
                    .filter(|row| row.effective)
                    .map(|row| row.permission.clone())
                    .collect();
                let effective_text = if effective_scope.is_empty() {
                    "—".to_owned()
                } else {
                    effective_scope.join(", ")
                };
                let mut details = div()
                    .w_full()
                    .px(px(ROW_PAD_X))
                    .py(px(12.0))
                    .border_t_1()
                    .border_color(palette.line)
                    .bg(palette.card_strong)
                    .flex()
                    .flex_col()
                    .gap(px(5.0))
                    .child(
                        div()
                            .font(ui_font(560.0))
                            .text_size(px(10.5 * scale))
                            .text_color(palette.muted)
                            .child(tr(lang, "plugins.debug.title")),
                    )
                    .child(
                        div()
                            .font(ui_font(430.0))
                            .text_size(px(10.0 * scale))
                            .text_color(palette.text)
                            .child(format!(
                                "{}: {}",
                                tr(lang, "plugins.debug.runtime"),
                                plugin.runtime
                            )),
                    )
                    .child(
                        div()
                            .font(ui_font(430.0))
                            .text_size(px(10.0 * scale))
                            .text_color(palette.text)
                            .child(format!(
                                "{}: {}",
                                tr(lang, "plugins.debug.scope"),
                                effective_text
                            )),
                    )
                    .child(
                        div()
                            .font(ui_font(520.0))
                            .text_size(px(10.0 * scale))
                            .text_color(palette.muted)
                            .child(format!(
                                "{} ({})",
                                tr(lang, "plugins.debug.commands"),
                                plugin.commands.len()
                            )),
                    );
                if plugin.commands.is_empty() {
                    details = details.child(
                        div()
                            .font(ui_font(420.0))
                            .text_size(px(10.0 * scale))
                            .text_color(palette.muted)
                            .child(tr(lang, "plugins.debug.empty")),
                    );
                } else {
                    for command in &plugin.commands {
                        let accepts = if command.accepts.is_empty() {
                            "—".to_owned()
                        } else {
                            command.accepts.join(", ")
                        };
                        let permissions = if command.permissions.is_empty() {
                            "—".to_owned()
                        } else {
                            command.permissions.join(", ")
                        };
                        details = details.child(
                            div()
                                .flex()
                                .flex_col()
                                .gap(px(1.0))
                                .child(
                                    div()
                                        .font(ui_font(520.0))
                                        .text_size(px(10.0 * scale))
                                        .text_color(palette.text)
                                        .child(format!(
                                            "{} · {} · {}",
                                            command.command_id, command.stable_key, command.mode
                                        )),
                                )
                                .child(
                                    div()
                                        .font(ui_font(420.0))
                                        .text_size(px(9.5 * scale))
                                        .line_height(px(13.0 * scale))
                                        .text_color(palette.muted)
                                        .child(format!(
                                            "{}: {} · {}: {}",
                                            tr(lang, "plugins.debug.contexts"),
                                            accepts,
                                            tr(lang, "plugins.debug.permissions"),
                                            permissions
                                        )),
                                ),
                        );
                    }
                }
                card = card.child(details);
            }
            cards.push(card.into_any_element());
        }
        cards
    }

    /// 隐私页：历史保留开关、清除历史按钮与隐私边界说明。
    fn build_privacy_page(
        &self,
        palette: ThemePalette,
        lang: Lang,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let scale = self.font_scale();
        let history_toggle = self.toggle(
            "privacy-history",
            self.state.privacy.keep_search_history,
            palette,
            cx,
            SettingsView::toggle_keep_search_history,
        );
        let clear_button = self.button(
            "privacy-clear-history",
            tr(lang, "privacy.clear.button"),
            CLEAR_HISTORY_BUTTON_WIDTH,
            palette,
            ButtonKind::Danger,
            cx,
            SettingsView::clear_search_history,
        );
        let card_one = self
            .card(palette)
            .child(self.row(
                palette,
                true,
                tr(lang, "privacy.history"),
                tr(lang, "privacy.history.desc"),
                history_toggle,
                scale,
            ))
            .into_any_element();
        let card_two = self
            .card(palette)
            .child(self.row(
                palette,
                true,
                tr(lang, "privacy.clear.title"),
                tr(lang, "privacy.clear.desc"),
                clear_button,
                scale,
            ))
            .into_any_element();
        let mut note_content = div()
            .p(px(18.0))
            .flex()
            .flex_col()
            .gap(px(8.0))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.0))
                    .child(mono_icon("shield", 15.0, palette.accent))
                    .child(
                        div()
                            .font(ui_font(590.0))
                            .text_size(px(12.0 * scale))
                            .text_color(palette.text)
                            .child(tr(lang, "privacy.note.title")),
                    ),
            )
            .child(
                div()
                    .font(ui_font(420.0))
                    .text_size(px(10.5 * scale))
                    .line_height(px(16.0 * scale))
                    .text_color(palette.muted)
                    .child(tr(lang, "privacy.note.desc")),
            );
        if let Some(report) = &self.last_history_clear {
            note_content = note_content.child(
                div()
                    .font(ui_font(450.0))
                    .text_size(px(10.0 * scale))
                    .text_color(palette.faint)
                    .child(format!(
                        "{} · {} {} / {} {}",
                        tr(lang, "privacy.last_clear"),
                        tr(lang, "history.history"),
                        report.removed_history_entries,
                        tr(lang, "history.recent"),
                        report.removed_recent_entries
                    )),
            );
        }
        vec![
            card_one,
            card_two,
            self.card(palette).child(note_content).into_any_element(),
        ]
    }

    /// 配置页：导出/导入行、备份与恢复按钮、备份列表和权限不提升说明。
    fn build_config_page(
        &self,
        palette: ThemePalette,
        lang: Lang,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let scale = self.font_scale();
        let export_controls = div()
            .flex()
            .items_center()
            .gap(px(8.0))
            .child(self.build_input(
                FieldId::ExportPath,
                tr(lang, "config.export.path"),
                CONFIG_PATH_INPUT_WIDTH,
                palette,
                cx,
            ))
            .child(self.button(
                "config-export",
                tr(lang, "config.export.button"),
                SMALL_BUTTON_WIDTH,
                palette,
                ButtonKind::Primary,
                cx,
                SettingsView::export_config_from_field,
            ))
            .into_any_element();
        let import_controls = div()
            .flex()
            .items_center()
            .gap(px(8.0))
            .child(self.build_input(
                FieldId::ImportPath,
                tr(lang, "config.import.path"),
                CONFIG_PATH_INPUT_WIDTH,
                palette,
                cx,
            ))
            .child(self.button(
                "config-import",
                tr(lang, "config.import.button"),
                SMALL_BUTTON_WIDTH,
                palette,
                ButtonKind::Primary,
                cx,
                SettingsView::import_config_from_field,
            ))
            .into_any_element();
        let card_one = self
            .card(palette)
            .child(self.row(
                palette,
                false,
                tr(lang, "config.export.title"),
                tr(lang, "config.export.desc"),
                export_controls,
                scale,
            ))
            .child(self.row(
                palette,
                true,
                tr(lang, "config.import.title"),
                tr(lang, "config.import.desc"),
                import_controls,
                scale,
            ))
            .into_any_element();
        let backup_buttons = div()
            .flex()
            .items_center()
            .gap(px(8.0))
            .child(self.button(
                "config-create-backup",
                tr(lang, "config.backup.create"),
                88.0,
                palette,
                ButtonKind::Secondary,
                cx,
                SettingsView::create_backup,
            ))
            .child(self.button(
                "config-restore-defaults",
                tr(lang, "config.backup.restore_defaults"),
                112.0,
                palette,
                ButtonKind::Danger,
                cx,
                SettingsView::restore_defaults,
            ))
            .into_any_element();
        let mut backup_card = self
            .card(palette)
            .child(
                div()
                    .w_full()
                    .h(px(CONFIG_BACKUP_HEADER_HEIGHT))
                    .px(px(ROW_PAD_X))
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(16.0))
                    .border_b_1()
                    .border_color(palette.line)
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(3.0))
                            .min_w(px(0.0))
                            .child(
                                div()
                                    .font(ui_font(570.0))
                                    .text_size(px(12.5 * scale))
                                    .text_color(palette.text)
                                    .child(tr(lang, "config.backup.title")),
                            )
                            .child(
                                div()
                                    .font(ui_font(420.0))
                                    .text_size(px(10.0 * scale))
                                    .line_height(px(14.0 * scale))
                                    .text_color(palette.muted)
                                    .child(tr(lang, "config.backup.desc")),
                            ),
                    )
                    .child(backup_buttons),
            )
            .child(
                div()
                    .w_full()
                    .h(px(CONFIG_BACKUP_LIST_HEADER_HEIGHT))
                    .px(px(ROW_PAD_X))
                    .flex()
                    .items_center()
                    .justify_between()
                    .border_b_1()
                    .border_color(palette.line)
                    .child(
                        div()
                            .font(ui_font(540.0))
                            .text_size(px(10.5 * scale))
                            .text_color(palette.muted)
                            .child(tr(lang, "config.backup.list")),
                    )
                    .child(
                        div()
                            .font(ui_font(450.0))
                            .text_size(px(10.0 * scale))
                            .text_color(palette.faint)
                            .child(format!("{}", self.backups.len())),
                    ),
            );
        if self.backups.is_empty() {
            backup_card = backup_card.child(
                div()
                    .px(px(ROW_PAD_X))
                    .h(px(LIST_ROW_HEIGHT))
                    .flex()
                    .items_center()
                    .font(ui_font(440.0))
                    .text_size(px(10.5 * scale))
                    .text_color(palette.muted)
                    .child(tr(lang, "config.backup.none")),
            );
        } else {
            for (index, backup) in self.backups.iter().enumerate() {
                let path = backup.path.clone();
                let last = index + 1 == self.backups.len();
                let mut row = div()
                    .w_full()
                    .h(px(CONFIG_BACKUP_ROW_HEIGHT))
                    .px(px(ROW_PAD_X))
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(12.0));
                if !last {
                    row = row.border_b_1().border_color(palette.line);
                }
                backup_card = backup_card.child(
                    row.child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(1.0))
                            .min_w(px(0.0))
                            .child(
                                div()
                                    .font(ui_font(480.0))
                                    .text_size(px(10.5 * scale))
                                    .text_color(palette.text2)
                                    .whitespace_nowrap()
                                    .overflow_hidden()
                                    .text_ellipsis()
                                    .child(backup.file_name.clone()),
                            )
                            .child(
                                div()
                                    .font(ui_font(410.0))
                                    .text_size(px(9.5 * scale))
                                    .text_color(palette.faint)
                                    .child(format!(
                                        "schema v{} · {} B",
                                        backup.schema_version, backup.size_bytes
                                    )),
                            ),
                    )
                    .child(self.button_owned(
                        format!("config-backup-restore-{index}"),
                        tr(lang, "config.backup.restore").to_owned(),
                        56.0,
                        palette,
                        ButtonKind::Secondary,
                        cx,
                        move |this, cx| this.request_restore_backup(path.clone(), cx),
                    )),
                );
            }
        }
        let note = self
            .card(palette)
            .child(
                div()
                    .px(px(ROW_PAD_X))
                    .py(px(14.0))
                    .flex()
                    .items_start()
                    .gap(px(8.0))
                    .child(mono_icon("lock", 14.0, palette.faint))
                    .child(
                        div()
                            .font(ui_font(420.0))
                            .text_size(px(10.5 * scale))
                            .line_height(px(16.0 * scale))
                            .text_color(palette.muted)
                            .child(tr(lang, "config.note")),
                    ),
            )
            .into_any_element();
        vec![card_one, backup_card.into_any_element(), note]
    }

    /// 统一卡片容器：14px 圆角、1px 主题分割线、主题卡片底色。
    fn card(&self, palette: ThemePalette) -> gpui_kit::Div {
        div()
            .w_full()
            .rounded(px(14.0))
            .border_1()
            .border_color(palette.line)
            .bg(palette.card)
            .overflow_hidden()
            .flex()
            .flex_col()
    }

    /// 设置行：左侧标题/说明，右侧控件；固定 62px 高度保证页面与验收坐标一致。
    fn row(
        &self,
        palette: ThemePalette,
        last: bool,
        title: &str,
        desc: &str,
        control: AnyElement,
        scale: f32,
    ) -> AnyElement {
        let mut row = div()
            .w_full()
            .h(px(ROW_HEIGHT))
            .px(px(ROW_PAD_X))
            .flex()
            .items_center()
            .justify_between()
            .gap(px(16.0));
        if !last {
            row = row.border_b_1().border_color(palette.line);
        }
        row.child(
            div()
                .flex()
                .flex_col()
                .gap(px(3.0))
                .min_w(px(0.0))
                .child(
                    div()
                        .font(ui_font(560.0))
                        .text_size(px(12.5 * scale))
                        .text_color(palette.text)
                        .child(title.to_owned()),
                )
                .child(
                    div()
                        .font(ui_font(420.0))
                        .text_size(px(10.0 * scale))
                        .line_height(px(14.0 * scale))
                        .text_color(palette.muted)
                        .child(desc.to_owned()),
                ),
        )
        .child(control)
        .into_any_element()
    }

    /// 空列表占位行，保持卡片高度稳定并提示当前没有条目。
    fn list_empty_row(&self, text: &str, palette: ThemePalette, scale: f32) -> AnyElement {
        div()
            .w_full()
            .h(px(LIST_ROW_HEIGHT))
            .px(px(ROW_PAD_X))
            .flex()
            .items_center()
            .font(ui_font(430.0))
            .text_size(px(10.5 * scale))
            .text_color(palette.muted)
            .child(text.to_owned())
            .into_any_element()
    }

    /// 分段控件：选中项立即回调，未选中项悬停高亮；窗口坐标由固定宽度决定。
    fn segmented<T>(
        &self,
        id_prefix: &'static str,
        options: Vec<(T, String)>,
        selected: T,
        palette: ThemePalette,
        cx: &mut Context<Self>,
        on_select: fn(&mut SettingsView, T, &mut Context<SettingsView>),
    ) -> AnyElement
    where
        T: Copy + PartialEq + 'static,
    {
        let mut track = div()
            .flex()
            .items_center()
            .p(px(SEGMENT_PADDING))
            .rounded(px(9.0))
            .border_1()
            .border_color(palette.line)
            .bg(palette.card_strong);
        for (index, (value, label)) in options.into_iter().enumerate() {
            let active = value == selected;
            let mut option = div()
                .id(SharedString::from(format!("{id_prefix}-{index}")))
                .w(px(SEGMENT_OPTION_WIDTH))
                .h(px(28.0))
                .rounded(px(7.0))
                .flex()
                .items_center()
                .justify_center()
                .cursor_pointer()
                .font(ui_font(if active { 570.0 } else { 450.0 }))
                .text_size(px(11.0))
                .text_color(if active { palette.text } else { palette.muted });
            if active {
                option = option
                    .bg(palette.sel)
                    .border_1()
                    .border_color(palette.line_strong);
            } else {
                option = option.hover(move |style| style.bg(palette.hover));
            }
            track = track.child(
                option
                    .on_click(cx.listener(move |this, _event: &ClickEvent, _window, cx| {
                        on_select(this, value, cx);
                    }))
                    .child(label),
            );
        }
        track.into_any_element()
    }

    /// 开关控件：开=强调色轨道与右移白色滑块，关=中性轨道与左侧滑块。
    fn toggle<F>(
        &self,
        id: &'static str,
        on: bool,
        palette: ThemePalette,
        cx: &mut Context<Self>,
        on_toggle: F,
    ) -> AnyElement
    where
        F: Fn(&mut SettingsView, &mut Context<SettingsView>) + 'static,
    {
        div()
            .id(id)
            .w(px(TOGGLE_WIDTH))
            .h(px(TOGGLE_HEIGHT))
            .relative()
            .rounded(px(11.0))
            .bg(if on {
                palette.accent
            } else {
                palette.line_strong
            })
            .cursor_pointer()
            .on_click(cx.listener(move |this, _event: &ClickEvent, _window, cx| {
                on_toggle(this, cx);
            }))
            .child(
                div()
                    .absolute()
                    .top(px(3.0))
                    .left(px(if on { TOGGLE_WIDTH - 19.0 } else { 3.0 }))
                    .size(px(16.0))
                    .rounded(px(8.0))
                    .bg(palette.white),
            )
            .into_any_element()
    }

    /// 固定文案按钮，回调只接收视图与上下文；捕获值按钮走 `button_owned`。
    #[allow(clippy::too_many_arguments)]
    fn button<F>(
        &self,
        id: &'static str,
        label: &str,
        width: f32,
        palette: ThemePalette,
        kind: ButtonKind,
        cx: &mut Context<Self>,
        on_click: F,
    ) -> AnyElement
    where
        F: Fn(&mut SettingsView, &mut Context<SettingsView>) + 'static,
    {
        self.button_owned(
            SharedString::from(id),
            label.to_owned(),
            width,
            palette,
            kind,
            cx,
            on_click,
        )
    }

    /// 通用按钮：统一高度、圆角、悬停与点击回调；扁平参数避免每次调用构造临时结构。
    #[allow(clippy::too_many_arguments)]
    fn button_owned<F>(
        &self,
        id: impl Into<SharedString>,
        label: String,
        width: f32,
        palette: ThemePalette,
        kind: ButtonKind,
        cx: &mut Context<Self>,
        on_click: F,
    ) -> AnyElement
    where
        F: Fn(&mut SettingsView, &mut Context<SettingsView>) + 'static,
    {
        let (bg, hover_bg, border, text) = match kind {
            ButtonKind::Primary => (
                palette.accent,
                palette.accent_hover,
                palette.accent,
                palette.white,
            ),
            ButtonKind::Secondary => (
                palette.card_strong,
                palette.sel,
                palette.line_strong,
                palette.text2,
            ),
            ButtonKind::Danger => (
                palette.danger_soft,
                palette.danger_soft,
                palette.danger_border,
                palette.danger,
            ),
        };
        div()
            .id(id.into())
            .flex_none()
            .h(px(BUTTON_HEIGHT))
            .w(px(width))
            .rounded(px(8.0))
            .border_1()
            .border_color(border)
            .bg(bg)
            .flex()
            .items_center()
            .justify_center()
            .cursor_pointer()
            .font(ui_font(550.0))
            .text_size(px(11.0))
            .text_color(text)
            .whitespace_nowrap()
            .hover(move |style| style.bg(hover_bg))
            .on_click(cx.listener(move |this, _event: &ClickEvent, _window, cx| {
                on_click(this, cx);
            }))
            .child(label)
            .into_any_element()
    }

    /// 单行输入框：活动字段渲染真实光标/选区/IME 画布，非活动字段静态显示文本。
    fn build_input(
        &self,
        field: FieldId,
        placeholder: &str,
        width: f32,
        palette: ThemePalette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let active = self.active_field == Some(field);
        let mut container = div()
            .flex_none()
            .w(px(width))
            .h(px(INPUT_HEIGHT))
            .rounded(px(8.0))
            .border_1()
            .border_color(if active {
                palette.accent_line
            } else {
                palette.line
            })
            .bg(if active {
                palette.card_strong
            } else {
                palette.card
            })
            .px(px(10.0))
            .flex()
            .items_center()
            .cursor_text()
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, _event: &MouseDownEvent, window, cx| {
                    if this.capture.is_some() {
                        this.cancel_shortcut_capture(cx);
                    }
                    this.invalidate_pending_paste();
                    this.active_field = Some(field);
                    window.focus(&this.focus_handle, cx);
                    window.invalidate_character_coordinates();
                    cx.notify();
                }),
            );
        if active {
            container = container.child(self.build_active_input_canvas(field, palette, cx));
        } else {
            let text = self.field_text(field).to_owned();
            if text.is_empty() {
                container = container.child(
                    div()
                        .min_w(px(0.0))
                        .font(ui_font(430.0))
                        .text_size(px(11.5))
                        .text_color(palette.placeholder)
                        .whitespace_nowrap()
                        .overflow_hidden()
                        .text_ellipsis()
                        .child(placeholder.to_owned()),
                );
            } else {
                container = container.child(
                    div()
                        .min_w(px(0.0))
                        .font(ui_font(450.0))
                        .text_size(px(11.5))
                        .text_color(palette.text)
                        .whitespace_nowrap()
                        .overflow_hidden()
                        .text_ellipsis()
                        .child(text),
                );
            }
        }
        container.into_any_element()
    }

    /// 活动输入画布：注册 GPUI 输入处理器、绘制文本/选区/组合下划线/光标与 IME 锚点。
    fn build_active_input_canvas(
        &self,
        field: FieldId,
        palette: ThemePalette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let entity = cx.entity();
        let focus = self.focus_handle.clone();
        let metrics = self.field_metrics.clone();
        let Some(input) = self.fields.get(&field) else {
            return div().into_any_element();
        };
        let text = input.text().to_owned();
        let selection = input.selection();
        let marked = input.marked();
        canvas(
            |_bounds, _window, _cx| {},
            move |bounds, _prepaint, window, cx| {
                window.handle_input(&focus, ElementInputHandler::new(bounds, entity.clone()), cx);
                let focused = focus.is_focused(window);
                let font_size = px(11.5);
                let line_height = px(16.0);
                let available = bounds.size.width.as_f32().max(24.0);
                let text_top = ((bounds.size.height.as_f32() - 16.0) / 2.0).max(0.0);
                if text.is_empty() {
                    if focused {
                        let caret_bounds = Bounds::new(
                            point(bounds.origin.x, bounds.origin.y + px(text_top + 1.0)),
                            gpui_kit::size(px(1.5), px(14.0)),
                        );
                        window.paint_quad(fill(caret_bounds, palette.accent).corner_radii(px(0.8)));
                    }
                    metrics.set(FieldMetrics {
                        caret_x: 0.0,
                        y: text_top + 1.0,
                        height: 14.0,
                    });
                    return;
                }
                let safe_len = text.len();
                let sel_start = selection.start.min(safe_len);
                let sel_end = selection.end.min(safe_len);
                let marked_range = marked
                    .as_ref()
                    .map(|range| range.start.min(safe_len)..range.end.min(safe_len));
                let mut boundaries = vec![0usize, safe_len];
                if !selection.is_empty() {
                    boundaries.push(sel_start);
                    boundaries.push(sel_end);
                }
                if let Some(range) = &marked_range {
                    boundaries.push(range.start);
                    boundaries.push(range.end);
                }
                boundaries.retain(|index| text.is_char_boundary(*index));
                boundaries.sort_unstable();
                boundaries.dedup();
                let mut runs = Vec::new();
                for pair in boundaries.windows(2) {
                    let start = pair[0];
                    let end = pair[1];
                    if start >= end {
                        continue;
                    }
                    let in_selection =
                        !selection.is_empty() && start >= sel_start && end <= sel_end;
                    let in_marked = marked_range
                        .as_ref()
                        .is_some_and(|range| start >= range.start && end <= range.end);
                    runs.push(TextRun {
                        len: end - start,
                        font: ui_font(450.0),
                        color: palette.text,
                        background_color: in_selection.then_some(palette.accent_soft),
                        underline: in_marked.then_some(UnderlineStyle {
                            thickness: px(1.2),
                            color: Some(palette.accent),
                            wavy: false,
                        }),
                        strikethrough: None,
                    });
                }
                if runs.is_empty() {
                    runs.push(TextRun {
                        len: safe_len,
                        font: ui_font(450.0),
                        color: palette.text,
                        background_color: None,
                        underline: None,
                        strikethrough: None,
                    });
                }
                let line = window.text_system().shape_line(
                    SharedString::from(text.clone()),
                    font_size,
                    &runs,
                    None,
                );
                let caret_byte = floor_char_boundary(&text, sel_end.min(safe_len));
                let caret_raw = line.x_for_index(caret_byte).as_f32();
                let total_width = line.width().as_f32();
                let max_scroll = (total_width - (available - 6.0)).max(0.0);
                let scroll_x = (caret_raw - (available - 10.0)).clamp(0.0, max_scroll);
                let origin = point(
                    bounds.origin.x - px(scroll_x),
                    bounds.origin.y + px(text_top),
                );
                let clip = Bounds::new(
                    point(bounds.origin.x, bounds.origin.y),
                    gpui_kit::size(px(available), bounds.size.height),
                );
                window.paint_layer(clip, |window| {
                    line.paint(origin, line_height, TextAlign::Left, None, window, cx)
                        .ok();
                });
                if focused && selection.is_empty() {
                    let caret_x = bounds.origin.x + px(caret_raw - scroll_x);
                    let caret_bounds = Bounds::new(
                        point(caret_x, bounds.origin.y + px(text_top + 1.0)),
                        gpui_kit::size(px(1.5), px(14.0)),
                    );
                    window.paint_quad(fill(caret_bounds, palette.accent).corner_radii(px(0.8)));
                }
                metrics.set(FieldMetrics {
                    caret_x: caret_raw - scroll_x,
                    y: text_top + 1.0,
                    height: 14.0,
                });
            },
        )
        .flex_1()
        .h(px(24.0))
        .into_any_element()
    }

    /// 当前字号缩放系数，用于文字大小随档位变化而保持行高与控件坐标稳定。
    fn font_scale(&self) -> f32 {
        self.state.appearance.font_size.scale()
    }
}

/// 按钮视觉类别；统一在一个枚举里避免各页出现不一致的强调/危险样式。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ButtonKind {
    Primary,
    Secondary,
    Danger,
}

/// 便捷样式扩展：按条件追加底部分割线，避免为每行写重复 if 分支。
trait RowStyleExt: Sized {
    fn when_style(
        self,
        condition: bool,
        palette: ThemePalette,
        style: impl FnOnce(Self) -> Self,
    ) -> Self;
}

impl RowStyleExt for gpui_kit::Div {
    /// 仅在条件成立时应用样式闭包；用于列表非末行分割线。
    fn when_style(
        self,
        condition: bool,
        _palette: ThemePalette,
        style: impl FnOnce(Self) -> Self,
    ) -> Self {
        if condition { style(self) } else { self }
    }
}

/// 自定义条目是否属于当前二级页签，用于列表过滤。
fn entry_matches_tab(entry: &CustomEntry, tab: CommandTab) -> bool {
    matches!(
        (tab, &entry.action),
        (CommandTab::WebSearch, CustomAction::WebSearch { .. })
            | (CommandTab::Folder, CustomAction::Folder { .. })
            | (CommandTab::Template, CustomAction::TextTemplate { .. })
            | (CommandTab::Command, CustomAction::Command { .. })
    )
}

/// 生成自定义条目列表的图标与展开摘要，便于一眼区分触发词与目标。
fn entry_summary(entry: &CustomEntry) -> (&'static str, String) {
    match &entry.action {
        CustomAction::WebSearch { url_template } => ("web", web_search_url(url_template, "…")),
        CustomAction::Folder { path } => ("folder", path.clone()),
        CustomAction::TextTemplate { content } => {
            ("template", expand_text_template(content, "{query}"))
        }
        CustomAction::Command { program, args } => (
            "terminal",
            if args.is_empty() {
                program.clone()
            } else {
                format!("{program} {}", args.join(" "))
            },
        ),
    }
}

/// 备份按创建时间倒序排列；时间相同用路径稳定排序，避免刷新后列表跳动。
fn sort_backups(backups: &mut [BackupInfo]) {
    backups.sort_by(|left, right| {
        right
            .created_at_unix_ms
            .cmp(&left.created_at_unix_ms)
            .then_with(|| right.file_name.cmp(&left.file_name))
    });
}

/// 判断按键事件是否只是修饰键本身；录入时忽略单独的 Shift/Ctrl/Alt/Win 事件。
fn is_modifier_only_key(key: &str) -> bool {
    matches!(
        key,
        "shift"
            | "lshift"
            | "rshift"
            | "control"
            | "ctrl"
            | "lctrl"
            | "rctrl"
            | "alt"
            | "option"
            | "lalt"
            | "ralt"
            | "platform"
            | "win"
            | "super"
            | "meta"
            | "cmd"
            | "command"
            | "lwin"
            | "rwin"
            | "fn"
            | "function"
    )
}

/// 按候选 ID/来源选择线性图标，名称候选弹层与已选列表共享同一视觉语义。
fn target_icon(target: &CommandTarget) -> &'static str {
    let source = target.source.to_lowercase();
    if target.id.starts_with("plugin:") || source.contains("插件") || source.contains("plugin") {
        "plugin"
    } else if target.id.starts_with("app:") || source.contains("应用") || source.contains("app") {
        "app"
    } else if source.contains("自定义") || source.contains("custom") {
        "notes"
    } else {
        "command"
    }
}

/// 向下取整到字符边界，供输入法光标按 UTF-8 安全定位。
fn floor_char_boundary(text: &str, index: usize) -> usize {
    let mut boundary = index.min(text.len());
    while boundary > 0 && !text.is_char_boundary(boundary) {
        boundary -= 1;
    }
    boundary
}

/// 把设置错误转成界面单行提示，并在已回滚/回滚失败时明确说明状态。
fn describe_error(lang: Lang, error: &SettingsError) -> String {
    match error.rollback() {
        RollbackStatus::NotNeeded => error.message().to_owned(),
        RollbackStatus::Restored => format!(
            "{} · {}",
            error.message(),
            match lang {
                Lang::ZhCn => "已回滚原设置与宿主状态",
                Lang::EnUs => "rolled back settings and host state",
            }
        ),
        RollbackStatus::Failed { message } => format!(
            "{} · {}:{}",
            error.message(),
            match lang {
                Lang::ZhCn => "回滚未完成",
                Lang::EnUs => "rollback incomplete",
            },
            message
        ),
    }
}

/// 成功应用分组的简短反馈文案。
fn format_section_applied(lang: Lang, section: SettingsSection) -> String {
    match lang {
        Lang::ZhCn => format!("{} 分组已写入并回读", section.as_str()),
        Lang::EnUs => format!("{} section saved and read back", section.as_str()),
    }
}

/// 权限授权/撤销成功后的反馈，包含权限名与新授权代次。
fn format_permission_applied(lang: Lang, outcome: &PluginPermissionOutcome) -> String {
    match lang {
        Lang::ZhCn => format!(
            "{} · {} · 授权代次 {}",
            outcome.plugin_id, outcome.permission, outcome.snapshot.epoch
        ),
        Lang::EnUs => format!(
            "{} · {} · epoch {}",
            outcome.plugin_id, outcome.permission, outcome.snapshot.epoch
        ),
    }
}

/// 清除历史成功后的反馈，包含清除数量与备份文件名。
fn format_history_clear(lang: Lang, report: &HistoryClearReport) -> String {
    let backup = report
        .backup_path
        .as_ref()
        .and_then(|path| path.file_name())
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default();
    match lang {
        Lang::ZhCn => format!(
            "历史 {} 条 / 最近 {} 条；备份 {}",
            report.removed_history_entries, report.removed_recent_entries, backup
        ),
        Lang::EnUs => format!(
            "{} history / {} recent cleared; backup {}",
            report.removed_history_entries, report.removed_recent_entries, backup
        ),
    }
}

/// 插件数据清除成功后的反馈，包含 P06 两个命名空间删除条数。
fn format_plugin_data_cleared(lang: Lang, report: &PluginDataClearReport) -> String {
    match lang {
        Lang::ZhCn => format!(
            "{} · 设置 {} 条 / 存储 {} 条",
            report.plugin_id, report.settings_deleted, report.storage_deleted
        ),
        Lang::EnUs => format!(
            "{} · {} settings / {} storage rows",
            report.plugin_id, report.settings_deleted, report.storage_deleted
        ),
    }
}

/// 导入/恢复默认成功后的反馈，展示应用分组数量与备份文件名。
fn format_config_outcome(lang: Lang, outcome: &ConfigOutcome) -> String {
    let backup = outcome
        .backup_path
        .as_ref()
        .and_then(|path| path.file_name())
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default();
    match lang {
        Lang::ZhCn => format!(
            "已应用 {} 个分组；备份 {}",
            outcome.applied_sections.len(),
            backup
        ),
        Lang::EnUs => format!(
            "{} sections applied; backup {}",
            outcome.applied_sections.len(),
            backup
        ),
    }
}

/// 从剪贴板项中只提取纯文本或文件路径；图片等二进制内容忽略并返回 None。
///
/// 文本项按原顺序拼接；只有文件路径时用空格连接成单行，后续由 TextField 统一清洗
/// 换行/控制字符以保持单行约束；不读取或记录其他剪贴板元数据。
fn clipboard_item_plain_text(item: &ClipboardItem) -> Option<String> {
    let mut text = String::new();
    let mut has_string = false;
    for entry in item.entries() {
        if let ClipboardEntry::String(value) = entry {
            has_string = true;
            text.push_str(&value.text);
        }
    }
    if has_string {
        return (!text.is_empty()).then_some(text);
    }
    let mut paths = Vec::new();
    for entry in item.entries() {
        if let ClipboardEntry::ExternalPaths(list) = entry {
            for path in &list.0 {
                paths.push(path.to_string_lossy().into_owned());
            }
        }
    }
    (!paths.is_empty()).then(|| paths.join(" "))
}

/// 判断 Ctrl/⌘+V 显式粘贴快捷键；排除 AltGr（Ctrl+Alt）组合，避免误触普通字符输入。
fn is_paste_shortcut(key: &str, modifiers: gpui_kit::Modifiers) -> bool {
    key.eq_ignore_ascii_case("v") && !modifiers.alt && (modifiers.control || modifiers.platform)
}

impl EntityInputHandler for SettingsView {
    /// 把 UTF-16 查询范围转发给当前活动字段；无活动字段时返回空范围。
    fn text_for_range(
        &mut self,
        range_utf16: Range<usize>,
        adjusted_range: &mut Option<Range<usize>>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<String> {
        let Some(field) = self.active_field else {
            *adjusted_range = Some(range_utf16.start..range_utf16.start);
            return Some(String::new());
        };
        let input = self.fields.get_mut(&field)?;
        let (text, adjusted) = input.text_for_range(range_utf16);
        *adjusted_range = Some(adjusted);
        Some(text)
    }

    /// 当前活动字段的选区；未选择输入字段时返回 None，避免平台误以为可输入。
    fn selected_text_range(
        &mut self,
        _ignore_disabled_input: bool,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<UTF16Selection> {
        let field = self.active_field?;
        let input = self.fields.get(&field)?;
        Some(UTF16Selection {
            range: input.selection_utf16(),
            reversed: false,
        })
    }

    /// 输入法组合区范围，仅来自当前活动字段。
    fn marked_text_range(
        &self,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<Range<usize>> {
        let field = self.active_field?;
        self.fields.get(&field)?.marked_range_utf16()
    }

    /// 结束输入法组合并刷新画布；不触发自动提交，用户点击按钮或回车才应用。
    fn unmark_text(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.invalidate_pending_paste();
        let Some(field) = self.active_field else {
            return;
        };
        let changed = self
            .fields
            .get_mut(&field)
            .is_some_and(TextField::unmark_text);
        if changed {
            window.invalidate_character_coordinates();
            cx.notify();
        }
    }

    /// 平台主动投递的粘贴回退：仅将纯文本替换到活动选区，组合态/无字段时保持原样。
    ///
    /// 此处不主动读取系统剪贴板；空内容或二进制内容只显示固定提示，不回显剪贴板正文。
    fn paste(&mut self, item: ClipboardItem, window: &mut Window, cx: &mut Context<Self>) {
        self.invalidate_pending_paste();
        let Some(field) = self.active_field else {
            return;
        };
        if self.fields.get(&field).is_some_and(TextField::is_composing) {
            return;
        }
        self.paste_clipboard_item(field, &item, window, cx);
    }

    /// 把平台/输入法提交文本替换进活动字段；文本改动只更新草稿，不直接写库。
    fn replace_text_in_range(
        &mut self,
        range_utf16: Option<Range<usize>>,
        new_text: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.invalidate_pending_paste();
        let Some(field) = self.active_field else {
            return;
        };
        let Some(input) = self.fields.get_mut(&field) else {
            return;
        };
        let outcome = input.replace_text_in_range(range_utf16, new_text);
        if outcome.text_changed
            && matches!(
                field,
                FieldId::ShortcutTargetSearch | FieldId::AliasTargetSearch
            )
        {
            self.picker_highlight = 0;
        }
        if outcome.text_changed || outcome.composition_ended || outcome.caret_moved {
            window.invalidate_character_coordinates();
            cx.notify();
        }
    }

    /// 更新输入法预编辑文本与组合下划线，组合期间不提交任何设置。
    fn replace_and_mark_text_in_range(
        &mut self,
        range_utf16: Option<Range<usize>>,
        new_text: &str,
        new_selected_range_utf16: Option<Range<usize>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.invalidate_pending_paste();
        let Some(field) = self.active_field else {
            return;
        };
        let Some(input) = self.fields.get_mut(&field) else {
            return;
        };
        let outcome =
            input.replace_and_mark_text_in_range(range_utf16, new_text, new_selected_range_utf16);
        if outcome.text_changed
            && matches!(
                field,
                FieldId::ShortcutTargetSearch | FieldId::AliasTargetSearch
            )
        {
            self.picker_highlight = 0;
        }
        if outcome.text_changed {
            window.invalidate_character_coordinates();
            cx.notify();
        }
    }

    /// 输入法候选窗定位：根据最近绘制的活动输入框光标坐标映射到窗口元素边界。
    fn bounds_for_range(
        &mut self,
        _range_utf16: Range<usize>,
        element_bounds: Bounds<Pixels>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<Bounds<Pixels>> {
        let metrics = self.field_metrics.get();
        if metrics.height <= 0.0 {
            return Some(Bounds::new(
                element_bounds.origin,
                gpui_kit::size(px(1.0), px(16.0)),
            ));
        }
        Some(Bounds::new(
            point(
                element_bounds.origin.x + px(metrics.caret_x),
                element_bounds.origin.y + px(metrics.y),
            ),
            gpui_kit::size(px(1.0), px(metrics.height)),
        ))
    }

    /// 不提供按坐标反查字符，视觉光标由 TextField 维护并始终位于文本末尾/选区活动端。
    fn character_index_for_point(
        &mut self,
        _point: gpui_kit::Point<Pixels>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<usize> {
        let field = self.active_field?;
        Some(self.fields.get(&field).map_or(0, TextField::text_utf16_len))
    }
}

impl Render for SettingsView {
    /// 渲染整窗：顶栏固定、内容区独立滚动，窗口缩放时预览宽度自适应不溢出。
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.render_generation = self.render_generation.wrapping_add(1);
        if self.activate_requested {
            self.activate_requested = false;
            window.activate_window();
            window.focus(&self.focus_handle, cx);
            window.invalidate_character_coordinates();
        }
        self.build_root(window, cx)
    }
}

impl Drop for SettingsView {
    /// 外部销毁/系统关闭窗口时同样结束本窗口会话并释放视图持有句柄。
    fn drop(&mut self) {
        if let Some(service) = self.service.take() {
            service.close_session();
        }
    }
}

/// 把事件列表中的别名变化提取出来，供宿主监听事件时直接拿到最新别名映射。
#[allow(dead_code)]
pub fn aliases_from_events(events: &[SettingsEvent]) -> Option<Vec<AliasBinding>> {
    events.iter().rev().find_map(|event| match event {
        SettingsEvent::AliasesChanged { aliases } => Some(aliases.clone()),
        _ => None,
    })
}

/// 把事件列表中的自定义条目变化提取出来，供宿主刷新搜索目录。
#[allow(dead_code)]
pub fn entries_from_events(events: &[SettingsEvent]) -> Option<Vec<CustomEntry>> {
    events.iter().rev().find_map(|event| match event {
        SettingsEvent::CustomEntriesChanged { entries } => Some(entries.clone()),
        _ => None,
    })
}

/// 把事件列表中的搜索配置变化提取出来，供宿主更新 P07 索引过滤。
#[allow(dead_code)]
pub fn search_from_events(events: &[SettingsEvent]) -> Option<SearchSettings> {
    events.iter().rev().find_map(|event| match event {
        SettingsEvent::SearchConfigChanged {
            index_directories,
            ignore_patterns,
        } => Some(SearchSettings {
            index_directories: index_directories.clone(),
            ignore_patterns: ignore_patterns.clone(),
        }),
        _ => None,
    })
}

#[cfg(test)]
mod paste_tests {
    use super::*;

    /// 只提取文本/路径，图片与空字符串不得成为可粘贴正文。
    #[test]
    fn clipboard_text_extraction_ignores_non_text_content() {
        assert_eq!(
            clipboard_item_plain_text(&ClipboardItem::new_string("a\nb".to_owned())).as_deref(),
            Some("a\nb")
        );
        assert_eq!(
            clipboard_item_plain_text(&ClipboardItem::new_string(String::new())),
            None
        );
        assert_eq!(
            clipboard_item_plain_text(&ClipboardItem::new_image(&gpui_kit::Image::empty())),
            None
        );
    }

    /// 平台读取失败只映射为固定类别，不能携带被拒绝内容或底层错误正文。
    #[test]
    fn clipboard_read_errors_map_to_fixed_feedback_categories() {
        assert_eq!(
            ClipboardPasteIssue::from_read_error(ClipboardReadError::Unavailable),
            ClipboardPasteIssue::Unavailable
        );
        assert_eq!(
            ClipboardPasteIssue::from_read_error(ClipboardReadError::Denied(
                "secret-detail".to_owned()
            )),
            ClipboardPasteIssue::Denied
        );
        assert_eq!(
            ClipboardPasteIssue::from_read_error(ClipboardReadError::UnsupportedContent),
            ClipboardPasteIssue::Unsupported
        );
    }
}
