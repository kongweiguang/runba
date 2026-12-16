// @author kongweiguang

//! 启动器状态机：纯 Rust、无 GPUI 依赖，便于在不创建窗口的情况下穷举交互。
//!
//! 视图把按键、输入法文本、鼠标与拖放事件翻译成这里的方法调用，再把产生的
//! `LauncherEvent` 交给宿主（P10）。这里不启动应用、不搜索真实索引、不访问系统剪贴板；
//! 搜索由宿主在收到 `QueryChanged` 后通过 `set_search_outcome` 回填，迟到或旧查询的
//! 结果会被丢弃。布局几何在同一模块计算，绘制和方向键导航共用同一份矩形。

use std::collections::HashSet;

use crate::model::{
    ActionFeedback, BrandMenuAction, FeedbackAction, ItemKind, ItemMenuAction, ItemSource,
    LaunchError, LauncherContext, LauncherData, LauncherEvent, LauncherItem, SearchOutcome,
    TextHighlight, UpdateCheckState, is_ephemeral_match_action_id, normalize_alias_input,
};
use crate::theme::{
    CELL_HEIGHT, CHIPS_HEIGHT, CONTENT_PAD_BOTTOM, CONTENT_PAD_X, EMPTY_STATE_HEIGHT,
    FIRST_NOTE_HEIGHT, GROUP_GAP, GROUP_HEAD_HEIGHT, INSTANT_ROW_HEIGHT, LanguageKind,
    MAX_WINDOW_HEIGHT, MIN_WINDOW_HEIGHT, NOTICE_GAP, NOTICE_HEIGHT, TOPBAR_HEIGHT, ThemeKind,
    columns_for_width, two_line_capacity,
};

/// 分组语义类别；同时决定选中键前缀、截断容量与绘制方式。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum GroupKind {
    First,
    Tools,
    Recent,
    Pinned,
    Results,
    Matches,
    Context,
    Instant,
}

impl GroupKind {
    /// 选中键前缀与展开状态使用的稳定短名；不能包含冒号，因为键格式为 `组:条目 ID`。
    pub fn key(self) -> &'static str {
        match self {
            Self::First => "first",
            Self::Tools => "tools",
            Self::Recent => "recent",
            Self::Pinned => "pinned",
            Self::Results => "results",
            Self::Matches => "matches",
            Self::Context => "context",
            Self::Instant => "instant",
        }
    }

    /// 分组中文标题，与已验收原型一致。
    pub fn title(self) -> &'static str {
        self.title_for(LanguageKind::ZhCn)
    }

    /// 按界面语言返回分组标题；英文仅切换可见文案，不改变分组键与布局。
    pub fn title_for(self, language: LanguageKind) -> &'static str {
        match (language, self) {
            (LanguageKind::ZhCn, Self::First) => "开始使用",
            (LanguageKind::ZhCn, Self::Tools) => "系统工具",
            (LanguageKind::ZhCn, Self::Recent) => "最近使用",
            (LanguageKind::ZhCn, Self::Pinned) => "已固定",
            (LanguageKind::ZhCn, Self::Results) => "搜索结果",
            (LanguageKind::ZhCn, Self::Matches) => "匹配结果",
            (LanguageKind::ZhCn, Self::Context) => "可处理此内容",
            (LanguageKind::ZhCn, Self::Instant) => "即时结果",
            (LanguageKind::EnUs, Self::First) => "Get started",
            (LanguageKind::EnUs, Self::Tools) => "System tools",
            (LanguageKind::EnUs, Self::Recent) => "Recent",
            (LanguageKind::EnUs, Self::Pinned) => "Pinned",
            (LanguageKind::EnUs, Self::Results) => "Results",
            (LanguageKind::EnUs, Self::Matches) => "Matching commands",
            (LanguageKind::EnUs, Self::Context) => "Available handlers",
            (LanguageKind::EnUs, Self::Instant) => "Instant result",
        }
    }
}

/// 带稳定键的渲染条目；`instant` 非空时按即时结果整行绘制，其余按图标网格绘制。
#[derive(Clone, Debug, PartialEq)]
pub struct RenderedItem {
    pub key: String,
    pub group: GroupKind,
    pub item: LauncherItem,
    pub highlights: Vec<TextHighlight>,
    pub instant: Option<crate::model::InstantResult>,
    /// 当前条目别名；网格在标题下方用紧凑小字显示，供内联重命名后即时核对。
    pub alias: Option<String>,
    /// 别名命中当前查询的高亮范围（字符计）；查询为空时为空，不影响标题高亮。
    pub alias_highlights: Vec<TextHighlight>,
}

/// 分组右侧操作（展开/收起/全部）的展示信息。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GroupActionView {
    pub label: String,
    pub expanded: bool,
}

/// 一个可绘制分组：标题、副标题、右侧动作与截断后的条目。
#[derive(Clone, Debug, PartialEq)]
pub struct GroupRender {
    pub kind: GroupKind,
    pub key: &'static str,
    pub title: &'static str,
    pub subtitle: Option<&'static str>,
    pub action: Option<GroupActionView>,
    pub items: Vec<RenderedItem>,
    pub total: usize,
}

/// 逻辑像素矩形，原点位于窗口左上角；内容坐标的 y 以滚动内容顶部为 0。
#[derive(Clone, Copy, Debug, PartialEq, Default)]
pub struct RectF {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
}

impl RectF {
    /// 构造矩形；调用方保证宽高非负。
    pub const fn new(x: f32, y: f32, width: f32, height: f32) -> Self {
        Self {
            x,
            y,
            width,
            height,
        }
    }

    /// 右边界。
    pub fn right(&self) -> f32 {
        self.x + self.width
    }

    /// 下边界。
    pub fn bottom(&self) -> f32 {
        self.y + self.height
    }

    /// 水平中心。
    pub fn center_x(&self) -> f32 {
        self.x + self.width / 2.0
    }

    /// 垂直中心。
    pub fn center_y(&self) -> f32 {
        self.y + self.height / 2.0
    }
}

/// 条目在内容坐标系中的矩形。
#[derive(Clone, Debug, PartialEq)]
pub struct ItemRect {
    pub key: String,
    pub rect: RectF,
}

/// 分组在内容坐标系中的位置。
#[derive(Clone, Debug, PartialEq)]
pub struct GroupLayout {
    pub kind: GroupKind,
    /// 分组头区域（含上下间距的起始 y，与内容流一致）。
    pub head: RectF,
    pub items: Vec<ItemRect>,
}

/// 空态/加载态类型；决定文案、高度与主操作。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EmptyKind {
    SearchPending,
    NoResults,
    NoContextMatch,
    HomeEmpty,
}

/// 整窗布局结果；绘制与键盘滚动共用，不依赖实际字体度量。
#[derive(Clone, Debug, PartialEq)]
pub struct LauncherLayout {
    pub width: f32,
    pub height: f32,
    pub columns: usize,
    pub content_width: f32,
    pub content_height: f32,
    pub chips_height: f32,
    pub viewport_y: f32,
    pub viewport_height: f32,
    pub scroll_top: f32,
    pub first_note: bool,
    pub notice: Option<RectF>,
    pub empty_kind: Option<EmptyKind>,
    pub empty_rect: Option<RectF>,
    pub groups: Vec<GroupLayout>,
}

impl LauncherLayout {
    /// 按稳定键查找条目在内容坐标系中的矩形；不存在时返回 `None`。
    pub fn item_rect(&self, key: &str) -> Option<RectF> {
        self.groups
            .iter()
            .flat_map(|group| group.items.iter())
            .find(|item| item.key == key)
            .map(|item| item.rect)
    }

    /// 条目在窗口坐标系中的矩形（已扣除滚动偏移），供操作菜单定位。
    pub fn item_window_rect(&self, key: &str) -> Option<RectF> {
        self.item_rect(key).map(|rect| RectF {
            y: rect.y - self.scroll_top + self.viewport_y,
            ..rect
        })
    }
}

/// 方向键导航方向。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MoveDirection {
    Up,
    Down,
    Left,
    Right,
}

/// 与平台无关的按键描述；视图把 GPUI `Keystroke` 规范化后传入。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct KeyChord {
    pub key: String,
    pub ctrl: bool,
    pub alt: bool,
    pub shift: bool,
    pub platform: bool,
}

impl KeyChord {
    /// 构造普通按键（无修饰键）；测试与视图共用，避免修饰键状态分散。
    pub fn plain(key: impl Into<String>) -> Self {
        Self {
            key: key.into(),
            ctrl: false,
            alt: false,
            shift: false,
            platform: false,
        }
    }

    /// 追加 Ctrl 修饰键标记。
    pub fn ctrl(mut self) -> Self {
        self.ctrl = true;
        self
    }

    /// 追加 Alt 修饰键标记。
    pub fn alt(mut self) -> Self {
        self.alt = true;
        self
    }

    /// 追加平台修饰键（macOS Command）标记，与 Ctrl 组合同等对待。
    pub fn platform(mut self) -> Self {
        self.platform = true;
        self
    }

    /// 追加 Shift 修饰键标记。
    pub fn shift(mut self) -> Self {
        self.shift = true;
        self
    }

    /// Ctrl/⌘ 合并判断：Windows 用 Ctrl，macOS 用 Command。
    fn primary_modifier(&self) -> bool {
        (self.ctrl || self.platform) && !self.alt
    }

    /// 规范化键名：统一小写并兼容空格键的不同表示。
    pub fn normalized_key(&self) -> String {
        let key = self.key.to_ascii_lowercase();
        if key == " " { "space".to_owned() } else { key }
    }
}

/// 菜单项通用展示模型；品牌菜单与当前项菜单共用绘制逻辑。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MenuEntryView<A> {
    pub action: A,
    pub label: String,
    pub icon: &'static str,
    pub shortcut: Option<String>,
    pub danger: bool,
    pub dot: bool,
    pub separator_before: bool,
    pub enabled: bool,
}

/// 品牌菜单当前态：记录键盘高亮项索引。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BrandMenuState {
    pub active: usize,
}

/// 弹出菜单的窗口坐标（逻辑像素）。
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct MenuPlacement {
    pub left: f32,
    pub top: f32,
    pub width: f32,
    pub height: f32,
}

/// 当前项操作菜单状态：绑定目标条目键与锚点计算出的位置。
#[derive(Clone, Debug, PartialEq)]
pub struct ActionMenuState {
    pub target_key: String,
    pub active: usize,
    pub placement: MenuPlacement,
}

/// 菜单固定尺寸：宽度 248、上下内距 6、标签 24、每项 33（与原型 `.action-pop` 对齐）。
pub const ACTION_MENU_WIDTH: f32 = 248.0;
/// 品牌菜单宽度（原型 `.menu-pop` 238）。
pub const BRAND_MENU_WIDTH: f32 = 238.0;
const ACTION_MENU_PAD: f32 = 6.0;
const ACTION_MENU_LABEL_H: f32 = 24.0;
const ACTION_MENU_ITEM_H: f32 = 33.0;
const BRAND_MENU_PAD: f32 = 6.0;
const BRAND_MENU_LABEL_H: f32 = 24.0;
const BRAND_MENU_ITEM_H: f32 = 34.0;
const BRAND_MENU_SEP_H: f32 = 11.0;
const BRAND_MENU_TOP: f32 = 60.0;
const BRAND_MENU_RIGHT: f32 = 16.0;
/// 即时结果行在分组与选中键中的固定键；迟到到达时未被用户导航则提升为首项。
const INSTANT_RESULT_KEY: &str = "instant:instant";

/// 内联别名编辑浮层尺寸；紧凑单行输入不遮挡整页，也不新建独立设置窗口。
pub const ALIAS_EDITOR_WIDTH: f32 = 360.0;
/// 内联别名编辑浮层高度（标题、输入框与提示/错误行）。
pub const ALIAS_EDITOR_HEIGHT: f32 = 112.0;
/// 浮层与窗口边距，保持与操作菜单一致的安全边距。
pub const ALIAS_EDITOR_MARGIN: f32 = 12.0;

/// 固定项“全部”管理栏按钮固定宽度，绘制与点击几何共用，避免两处尺寸漂移。
pub const PINNED_MOVE_BUTTON_WIDTH: f32 = 22.0;
/// 别名按钮宽度。
pub const PINNED_ALIAS_BUTTON_WIDTH: f32 = 42.0;
/// 独立快捷键入口按钮宽度。
pub const PINNED_SHORTCUT_BUTTON_WIDTH: f32 = 58.0;
/// 取消固定按钮宽度。
pub const PINNED_UNPIN_BUTTON_WIDTH: f32 = 58.0;
/// 管理栏按钮间距。
pub const PINNED_BUTTON_GAP: f32 = 4.0;
/// 已固定组展开时右侧“收起”按钮固定宽度，便于管理栏几何精确。
pub const PINNED_COLLAPSE_BUTTON_WIDTH: f32 = 40.0;

/// 固定项“全部”管理栏动作；只面向当前选中的固定项。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PinnedManageAction {
    MoveUp,
    MoveDown,
    MoveLeft,
    MoveRight,
    SetAlias,
    SetShortcut,
    Unpin,
}

/// 管理栏按钮的绘制/验收几何；`rect` 使用窗口坐标，可直接供窄验收点击。
#[derive(Clone, Debug, PartialEq)]
pub struct PinnedManageButton {
    pub action: PinnedManageAction,
    pub label: String,
    pub rect: RectF,
    pub enabled: bool,
}

/// 当前项内联别名编辑器状态：独立文本缓冲不占用查询输入，Esc 取消、回车提交。
#[derive(Clone, Debug, PartialEq)]
pub struct AliasEditorState {
    pub item_id: String,
    pub item_key: String,
    pub item_title: String,
    pub original_alias: Option<String>,
    pub input: TextField,
    pub error: Option<String>,
    pub placement: MenuPlacement,
}

/// 固定项拖动载荷；视图内部拖拽与落点按稳定 ID 传递，不依赖可见位置。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PinnedDragPayload {
    pub item_id: String,
    pub title: String,
}

/// 选中保持策略：不同触发源对“原目标消失”的处理不同，集中在一处避免误启动。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ReconcileMode {
    /// 数据和搜索回包共享手动选择保护，未导航的搜索默认选排名首项。
    Keep,
    /// 列数变化：原格不可达时回落到同组最后一个仍可见的格子。
    ColumnChange,
    /// 清空查询回首页：优先恢复离开首页前记住的选择。
    RestoreHome,
}

/// 撤销历史最多保留的输入快照数；剪贴板上下文只保留当前值，不进入历史栈。
const MAX_UNDO_STEPS: usize = 32;

/// 一次可撤销的输入状态；只保存查询文本缓冲与上下文引用，不写日志或持久化。
#[derive(Clone, Debug)]
struct LauncherSnapshot {
    text: TextField,
    context: Option<LauncherContext>,
}

/// 启动器纯状态机；视图通过公开方法驱动并读取事件与几何。
pub struct LauncherController {
    data: LauncherData,
    text: TextField,
    theme: ThemeKind,
    language: LanguageKind,
    font_scale: f32,
    fixed_columns: Option<usize>,
    motion_enabled: bool,
    width: f32,
    max_window_height: f32,
    update_available: bool,
    /// 主菜单检查更新的真实最近状态；默认未检查，不再把 false 误显示为“最新”。
    update_check_state: UpdateCheckState,
    hide_shortcut: String,
    /// 主窗口固定态；只在视图本地即时反馈，权威值由宿主启动时回填。
    window_pinned: bool,
    expanded_recent: bool,
    expanded_pinned: bool,
    expanded_search: bool,
    expanded_first: bool,
    expanded_tools: bool,
    selected: Option<String>,
    home_selected: Option<String>,
    user_navigated: bool,
    hover_key: Option<String>,
    context: Option<LauncherContext>,
    launch_error: Option<LaunchError>,
    brand_menu: Option<BrandMenuState>,
    action_menu: Option<ActionMenuState>,
    scroll_top: f32,
    drag_hover: bool,
    pinned_drag_target: Option<String>,
    alias_editor: Option<AliasEditorState>,
    feedback: Option<ActionFeedback>,
    undo_stack: Vec<LauncherSnapshot>,
    redo_stack: Vec<LauncherSnapshot>,
    composition_snapshot: Option<LauncherSnapshot>,
    last_copy_request: Option<(String, String)>,
    last_shortcut_request: Option<String>,
    /// 当前用户显式 Ctrl+V/重试粘贴请求的令牌；只有完全匹配的宿主结果才被接受。
    pending_paste_token: Option<u64>,
    /// 下一个待分配粘贴请求令牌；单调递增，保证新请求与旧结果可区分。
    next_paste_token: u64,
    outbox: Vec<LauncherEvent>,
}

/// 启动器初始选项；默认 800 逻辑宽、暗色、最大高 640。
#[derive(Clone, Debug)]
pub struct LauncherOptions {
    pub theme: ThemeKind,
    pub width: f32,
    pub max_window_height: f32,
    pub update_available: bool,
    pub hide_shortcut: String,
    pub language: LanguageKind,
    pub font_scale: f32,
    pub fixed_columns: Option<usize>,
    pub motion_enabled: bool,
}

impl Default for LauncherOptions {
    /// 使用与界面设计文档一致的默认值，演示与 P10 只需覆盖差异项。
    fn default() -> Self {
        Self {
            theme: ThemeKind::Dark,
            width: crate::theme::DEFAULT_WINDOW_WIDTH,
            max_window_height: MAX_WINDOW_HEIGHT,
            update_available: false,
            hide_shortcut: "Alt+Space".to_owned(),
            language: LanguageKind::ZhCn,
            font_scale: 1.0,
            fixed_columns: None,
            motion_enabled: true,
        }
    }
}

impl LauncherController {
    /// 以宿主数据创建控制器并选中首个可见条目；状态机不发起任何搜索。
    pub fn new(data: LauncherData, options: LauncherOptions) -> Self {
        let mut controller = Self {
            data,
            text: TextField::default(),
            theme: options.theme,
            language: options.language,
            font_scale: options.font_scale.clamp(0.8, 1.3),
            fixed_columns: options.fixed_columns.map(|columns| columns.clamp(4, 8)),
            motion_enabled: options.motion_enabled,
            width: options.width.clamp(320.0, 2400.0),
            max_window_height: options.max_window_height.max(MIN_WINDOW_HEIGHT),
            update_available: options.update_available,
            update_check_state: if options.update_available {
                UpdateCheckState::Available
            } else {
                UpdateCheckState::Initial
            },
            hide_shortcut: options.hide_shortcut,
            window_pinned: false,
            expanded_recent: false,
            expanded_pinned: false,
            expanded_search: false,
            expanded_first: false,
            expanded_tools: false,
            selected: None,
            home_selected: None,
            user_navigated: false,
            hover_key: None,
            context: None,
            launch_error: None,
            brand_menu: None,
            action_menu: None,
            scroll_top: 0.0,
            drag_hover: false,
            pinned_drag_target: None,
            alias_editor: None,
            feedback: None,
            undo_stack: Vec::new(),
            redo_stack: Vec::new(),
            composition_snapshot: None,
            last_copy_request: None,
            last_shortcut_request: None,
            pending_paste_token: None,
            next_paste_token: 1,
            outbox: Vec::new(),
        };
        controller.normalize_local_pinned();
        let groups = controller.build_groups();
        let first = first_key(&groups);
        controller.selected = first.clone();
        controller.home_selected = first;
        controller
    }

    /// 当前主题。
    pub fn theme(&self) -> ThemeKind {
        self.theme
    }

    /// 更新主题；仅改调色板，不改变选择与滚动位置。
    pub fn set_theme(&mut self, theme: ThemeKind) {
        if self.theme != theme {
            self.theme = theme;
            self.close_menus();
        }
    }

    /// 当前界面语言；视图据此切换分组标题、占位与菜单文案。
    pub fn language(&self) -> LanguageKind {
        self.language
    }

    /// 主窗口是否固定；固定态由宿主持久化并在重启/恢复后回填。
    pub fn window_pinned(&self) -> bool {
        self.window_pinned
    }

    /// 同步权威固定态；返回是否变化，仅联动品牌菜单文案而不触碰查询/选中。
    pub fn set_window_pinned(&mut self, pinned: bool) -> bool {
        if self.window_pinned == pinned {
            return false;
        }
        self.window_pinned = pinned;
        true
    }

    /// 是否存在需要保留父窗口的浮层/弹层（菜单、别名编辑）；宿主据此抑制失焦隐藏。
    pub fn overlay_open(&self) -> bool {
        self.brand_menu.is_some() || self.action_menu.is_some() || self.alias_editor.is_some()
    }

    /// 更新界面语言；返回是否变化，保持查询、选中与滚动状态不变。
    pub fn set_language(&mut self, language: LanguageKind) -> bool {
        if self.language == language {
            return false;
        }
        self.language = language;
        true
    }

    /// 当前文字缩放系数；布局尺寸保持固定，只缩放绘制字号。
    pub fn font_scale(&self) -> f32 {
        self.font_scale
    }

    /// 更新字号档位缩放系数；限制在 0.8–1.3，返回是否变化。
    pub fn set_font_scale(&mut self, scale: f32) -> bool {
        let scale = scale.clamp(0.8, 1.3);
        if (scale - self.font_scale).abs() < 0.001 {
            return false;
        }
        self.font_scale = scale;
        true
    }

    /// 当前固定列数；None 表示随窗口宽度自动切换。
    pub fn fixed_columns(&self) -> Option<usize> {
        self.fixed_columns
    }

    /// 更新图标密度固定列数；列数变化时按列变化规则重排分组容量并回落选择。
    pub fn set_icon_density(&mut self, columns: Option<usize>) -> bool {
        let columns = columns.map(|value| value.clamp(4, 8));
        if columns == self.fixed_columns {
            return false;
        }
        let previous_columns = self.columns();
        let previous = self.selected_snapshot();
        self.fixed_columns = columns;
        if self.columns() != previous_columns {
            self.reconcile(previous.0, previous.1, ReconcileMode::ColumnChange);
        }
        true
    }

    /// 当前是否允许动效；关闭后视图不安排平滑过渡帧。
    pub fn motion_enabled(&self) -> bool {
        self.motion_enabled
    }

    /// 更新动效开关；仅影响视觉过渡，不改变布局与选中状态。
    pub fn set_motion_enabled(&mut self, enabled: bool) -> bool {
        if self.motion_enabled == enabled {
            return false;
        }
        self.motion_enabled = enabled;
        true
    }

    /// 当前逻辑宽度。
    pub fn width(&self) -> f32 {
        self.width
    }

    /// 同步窗口宽度；列数变化时按原型规则重新截断分组并回落选择。
    ///
    /// 返回是否发生了变化（宽度或列数），视图据此安排一次高度同步。
    pub fn set_width(&mut self, width: f32) -> bool {
        let width = width.clamp(320.0, 2400.0);
        if (width - self.width).abs() < 0.01 {
            return false;
        }
        let previous_columns = self.columns();
        let previous = self.selected_snapshot();
        self.width = width;
        let new_columns = self.columns();
        if new_columns != previous_columns {
            self.reconcile(previous.0, previous.1, ReconcileMode::ColumnChange);
        }
        true
    }

    /// 当前最大窗口高度（逻辑像素），适配器按工作区可用高度设置。
    pub fn max_window_height(&self) -> f32 {
        self.max_window_height
    }

    /// 设置最大窗口高度；内容超过时只滚动内容区。
    pub fn set_max_window_height(&mut self, height: f32) {
        self.max_window_height = height.max(MIN_WINDOW_HEIGHT);
        self.clamp_scroll_to_layout();
    }

    /// 当前列数：显式图标密度优先，自动档沿用设计文档宽度断点（680→6、800→8）。
    pub fn columns(&self) -> usize {
        self.fixed_columns
            .unwrap_or_else(|| columns_for_width(self.width))
    }

    /// 隐藏窗口快捷键文案，显示在品牌菜单中。
    pub fn hide_shortcut(&self) -> &str {
        &self.hide_shortcut
    }

    /// 宿主热键配置变化时同步菜单文案；视图不自行注册快捷键。
    pub fn set_hide_shortcut(&mut self, label: impl Into<String>) {
        self.hide_shortcut = label.into();
    }

    /// 是否有可用更新；仅可信检查确认存在更新时返回 true。
    pub fn update_available(&self) -> bool {
        self.update_check_state.has_update()
    }

    /// 当前更新检查菜单状态；供宿主与验收确认未检查/检查中/最新/可用/不可用/失败。
    pub fn update_check_state(&self) -> UpdateCheckState {
        self.update_check_state
    }

    /// 更新可信检查状态并同步旧 `update_available` 字段；仅 Available 显示提示点。
    pub fn set_update_check_state(&mut self, state: UpdateCheckState) -> bool {
        if self.update_check_state == state {
            return false;
        }
        self.update_check_state = state;
        self.update_available = state.has_update();
        true
    }

    /// 兼容旧调用：true 表示确认有更新，false 表示可信检查已是最新（显示“最新”）。
    pub fn set_update_available(&mut self, available: bool) {
        let state = if available {
            UpdateCheckState::Available
        } else {
            UpdateCheckState::UpToDate
        };
        let _ = self.set_update_check_state(state);
    }

    /// 只读访问宿主数据。
    pub fn data(&self) -> &LauncherData {
        &self.data
    }

    /// 输入框文本（含输入法组合中的中间文本）。
    pub fn query(&self) -> &str {
        self.text.text()
    }

    /// 当前输入目标是否有输入法组合未提交（内联别名编辑器优先于主查询）。
    pub fn is_composing(&self) -> bool {
        self.active_text_field().is_composing()
    }

    /// 当前真正接收文本输入与 IME 的字段：别名编辑器打开时用其独立缓冲，
    /// 否则仍为主查询；保持主查询绘制与别名草稿互不覆盖。
    fn active_text_field(&self) -> &TextField {
        self.alias_editor
            .as_ref()
            .map(|editor| &editor.input)
            .unwrap_or(&self.text)
    }

    /// 输入框字节选择范围；供输入法查询与绘制选区。
    pub fn text_selection(&self) -> std::ops::Range<usize> {
        self.text.selection()
    }

    /// 输入法组合区间（字节）；绘制时加下划线。
    pub fn text_marked(&self) -> Option<std::ops::Range<usize>> {
        self.text.marked()
    }

    /// 当前输入光标的 UTF-8 字节位置；供鼠标点击定位和输入法锚点换算读取。
    pub fn text_caret(&self) -> usize {
        self.text.caret()
    }

    /// 按 UTF-8 字节位置放置输入光标（或按住 Shift 扩展选区）。
    ///
    /// 组合输入期间忽略点击，避免破坏输入法预编辑；不在字符边界的字节会被夹到
    /// 前一个字符边界，保证后续切片与查询文本一致。返回是否实际改变了选区。
    pub fn set_text_caret(&mut self, byte: usize, extend: bool) -> bool {
        if self.text.is_composing() {
            return false;
        }
        self.text.set_caret(byte, extend)
    }

    /// 更新宿主数据时保留搜索与稳定选择；即时行换了执行目标时先清空，避免相同 UI 键指向另一插件。
    pub fn set_data(&mut self, mut data: LauncherData) {
        if data.search.is_some() {
            self.invalidate_changed_instant_target(data.search.as_ref());
        } else {
            data.search = self.data.search.take();
        }
        self.data = data;
        self.normalize_local_pinned();
        let (key, id) = self.selected_snapshot();
        self.reconcile(key, id, ReconcileMode::Keep);
    }

    /// 收敛视图本地持久化可见副本：过滤临时匹配动作，按稳定 ID 去重并裁到 24 项。
    ///
    /// 旧版本曾允许把内置“插件中心搜一搜”固定或设别名；即使宿主回传了脏历史数据，
    /// 视图也不得在首页已固定/最近或别名显示中复活该临时入口，同时保留其它条目。
    fn normalize_local_pinned(&mut self) {
        self.data
            .recent
            .retain(|item| !is_ephemeral_match_action_id(&item.id));
        self.data
            .aliases
            .retain(|item_id, _| !is_ephemeral_match_action_id(item_id));
        let mut seen = HashSet::new();
        let mut unique = Vec::with_capacity(self.data.pinned.len().min(24));
        for item in std::mem::take(&mut self.data.pinned) {
            if is_ephemeral_match_action_id(&item.id) {
                continue;
            }
            if seen.insert(item.id.clone()) {
                unique.push(item);
                if unique.len() >= 24 {
                    break;
                }
            }
        }
        self.data.pinned = unique;
    }

    /// 仅更新上下文可处理命令列表；宿主收到 `ContextChanged` 后调用。
    pub fn set_context_matches(&mut self, matches: Vec<LauncherItem>) {
        self.data.context_matches = matches;
        let (key, id) = self.selected_snapshot();
        self.reconcile(key, id, ReconcileMode::Keep);
    }

    /// 取走待发送给宿主的事件；视图与测试都在每次操作后调用，避免事件堆积。
    pub fn take_events(&mut self) -> Vec<LauncherEvent> {
        std::mem::take(&mut self.outbox)
    }

    /// 当前选中条目的稳定键（`组:条目 ID`）。
    pub fn selected_key(&self) -> Option<&str> {
        self.selected.as_deref()
    }

    /// 鼠标悬停条目键；只由真实鼠标移动更新，方向键不会改动它。
    pub fn hovered_key(&self) -> Option<&str> {
        self.hover_key.as_deref()
    }

    /// 用户是否已用方向键/鼠标主动移动过选择；迟到结果依赖它判断能否清空选择。
    pub fn has_user_navigated(&self) -> bool {
        self.user_navigated
    }

    /// 当前滚动偏移（内容坐标，向下为正）。
    pub fn scroll_top(&self) -> f32 {
        self.scroll_top
    }

    /// 拖放悬停高亮状态；由视图文件拖入事件与超时清理维护。
    pub fn is_drag_hover(&self) -> bool {
        self.drag_hover
    }

    /// 设置拖放悬停高亮。
    pub fn set_drag_hover(&mut self, hover: bool) {
        self.drag_hover = hover;
    }

    /// 固定项拖动落点稳定 ID；视图据此高亮候选目标，释放或取消后清空。
    pub fn pinned_drag_target(&self) -> Option<&str> {
        self.pinned_drag_target.as_deref()
    }

    /// 记录固定项拖动落点；只在目标变化时返回 true，避免悬停移动反复重绘。
    pub fn set_pinned_drag_target(&mut self, target: Option<String>) -> bool {
        if self.pinned_drag_target == target {
            return false;
        }
        self.pinned_drag_target = target;
        true
    }

    /// 读取稳定 ID 的当前别名；映射包含隐藏条目，供显示与冲突检查共用。
    pub fn alias_for(&self, item_id: &str) -> Option<&str> {
        self.data.aliases.get(item_id).map(String::as_str)
    }

    /// 当前内联别名编辑器状态；未打开时为 None。
    pub fn alias_editor(&self) -> Option<&AliasEditorState> {
        self.alias_editor.as_ref()
    }

    /// 内联别名编辑器窗口位置；布局增高与视图绘制共用同一矩形。
    pub fn alias_editor_placement(&self) -> Option<MenuPlacement> {
        self.alias_editor.as_ref().map(|editor| editor.placement)
    }

    /// 编辑器输入文本；视图绘制与测试断言读取，绝不混入主查询缓冲。
    pub fn alias_input_text(&self) -> Option<&str> {
        self.alias_editor.as_ref().map(|editor| editor.input.text())
    }

    /// 编辑器字节选区；仅在编辑器打开时返回。
    pub fn alias_input_selection(&self) -> Option<std::ops::Range<usize>> {
        self.alias_editor
            .as_ref()
            .map(|editor| editor.input.selection())
    }

    /// 编辑器输入法组合区（字节）。
    pub fn alias_input_marked(&self) -> Option<std::ops::Range<usize>> {
        self.alias_editor
            .as_ref()
            .and_then(|editor| editor.input.marked())
    }

    /// 编辑器活动光标字节位置。
    pub fn alias_input_caret(&self) -> Option<usize> {
        self.alias_editor
            .as_ref()
            .map(|editor| editor.input.caret())
    }

    /// 为当前选中项打开内联别名编辑器；无选中项或目标不存在时返回 false。
    pub fn open_alias_editor_for_selected(&mut self) -> bool {
        let Some(key) = self.selected.clone() else {
            return false;
        };
        let Some(item_id) = self.find_item_by_key(&key).map(|item| item.id) else {
            return false;
        };
        self.open_alias_editor(&item_id)
    }

    /// 为指定稳定 ID 打开内联别名编辑器。
    ///
    /// 编辑器使用独立 TextField，不修改查询、搜索回包、选中与上下文，也不触碰
    /// 粘贴请求令牌；用户可 Ctrl+K 菜单或“全部”管理栏进入，输入法与焦点仍留在启动器窗口。
    /// 临时匹配动作不属于目录条目，禁止为其建立别名。
    pub fn open_alias_editor(&mut self, item_id: &str) -> bool {
        if is_ephemeral_match_action_id(item_id) {
            return false;
        }
        let groups = self.build_groups();
        let found = groups
            .iter()
            .flat_map(|group| group.items.iter())
            .find(|rendered| rendered.item.id == item_id)
            .map(|rendered| (rendered.key.clone(), rendered.item.clone()));
        let Some((item_key, item)) = found else {
            return false;
        };
        let layout = self.layout_for(&groups);
        let width = ALIAS_EDITOR_WIDTH.min((self.width - 2.0 * ALIAS_EDITOR_MARGIN).max(200.0));
        let height = ALIAS_EDITOR_HEIGHT;
        let margin = ALIAS_EDITOR_MARGIN;
        let max_left = (self.width - width - margin).max(margin);
        let max_top = (layout.height - height - margin).max(margin);
        let (default_left, default_top) = (
            ((self.width - width) / 2.0).clamp(margin, max_left),
            layout.viewport_y + 8.0,
        );
        let (left, top) = layout
            .item_window_rect(&item_key)
            .map(|anchor| {
                let left = (anchor.center_x() - width / 2.0).clamp(margin, max_left);
                let below = anchor.bottom() + 8.0;
                let above = anchor.y - height - 8.0;
                let top = if below <= max_top {
                    below
                } else if above >= margin {
                    above
                } else {
                    max_top
                };
                (left, top.clamp(margin, max_top))
            })
            .unwrap_or((
                default_left.clamp(margin, max_left),
                default_top.clamp(margin, max_top),
            ));
        let original_alias = self.data.aliases.get(item_id).cloned();
        let mut input = TextField::default();
        input.set_text(original_alias.as_deref().unwrap_or(""));
        input.select_all();
        self.brand_menu = None;
        self.action_menu = None;
        self.pinned_drag_target = None;
        self.alias_editor = Some(AliasEditorState {
            item_id: item_id.to_owned(),
            item_key,
            item_title: item.title,
            original_alias,
            input,
            error: None,
            placement: MenuPlacement {
                left,
                top,
                width,
                height,
            },
        });
        true
    }

    /// 取消内联别名编辑并丢弃草稿；保留查询、选中、上下文与待粘贴令牌。
    pub fn cancel_alias_editor(&mut self) {
        self.alias_editor = None;
    }

    /// 提交内联别名：与设置页相同规则校验冲突，失败留在编辑器并保留草稿供恢复。
    ///
    /// 成功时乐观更新本地别名映射并发出 `SetAlias`；宿主成功后会回填权威数据与
    /// 当前查询结果，保持查询与选中稳定且不消耗待粘贴令牌。
    pub fn submit_alias_editor(&mut self) -> bool {
        let Some(editor) = self.alias_editor.as_ref() else {
            return false;
        };
        let item_id = editor.item_id.clone();
        if is_ephemeral_match_action_id(&item_id) {
            self.alias_editor = None;
            return false;
        }
        let raw = editor.input.text().to_owned();
        let normalized = match normalize_alias_input(&raw) {
            Ok(value) => value,
            Err(reason) => {
                if let Some(editor) = self.alias_editor.as_mut() {
                    editor.error = Some(reason);
                }
                return false;
            }
        };
        if let Some(alias) = &normalized
            && let Some(other_id) = self
                .data
                .aliases
                .iter()
                .find(|(id, existing)| {
                    id.as_str() != item_id && existing.eq_ignore_ascii_case(alias)
                })
                .map(|(id, _)| id.clone())
        {
            let other_title = self
                .find_item_by_id(&other_id)
                .map(|item| item.title)
                .unwrap_or(other_id);
            if let Some(editor) = self.alias_editor.as_mut() {
                editor.error = Some(format!(
                    "别名 `{alias}` 已被“{other_title}”占用，请修改或取消"
                ));
            }
            return false;
        }
        if self.data.aliases.get(&item_id).cloned() == normalized {
            self.alias_editor = None;
            return true;
        }
        match &normalized {
            Some(alias) => {
                self.data.aliases.insert(item_id.clone(), alias.clone());
            }
            None => {
                self.data.aliases.remove(&item_id);
            }
        }
        self.alias_editor = None;
        self.pinned_drag_target = None;
        self.outbox.push(LauncherEvent::SetAlias {
            item_id,
            alias: normalized,
        });
        let (key, id) = self.selected_snapshot();
        self.reconcile(key, id, ReconcileMode::Keep);
        true
    }

    /// 按稳定 ID 在可见分组或首页条目中查找条目，用于别名冲突提示里的对方名称。
    fn find_item_by_id(&self, item_id: &str) -> Option<LauncherItem> {
        self.build_groups()
            .into_iter()
            .flat_map(|group| group.items)
            .find(|rendered| rendered.item.id == item_id)
            .map(|rendered| rendered.item)
            .or_else(|| {
                self.data
                    .recent
                    .iter()
                    .chain(self.data.pinned.iter())
                    .chain(self.data.suggested.iter())
                    .chain(self.data.discovered_tools.iter())
                    .find(|item| item.id == item_id)
                    .cloned()
            })
    }

    /// 当前上下文标签。
    pub fn context(&self) -> Option<&LauncherContext> {
        self.context.as_ref()
    }

    /// 当前启动失败提示。
    pub fn launch_error(&self) -> Option<&LaunchError> {
        self.launch_error.as_ref()
    }

    /// 当前动作反馈（复制/粘贴/独立快捷键入口）；宿主回填纯数据，视图只负责绘制。
    pub fn feedback(&self) -> Option<&ActionFeedback> {
        self.feedback.as_ref()
    }

    /// 显示一条动作反馈并关闭悬浮菜单，避免反馈条被菜单遮挡或抢占输入焦点。
    pub fn show_feedback(&mut self, feedback: ActionFeedback) {
        self.feedback = Some(feedback);
        self.brand_menu = None;
        self.action_menu = None;
    }

    /// 关闭当前动作反馈；不改变查询、选区或上下文。
    pub fn dismiss_feedback(&mut self) {
        self.feedback = None;
    }

    /// 是否存在等待宿主返回的粘贴请求；视图只用它校验迟到/乱序剪贴板响应。
    pub fn paste_pending(&self) -> bool {
        self.pending_paste_token.is_some()
    }

    /// 当前待粘贴请求令牌，供验收核对请求与回填身份一致。
    pub fn pending_paste_token(&self) -> Option<u64> {
        self.pending_paste_token
    }

    /// 登记用户刚发出的粘贴请求并返回唯一令牌；该令牌随请求进入宿主结果，旧结果不匹配。
    fn mark_paste_requested(&mut self) -> u64 {
        let token = self.next_paste_token;
        self.next_paste_token = self.next_paste_token.wrapping_add(1).max(1);
        self.pending_paste_token = Some(token);
        token
    }

    /// 取消待处理粘贴，防止隐藏、退出/恢复、重新键入或上下文切换后迟到正文覆盖新状态。
    pub fn invalidate_pending_paste(&mut self) {
        self.pending_paste_token = None;
    }

    /// 接受宿主粘贴成功结果：令牌完全匹配才原子应用上下文与撤销反馈，过期结果整组丢弃。
    pub fn accept_paste_success(
        &mut self,
        token: u64,
        context: LauncherContext,
        feedback: ActionFeedback,
    ) -> bool {
        if self.pending_paste_token != Some(token) {
            return false;
        }
        self.pending_paste_token = None;
        self.set_context(context);
        self.show_feedback(feedback);
        true
    }

    /// 接受宿主粘贴失败/空剪贴板反馈；仅当前令牌匹配时展示，旧请求错误不得覆盖新状态。
    pub fn accept_paste_failure(&mut self, token: u64, feedback: ActionFeedback) -> bool {
        if self.pending_paste_token != Some(token) {
            return false;
        }
        self.pending_paste_token = None;
        self.show_feedback(feedback);
        true
    }

    /// 触发反馈条上的恢复动作；视图只发语义事件或调用本地撤销，不直接碰系统能力。
    pub fn activate_feedback_action(&mut self) -> bool {
        let Some(action) = self.feedback.take().and_then(|feedback| feedback.action) else {
            return false;
        };
        match action {
            FeedbackAction::RetryCopy => {
                let Some((text, label)) = self.last_copy_request.clone() else {
                    return false;
                };
                self.outbox.push(LauncherEvent::CopyText { text, label });
                true
            }
            FeedbackAction::RetryPaste => {
                let token = self.mark_paste_requested();
                self.outbox.push(LauncherEvent::PasteRequested { token });
                true
            }
            FeedbackAction::UndoPaste => {
                self.invalidate_pending_paste();
                let _ = self.undo();
                true
            }
            FeedbackAction::RetryShortcut => {
                let Some(item_id) = self.last_shortcut_request.clone() else {
                    return false;
                };
                self.outbox
                    .push(LauncherEvent::ShortcutRequested { item_id });
                true
            }
        }
    }

    /// 撤销最近一次输入/粘贴上下文变更；组合期间拒绝以免破坏输入法预编辑。
    pub fn undo(&mut self) -> bool {
        self.restore_history(true)
    }

    /// 重做最近一次撤销；只重放普通输入状态，不恢复含剪贴板正文的上下文快照。
    pub fn redo(&mut self) -> bool {
        self.restore_history(false)
    }

    /// 是否还有可撤销步骤，供验收与界面状态读取。
    pub fn can_undo(&self) -> bool {
        !self.undo_stack.is_empty()
    }

    /// 当前输入与上下文的轻量快照；不包含选中键或菜单等瞬态 UI 状态。
    fn snapshot(&self) -> LauncherSnapshot {
        LauncherSnapshot {
            text: self.text.clone(),
            context: self.context.clone(),
        }
    }

    /// 比较快照的文本与上下文内容；选区/组合区差异不视为独立撤销步骤。
    fn same_snapshot_content(left: &LauncherSnapshot, right: &LauncherSnapshot) -> bool {
        left.text.text() == right.text.text() && left.context == right.context
    }

    /// 记录一次编辑前的快照并清空重做栈；重复状态不重复占用历史配额。
    fn push_undo_entry(&mut self, before: LauncherSnapshot) {
        if Self::same_snapshot_content(&before, &self.snapshot()) {
            return;
        }
        if self
            .undo_stack
            .last()
            .is_some_and(|last| Self::same_snapshot_content(last, &before))
        {
            self.redo_stack.clear();
            return;
        }
        self.undo_stack.push(before);
        if self.undo_stack.len() > MAX_UNDO_STEPS {
            let overflow = self.undo_stack.len() - MAX_UNDO_STEPS;
            self.undo_stack.drain(0..overflow);
        }
        self.redo_stack.clear();
    }

    /// 记录编辑前的撤销快照；从剪贴板上下文切换回输入时清空历史，避免敏感正文滞留。
    fn record_edit_undo(&mut self, before: LauncherSnapshot) {
        if before.context.is_some() {
            self.clear_undo_history();
        } else {
            self.push_undo_entry(before);
        }
    }

    /// 丢弃全部撤销/重做与组合快照；上下文移除、执行或隐私切换后调用。
    fn clear_undo_history(&mut self) {
        self.undo_stack.clear();
        self.redo_stack.clear();
        self.composition_snapshot = None;
    }

    /// 在撤销/重做栈之间移动并恢复状态；隐私上下文不会写入重做栈。
    fn restore_history(&mut self, take_undo: bool) -> bool {
        if self.text.is_composing() {
            return false;
        }
        self.invalidate_pending_paste();
        let snapshot = if take_undo {
            self.undo_stack.pop()
        } else {
            self.redo_stack.pop()
        };
        let Some(snapshot) = snapshot else {
            return false;
        };
        let current = self.snapshot();
        if current.context.is_none() {
            let target = if take_undo {
                &mut self.redo_stack
            } else {
                &mut self.undo_stack
            };
            target.push(current);
            if target.len() > MAX_UNDO_STEPS {
                let overflow = target.len() - MAX_UNDO_STEPS;
                target.drain(0..overflow);
            }
        } else {
            self.redo_stack.clear();
        }
        self.restore_snapshot(snapshot);
        true
    }

    /// 把历史快照写回查询/上下文并按实际差异补发宿主事件，保持输入法与选中稳定。
    fn restore_snapshot(&mut self, mut snapshot: LauncherSnapshot) {
        let old_text = self.text.text().to_owned();
        let old_context = self.context.clone();
        snapshot.text.clear_mark();
        let new_text = snapshot.text.text().to_owned();
        self.text = snapshot.text;
        self.context = snapshot.context;
        self.data.search = None;
        self.launch_error = None;
        self.feedback = None;
        self.expanded_search = false;
        self.user_navigated = false;
        self.hover_key = None;
        self.brand_menu = None;
        self.action_menu = None;
        self.reset_scroll();
        if old_context != self.context {
            self.outbox.push(LauncherEvent::ContextChanged {
                context: self.context.clone(),
            });
        }
        if old_text != new_text {
            self.outbox
                .push(LauncherEvent::QueryChanged { query: new_text });
        }
        if self.context.is_none() && self.text.text().trim().is_empty() {
            self.reconcile(None, None, ReconcileMode::RestoreHome);
        } else if self.context.is_some() {
            self.selected = None;
        } else {
            // 恢复查询后等待宿主回填结果，期间清空选中防止回车误执行旧条目。
            self.selected = None;
        }
    }

    /// 当前是否处于首页模式（无查询内容、无上下文）。
    pub fn is_home_mode(&self) -> bool {
        self.context.is_none() && self.text.text().trim().is_empty()
    }

    /// 正在等待宿主回填搜索结果（查询非空且没有对应结果）。
    pub fn awaiting_search(&self) -> bool {
        !self.is_home_mode() && self.context.is_none() && self.data.search.is_none()
    }

    /// 品牌菜单状态。
    pub fn brand_menu(&self) -> Option<&BrandMenuState> {
        self.brand_menu.as_ref()
    }

    /// 当前项操作菜单状态。
    pub fn action_menu(&self) -> Option<&ActionMenuState> {
        self.action_menu.as_ref()
    }

    /// 当前展开状态：最近使用。
    pub fn expanded_recent(&self) -> bool {
        self.expanded_recent
    }

    /// 当前展开状态：已固定。
    pub fn expanded_pinned(&self) -> bool {
        self.expanded_pinned
    }

    /// 当前展开状态：搜索结果。
    pub fn expanded_search(&self) -> bool {
        self.expanded_search
    }

    // ---------------------------------------------------------------------
    // 分组构建
    // ---------------------------------------------------------------------

    /// 按界面语言选择展示文案；默认中文保持既有验收文本，英文为即时切换。
    fn pick(&self, zh: &'static str, en: &'static str) -> &'static str {
        match self.language {
            LanguageKind::ZhCn => zh,
            LanguageKind::EnUs => en,
        }
    }

    /// 按当前查询、上下文与展开状态构建可见分组；这是列表与布局的唯一数据来源。
    pub fn build_groups(&self) -> Vec<GroupRender> {
        let mut groups = Vec::new();
        if self.context.is_some() {
            let rows = dedupe_rows(
                self.data
                    .context_matches
                    .iter()
                    .map(|item| (item.clone(), Vec::new())),
            );
            add_group(
                &mut groups,
                GroupKind::Context,
                Some(self.pick("本地处理", "Local handlers")),
                rows,
                None,
                false,
                false,
                self.language,
            );
            return self.annotate_aliases(groups);
        }
        let query = self.text.text().trim();
        if !query.is_empty() {
            let Some(outcome) = self
                .data
                .search
                .as_ref()
                .filter(|outcome| outcome.query == query)
            else {
                return groups;
            };
            if let Some(instant) = &outcome.instant {
                let key = INSTANT_RESULT_KEY.to_owned();
                groups.push(GroupRender {
                    kind: GroupKind::Instant,
                    key: GroupKind::Instant.key(),
                    title: GroupKind::Instant.title_for(self.language),
                    subtitle: None,
                    action: None,
                    items: vec![RenderedItem {
                        key,
                        group: GroupKind::Instant,
                        item: instant.open.clone(),
                        highlights: Vec::new(),
                        instant: Some(instant.clone()),
                        alias: None,
                        alias_highlights: Vec::new(),
                    }],
                    total: 1,
                });
            }
            let results: Vec<(LauncherItem, Vec<TextHighlight>)> = outcome
                .results
                .iter()
                .map(|hit| {
                    let highlights = if hit.highlights.is_empty() {
                        hit.item.highlights.clone()
                    } else {
                        hit.highlights.clone()
                    };
                    (hit.item.clone(), highlights)
                })
                .collect();
            let columns = self.columns();
            let multiple = dedupe_count(&results) > 1;
            add_group(
                &mut groups,
                GroupKind::Results,
                multiple.then_some(self.pick("应用与系统入口", "Apps and system entries")),
                results,
                Some(two_line_capacity(columns)),
                self.expanded_search,
                false,
                self.language,
            );
            let matches = dedupe_rows(
                outcome
                    .matches
                    .iter()
                    .map(|item| (item.clone(), Vec::new())),
            );
            add_group(
                &mut groups,
                GroupKind::Matches,
                Some(self.pick("可直接处理当前输入", "Handles current input")),
                matches,
                None,
                false,
                false,
                self.language,
            );
            return self.annotate_aliases(groups);
        }
        // 首页
        let columns = self.columns();
        if self.data.first_run {
            let suggested = dedupe_rows(
                self.data
                    .suggested
                    .iter()
                    .map(|item| (item.clone(), Vec::new())),
            );
            add_group(
                &mut groups,
                GroupKind::First,
                Some(self.pick("推荐入口", "Suggested")),
                suggested,
                Some(columns),
                self.expanded_first,
                false,
                self.language,
            );
            let tools = dedupe_rows(
                self.data
                    .discovered_tools
                    .iter()
                    .map(|item| (item.clone(), Vec::new())),
            );
            add_group(
                &mut groups,
                GroupKind::Tools,
                Some(self.pick("已在本机发现", "Discovered locally")),
                tools,
                Some(columns),
                self.expanded_tools,
                false,
                self.language,
            );
            return self.annotate_aliases(groups);
        }
        let recent = dedupe_rows(
            self.data
                .recent
                .iter()
                .map(|item| (item.clone(), Vec::new())),
        );
        add_group(
            &mut groups,
            GroupKind::Recent,
            None,
            recent,
            Some(two_line_capacity(columns)),
            self.expanded_recent,
            false,
            self.language,
        );
        let pinned = dedupe_rows(
            self.data
                .pinned
                .iter()
                .map(|item| (item.clone(), Vec::new())),
        );
        add_group(
            &mut groups,
            GroupKind::Pinned,
            None,
            pinned,
            Some(columns),
            self.expanded_pinned,
            true,
            self.language,
        );
        self.annotate_aliases(groups)
    }

    /// 为可见条目附加别名与当前查询的别名命中高亮；只读映射，不改变行顺序。
    ///
    /// 搜索排序仍由宿主 P08 根据别名重新计算，这里负责让同一查询下已提交或已回填的
    /// 别名在网格中立即显示并染色，且不修改主标题命中高亮。
    fn annotate_aliases(&self, mut groups: Vec<GroupRender>) -> Vec<GroupRender> {
        let query = self.text.text().trim();
        for group in &mut groups {
            if group.kind == GroupKind::Instant {
                continue;
            }
            for rendered in &mut group.items {
                if let Some(alias) = self.data.aliases.get(&rendered.item.id) {
                    rendered.alias = Some(alias.clone());
                    rendered.alias_highlights = if query.is_empty() {
                        Vec::new()
                    } else {
                        alias_match_highlights(alias, query)
                    };
                }
            }
        }
        groups
    }

    /// 当前可见条目快照（键、分组、ID、标题），供测试与验收报告核对渲染数据源。
    pub fn visible_items(&self) -> Vec<crate::model::VisibleItem> {
        self.build_groups()
            .into_iter()
            .flat_map(|group| {
                group
                    .items
                    .into_iter()
                    .map(move |item| crate::model::VisibleItem {
                        key: item.key,
                        group: group.key.to_owned(),
                        item_id: item.item.id,
                        title: item.item.title,
                    })
            })
            .collect()
    }

    /// 按当前状态计算整窗与内容布局。
    pub fn layout(&self) -> LauncherLayout {
        let groups = self.build_groups();
        self.layout_for(&groups)
    }

    /// 使用已构建的分组计算布局，避免视图在同一次渲染中重复构建分组。
    pub fn layout_for(&self, groups: &[GroupRender]) -> LauncherLayout {
        let width = self.width.max(320.0);
        let columns = self.columns();
        let content_width = (width - 2.0 * CONTENT_PAD_X).max(120.0);
        let cell_width = content_width / columns as f32;
        let mut y = 0.0f32;
        let notice = if self.launch_error.is_some() {
            let rect = RectF::new(CONTENT_PAD_X, y, content_width, NOTICE_HEIGHT);
            y += NOTICE_HEIGHT + NOTICE_GAP;
            Some(rect)
        } else {
            None
        };
        let first_note = self.data.first_run && self.is_home_mode() && !groups.is_empty();
        if first_note {
            y += FIRST_NOTE_HEIGHT;
        }
        let empty_kind = self.empty_kind(groups);
        let mut empty_rect = None;
        if let Some(kind) = empty_kind {
            let height = if kind == EmptyKind::SearchPending {
                96.0
            } else {
                EMPTY_STATE_HEIGHT
            };
            empty_rect = Some(RectF::new(CONTENT_PAD_X, y, content_width, height));
            y += height;
        }
        let mut laid_groups = Vec::with_capacity(groups.len());
        for (index, group) in groups.iter().enumerate() {
            if index > 0 {
                y += GROUP_GAP;
            }
            let head = RectF::new(CONTENT_PAD_X + 2.0, y + 3.0, content_width - 4.0, 24.0);
            y += GROUP_HEAD_HEIGHT;
            let mut items = Vec::with_capacity(group.items.len());
            if group.kind == GroupKind::Instant {
                for item in &group.items {
                    items.push(ItemRect {
                        key: item.key.clone(),
                        rect: RectF::new(CONTENT_PAD_X, y, content_width, INSTANT_ROW_HEIGHT),
                    });
                    y += INSTANT_ROW_HEIGHT;
                }
            } else {
                let rows = group.items.len().div_ceil(columns);
                for (item_index, item) in group.items.iter().enumerate() {
                    let row = item_index / columns;
                    let column = item_index % columns;
                    items.push(ItemRect {
                        key: item.key.clone(),
                        rect: RectF::new(
                            CONTENT_PAD_X + column as f32 * cell_width,
                            y + row as f32 * CELL_HEIGHT,
                            cell_width,
                            CELL_HEIGHT,
                        ),
                    });
                }
                y += rows as f32 * CELL_HEIGHT;
            }
            laid_groups.push(GroupLayout {
                kind: group.kind,
                head,
                items,
            });
        }
        y += CONTENT_PAD_BOTTOM;
        let content_height = y.max(1.0);
        let chips_height = if self.context.is_some() {
            CHIPS_HEIGHT
        } else {
            0.0
        };
        let viewport_y = TOPBAR_HEIGHT + chips_height;
        let max_viewport = (self.max_window_height - viewport_y).max(140.0);
        let viewport_height = content_height.min(max_viewport);
        let max_scroll = (content_height - viewport_height).max(0.0);
        let scroll_top = self.scroll_top.clamp(0.0, max_scroll);
        let mut height = (viewport_y + viewport_height).max(MIN_WINDOW_HEIGHT);
        // 操作菜单是绝对定位浮层；打开时窗口需临时增高到菜单底边以内，否则
        // 根视图的 overflow_hidden 会裁切菜单，或在矮窗口里被迫压到选中格上。
        if let Some(menu) = &self.action_menu {
            height = height.max(menu.placement.top + menu.placement.height + 12.0);
        }
        // 内联别名编辑浮层同理：窗口过矮时只向下补足到浮层底边，不移动顶部输入区。
        if let Some(editor) = &self.alias_editor {
            height = height.max(editor.placement.top + editor.placement.height + 12.0);
        }
        LauncherLayout {
            width,
            height,
            columns,
            content_width,
            content_height,
            chips_height,
            viewport_y,
            viewport_height,
            scroll_top,
            first_note,
            notice,
            empty_kind,
            empty_rect,
            groups: laid_groups,
        }
    }

    /// 计算空态类型；有分组时为空。查询非空且没有对应结果时为搜索中。
    fn empty_kind(&self, groups: &[GroupRender]) -> Option<EmptyKind> {
        if !groups.is_empty() {
            return None;
        }
        if self.context.is_some() {
            return Some(EmptyKind::NoContextMatch);
        }
        let query = self.text.text().trim();
        if !query.is_empty() {
            return Some(match &self.data.search {
                Some(outcome) if outcome.query == query => EmptyKind::NoResults,
                _ => EmptyKind::SearchPending,
            });
        }
        Some(EmptyKind::HomeEmpty)
    }

    // ---------------------------------------------------------------------
    // 选择与滚动
    // ---------------------------------------------------------------------

    /// 记录当前选择键与条目 ID，供重建分组后的保持策略使用。
    fn selected_snapshot(&self) -> (Option<String>, Option<String>) {
        let key = self.selected.clone();
        let id = key
            .as_ref()
            .and_then(|key| key_item_id(key).map(str::to_owned));
        (key, id)
    }

    /// 未手动导航的搜索跟随最新排名；手动选择失效后保持空态，直到新查询或再次导航。
    fn reconcile(
        &mut self,
        prev_key: Option<String>,
        prev_id: Option<String>,
        mode: ReconcileMode,
    ) {
        let groups = self.build_groups();
        let keys: Vec<String> = groups
            .iter()
            .flat_map(|group| group.items.iter().map(|item| item.key.clone()))
            .collect();
        let retained = prev_key
            .as_ref()
            .filter(|key| keys.contains(key))
            .or_else(|| {
                let id = prev_id.as_deref()?;
                keys.iter().find(|key| key_item_id(key) == Some(id))
            });
        self.selected = match mode {
            ReconcileMode::RestoreHome => self
                .home_selected
                .as_ref()
                .filter(|key| keys.contains(key))
                .or_else(|| keys.first()),
            // 手动选中后只能保留同一目标；若已失效，后续刷新也不能自动填补空选择。
            _ if self.user_navigated => retained,
            // 即时行、直接命中和匹配动作按显示顺序排列，未导航时始终跟随首项。
            _ if !self.is_home_mode() => keys.first(),
            ReconcileMode::ColumnChange => retained
                .or_else(|| {
                    let (prefix, _) = prev_key.as_ref()?.split_once(':')?;
                    keys.iter().rev().find(|key| {
                        key.split_once(':')
                            .is_some_and(|(group, _)| group == prefix)
                    })
                })
                .or_else(|| keys.first()),
            ReconcileMode::Keep => retained.or_else(|| keys.first()),
        }
        .cloned();
        if self.is_home_mode() {
            self.home_selected = self.selected.clone();
        }
        if let Some(hover) = &self.hover_key
            && !keys.contains(hover)
        {
            self.hover_key = None;
        }
        self.clamp_scroll_to_layout();
        // 展开/收起、列数变化或迟到结果可能让选中项移出视口：保持选中可见，
        // 但滚动只影响内容区，顶部输入区与窗口上缘不动。
        let selected = self.selected.clone();
        self.ensure_visible(selected.as_deref());
    }

    /// 右键菜单和显式选择均需登记导航意图，失效时才能保留空选择。
    pub fn select_key(&mut self, key: &str) -> bool {
        let groups = self.build_groups();
        let exists = groups
            .iter()
            .any(|group| group.items.iter().any(|item| item.key == key));
        if !exists {
            return false;
        }
        self.selected = Some(key.to_owned());
        self.user_navigated = true;
        if self.is_home_mode() {
            self.home_selected = self.selected.clone();
        }
        self.ensure_visible(Some(key));
        true
    }

    /// 鼠标悬停到条目（真实指针移动）；`None` 清除悬停。
    pub fn set_hover(&mut self, key: Option<String>) {
        self.hover_key = key;
    }

    /// 方向键二维导航：按当前布局矩形寻找最接近的有效格，支持跨组与末行不足。
    ///
    /// 返回是否移动了选择；没有当前选择时选中首项（与原型一致），便于迟到结果
    /// 清空选择后重新进入网格。
    pub fn move_selection(&mut self, direction: MoveDirection) -> bool {
        let groups = self.build_groups();
        let layout = self.layout_for(&groups);
        let items: Vec<&ItemRect> = layout
            .groups
            .iter()
            .flat_map(|group| group.items.iter())
            .collect();
        if items.is_empty() {
            return false;
        }
        let Some(current_key) = self.selected.as_deref() else {
            return self.select_key(&items[0].key);
        };
        let Some(current) = layout.item_rect(current_key) else {
            return self.select_key(&items[0].key);
        };
        let current_x = current.center_x();
        let current_y = current.center_y();
        let mut best: Option<(&str, f32)> = None;
        for item in items {
            if item.key == current_key {
                continue;
            }
            let rect = item.rect;
            let x = rect.center_x();
            let y = rect.center_y();
            let score = match direction {
                MoveDirection::Right
                    if x > current.right() - 2.0
                        && (y - current_y).abs() < current.height / 2.0 + 2.0 =>
                {
                    Some(x - current.right())
                }
                MoveDirection::Left
                    if x < current.x + 2.0
                        && (y - current_y).abs() < current.height / 2.0 + 2.0 =>
                {
                    Some(current.x - x)
                }
                MoveDirection::Down if rect.y >= current.bottom() - 2.0 => {
                    Some((y - current_y) * 10.0 + (x - current_x).abs())
                }
                MoveDirection::Up if rect.bottom() <= current.y + 2.0 => {
                    Some((current_y - y) * 10.0 + (x - current_x).abs())
                }
                _ => None,
            };
            if let Some(score) = score
                && best.is_none_or(|(_, best_score)| score < best_score)
            {
                best = Some((&item.key, score));
            }
        }
        if let Some((key, _)) = best {
            self.selected = Some(key.to_owned());
            self.user_navigated = true;
            if self.is_home_mode() {
                self.home_selected = self.selected.clone();
            }
            self.ensure_visible(Some(key));
            true
        } else {
            false
        }
    }

    /// 把选中项滚动到可视区，保留 6px 余量；没有选择时不动滚动位置。
    fn ensure_visible(&mut self, key: Option<&str>) {
        let Some(key) = key else {
            return;
        };
        let layout = self.layout();
        let Some(rect) = layout.item_rect(key) else {
            return;
        };
        let viewport = layout.viewport_height;
        let max_scroll = (layout.content_height - viewport).max(0.0);
        let mut scroll = layout.scroll_top;
        if rect.y < scroll + 4.0 {
            scroll = rect.y - 6.0;
        } else if rect.bottom() > scroll + viewport - 4.0 {
            scroll = rect.bottom() - viewport + 6.0;
        }
        self.scroll_top = scroll.clamp(0.0, max_scroll);
    }

    /// 将滚动偏移夹紧到当前内容允许范围，内容缩短或窗口变高后不回落到空白。
    fn clamp_scroll_to_layout(&mut self) {
        let layout = self.layout();
        let max_scroll = (layout.content_height - layout.viewport_height).max(0.0);
        self.scroll_top = self.scroll_top.clamp(0.0, max_scroll);
    }

    /// 鼠标滚轮滚动：`delta_y` 为正向下滚，返回是否实际变化。
    pub fn scroll_by(&mut self, delta_y: f32) -> bool {
        if !delta_y.is_finite() || delta_y == 0.0 {
            return false;
        }
        let layout = self.layout();
        let max_scroll = (layout.content_height - layout.viewport_height).max(0.0);
        let next = (self.scroll_top + delta_y).clamp(0.0, max_scroll);
        if (next - self.scroll_top).abs() > 0.01 {
            self.scroll_top = next;
            true
        } else {
            false
        }
    }

    /// 滚动到顶部（内容切换、错误提示出现时使用）。
    fn reset_scroll(&mut self) {
        self.scroll_top = 0.0;
    }

    // ---------------------------------------------------------------------
    // 文本输入与输入法
    // ---------------------------------------------------------------------

    /// 直接替换输入文本（宿主预填、演示场景与测试）；等价于一次完整提交。
    pub fn set_query_text(&mut self, query: &str) -> bool {
        self.invalidate_pending_paste();
        if self.text.text() == query {
            return false;
        }
        let before = self.snapshot();
        let changed = self.text.set_text(query);
        if changed {
            self.record_edit_undo(before);
            self.after_text_changed();
        }
        changed
    }

    /// 清空按钮与空首页 Esc 共用：清空文本、上下文、错误与搜索展开，恢复首页选择。
    pub fn clear_input(&mut self) {
        let had_text = !self.text.text().is_empty();
        let had_context = self.context.is_some();
        if !had_text && !had_context {
            return;
        }
        let before = self.snapshot();
        self.invalidate_pending_paste();
        self.text.clear();
        self.context = None;
        self.data.search = None;
        self.launch_error = None;
        self.feedback = None;
        self.expanded_search = false;
        self.user_navigated = false;
        self.hover_key = None;
        self.action_menu = None;
        self.brand_menu = None;
        self.reset_scroll();
        if had_context {
            // 粘贴上下文被移除后丢弃历史，避免剪贴板正文继续留在撤销栈内存。
            self.clear_undo_history();
            self.outbox
                .push(LauncherEvent::ContextChanged { context: None });
        } else {
            self.push_undo_entry(before);
        }
        if had_text {
            self.outbox.push(LauncherEvent::QueryChanged {
                query: String::new(),
            });
        }
        self.reconcile(None, None, ReconcileMode::RestoreHome);
    }

    /// 文本变化后的统一状态迁移：清空旧搜索、上下文与错误，重置展开与滚动。
    fn after_text_changed(&mut self) {
        self.invalidate_pending_paste();
        if self.context.take().is_some() {
            self.outbox
                .push(LauncherEvent::ContextChanged { context: None });
        }
        self.data.search = None;
        self.launch_error = None;
        self.feedback = None;
        self.expanded_search = false;
        self.user_navigated = false;
        self.hover_key = None;
        self.brand_menu = None;
        self.action_menu = None;
        self.reset_scroll();
        let query = self.text.text().trim().to_owned();
        if query.is_empty() {
            self.reconcile(None, None, ReconcileMode::RestoreHome);
        } else {
            // 结果未回填前不保留旧选择，避免回车误执行旧条目。
            self.selected = None;
        }
        self.outbox.push(LauncherEvent::QueryChanged {
            query: self.text.text().to_owned(),
        });
    }

    /// 文本提交（WM_CHAR 或合成测试按键）：`range_utf16` 为空时替换选区或组合区。
    ///
    /// 组合结束（`was_composing`）或文本实际变化都会触发一次查询变更；
    /// 菜单打开时返回 `false` 表示忽略该次输入，避免真实 Windows 上菜单期间
    /// 仍到达的 WM_CHAR 改写查询。
    pub fn ime_replace_text(
        &mut self,
        range_utf16: Option<std::ops::Range<usize>>,
        new_text: &str,
    ) -> bool {
        if self.brand_menu.is_some() || self.action_menu.is_some() {
            return false;
        }
        if let Some(editor) = self.alias_editor.as_mut() {
            let outcome = editor.input.replace_text_in_range(range_utf16, new_text);
            if outcome.text_changed || outcome.composition_ended {
                editor.error = None;
            }
            // 别名输入独立于主查询和待粘贴令牌：不改写搜索、不取消粘贴请求。
            return outcome.text_changed || outcome.composition_ended || outcome.caret_moved;
        }
        self.invalidate_pending_paste();
        let was_composing = self.text.is_composing();
        let base = if was_composing {
            self.composition_snapshot.take()
        } else {
            Some(self.snapshot())
        };
        let outcome = self.text.replace_text_in_range(range_utf16, new_text);
        if outcome.text_changed || outcome.composition_ended {
            if let Some(base) = base
                && !Self::same_snapshot_content(&base, &self.snapshot())
            {
                self.record_edit_undo(base);
            }
            self.after_text_changed();
            true
        } else {
            if let Some(base) = base {
                self.composition_snapshot = Some(base);
            }
            outcome.caret_moved
        }
    }

    /// 输入法组合更新：只更新显示文本与组合区间，不触发搜索，直到提交或取消。
    pub fn ime_replace_and_mark(
        &mut self,
        range_utf16: Option<std::ops::Range<usize>>,
        new_text: &str,
        selected_range_utf16: Option<std::ops::Range<usize>>,
    ) -> bool {
        if self.brand_menu.is_some() || self.action_menu.is_some() {
            return false;
        }
        if let Some(editor) = self.alias_editor.as_mut() {
            editor.input.replace_and_mark_text_in_range(
                range_utf16,
                new_text,
                selected_range_utf16,
            );
            if !new_text.is_empty() {
                editor.error = None;
            }
            // 组合期间同样不触碰主查询与粘贴令牌，提交由 IME 后续事件触发。
            return true;
        }
        self.invalidate_pending_paste();
        let was_composing = self.text.is_composing();
        if !was_composing {
            // 组合只记录起点快照，预编辑更新不重复入栈；撤销时整段回到组合前。
            self.composition_snapshot = Some(self.snapshot());
        }
        let outcome =
            self.text
                .replace_and_mark_text_in_range(range_utf16, new_text, selected_range_utf16);
        if new_text.is_empty() && was_composing {
            // IME 取消组合：移除预编辑文本；若文本因此变化则按普通变更处理。
            if let Some(base) = self.composition_snapshot.take()
                && outcome.text_changed
                && !Self::same_snapshot_content(&base, &self.snapshot())
            {
                self.record_edit_undo(base);
            }
            if outcome.text_changed {
                self.after_text_changed();
            }
            return true;
        }
        true
    }

    /// 输入法结束组合但保留预编辑文本（某些平台只调用 unmark）。
    pub fn ime_unmark(&mut self) -> bool {
        if self.brand_menu.is_some() || self.action_menu.is_some() {
            return false;
        }
        if self.alias_editor.is_some() {
            return self
                .alias_editor
                .as_mut()
                .is_some_and(|editor| editor.input.unmark_text());
        }
        if self.text.unmark_text() {
            self.invalidate_pending_paste();
            if let Some(base) = self.composition_snapshot.take()
                && !Self::same_snapshot_content(&base, &self.snapshot())
            {
                self.record_edit_undo(base);
            }
            self.after_text_changed();
            true
        } else {
            false
        }
    }

    /// 平台文本范围查询（UTF-16）；由视图的 `EntityInputHandler` 转发。
    pub fn ime_text_for_range(
        &self,
        range_utf16: std::ops::Range<usize>,
    ) -> (String, std::ops::Range<usize>) {
        self.active_text_field().text_for_range(range_utf16)
    }

    /// 平台选区查询（UTF-16）。
    pub fn ime_selected_range(&self) -> std::ops::Range<usize> {
        self.active_text_field().selection_utf16()
    }

    /// 平台组合区查询（UTF-16）。
    pub fn ime_marked_range(&self) -> Option<std::ops::Range<usize>> {
        self.active_text_field().marked_range_utf16()
    }

    /// 平台文本总长（UTF-16）。
    pub fn ime_text_length(&self) -> usize {
        self.active_text_field().text_utf16_len()
    }

    // ---------------------------------------------------------------------
    // 搜索、上下文与展开
    // ---------------------------------------------------------------------

    /// 共用即时行固定键时必须比较真实打开目标，失效后保持空选择直到用户重新导航。
    fn invalidate_changed_instant_target(&mut self, next: Option<&SearchOutcome>) {
        if self.selected.as_deref() != Some(INSTANT_RESULT_KEY) {
            return;
        }
        let previous = self
            .data
            .search
            .as_ref()
            .and_then(|value| value.instant.as_ref());
        let upcoming = next.and_then(|value| value.instant.as_ref());
        if previous.map(|value| value.open.id.as_str())
            != upcoming.map(|value| value.open.id.as_str())
        {
            self.selected = None;
            self.user_navigated = true;
        }
    }

    /// 回填宿主搜索结果；查询不匹配（旧查询迟到回复）直接丢弃并返回 false。
    ///
    /// 同一查询的结果更新按稳定 ID 保持选中；用户已主动导航且原目标消失时清空选择，
    /// 防止迟到重排导致回车误启动。不会抢走输入焦点或改动输入文本。
    /// 即时结果可能晚于普通搜索回包到达：若用户尚未手动导航，新的即时结果行应提升
    /// 为首选，保证输入编码等内容后直接回车执行即时命令而不是下组首个普通动作。
    pub fn set_search_outcome(&mut self, outcome: SearchOutcome) -> bool {
        let query = self.text.text().trim();
        if query.is_empty() || outcome.query != query {
            return false;
        }
        self.invalidate_changed_instant_target(Some(&outcome));
        self.data.search = Some(outcome);
        let (key, id) = self.selected_snapshot();
        self.reconcile(key, id, ReconcileMode::Keep);
        true
    }

    /// 设置上下文标签：清空查询、搜索与错误，选中项待宿主回填可处理命令后落到首项。
    ///
    /// 从普通输入/首页进入上下文时记录一次可撤销快照，供 Ctrl+Z 或反馈条“撤销”
    /// 恢复粘贴前的查询；已有上下文被替换时清空历史，避免剪贴板正文进入撤销栈。
    pub fn set_context(&mut self, context: LauncherContext) {
        self.invalidate_pending_paste();
        let before = self.snapshot();
        let had_text = !self.text.text().is_empty();
        self.text.clear();
        self.context = Some(context);
        self.data.search = None;
        self.launch_error = None;
        self.feedback = None;
        self.expanded_search = false;
        self.user_navigated = false;
        self.hover_key = None;
        self.brand_menu = None;
        self.action_menu = None;
        self.selected = None;
        self.reset_scroll();
        if before.context.is_none() {
            self.push_undo_entry(before);
        } else {
            self.clear_undo_history();
        }
        if had_text {
            self.outbox.push(LauncherEvent::QueryChanged {
                query: String::new(),
            });
        }
        self.outbox.push(LauncherEvent::ContextChanged {
            context: self.context.clone(),
        });
    }

    /// 移除上下文标签并回到首页；选中项恢复为记住的首页选择。
    pub fn clear_context(&mut self) {
        self.invalidate_pending_paste();
        if self.context.take().is_some() {
            self.action_menu = None;
            self.brand_menu = None;
            self.feedback = None;
            self.clear_undo_history();
            self.reset_scroll();
            self.outbox
                .push(LauncherEvent::ContextChanged { context: None });
            self.reconcile(None, None, ReconcileMode::RestoreHome);
        }
    }

    /// 切换分组展开/收起（最近使用、已固定、搜索结果、首次启动两组）。
    pub fn toggle_group(&mut self, kind: GroupKind) -> bool {
        match kind {
            GroupKind::Recent => self.expanded_recent = !self.expanded_recent,
            GroupKind::Pinned => self.expanded_pinned = !self.expanded_pinned,
            GroupKind::Results => self.expanded_search = !self.expanded_search,
            GroupKind::First => self.expanded_first = !self.expanded_first,
            GroupKind::Tools => self.expanded_tools = !self.expanded_tools,
            _ => return false,
        }
        let (key, id) = self.selected_snapshot();
        self.reconcile(key, id, ReconcileMode::Keep);
        // 展开“全部”时若当前选中的是最近条目，自动落到首个固定项，管理栏与方向键可直接操作。
        if kind == GroupKind::Pinned
            && self.expanded_pinned
            && !self
                .selected
                .as_deref()
                .is_some_and(|key| key.starts_with("pinned:"))
        {
            let first_pinned = self
                .build_groups()
                .into_iter()
                .find(|group| group.kind == GroupKind::Pinned)
                .and_then(|group| group.items.into_iter().next().map(|item| item.key));
            if let Some(key) = first_pinned {
                self.selected = Some(key);
                if self.is_home_mode() {
                    self.home_selected = self.selected.clone();
                }
                let selected = self.selected.clone();
                self.ensure_visible(selected.as_deref());
            }
        }
        true
    }

    // ---------------------------------------------------------------------
    // 错误回退
    // ---------------------------------------------------------------------

    /// 宿主启动条目失败时调用：保留当前界面并在内容顶部显示可恢复错误卡。
    pub fn show_launch_error(&mut self, item_id: impl Into<String>, reason: impl Into<String>) {
        let item_id = item_id.into();
        let title = self
            .build_groups()
            .into_iter()
            .flat_map(|group| group.items)
            .find(|item| item.item.id == item_id)
            .map(|item| item.item.title)
            .or_else(|| {
                self.data
                    .recent
                    .iter()
                    .chain(self.data.pinned.iter())
                    .find(|item| item.id == item_id)
                    .map(|item| item.title.clone())
            })
            .unwrap_or_else(|| item_id.clone());
        self.show_launch_error_with_title(item_id, title, reason);
    }

    /// 宿主级错误（存储/索引/快捷键）直接提供主题标题，避免把内部错误 ID 显示给用户。
    pub fn show_launch_error_with_title(
        &mut self,
        item_id: impl Into<String>,
        title: impl Into<String>,
        reason: impl Into<String>,
    ) {
        self.launch_error = Some(LaunchError {
            item_id: item_id.into(),
            title: title.into(),
            reason: reason.into(),
        });
        self.action_menu = None;
        self.brand_menu = None;
        self.reset_scroll();
    }

    /// 清除启动失败提示（下一次输入、执行成功或宿主确认后调用）。
    pub fn clear_launch_error(&mut self) {
        self.launch_error = None;
        self.clamp_scroll_to_layout();
    }

    /// 点击错误卡“重试”：发出重试意图，保留错误提示直到宿主回填新结果。
    pub fn retry_launch(&mut self) {
        if let Some(error) = &self.launch_error {
            self.outbox.push(LauncherEvent::RetryLaunch {
                item_id: error.item_id.clone(),
            });
        }
    }

    /// 重扫只清除错误并请求刷新，保留手动导航标记，防止失效项被移除后回车误启动其他应用。
    pub fn rescan_after_failure(&mut self) {
        if let Some(error) = self.launch_error.take() {
            self.outbox.push(LauncherEvent::RescanRequested {
                failed_item_id: Some(error.item_id),
            });
            self.clamp_scroll_to_layout();
        }
    }

    /// 点击错误卡“查看诊断”：把诊断请求交给宿主/桌面层，不在视图内收集系统信息。
    pub fn diagnose(&mut self) {
        self.outbox.push(LauncherEvent::Diagnose {
            item_id: self
                .launch_error
                .as_ref()
                .map(|error| error.item_id.clone()),
        });
    }

    // ---------------------------------------------------------------------
    // 菜单
    // ---------------------------------------------------------------------

    /// 打开右上角品牌菜单并高亮第一项；同时关闭当前项操作菜单与别名草稿。
    pub fn open_brand_menu(&mut self) -> bool {
        self.action_menu = None;
        self.alias_editor = None;
        self.brand_menu = Some(BrandMenuState { active: 0 });
        true
    }

    /// 关闭品牌菜单。
    pub fn close_brand_menu(&mut self) {
        self.brand_menu = None;
    }

    /// 关闭两个菜单（重置或执行动作前调用）。
    fn close_menus(&mut self) {
        self.brand_menu = None;
        self.action_menu = None;
    }

    /// 品牌菜单项列表；顺序与原型一致（插件中心、设置、检查更新、隐藏、退出）。
    pub fn brand_menu_entries(&self) -> Vec<MenuEntryView<BrandMenuAction>> {
        vec![
            MenuEntryView {
                action: BrandMenuAction::PluginCenter,
                label: self.pick("插件中心", "Plugin Center").to_owned(),
                icon: "sparkle",
                shortcut: None,
                danger: false,
                dot: false,
                separator_before: false,
                enabled: true,
            },
            MenuEntryView {
                action: BrandMenuAction::Settings,
                label: self.pick("设置", "Settings").to_owned(),
                icon: "gear",
                shortcut: Some("Ctrl ,".to_owned()),
                danger: false,
                dot: false,
                separator_before: false,
                enabled: true,
            },
            MenuEntryView {
                action: BrandMenuAction::CheckUpdates,
                label: self.pick("检查更新", "Check for updates").to_owned(),
                icon: "update",
                shortcut: match self.update_check_state {
                    UpdateCheckState::Initial => None,
                    UpdateCheckState::Checking => {
                        Some(self.pick("检查中…", "Checking…").to_owned())
                    }
                    UpdateCheckState::UpToDate => Some(self.pick("最新", "Up to date").to_owned()),
                    UpdateCheckState::Available => None,
                    UpdateCheckState::Unavailable => {
                        Some(self.pick("不可用", "Unavailable").to_owned())
                    }
                    UpdateCheckState::Failed => Some(self.pick("失败", "Failed").to_owned()),
                },
                danger: false,
                dot: self.update_check_state.has_update(),
                separator_before: false,
                enabled: self.update_check_state != UpdateCheckState::Checking,
            },
            MenuEntryView {
                action: BrandMenuAction::ToggleWindowPin,
                label: if self.window_pinned {
                    self.pick("取消固定窗口", "Unpin window")
                } else {
                    self.pick("固定窗口", "Pin window")
                }
                .to_owned(),
                icon: "pin",
                shortcut: None,
                danger: false,
                dot: self.window_pinned,
                separator_before: false,
                enabled: true,
            },
            MenuEntryView {
                action: BrandMenuAction::Hide,
                label: self.pick("隐藏窗口", "Hide window").to_owned(),
                icon: "eye-off",
                shortcut: Some(self.hide_shortcut.clone()),
                danger: false,
                dot: false,
                separator_before: true,
                enabled: true,
            },
            MenuEntryView {
                action: BrandMenuAction::Quit,
                label: self.pick("退出 Runba", "Quit Runba").to_owned(),
                icon: "power",
                shortcut: None,
                danger: true,
                dot: false,
                separator_before: false,
                enabled: true,
            },
        ]
    }

    /// 品牌菜单浮层在窗口中的逻辑矩形；固定在右上角，与原型 `.menu-pop` 一致。
    pub fn brand_menu_placement(&self) -> MenuPlacement {
        let entries = self.brand_menu_entries();
        let height = BRAND_MENU_PAD * 2.0
            + BRAND_MENU_LABEL_H
            + entries.len() as f32 * BRAND_MENU_ITEM_H
            + BRAND_MENU_SEP_H;
        let width = BRAND_MENU_WIDTH;
        MenuPlacement {
            left: (self.width - BRAND_MENU_RIGHT - width).max(12.0),
            top: BRAND_MENU_TOP,
            width,
            height,
        }
    }

    /// 在品牌菜单内上下移动高亮项（循环）。
    pub fn brand_menu_move(&mut self, delta: i32) -> bool {
        let count = self.brand_menu_entries().len();
        let Some(menu) = self.brand_menu.as_mut() else {
            return false;
        };
        if count == 0 {
            return false;
        }
        menu.active = wrap_index(menu.active, delta, count);
        true
    }

    /// 激活品牌菜单当前高亮项。
    pub fn brand_menu_activate_active(&mut self) -> bool {
        let Some(active) = self.brand_menu.as_ref().map(|menu| menu.active) else {
            return false;
        };
        let entries = self.brand_menu_entries();
        let Some(entry) = entries.get(active).cloned() else {
            return false;
        };
        if !entry.enabled {
            return false;
        }
        self.activate_brand_action(entry.action)
    }

    /// 执行品牌菜单动作：先关闭菜单，再发出对应宿主事件。
    pub fn activate_brand_action(&mut self, action: BrandMenuAction) -> bool {
        let Some(active) = self.brand_menu.as_ref().map(|menu| menu.active) else {
            return false;
        };
        let entries = self.brand_menu_entries();
        if entries
            .get(active)
            .is_none_or(|entry| entry.action != action || !entry.enabled)
        {
            return false;
        }
        self.brand_menu = None;
        match action {
            BrandMenuAction::PluginCenter => self
                .outbox
                .push(LauncherEvent::OpenPluginCenter { query: None }),
            BrandMenuAction::Settings => self.outbox.push(LauncherEvent::OpenSettings),
            BrandMenuAction::CheckUpdates => self.outbox.push(LauncherEvent::CheckUpdates),
            BrandMenuAction::ToggleWindowPin => {
                self.window_pinned = !self.window_pinned;
                self.outbox.push(LauncherEvent::WindowPinChanged {
                    pinned: self.window_pinned,
                });
            }
            BrandMenuAction::Hide => self.outbox.push(LauncherEvent::HideRequested),
            BrandMenuAction::Quit => self.outbox.push(LauncherEvent::QuitRequested),
        }
        true
    }

    /// 点击品牌菜单第 `index` 项；仅在一项被激活时保持与键盘一致的行为。
    pub fn brand_menu_click(&mut self, index: usize) -> bool {
        let entries = self.brand_menu_entries();
        let Some(entry) = entries.get(index) else {
            return false;
        };
        if !entry.enabled {
            return false;
        }
        let Some(menu) = self.brand_menu.as_mut() else {
            return false;
        };
        menu.active = index;
        let action = entry.action;
        self.activate_brand_action(action)
    }

    /// 为当前选中项打开操作菜单（Ctrl+K）；没有选择时返回 false。
    pub fn open_item_menu_for_selected(&mut self) -> bool {
        let Some(key) = self.selected.clone() else {
            return false;
        };
        self.open_item_menu_at(&key)
    }

    /// 为指定条目打开操作菜单（右键点击或 Ctrl+K）；始终优先避开选中格并夹紧在窗口内。
    ///
    /// 早期实现只在上/下方之间二选一并直接夹紧到 12px，窗口较矮时会把菜单压到
    /// 选中格上，既遮挡标题又让点击落回被操作项。这里改为按“下方 → 上方 → 右侧 →
    /// 左侧”顺序评估候选位置，候选必须完整落在窗口边距内且与选中格矩形不相交；
    /// 实在没有无重叠位置时选择重叠面积最小的候选，保证菜单仍完整可操作。
    pub fn open_item_menu_at(&mut self, key: &str) -> bool {
        let groups = self.build_groups();
        let Some(item) = groups
            .iter()
            .flat_map(|group| group.items.iter())
            .find(|item| item.key == key)
        else {
            return false;
        };
        let layout = self.layout_for(&groups);
        let Some(anchor) = layout.item_window_rect(key) else {
            return false;
        };
        let entries = self.item_menu_entries_for(&item.item);
        let height =
            ACTION_MENU_PAD * 2.0 + ACTION_MENU_LABEL_H + entries.len() as f32 * ACTION_MENU_ITEM_H;
        let width = ACTION_MENU_WIDTH;
        // 预留菜单高度加边距的窗口空间，确保侧放候选可以完整落在窗口内且
        // 不压住选中格；侧放菜单从内容区顶部起排，不覆盖顶部输入区。
        let margin = 12.0;
        let gap = 8.0;
        let side_min_top = layout.viewport_y.max(margin);
        let window_height = layout
            .height
            .max(MIN_WINDOW_HEIGHT)
            .max(height + 24.0)
            .max(side_min_top + height + margin);
        let max_left = (self.width - width - margin).max(margin);
        let max_top = (window_height - height - margin).max(side_min_top);
        let centered_left = (anchor.center_x() - width / 2.0).clamp(margin, max_left);
        let centered_top = (anchor.center_y() - height / 2.0).clamp(side_min_top, max_top);
        let candidates = [
            (centered_left, anchor.bottom() + gap),
            (centered_left, anchor.y - gap - height),
            (anchor.right() + gap, centered_top),
            (anchor.x - gap - width, centered_top),
        ];
        let inside = |left: f32, top: f32| {
            left >= margin - 0.01
                && top >= margin - 0.01
                && left + width <= self.width - margin + 0.01
                && top + height <= window_height - margin + 0.01
        };
        let overlap_area = |left: f32, top: f32| {
            let overlap_x = (left + width).min(anchor.right()) - left.max(anchor.x);
            let overlap_y = (top + height).min(anchor.bottom()) - top.max(anchor.y);
            overlap_x.max(0.0) * overlap_y.max(0.0)
        };
        let (left, top) = candidates
            .iter()
            .copied()
            .find(|(left, top)| inside(*left, *top) && overlap_area(*left, *top) <= 0.01)
            .or_else(|| {
                candidates
                    .iter()
                    .copied()
                    .filter(|(left, top)| inside(*left, *top))
                    .min_by(|a, b| {
                        overlap_area(a.0, a.1)
                            .partial_cmp(&overlap_area(b.0, b.1))
                            .unwrap_or(std::cmp::Ordering::Equal)
                    })
            })
            .unwrap_or((
                centered_left,
                (anchor.bottom() + gap).clamp(margin, max_top),
            ));
        self.brand_menu = None;
        self.alias_editor = None;
        self.action_menu = Some(ActionMenuState {
            target_key: key.to_owned(),
            active: 0,
            placement: MenuPlacement {
                left,
                top,
                width,
                height,
            },
        });
        true
    }

    /// 关闭当前项操作菜单（不执行动作）。
    pub fn close_item_menu(&mut self) {
        self.action_menu = None;
    }

    /// 当前项操作菜单的条目（针对打开菜单时绑定的目标条目，而非之后移动的选择）。
    pub fn item_menu_entries(&self) -> Vec<MenuEntryView<ItemMenuAction>> {
        let Some(menu) = &self.action_menu else {
            return Vec::new();
        };
        let Some(item) = self.find_item_by_key(&menu.target_key) else {
            return Vec::new();
        };
        self.item_menu_entries_for(&item)
    }

    /// 为条目生成七项操作菜单；新增就地设置别名，禁用项保留位置但不可执行。
    fn item_menu_entries_for(&self, item: &LauncherItem) -> Vec<MenuEntryView<ItemMenuAction>> {
        let pinned = self.data.pinned.iter().any(|pinned| pinned.id == item.id);
        let in_recent = self.data.recent.iter().any(|recent| recent.id == item.id);
        let is_plugin_like = item.source == ItemSource::Plugin || item.kind == ItemKind::Command;
        let has_reveal = item.target.is_some() && !is_plugin_like;
        // 查询匹配组中的临时内置入口不能固定、设别名或绑定独立快捷键；菜单项保持
        // 原位但禁用，避免直接键盘快捷键或脏状态绕过约束写入持久化目录。
        let persistent = !is_ephemeral_match_action_id(&item.id);
        vec![
            MenuEntryView {
                action: ItemMenuAction::Open,
                label: "打开".to_owned(),
                icon: "external",
                shortcut: None,
                danger: false,
                dot: false,
                separator_before: false,
                enabled: true,
            },
            MenuEntryView {
                action: ItemMenuAction::CopyTarget,
                label: if is_plugin_like {
                    "复制插件 ID".to_owned()
                } else {
                    "复制路径".to_owned()
                },
                icon: "copy",
                shortcut: None,
                danger: false,
                dot: false,
                separator_before: false,
                enabled: item.target.is_some(),
            },
            MenuEntryView {
                action: ItemMenuAction::TogglePin,
                label: if pinned {
                    "取消固定".to_owned()
                } else {
                    "固定到首页".to_owned()
                },
                icon: "pin",
                shortcut: None,
                danger: false,
                dot: false,
                separator_before: false,
                enabled: persistent,
            },
            MenuEntryView {
                action: ItemMenuAction::SetAlias,
                label: "设置别名…".to_owned(),
                icon: "tag",
                shortcut: None,
                danger: false,
                dot: false,
                separator_before: false,
                enabled: persistent,
            },
            MenuEntryView {
                action: ItemMenuAction::SetShortcut,
                label: "设置独立快捷键…".to_owned(),
                icon: "keyboard",
                shortcut: None,
                danger: false,
                dot: false,
                separator_before: false,
                enabled: persistent,
            },
            MenuEntryView {
                action: ItemMenuAction::Reveal,
                label: "在文件夹中显示".to_owned(),
                icon: "folder",
                shortcut: None,
                danger: false,
                dot: false,
                separator_before: false,
                enabled: has_reveal,
            },
            MenuEntryView {
                action: ItemMenuAction::RemoveRecent,
                label: "从最近使用中移除".to_owned(),
                icon: "trash",
                shortcut: None,
                danger: false,
                dot: false,
                separator_before: false,
                enabled: in_recent,
            },
        ]
    }

    /// 在操作菜单内移动高亮项，跳过禁用项；返回是否移动到新项。
    pub fn item_menu_move(&mut self, delta: i32) -> bool {
        let entries = self.item_menu_entries();
        if entries.is_empty() {
            return false;
        }
        let Some(menu) = self.action_menu.as_mut() else {
            return false;
        };
        let count = entries.len() as i32;
        let mut index = menu.active as i32;
        for _ in 0..count {
            index = (index + delta).rem_euclid(count);
            if entries[index as usize].enabled {
                let changed = menu.active != index as usize;
                menu.active = index as usize;
                return changed;
            }
        }
        false
    }

    /// 激活操作菜单当前高亮项；禁用项返回 false 并保留菜单。
    pub fn item_menu_activate_active(&mut self) -> bool {
        let Some(active) = self.action_menu.as_ref().map(|menu| menu.active) else {
            return false;
        };
        self.item_menu_click(active)
    }

    /// 点击操作菜单第 `index` 项；禁用项不执行。
    pub fn item_menu_click(&mut self, index: usize) -> bool {
        let entries = self.item_menu_entries();
        let Some(entry) = entries.get(index) else {
            return false;
        };
        if !entry.enabled {
            return false;
        }
        let Some(menu) = self.action_menu.as_mut() else {
            return false;
        };
        menu.active = index;
        let action = entry.action;
        self.activate_item_action(action)
    }

    /// 鼠标悬停操作菜单项时仅更新高亮（禁用项不高亮）。
    pub fn item_menu_hover(&mut self, index: usize) {
        let entries = self.item_menu_entries();
        let enabled = entries.get(index).is_some_and(|entry| entry.enabled);
        if enabled && let Some(menu) = self.action_menu.as_mut() {
            menu.active = index;
        }
    }

    /// 执行当前项操作菜单动作。
    ///
    /// 所有动作都先关闭菜单再读取目标条目（打开/复制/固定/快捷键/定位/移除最近）。
    pub fn activate_item_action(&mut self, action: ItemMenuAction) -> bool {
        let Some(menu) = self.action_menu.take() else {
            return false;
        };
        let Some(item) = self.find_item_by_key(&menu.target_key) else {
            return false;
        };
        // 设置别名使用独立编辑缓冲，不消耗待粘贴令牌；其余菜单动作保持原有失效规则。
        if action != ItemMenuAction::SetAlias {
            self.invalidate_pending_paste();
            self.feedback = None;
        }
        match action {
            ItemMenuAction::Open => {
                self.outbox.push(LauncherEvent::Execute { item });
            }
            ItemMenuAction::CopyTarget => {
                let plugin_like =
                    item.source == ItemSource::Plugin || item.kind == ItemKind::Command;
                // 插件命令的 `target` 可能携带 `pluginId:commandId` 用作动作定位，但菜单承诺
                // 复制的是插件 ID；优先从稳定条目 ID `plugin:<id>:<command>` 提取插件 ID，
                // 解析失败才退回宿主目标文本，避免把命令键误当插件 ID 交给剪贴板。
                let text = if plugin_like {
                    item.id
                        .strip_prefix("plugin:")
                        .and_then(|rest| rest.split_once(':'))
                        .map(|(plugin_id, _)| plugin_id.to_owned())
                        .or_else(|| item.target.clone())
                } else {
                    item.target.clone()
                };
                let Some(text) = text else {
                    return false;
                };
                let label = if plugin_like {
                    "插件 ID 已复制"
                } else {
                    "路径已复制"
                };
                self.last_copy_request = Some((text.clone(), label.to_owned()));
                self.outbox.push(LauncherEvent::CopyText {
                    text,
                    label: label.to_owned(),
                });
            }
            ItemMenuAction::TogglePin => {
                if !self.toggle_pinned(&item) {
                    return false;
                }
            }
            ItemMenuAction::SetAlias => {
                if !self.open_alias_editor(&item.id) {
                    return false;
                }
            }
            ItemMenuAction::SetShortcut => {
                if is_ephemeral_match_action_id(&item.id) {
                    return false;
                }
                self.last_shortcut_request = Some(item.id.clone());
                self.outbox.push(LauncherEvent::ShortcutRequested {
                    item_id: item.id.clone(),
                });
            }
            ItemMenuAction::Reveal => {
                self.outbox.push(LauncherEvent::Reveal {
                    item_id: item.id.clone(),
                });
            }
            ItemMenuAction::RemoveRecent => {
                self.data.recent.retain(|recent| recent.id != item.id);
                let (key, id) = self.selected_snapshot();
                self.reconcile(key, id, ReconcileMode::Keep);
                self.outbox
                    .push(LauncherEvent::RemoveRecent { item_id: item.id });
            }
        }
        true
    }

    /// 按稳定键查找当前分组里的条目（含即时结果的目标条目）。
    fn find_item_by_key(&self, key: &str) -> Option<LauncherItem> {
        self.build_groups()
            .into_iter()
            .flat_map(|group| group.items)
            .find(|item| item.key == key)
            .map(|item| item.item)
    }

    // ---------------------------------------------------------------------
    // 固定与执行
    // ---------------------------------------------------------------------

    /// 切换条目固定状态：本地数据立即更新以便即时反馈，同时发出 `PinChanged`。
    ///
    /// 新固定项追加到末尾并裁剪到 24 项上限，与原型 `togglePinned` 一致；
    /// 固定项副本清除搜索命中高亮，避免首页复用条目时带出橙色染色。
    pub fn toggle_pinned_item(&mut self, item: &LauncherItem) -> bool {
        if is_ephemeral_match_action_id(&item.id) {
            return false;
        }
        self.normalize_local_pinned();
        let pinned = self.data.pinned.iter().any(|entry| entry.id == item.id);
        if pinned {
            self.data.pinned.retain(|entry| entry.id != item.id);
        } else {
            let copy = item.clone().without_highlights();
            self.data.pinned.push(copy);
            if self.data.pinned.len() > 24 {
                let overflow = self.data.pinned.len() - 24;
                self.data.pinned.drain(0..overflow);
            }
        }
        self.pinned_drag_target = None;
        let (key, id) = self.selected_snapshot();
        self.reconcile(key, id, ReconcileMode::Keep);
        self.outbox.push(LauncherEvent::PinChanged {
            item: item.clone(),
            pinned: !pinned,
        });
        true
    }

    /// 当前选中的固定项稳定 ID；只有选中的键属于已固定组时可用。
    pub fn selected_pinned_item_id(&self) -> Option<&str> {
        let selected = self.selected.as_deref()?;
        let id = selected.strip_prefix("pinned:")?;
        self.data
            .pinned
            .iter()
            .any(|item| item.id == id)
            .then_some(id)
    }

    /// 把固定项按稳定 ID 移动到新位置并发出完整可见顺序；视图乐观更新后由宿主确认。
    fn apply_pinned_order(&mut self, next: Vec<LauncherItem>) -> bool {
        if next == self.data.pinned {
            return false;
        }
        self.data.pinned = next;
        self.pinned_drag_target = None;
        let ordered_ids = self
            .data
            .pinned
            .iter()
            .map(|item| item.id.clone())
            .collect();
        let (key, id) = self.selected_snapshot();
        self.reconcile(key, id, ReconcileMode::Keep);
        self.outbox
            .push(LauncherEvent::ReorderPinned { ordered_ids });
        true
    }

    /// 按方向重排可见固定项；收起时只允许在当前可见行内移动，展开“全部”后可跨行。
    pub fn move_pinned_item(&mut self, item_id: &str, direction: MoveDirection) -> bool {
        self.normalize_local_pinned();
        let len = self.data.pinned.len();
        let Some(index) = self.data.pinned.iter().position(|item| item.id == item_id) else {
            return false;
        };
        let limit = len;
        let columns = self.columns().max(1);
        let target = match direction {
            MoveDirection::Left => index.checked_sub(1),
            MoveDirection::Right => (index + 1 < limit).then_some(index + 1),
            MoveDirection::Up => index.checked_sub(columns),
            MoveDirection::Down => {
                let next = index + columns;
                (next < limit).then_some(next)
            }
        };
        let Some(target) = target else {
            return false;
        };
        if target == index || target >= limit {
            return false;
        }
        let mut next = self.data.pinned.clone();
        let item = next.remove(index);
        next.insert(target, item);
        self.apply_pinned_order(next)
    }

    /// 键盘重排当前选中固定项；收起态限制在一行内，展开“全部”时允许完整顺序调整。
    pub fn move_pinned_selected(&mut self, direction: MoveDirection) -> bool {
        let Some(id) = self.selected_pinned_item_id().map(str::to_owned) else {
            return false;
        };
        self.normalize_local_pinned();
        let len = self.data.pinned.len();
        let Some(index) = self.data.pinned.iter().position(|item| item.id == id) else {
            return false;
        };
        let limit = if self.expanded_pinned {
            len
        } else {
            self.columns().max(1).min(len)
        };
        if index >= limit {
            return false;
        }
        let columns = self.columns().max(1);
        let target = match direction {
            MoveDirection::Left => index.checked_sub(1),
            MoveDirection::Right => (index + 1 < limit).then_some(index + 1),
            MoveDirection::Up => index.checked_sub(columns),
            MoveDirection::Down => {
                let next = index + columns;
                (next < limit).then_some(next)
            }
        };
        let Some(target) = target else {
            return false;
        };
        if target == index {
            return false;
        }
        let mut next = self.data.pinned.clone();
        let item = next.remove(index);
        next.insert(target, item);
        self.apply_pinned_order(next)
    }

    /// 拖动固定项到目标格：稳定 ID 移到目标原位置，重复/同项/不存在均不修改状态。
    pub fn reorder_pinned_drag(&mut self, source_id: &str, target_id: &str) -> bool {
        if source_id == target_id {
            self.pinned_drag_target = None;
            return false;
        }
        self.normalize_local_pinned();
        let Some(source) = self
            .data
            .pinned
            .iter()
            .position(|item| item.id == source_id)
        else {
            self.pinned_drag_target = None;
            return false;
        };
        let Some(target) = self
            .data
            .pinned
            .iter()
            .position(|item| item.id == target_id)
        else {
            self.pinned_drag_target = None;
            return false;
        };
        let mut next = self.data.pinned.clone();
        let item = next.remove(source);
        next.insert(target, item);
        self.apply_pinned_order(next)
    }

    /// “全部”视图管理栏按钮与窗口坐标几何；仅在首页固定组展开时返回。
    pub fn pinned_manage_buttons(&self) -> Vec<PinnedManageButton> {
        if !self.expanded_pinned || !self.is_home_mode() {
            return Vec::new();
        }
        let groups = self.build_groups();
        let layout = self.layout_for(&groups);
        let Some(group) = layout
            .groups
            .iter()
            .find(|group| group.kind == GroupKind::Pinned)
        else {
            return Vec::new();
        };
        let target_id = self.selected_pinned_item_id().map(str::to_owned);
        let index = target_id
            .as_deref()
            .and_then(|id| self.data.pinned.iter().position(|item| item.id == id));
        let len = self.data.pinned.len();
        let columns = self.columns().max(1);
        let enabled = |action: PinnedManageAction| match action {
            PinnedManageAction::MoveUp => index.is_some_and(|index| index >= columns),
            PinnedManageAction::MoveDown => index.is_some_and(|index| index + columns < len),
            PinnedManageAction::MoveLeft => index.is_some_and(|index| index > 0),
            PinnedManageAction::MoveRight => index.is_some_and(|index| index + 1 < len),
            PinnedManageAction::SetAlias
            | PinnedManageAction::SetShortcut
            | PinnedManageAction::Unpin => target_id.is_some(),
        };
        let specs = [
            (
                PinnedManageAction::MoveUp,
                self.pick("↑", "↑").to_owned(),
                PINNED_MOVE_BUTTON_WIDTH,
            ),
            (
                PinnedManageAction::MoveDown,
                self.pick("↓", "↓").to_owned(),
                PINNED_MOVE_BUTTON_WIDTH,
            ),
            (
                PinnedManageAction::MoveLeft,
                self.pick("←", "←").to_owned(),
                PINNED_MOVE_BUTTON_WIDTH,
            ),
            (
                PinnedManageAction::MoveRight,
                self.pick("→", "→").to_owned(),
                PINNED_MOVE_BUTTON_WIDTH,
            ),
            (
                PinnedManageAction::SetAlias,
                self.pick("别名", "Alias").to_owned(),
                PINNED_ALIAS_BUTTON_WIDTH,
            ),
            (
                PinnedManageAction::SetShortcut,
                self.pick("快捷键", "Shortcut").to_owned(),
                PINNED_SHORTCUT_BUTTON_WIDTH,
            ),
            (
                PinnedManageAction::Unpin,
                self.pick("取消固定", "Unpin").to_owned(),
                PINNED_UNPIN_BUTTON_WIDTH,
            ),
        ];
        let total_width: f32 = specs.iter().map(|(_, _, width)| *width).sum::<f32>()
            + PINNED_COLLAPSE_BUTTON_WIDTH
            + PINNED_BUTTON_GAP * specs.len() as f32;
        let right = group.head.right();
        let mut left = (right - total_width).max(group.head.x);
        let y = layout.viewport_y + group.head.y - layout.scroll_top;
        let mut buttons = Vec::with_capacity(specs.len());
        for (action, label, width) in specs {
            buttons.push(PinnedManageButton {
                action,
                label,
                rect: RectF::new(left, y, width, group.head.height),
                enabled: enabled(action),
            });
            left += width + PINNED_BUTTON_GAP;
        }
        buttons
    }

    /// 执行“全部”视图管理栏动作；无选中固定项时返回 false，快捷键仅发起既有设置入口。
    pub fn activate_pinned_manage(&mut self, action: PinnedManageAction) -> bool {
        if !self.expanded_pinned {
            return false;
        }
        let Some(item_id) = self.selected_pinned_item_id().map(str::to_owned) else {
            return false;
        };
        match action {
            PinnedManageAction::MoveUp => self.move_pinned_item(&item_id, MoveDirection::Up),
            PinnedManageAction::MoveDown => self.move_pinned_item(&item_id, MoveDirection::Down),
            PinnedManageAction::MoveLeft => self.move_pinned_item(&item_id, MoveDirection::Left),
            PinnedManageAction::MoveRight => self.move_pinned_item(&item_id, MoveDirection::Right),
            PinnedManageAction::SetAlias => self.open_alias_editor(&item_id),
            PinnedManageAction::SetShortcut => {
                self.last_shortcut_request = Some(item_id.clone());
                self.outbox
                    .push(LauncherEvent::ShortcutRequested { item_id });
                true
            }
            PinnedManageAction::Unpin => {
                let Some(item) = self
                    .data
                    .pinned
                    .iter()
                    .find(|item| item.id == item_id)
                    .cloned()
                else {
                    return false;
                };
                self.toggle_pinned_item(&item)
            }
        }
    }

    /// 切换当前选中项的固定状态（Ctrl+D 与菜单共用）。
    fn toggle_pinned(&mut self, item: &LauncherItem) -> bool {
        self.toggle_pinned_item(item)
    }

    /// 切换当前选中项的固定状态（Ctrl+D）；无选中项返回 false。
    pub fn toggle_pinned_selected(&mut self) -> bool {
        let Some(key) = self.selected.clone() else {
            return false;
        };
        let Some(item) = self.find_item_by_key(&key) else {
            return false;
        };
        self.toggle_pinned(&item)
    }

    /// 鼠标点击条目：选中、标记用户已主动导航，并返回选中是否成功。
    ///
    /// 点击与键盘导航共用同一选中键与滚动可见逻辑，后续回车/点击都执行当前选中项；
    /// 标记 `user_navigated` 让迟到结果在原目标消失时清空选择，而不是回车误启动。
    pub fn click_select(&mut self, key: &str) -> bool {
        self.select_key(key)
    }

    /// 发送“打开插件中心”意图（空态按钮与搜索入口共用）；不自行打开外部窗口。
    pub fn emit_open_plugin_center(&mut self, query: Option<String>) {
        self.close_menus();
        self.outbox.push(LauncherEvent::OpenPluginCenter { query });
    }

    /// 发送“打开设置”意图（空首页缺省态按钮使用）。
    pub fn emit_open_settings(&mut self) {
        self.close_menus();
        self.outbox.push(LauncherEvent::OpenSettings);
    }

    /// 执行当前选中项（回车/点击共用）：即时结果发 `ExecuteInstant`，其余发 `Execute`。
    pub fn execute_selected(&mut self) -> bool {
        self.close_menus();
        self.invalidate_pending_paste();
        self.feedback = None;
        let Some(key) = self.selected.clone() else {
            return false;
        };
        let Some(rendered) = self
            .build_groups()
            .into_iter()
            .flat_map(|group| group.items)
            .find(|item| item.key == key)
        else {
            return false;
        };
        if let Some(instant) = rendered.instant {
            self.outbox.push(LauncherEvent::ExecuteInstant {
                expression: instant.expression,
                result: instant.result,
                open: instant.open,
            });
        } else {
            self.outbox.push(LauncherEvent::Execute {
                item: rendered.item,
            });
        }
        true
    }

    // ---------------------------------------------------------------------
    // 键盘事件
    // ---------------------------------------------------------------------

    /// 统一的键盘处理入口；返回是否已消费（视图据此阻止继续传播）。
    ///
    /// 优先级：输入法组合（平台处理）> 菜单 > 全局快捷键 > 文本编辑与网格导航。
    /// 文本字符不在这里插入，真实窗口由 `EntityInputHandler` 接收 WM_CHAR/IME，
    /// 合成测试由 `TextField` 的 `ime_replace_text` 路径进入。
    pub fn handle_key(&mut self, chord: &KeyChord) -> bool {
        let key = chord.normalized_key();
        if chord.alt && !chord.ctrl && !chord.platform && key == "space" {
            // 隐藏仍为全局动作；别名编辑中关闭草稿但保留待粘贴令牌，普通状态沿用取消语义。
            if self.alias_editor.is_some() {
                self.alias_editor = None;
            } else {
                self.invalidate_pending_paste();
            }
            self.outbox.push(LauncherEvent::HideRequested);
            return true;
        }
        if self.alias_editor.is_some() {
            return self.handle_alias_editor_key(&key, chord);
        }
        // 只有真正会发出 PasteRequested 的 Ctrl/⌘+V 保留待粘贴；任何其他按键先取消
        // 未完成的粘贴请求，防止用户继续导航/输入后迟到剪贴板正文落到新状态。
        let starts_paste = self.brand_menu.is_none()
            && self.action_menu.is_none()
            && !self.text.is_composing()
            && chord.primary_modifier()
            && key == "v";
        if !starts_paste {
            self.invalidate_pending_paste();
        }
        if self.brand_menu.is_some() {
            return self.handle_brand_menu_key(&key);
        }
        if self.action_menu.is_some() {
            return self.handle_item_menu_key(&key);
        }
        if self.text.is_composing() {
            // 组合期间由系统输入法处理候选键、回车、方向键与退格；
            // 不消费事件，让平台把按键交给 IME，绝不误启动或清空查询。
            return false;
        }
        // 固定项键盘重排：Alt+方向键或 Ctrl/⌘+Shift+方向键；非固定项保留原导航/编辑语义。
        if matches!(key.as_str(), "up" | "down" | "left" | "right")
            && ((chord.alt && !chord.ctrl && !chord.platform)
                || (chord.primary_modifier() && chord.shift))
            && self.selected_pinned_item_id().is_some()
        {
            let direction = match key.as_str() {
                "up" => MoveDirection::Up,
                "down" => MoveDirection::Down,
                "left" => MoveDirection::Left,
                _ => MoveDirection::Right,
            };
            let _ = self.move_pinned_selected(direction);
            return true;
        }
        if chord.primary_modifier() {
            match key.as_str() {
                "," => {
                    self.outbox.push(LauncherEvent::OpenSettings);
                    return true;
                }
                "k" => {
                    self.open_item_menu_for_selected();
                    return true;
                }
                "d" => {
                    self.toggle_pinned_selected();
                    return true;
                }
                "v" => {
                    let token = self.mark_paste_requested();
                    self.outbox.push(LauncherEvent::PasteRequested { token });
                    return true;
                }
                "z" if chord.shift => {
                    let _ = self.redo();
                    return true;
                }
                "y" => {
                    let _ = self.redo();
                    return true;
                }
                "z" => {
                    let _ = self.undo();
                    return true;
                }
                "a" => {
                    self.text.select_all();
                    return true;
                }
                _ => return false,
            }
        }
        match key.as_str() {
            "escape" => {
                self.handle_escape();
                true
            }
            "enter" => {
                self.execute_selected();
                true
            }
            "up" | "down" | "left" | "right" => {
                let plain = !chord.ctrl && !chord.alt && !chord.shift && !chord.platform;
                if plain && !self.build_groups().is_empty() {
                    // 有结果时未修饰四方向键始终进入二维网格导航，不改输入光标；
                    // 输入框保持焦点，后续字符仍按当前光标插入并触发搜索更新。
                    let direction = match key.as_str() {
                        "up" => MoveDirection::Up,
                        "down" => MoveDirection::Down,
                        "left" => MoveDirection::Left,
                        _ => MoveDirection::Right,
                    };
                    self.move_selection(direction);
                    true
                } else {
                    self.handle_arrow(&key, chord.shift)
                }
            }
            "home" => {
                self.text.move_home(chord.shift);
                true
            }
            "end" => {
                self.text.move_end(chord.shift);
                true
            }
            "backspace" if !chord.alt && !chord.ctrl && !chord.platform => {
                let before = self.snapshot();
                if self.text.backspace() {
                    self.record_edit_undo(before);
                    self.after_text_changed();
                }
                true
            }
            "delete" if !chord.alt && !chord.ctrl && !chord.platform => {
                let before = self.snapshot();
                if self.text.delete_forward() {
                    self.record_edit_undo(before);
                    self.after_text_changed();
                }
                true
            }
            _ => false,
        }
    }

    /// 内联别名编辑器键盘处理：独立编辑缓冲、Esc 取消、回车提交，不触发底层搜索快捷键。
    ///
    /// 普通字符返回 false 让 GPUI 将 `key_char` 交给 EntityInputHandler 写入别名缓冲；
    /// 组合输入期间不消费，保证输入法候选键与退出键优先。
    fn handle_alias_editor_key(&mut self, key: &str, chord: &KeyChord) -> bool {
        if self
            .alias_editor
            .as_ref()
            .is_some_and(|editor| editor.input.is_composing())
        {
            return false;
        }
        if chord.primary_modifier() {
            match key {
                "a" => {
                    if let Some(editor) = self.alias_editor.as_mut() {
                        editor.input.select_all();
                    }
                }
                // Ctrl+V 不读取系统剪贴板，也不触发主窗口 PasteRequested；消费按键即可。
                "v" => {}
                _ => {}
            }
            return true;
        }
        match key {
            "escape" => {
                self.cancel_alias_editor();
                true
            }
            "enter" => {
                self.submit_alias_editor();
                true
            }
            _ => {
                let Some(editor) = self.alias_editor.as_mut() else {
                    return false;
                };
                match key {
                    "backspace" if !chord.alt => {
                        if editor.input.backspace() {
                            editor.error = None;
                        }
                        true
                    }
                    "delete" if !chord.alt => {
                        if editor.input.delete_forward() {
                            editor.error = None;
                        }
                        true
                    }
                    "left" => {
                        editor.input.move_left(chord.shift);
                        true
                    }
                    "right" => {
                        editor.input.move_right(chord.shift);
                        true
                    }
                    "home" => {
                        editor.input.move_home(chord.shift);
                        true
                    }
                    "end" => {
                        editor.input.move_end(chord.shift);
                        true
                    }
                    "up" | "down" | "tab" => true,
                    _ if chord.alt || chord.platform => true,
                    // 普通可打印字符放行给 key_char -> EntityInputHandler 路径。
                    _ => false,
                }
            }
        }
    }

    /// Esc 逐层返回：关闭菜单 → 关闭反馈 → 移除上下文 → 清空查询 → 请求隐藏窗口。
    fn handle_escape(&mut self) {
        self.pinned_drag_target = None;
        if self.action_menu.take().is_some() {
            return;
        }
        if self.brand_menu.take().is_some() {
            return;
        }
        if self.feedback.take().is_some() {
            return;
        }
        if self.context.is_some() {
            self.clear_context();
            return;
        }
        if !self.text.text().is_empty() {
            self.clear_input();
            return;
        }
        self.outbox.push(LauncherEvent::HideRequested);
    }

    /// 无结果或带修饰键时保留原方向键语义：Shift 左右选择文本、无结果时左右移动光标，
    /// 上下键仍尝试网格导航；有结果的未修饰四方向键已由 `handle_key` 直接导航。
    fn handle_arrow(&mut self, key: &str, shift: bool) -> bool {
        match key {
            "up" => {
                self.move_selection(MoveDirection::Up);
                true
            }
            "down" => {
                self.move_selection(MoveDirection::Down);
                true
            }
            "left" => {
                if shift {
                    self.text.move_left(true);
                    return true;
                }
                let selection = self.text.selection();
                if !selection.is_empty() {
                    self.text.move_left(false);
                    return true;
                }
                if self.text.caret() > 0 {
                    self.text.move_left(false);
                    return true;
                }
                self.move_selection(MoveDirection::Left);
                true
            }
            "right" => {
                if shift {
                    self.text.move_right(true);
                    return true;
                }
                let selection = self.text.selection();
                if !selection.is_empty() {
                    self.text.move_right(false);
                    return true;
                }
                if self.text.caret() < self.text.text().len() {
                    self.text.move_right(false);
                    return true;
                }
                self.move_selection(MoveDirection::Right);
                true
            }
            _ => false,
        }
    }

    /// 品牌菜单键盘：上下移动、回车执行、Esc 关闭并返回输入焦点。
    fn handle_brand_menu_key(&mut self, key: &str) -> bool {
        match key {
            "escape" => {
                self.brand_menu = None;
                true
            }
            "up" => {
                self.brand_menu_move(-1);
                true
            }
            "down" | "tab" => {
                self.brand_menu_move(1);
                true
            }
            "enter" | "space" => {
                self.brand_menu_activate_active();
                true
            }
            _ => true,
        }
    }

    /// 当前项操作菜单键盘：上下跳过禁用项、回车执行、Esc 关闭并恢复输入态。
    fn handle_item_menu_key(&mut self, key: &str) -> bool {
        match key {
            "escape" => {
                self.action_menu = None;
                true
            }
            "up" => {
                self.item_menu_move(-1);
                true
            }
            "down" | "tab" => {
                self.item_menu_move(1);
                true
            }
            "enter" | "space" => {
                self.item_menu_activate_active();
                true
            }
            _ => true,
        }
    }
}

// -------------------------------------------------------------------------
// 分组辅助
// -------------------------------------------------------------------------

/// 从稳定键切出条目 ID（去掉第一个 `组:` 前缀）；没有前缀时返回 None。
fn key_item_id(key: &str) -> Option<&str> {
    key.split_once(':').map(|(_, id)| id)
}

/// 取所有分组中的第一个条目键，没有条目时返回 None。
fn first_key(groups: &[GroupRender]) -> Option<String> {
    groups
        .iter()
        .find_map(|group| group.items.first().map(|item| item.key.clone()))
}

/// 组内按稳定 ID 去重并保留首次出现顺序；与原型 `addGroup` 的去重规则一致。
fn dedupe_rows(
    rows: impl IntoIterator<Item = (LauncherItem, Vec<TextHighlight>)>,
) -> Vec<(LauncherItem, Vec<TextHighlight>)> {
    let mut seen = HashSet::new();
    let mut unique = Vec::new();
    for (item, highlights) in rows {
        if seen.insert(item.id.clone()) {
            unique.push((item, highlights));
        }
    }
    unique
}

/// 统计去重后的可见条目数，用于决定结果组副标题是否展示。
fn dedupe_count(rows: &[(LauncherItem, Vec<TextHighlight>)]) -> usize {
    let mut seen = HashSet::new();
    rows.iter()
        .filter(|(item, _)| seen.insert(item.id.clone()))
        .count()
}

/// 统一去重、容量截断与右侧动作文案；`all_style` 为真时收起态显示“全部”（已固定组）。
/// 语言参数使内部聚合函数增至 8 项；调用点固定且参数语义清晰，保留单函数避免拆散分组构建。
#[allow(clippy::too_many_arguments)]
fn add_group(
    groups: &mut Vec<GroupRender>,
    kind: GroupKind,
    subtitle: Option<&'static str>,
    rows: Vec<(LauncherItem, Vec<TextHighlight>)>,
    limit: Option<usize>,
    expanded: bool,
    all_style: bool,
    language: LanguageKind,
) {
    let unique = dedupe_rows(rows);
    if unique.is_empty() {
        return;
    }
    let total = unique.len();
    let limit = limit.unwrap_or(total);
    let can_expand = limit < total;
    let shown = if expanded {
        unique
    } else {
        unique.into_iter().take(limit).collect()
    };
    // 已固定组即使未满一行也保留“全部”入口，便于随时进入管理视图（取消固定、排序、
    // 别名与快捷键），不要求用户先固定到溢出才出现管理能力。
    let show_action = can_expand || all_style;
    let action = show_action.then(|| {
        let label = match (language, expanded) {
            (_, true) => {
                if language == LanguageKind::EnUs {
                    "Collapse".to_owned()
                } else {
                    "收起".to_owned()
                }
            }
            (LanguageKind::ZhCn, false) if all_style => "全部".to_owned(),
            (LanguageKind::EnUs, false) if all_style => "All".to_owned(),
            (LanguageKind::ZhCn, false) => format!("展开（{total}）"),
            (LanguageKind::EnUs, false) => format!("Show all ({total})"),
        };
        GroupActionView { label, expanded }
    });
    let items = shown
        .into_iter()
        .map(|(item, highlights)| RenderedItem {
            key: format!("{}:{}", kind.key(), item.id),
            group: kind,
            item,
            highlights,
            instant: None,
            alias: None,
            alias_highlights: Vec::new(),
        })
        .collect();
    groups.push(GroupRender {
        kind,
        key: kind.key(),
        title: kind.title_for(language),
        subtitle,
        action,
        items,
        total,
    });
}

/// 计算当前查询在别名文本中的字符高亮范围；不改变标题自身的高亮。
///
/// 精确/前缀等连续命中按 ASCII 小写折叠匹配并保留原字符下标；拼音或模糊别名
/// 仍由 P08 决定排序，网格至少展示别名原文而不误标未命中字符。
fn alias_match_highlights(alias: &str, query: &str) -> Vec<TextHighlight> {
    let query = query.trim();
    if query.is_empty() {
        return Vec::new();
    }
    let alias_chars: Vec<char> = alias.chars().collect();
    let query_chars: Vec<char> = query.chars().collect();
    if query_chars.is_empty() || query_chars.len() > alias_chars.len() {
        return Vec::new();
    }
    let start = (0..=alias_chars.len() - query_chars.len()).find(|&start| {
        query_chars
            .iter()
            .enumerate()
            .all(|(offset, &expected)| alias_chars[start + offset].eq_ignore_ascii_case(&expected))
    });
    start
        .map(|start| vec![TextHighlight::new(start, query_chars.len())])
        .unwrap_or_default()
}

/// 在菜单项索引内循环移动，保证越界时仍落到有效项。
fn wrap_index(current: usize, delta: i32, count: usize) -> usize {
    if count == 0 {
        return 0;
    }
    let count_i = count as i32;
    ((current as i32 + delta).rem_euclid(count_i)) as usize
}

// -------------------------------------------------------------------------
// 单行文本缓冲
// -------------------------------------------------------------------------

/// 文本编辑结果：区分实际文本变化、组合结束与仅光标移动，供视图决定是否重发搜索。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct TextEditOutcome {
    pub text_changed: bool,
    pub composition_ended: bool,
    pub caret_moved: bool,
}

/// 单行查询文本缓冲：维护 UTF-8 文本、字节选区与输入法组合区。
///
/// 平台接口使用 UTF-16 索引，内部用字节索引方便与 Rust 字符串切片一致；
/// 所有转换都夹紧到字符边界，避免输入法提交多字节字符时切坏 UTF-8。
/// `reversed` 记录选区活动端：Shift+方向键扩展时锚点保持在另一端，
/// 这样连续 Shift+左/右可以收放选区，绘制光标也能判断是否隐藏。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TextField {
    text: String,
    selection: std::ops::Range<usize>,
    reversed: bool,
    marked: Option<std::ops::Range<usize>>,
}

impl TextField {
    /// 当前文本。
    pub fn text(&self) -> &str {
        &self.text
    }

    /// 当前字节选区（start ≤ end）。
    pub fn selection(&self) -> std::ops::Range<usize> {
        self.selection.clone()
    }

    /// 当前组合区（字节）。
    pub fn marked(&self) -> Option<std::ops::Range<usize>> {
        self.marked.clone()
    }

    /// 是否正在输入法组合中。
    pub fn is_composing(&self) -> bool {
        self.marked.is_some()
    }

    /// 当前活动光标所在的字节位置（无选区时为插入点，有选区时为活动端）。
    pub fn caret(&self) -> usize {
        if self.reversed {
            self.selection.start
        } else {
            self.selection.end
        }
    }

    /// 选区锚点：扩展选区时保持不动的一端。
    fn anchor(&self) -> usize {
        if self.reversed {
            self.selection.end
        } else {
            self.selection.start
        }
    }

    /// 把选区落到单个字节位置并清除方向标记。
    fn collapse_to(&mut self, caret: usize) {
        let caret = caret.min(self.text.len());
        self.selection = caret..caret;
        self.reversed = false;
    }

    /// 把选区两端设为 `anchor` 与 `caret`，并按方向记录活动端。
    fn set_extended(&mut self, anchor: usize, caret: usize) {
        let caret = caret.min(self.text.len());
        if caret < anchor {
            self.selection = caret..anchor;
            self.reversed = true;
        } else {
            self.selection = anchor..caret;
            self.reversed = false;
        }
    }

    /// 整体替换文本并把光标放到末尾（宿主预填/测试）；返回是否发生变化。
    pub fn set_text(&mut self, text: &str) -> bool {
        let sanitized = sanitize_single_line(text);
        let changed = sanitized != self.text;
        self.text = sanitized;
        let end = self.text.len();
        self.selection = end..end;
        self.reversed = false;
        self.marked = None;
        changed
    }

    /// 清空文本、选区与组合区。
    pub fn clear(&mut self) {
        self.text.clear();
        self.selection = 0..0;
        self.reversed = false;
        self.marked = None;
    }

    /// 全选文本；输入法组合期间不执行。
    pub fn select_all(&mut self) {
        if self.marked.is_some() {
            return;
        }
        self.selection = 0..self.text.len();
        self.reversed = false;
    }

    /// 清除组合区标记但保留文本与选区；撤销恢复快照时避免带入旧输入法组合态。
    pub(crate) fn clear_mark(&mut self) {
        self.marked = None;
    }

    /// 把插入点/选区活动端放到指定字节；`extend` 时保留原锚点扩展选区。
    ///
    /// 字节先夹到字符边界，避免把中文/表情切成半个字符导致切片 panic；
    /// 返回选区或活动端是否真正变化，供视图决定是否重绘与刷新输入法锚点。
    pub fn set_caret(&mut self, byte: usize, extend: bool) -> bool {
        if self.marked.is_some() {
            return false;
        }
        let mut caret = byte.min(self.text.len());
        while caret > 0 && !self.text.is_char_boundary(caret) {
            caret -= 1;
        }
        let before_selection = self.selection.clone();
        let before_reversed = self.reversed;
        if extend {
            let anchor = self.anchor();
            if anchor == caret {
                self.collapse_to(caret);
            } else {
                self.set_extended(anchor, caret);
            }
        } else {
            self.collapse_to(caret);
        }
        self.selection != before_selection || self.reversed != before_reversed
    }

    /// 文本 UTF-16 长度。
    pub fn text_utf16_len(&self) -> usize {
        self.text.encode_utf16().count()
    }

    /// 当前选区换算为 UTF-16 范围。
    pub fn selection_utf16(&self) -> std::ops::Range<usize> {
        utf16_from_byte(&self.text, self.selection.start)
            ..utf16_from_byte(&self.text, self.selection.end)
    }

    /// 当前组合区换算为 UTF-16 范围。
    pub fn marked_range_utf16(&self) -> Option<std::ops::Range<usize>> {
        self.marked.as_ref().map(|range| {
            utf16_from_byte(&self.text, range.start)..utf16_from_byte(&self.text, range.end)
        })
    }

    /// 按 UTF-16 范围读取文本，返回实际文本与夹紧后的 UTF-16 范围。
    pub fn text_for_range(
        &self,
        range_utf16: std::ops::Range<usize>,
    ) -> (String, std::ops::Range<usize>) {
        let start = byte_from_utf16(&self.text, range_utf16.start.min(range_utf16.end));
        let end = byte_from_utf16(&self.text, range_utf16.start.max(range_utf16.end));
        let text = self.text[start..end].to_owned();
        let adjusted = utf16_from_byte(&self.text, start)..utf16_from_byte(&self.text, end);
        (text, adjusted)
    }

    /// 计算要替换的字节范围：显式范围优先，其次组合区，最后选区。
    fn resolve_range(&self, range_utf16: Option<std::ops::Range<usize>>) -> std::ops::Range<usize> {
        match range_utf16 {
            Some(range) => {
                let start = byte_from_utf16(&self.text, range.start.min(range.end));
                let end = byte_from_utf16(&self.text, range.start.max(range.end));
                start..end
            }
            None => self
                .marked
                .clone()
                .unwrap_or_else(|| self.selection.clone()),
        }
    }

    /// 替换指定范围文本（提交文本/输入法提交）。
    ///
    /// 无论是否标记组合区都会结束组合；用替换前后片段比较实际变化，避免相同文本
    /// 触发无意义的查询事件。返回组合是否结束，供上层决定是否补发查询。
    pub fn replace_text_in_range(
        &mut self,
        range_utf16: Option<std::ops::Range<usize>>,
        new_text: &str,
    ) -> TextEditOutcome {
        let range = self.resolve_range(range_utf16);
        let was_composing = self.marked.is_some();
        let sanitized = sanitize_single_line(new_text);
        let text_changed = self.text.get(range.clone()) != Some(sanitized.as_str());
        self.text.replace_range(range.clone(), &sanitized);
        self.collapse_to(range.start + sanitized.len());
        self.marked = None;
        TextEditOutcome {
            text_changed,
            composition_ended: was_composing,
            caret_moved: true,
        }
    }

    /// 输入法组合更新：替换组合区/选区为临时文本并记录新的组合区间。
    ///
    /// `new_text` 为空表示取消组合：移除临时文本、清空组合区，并按普通文本变化处理。
    pub fn replace_and_mark_text_in_range(
        &mut self,
        range_utf16: Option<std::ops::Range<usize>>,
        new_text: &str,
        selected_range_utf16: Option<std::ops::Range<usize>>,
    ) -> TextEditOutcome {
        let range = self.resolve_range(range_utf16);
        let sanitized = sanitize_single_line(new_text);
        if sanitized.is_empty() {
            let removed = range.end > range.start;
            self.text.replace_range(range.clone(), "");
            self.collapse_to(range.start);
            self.marked = None;
            return TextEditOutcome {
                text_changed: removed,
                composition_ended: true,
                caret_moved: true,
            };
        }
        self.text.replace_range(range.clone(), &sanitized);
        let inserted = range.start..range.start + sanitized.len();
        self.marked = Some(inserted.clone());
        let caret = match selected_range_utf16 {
            Some(selected) => {
                inserted.start + byte_from_utf16(&sanitized, selected.start.max(selected.end))
            }
            None => inserted.end,
        };
        self.collapse_to(caret);
        TextEditOutcome {
            text_changed: false,
            composition_ended: false,
            caret_moved: true,
        }
    }

    /// 结束组合但把预编辑文本作为已提交文本保留；返回是否原来处于组合中。
    pub fn unmark_text(&mut self) -> bool {
        self.marked.take().is_some()
    }

    /// 退格：有选区删除选区，否则删除光标前一个字符；组合期间不处理。
    pub fn backspace(&mut self) -> bool {
        if self.marked.is_some() {
            return false;
        }
        if !self.selection.is_empty() {
            let start = self.selection.start;
            self.text.replace_range(self.selection.clone(), "");
            self.collapse_to(start);
            return true;
        }
        let caret = self.selection.start;
        if caret == 0 {
            return false;
        }
        let previous = previous_char_boundary(&self.text, caret);
        self.text.replace_range(previous..caret, "");
        self.collapse_to(previous);
        true
    }

    /// 删除光标后一个字符（Delete 键）；组合期间不处理。
    pub fn delete_forward(&mut self) -> bool {
        if self.marked.is_some() {
            return false;
        }
        if !self.selection.is_empty() {
            let start = self.selection.start;
            self.text.replace_range(self.selection.clone(), "");
            self.collapse_to(start);
            return true;
        }
        let caret = self.selection.start;
        if caret >= self.text.len() {
            return false;
        }
        let next = next_char_boundary(&self.text, caret);
        self.text.replace_range(caret..next, "");
        self.collapse_to(caret);
        true
    }

    /// 向左移动光标或取消选区；`extend` 为真时扩展选区。
    ///
    /// 无选区且已在开头时返回 false（不移动），供上层判断是否接管为网格导航。
    pub fn move_left(&mut self, extend: bool) -> bool {
        if self.marked.is_some() {
            return true;
        }
        if !extend {
            if !self.selection.is_empty() {
                self.collapse_to(self.selection.start);
                return true;
            }
            let caret = self.selection.start;
            if caret == 0 {
                return false;
            }
            let previous = previous_char_boundary(&self.text, caret);
            self.collapse_to(previous);
            return true;
        }
        let anchor = self.anchor();
        let caret = self.selection.start;
        if caret == 0 {
            return false;
        }
        let previous = previous_char_boundary(&self.text, caret);
        self.set_extended(anchor, previous);
        true
    }

    /// 向右移动光标或取消选区；`extend` 为真时扩展选区。
    pub fn move_right(&mut self, extend: bool) -> bool {
        if self.marked.is_some() {
            return true;
        }
        if !extend {
            if !self.selection.is_empty() {
                self.collapse_to(self.selection.end);
                return true;
            }
            let caret = self.selection.end;
            if caret >= self.text.len() {
                return false;
            }
            let next = next_char_boundary(&self.text, caret);
            self.collapse_to(next);
            return true;
        }
        let anchor = self.anchor();
        let caret = self.selection.end;
        if caret >= self.text.len() {
            return false;
        }
        let next = next_char_boundary(&self.text, caret);
        self.set_extended(anchor, next);
        true
    }

    /// 光标移到文本开头；`extend` 为真时扩展选区到开头。
    pub fn move_home(&mut self, extend: bool) {
        if self.marked.is_some() {
            return;
        }
        if extend {
            let anchor = self.anchor();
            self.set_extended(anchor, 0);
        } else {
            self.collapse_to(0);
        }
    }

    /// 光标移到文本末尾；`extend` 为真时扩展选区到末尾。
    pub fn move_end(&mut self, extend: bool) {
        if self.marked.is_some() {
            return;
        }
        if extend {
            let anchor = self.anchor();
            let end = self.text.len();
            self.set_extended(anchor, end);
        } else {
            let end = self.text.len();
            self.collapse_to(end);
        }
    }
}

/// 单行清洗：把换行、制表符与其他控制字符替换为空格，防止查询被换行破坏。
fn sanitize_single_line(input: &str) -> String {
    input
        .chars()
        .map(|ch| if ch.is_control() { ' ' } else { ch })
        .collect()
}

/// 返回 `text` 中 `byte` 之后的下一个字符边界。
fn next_char_boundary(text: &str, byte: usize) -> usize {
    if byte >= text.len() {
        return text.len();
    }
    byte + text[byte..].chars().next().map(char::len_utf8).unwrap_or(1)
}

/// 返回 `text` 中 `byte` 之前的上一个字符边界。
fn previous_char_boundary(text: &str, byte: usize) -> usize {
    let byte = byte.min(text.len());
    text[..byte]
        .char_indices()
        .next_back()
        .map(|(index, _)| index)
        .unwrap_or(0)
}

/// UTF-16 偏移转 UTF-8 字节偏移；落在代理对中间时夹到该字符之后，保证切片安全。
pub fn byte_from_utf16(text: &str, offset: usize) -> usize {
    let mut utf16 = 0;
    for (byte, ch) in text.char_indices() {
        if utf16 >= offset {
            return byte;
        }
        utf16 += ch.len_utf16();
        if utf16 > offset {
            return byte + ch.len_utf8();
        }
    }
    text.len()
}

/// UTF-8 字节偏移转 UTF-16 偏移；字节偏移会先夹紧到字符边界。
pub fn utf16_from_byte(text: &str, byte: usize) -> usize {
    let mut byte = byte.min(text.len());
    while byte > 0 && !text.is_char_boundary(byte) {
        byte -= 1;
    }
    text[..byte].encode_utf16().count()
}
