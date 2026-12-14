// @author kongweiguang

//! GPUI 原生启动器视图：图标网格、查询输入、输入法、菜单、拖放与错误回退。
//!
//! 视图只负责把 `LauncherController` 状态绘制为 GPUI 元素，并把键盘、鼠标、拖放和
//! 输入法事件翻译回状态机；真实数据与动作执行通过公开方法和 `LauncherEvent` 交给 P10。
//! 画布只使用 GPUI Fast 与 GPUI Kit base 层自带的元素，不启用组件库、不联网、不访问
//! 系统剪贴板；窗口高度按内容计算，顶部输入区高度固定，超出 640 时只滚动内容区。

use std::cell::RefCell;
use std::ops::Range;
use std::rc::Rc;

use gpui_kit::{
    AnyElement, AnyView, Bounds, BoxShadow, ClickEvent, ClipboardItem, Context, DragMoveEvent,
    EntityInputHandler, EventEmitter, ExternalPaths, FocusHandle, HoverListenerMode, Hsla, Image,
    ImageSource, InteractiveElement, IntoElement, KeyDownEvent, MouseButton, MouseDownEvent,
    ParentElement, Pixels, Render, ScrollDelta, ScrollEvent, SharedString,
    StatefulInteractiveElement, Styled, StyledText, TextAlign, TextRun, UTF16Selection,
    UnderlineStyle, Window, canvas, div, fill, img, linear_color_stop, linear_gradient, point, px,
    rgba, size, svg,
};

use crate::controller::{
    EmptyKind, GroupKind, GroupRender, KeyChord, LauncherController, LauncherLayout,
    LauncherOptions, MenuEntryView, RectF, RenderedItem, utf16_from_byte,
};
use crate::icons::{
    BRAND_LOGO_SVG, cached_empty_art, cached_icon_image, custom_png_image, mono_svg,
};
use crate::model::{
    BrandMenuAction, ItemMenuAction, LauncherContext, LauncherData, LauncherEvent, LauncherItem,
    PanelState, SearchOutcome,
};
use crate::theme::{
    CELL_HEIGHT, CHIPS_HEIGHT, CONTENT_PAD_BOTTOM, CONTENT_PAD_X, FIRST_NOTE_HEIGHT, GROUP_GAP,
    GROUP_HEAD_HEIGHT, ICON_BOX, INSTANT_ROW_HEIGHT, LanguageKind, NOTICE_GAP, NOTICE_HEIGHT,
    RADIUS_TILE, RADIUS_WINDOW, TOPBAR_HEIGHT, ThemeKind, ThemePalette, display_font, mono_font,
    ui_font,
};

/// 透明色；用于未选中格子的透明边框，保持网格几何一致。
fn clear_color() -> Hsla {
    rgba(0x00000000).into()
}

/// 查询输入框在画布中上次绘制出的几何；供 IME 候选窗定位与按坐标点击定位光标使用。
///
/// `boundaries` 保存每个 UTF-8 字符边界在文本行内的逻辑 x（未扣横向滚动），
/// 点击时用窗口坐标减画布原点并加回滚动偏移即可找到最近字符边界，不依赖再次排版。
#[derive(Clone, Debug, Default)]
struct FieldMetrics {
    caret_x: f32,
    y: f32,
    height: f32,
    origin_x: f32,
    available: f32,
}

/// 面板顶栏高度；返回按钮、名称与关闭按钮共用同一几何，验收点击坐标可直接复用。
pub const PANEL_TOPBAR_HEIGHT: f32 = 48.0;
/// 嵌入式插件面板默认逻辑高度，受工作区最大高度约束。
pub const PANEL_WINDOW_HEIGHT: f32 = 600.0;

/// 启动器视图实体；宿主通过公开方法喂入真实数据，并订阅 `LauncherEvent` 执行动作。
pub struct LauncherView {
    controller: LauncherController,
    focus_handle: FocusHandle,
    field_metrics: Rc<RefCell<FieldMetrics>>,
    drag_generation: u64,
    panel: Option<PanelState>,
    _activation_subscription: Option<gpui_kit::Subscription>,
}

impl EventEmitter<LauncherEvent> for LauncherView {}

impl LauncherView {
    /// 以初始数据与选项创建视图；此时尚未附着窗口，需由打开窗口的一方调用 `attach_window`。
    pub fn new(data: LauncherData, options: LauncherOptions, cx: &mut Context<Self>) -> Self {
        Self {
            controller: LauncherController::new(data, options),
            focus_handle: cx.focus_handle(),
            field_metrics: Rc::new(RefCell::new(FieldMetrics::default())),
            drag_generation: 0,
            panel: None,
            _activation_subscription: None,
        }
    }

    /// 附着窗口：把键盘焦点交给启动器输入框，并在窗口重新激活时恢复输入焦点。
    ///
    /// 视图内部只有一个焦点句柄，菜单高亮通过状态绘制，不创建独立焦点句柄；
    /// 因此关闭菜单或从宿主返回时不需要额外找回焦点，输入法上下文也不会被切换打断。
    pub fn attach_window(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        window.focus(&self.focus_handle, cx);
        self._activation_subscription =
            Some(cx.observe_window_activation(window, |this, window, cx| {
                if window.is_window_active() {
                    window.focus(&this.focus_handle, cx);
                    cx.notify();
                }
            }));
        cx.notify();
    }

    /// 焦点句柄，供主窗口与 P05 适配器在显示窗口后重新聚焦输入框。
    pub fn focus_handle(&self) -> &FocusHandle {
        &self.focus_handle
    }

    /// 只读状态机访问，用于验收断言与调试；宿主应通过公开方法驱动状态。
    pub fn controller(&self) -> &LauncherController {
        &self.controller
    }

    /// 把状态机产生的全部事件发送给订阅者。
    fn flush_events(&mut self, cx: &mut Context<Self>) {
        for event in self.controller.take_events() {
            cx.emit(event);
        }
    }

    /// 状态变化后的统一收尾：发送事件并请求重绘；高度由渲染阶段按布局同步到窗口。
    fn finish(&mut self, cx: &mut Context<Self>) {
        self.flush_events(cx);
        cx.notify();
    }

    /// 更新主题（亮/暗），不改变查询与选择。
    pub fn set_theme(&mut self, theme: ThemeKind, cx: &mut Context<Self>) {
        self.controller.set_theme(theme);
        self.finish(cx);
    }

    /// 更新界面语言；仅重绘文案，不重置查询与选中状态。
    pub fn set_language(&mut self, language: LanguageKind, cx: &mut Context<Self>) {
        if self.controller.set_language(language) {
            self.finish(cx);
        }
    }

    /// 同步字号缩放系数；下一次绘制立即按新字号排版，布局高度保持固定。
    pub fn set_font_scale(&mut self, scale: f32, cx: &mut Context<Self>) {
        if self.controller.set_font_scale(scale) {
            self.finish(cx);
        }
    }

    /// 同步图标密度固定列数（None 为自动）；变化时重绘并同步窗口高度。
    pub fn set_icon_density(&mut self, columns: Option<usize>, cx: &mut Context<Self>) {
        if self.controller.set_icon_density(columns) {
            self.finish(cx);
        }
    }

    /// 同步动效开关；关闭后不再安排平滑窗口过渡帧。
    pub fn set_motion_enabled(&mut self, enabled: bool, cx: &mut Context<Self>) {
        if self.controller.set_motion_enabled(enabled) {
            self.finish(cx);
        }
    }

    /// 回填宿主数据快照（最近使用、已固定、首次启动推荐与可处理命令）。
    pub fn set_data(&mut self, data: LauncherData, cx: &mut Context<Self>) {
        self.controller.set_data(data);
        self.finish(cx);
    }

    /// 回填当前查询的搜索结果；旧查询的迟到回复会被状态机丢弃。
    ///
    /// 返回是否被接受；接受后立即重绘，选中项按稳定 ID 保持或按规则清空。
    pub fn set_search_outcome(&mut self, outcome: SearchOutcome, cx: &mut Context<Self>) -> bool {
        let accepted = self.controller.set_search_outcome(outcome);
        self.finish(cx);
        accepted
    }

    /// 设置上下文标签（宿主受控粘贴或文件选择后调用）；清空查询并进入上下文模式。
    pub fn set_context(&mut self, context: LauncherContext, cx: &mut Context<Self>) {
        self.controller.set_context(context);
        self.finish(cx);
    }

    /// 移除上下文标签并回到首页。
    pub fn clear_context(&mut self, cx: &mut Context<Self>) {
        self.controller.clear_context();
        self.finish(cx);
    }

    /// 更新上下文可处理命令列表。
    pub fn set_context_matches(&mut self, matches: Vec<LauncherItem>, cx: &mut Context<Self>) {
        self.controller.set_context_matches(matches);
        self.finish(cx);
    }

    /// 由宿主预填查询（例如从插件中心返回保留搜索词），等价于一次完整文本提交。
    pub fn set_query_text(&mut self, query: &str, cx: &mut Context<Self>) -> bool {
        let changed = self.controller.set_query_text(query);
        self.finish(cx);
        changed
    }

    /// 宿主启动条目失败时显示可恢复错误卡；界面与查询保持不变。
    pub fn show_launch_error(
        &mut self,
        item_id: impl Into<String>,
        reason: impl Into<String>,
        cx: &mut Context<Self>,
    ) {
        self.controller.show_launch_error(item_id, reason);
        self.finish(cx);
    }

    /// 宿主级错误卡：由宿主提供主题标题（如“本地数据”“全局快捷键”），
    /// 避免内部错误 ID 直接出现在用户可读标题中。
    pub fn show_launch_error_with_title(
        &mut self,
        item_id: impl Into<String>,
        title: impl Into<String>,
        reason: impl Into<String>,
        cx: &mut Context<Self>,
    ) {
        self.controller
            .show_launch_error_with_title(item_id, title, reason);
        self.finish(cx);
    }

    /// 清除启动失败提示。
    pub fn clear_launch_error(&mut self, cx: &mut Context<Self>) {
        self.controller.clear_launch_error();
        self.finish(cx);
    }

    /// 同步“有可用更新”提示点，显示在品牌按钮和菜单中。
    pub fn set_update_available(&mut self, available: bool, cx: &mut Context<Self>) {
        self.controller.set_update_available(available);
        self.finish(cx);
    }

    /// 同步 P05 配置的隐藏快捷键文案，仅影响品牌菜单展示。
    pub fn set_hide_shortcut(&mut self, label: impl Into<String>, cx: &mut Context<Self>) {
        self.controller.set_hide_shortcut(label);
        self.finish(cx);
    }

    /// 显示嵌入式插件面板；启动器控制器状态（查询、选中、展开、滚动）保持不动。
    ///
    /// 面板实体由宿主创建并传入类型擦除句柄；视图只负责标题栏、返回与布局，不解析
    /// 插件类型，也不接触宿主通道或插件代码。
    pub fn show_panel(
        &mut self,
        title: impl Into<String>,
        subtitle: Option<String>,
        view: AnyView,
        cx: &mut Context<Self>,
    ) {
        self.panel = Some(PanelState {
            title: title.into(),
            subtitle,
            view,
        });
        cx.notify();
    }

    /// 关闭嵌入式面板，回到启动器原有查询/选中/展开/滚动状态。
    pub fn hide_panel(&mut self, cx: &mut Context<Self>) {
        if self.panel.take().is_some() {
            cx.notify();
        }
    }

    /// 当前是否显示嵌入式插件面板。
    pub fn panel_active(&self) -> bool {
        self.panel.is_some()
    }

    /// 当前面板标题，供宿主/验收确认打开的是请求插件。
    pub fn panel_title(&self) -> Option<&str> {
        self.panel.as_ref().map(|panel| panel.title.as_str())
    }

    /// 当前面板副标题（通常是插件标识/命令）。
    pub fn panel_subtitle(&self) -> Option<&str> {
        self.panel
            .as_ref()
            .and_then(|panel| panel.subtitle.as_deref())
    }

    /// 当前面板期望窗口高度；适配器与渲染阶段共用同一数值。
    pub fn panel_window_height(&self) -> f32 {
        self.controller
            .max_window_height()
            .clamp(crate::theme::MIN_WINDOW_HEIGHT, PANEL_WINDOW_HEIGHT)
    }

    /// 等价于点击面板顶栏返回按钮：发出返回意图，由宿主关闭面板并恢复焦点。
    pub fn request_panel_back(&mut self, cx: &mut Context<Self>) {
        if self.panel.is_some() {
            cx.emit(LauncherEvent::PanelBackRequested);
        }
    }

    /// 当前逻辑宽度下的期望窗口逻辑尺寸，供适配器打开/调整真实窗口。
    pub fn desired_window_height(&self) -> f32 {
        if self.panel.is_some() {
            self.panel_window_height()
        } else {
            self.controller.layout().height
        }
    }

    /// 当前面板默认宽度。
    pub fn desired_window_width(&self) -> f32 {
        self.controller.width()
    }

    /// 调整最大高度（逻辑像素），适配器按工作区可用高度设置。
    pub fn set_max_window_height(&mut self, height: f32, cx: &mut Context<Self>) {
        self.controller.set_max_window_height(height);
        self.finish(cx);
    }

    /// 切换分组展开/收起（最近使用、已固定、搜索结果、首次启动两组）。
    pub fn toggle_group(&mut self, kind: GroupKind, cx: &mut Context<Self>) -> bool {
        let changed = self.controller.toggle_group(kind);
        self.finish(cx);
        changed
    }

    /// 打开右上角品牌菜单（等价于点击品牌按钮）。
    pub fn open_brand_menu(&mut self, cx: &mut Context<Self>) {
        self.controller.open_brand_menu();
        self.finish(cx);
    }

    /// 为当前选中项打开操作菜单（等价于 Ctrl+K）。
    pub fn open_selected_item_menu(&mut self, cx: &mut Context<Self>) -> bool {
        let opened = self.controller.open_item_menu_for_selected();
        self.finish(cx);
        opened
    }

    /// 处理一组拖入路径（与真实文件拖入走同一上下文字段构造）。
    ///
    /// 只读取纯文件名并在 `ContextChanged` 中附带原始路径交由宿主解析资源句柄；
    /// 不读取文件内容、不写磁盘。真实系统拖放由 `on_paths_dropped` 转发到这里。
    pub fn drop_paths<P: AsRef<std::path::Path>>(
        &mut self,
        paths: &[P],
        cx: &mut Context<Self>,
    ) -> bool {
        let context = LauncherContext::from_paths(paths);
        self.controller.set_drag_hover(false);
        if let Some(context) = context {
            self.controller.set_context(context);
            self.finish(cx);
            true
        } else {
            self.finish(cx);
            false
        }
    }

    /// 设置逻辑窗口宽度（800 或 680 等），列数与分组容量随列数断点重排。
    ///
    /// 宽度由宿主/设置决定，窗口本身不可拖拽改宽；渲染阶段会按该宽度同步真实窗口内容尺寸。
    pub fn set_logical_width(&mut self, width: f32, cx: &mut Context<Self>) {
        if self.controller.set_width(width) {
            self.finish(cx);
        }
    }

    /// 键盘事件入口：面板模式下只截获 Esc 返回，其余按键留给面板内嵌视图处理，
    /// 避免插件输入被启动器查询状态机误消费。
    fn on_key_down(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        if self.panel.is_some() {
            let modifiers = event.keystroke.modifiers;
            if event.keystroke.key == "escape"
                && !modifiers.control
                && !modifiers.alt
                && !modifiers.shift
                && !modifiers.platform
            {
                cx.emit(LauncherEvent::PanelBackRequested);
                cx.stop_propagation();
                window.invalidate_character_coordinates();
            }
            return;
        }
        let modifiers = event.keystroke.modifiers;
        let chord = KeyChord {
            key: event.keystroke.key.clone(),
            ctrl: modifiers.control,
            alt: modifiers.alt,
            shift: modifiers.shift,
            platform: modifiers.platform,
        };
        let handled = self.controller.handle_key(&chord);
        if handled {
            cx.stop_propagation();
        }
        if handled {
            window.invalidate_character_coordinates();
        }
        self.finish(cx);
    }

    /// 文件拖入：只读取纯文件名构造上下文，完整路径通过 `ContextChanged` 交给宿主解析。
    ///
    /// 视图不读取文件内容，也不区分 `.runba` 安装包与普通文件；P10 收到事件后自行决定
    /// 进入安装预检还是插件匹配。
    fn on_paths_dropped(
        &mut self,
        paths: &ExternalPaths,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.drag_generation = self.drag_generation.wrapping_add(1);
        self.controller.set_drag_hover(false);
        if let Some(context) = LauncherContext::from_paths(paths.paths()) {
            self.controller.set_context(context);
            window.focus(&self.focus_handle, cx);
        }
        self.finish(cx);
    }
    /// 拖入悬停：真实文件拖入经过窗口时更新高亮状态。
    ///
    /// GPUI 在外部拖拽离开窗口后不一定投递对称的离开事件，因此每次移动递增代次并预约
    /// 240ms 后的清理；若期间没有新的拖入移动就自动熄灭高亮，避免桌面拖拽取消后残留遮罩。
    fn on_paths_drag_move(
        &mut self,
        _event: &DragMoveEvent<ExternalPaths>,
        cx: &mut Context<Self>,
    ) {
        self.drag_generation = self.drag_generation.wrapping_add(1);
        let generation = self.drag_generation;
        self.controller.set_drag_hover(true);
        cx.notify();
        cx.spawn(async move |weak, cx| {
            cx.background_executor()
                .timer(std::time::Duration::from_millis(240))
                .await;
            let _ = weak.update(cx, |this, cx| {
                if this.drag_generation == generation && this.controller.is_drag_hover() {
                    this.controller.set_drag_hover(false);
                    cx.notify();
                }
            });
        })
        .detach();
    }

    /// 滚轮只滚动内容区；按行滚动时折算为像素，夹紧由状态机负责。
    fn on_scroll(&mut self, event: &ScrollEvent, cx: &mut Context<Self>) {
        let delta = match event.delta {
            ScrollDelta::Pixels(delta) => delta.y.as_f32(),
            ScrollDelta::Lines(delta) => delta.y * CELL_HEIGHT,
        };
        if self.controller.scroll_by(delta) {
            cx.notify();
        }
    }

    /// 测试与验收示例调用的输入法提交入口（与平台 WM_CHAR/IME 提交走同一路径）。
    pub fn ime_commit_for_test(
        &mut self,
        range_utf16: Option<Range<usize>>,
        text: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let accepted = self.controller.ime_replace_text(range_utf16, text);
        if accepted {
            window.invalidate_character_coordinates();
            self.finish(cx);
        }
        accepted
    }

    /// 测试与验收示例调用的输入法组合入口（模拟 GCS_COMPSTR 预编辑文本）。
    pub fn ime_compose_for_test(
        &mut self,
        range_utf16: Option<Range<usize>>,
        text: &str,
        selected_range_utf16: Option<Range<usize>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let accepted =
            self.controller
                .ime_replace_and_mark(range_utf16, text, selected_range_utf16);
        if accepted {
            window.invalidate_character_coordinates();
            self.finish(cx);
        }
        accepted
    }

    /// 测试与验收示例调用的输入法取消组合入口；返回是否处理了组合结束。
    pub fn ime_unmark_for_test(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let handled = self.controller.ime_unmark();
        window.invalidate_character_coordinates();
        self.finish(cx);
        handled
    }
}

impl EntityInputHandler for LauncherView {
    /// 读取 UTF-16 范围文本并回填实际范围；平台用它同步输入法上下文。
    fn text_for_range(
        &mut self,
        range_utf16: Range<usize>,
        adjusted_range: &mut Option<Range<usize>>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<String> {
        let (text, adjusted) = self.controller.ime_text_for_range(range_utf16);
        *adjusted_range = Some(adjusted);
        Some(text)
    }

    /// 当前选区（UTF-16）；本视图不实现反向鼠标拖选，`reversed` 恒为 false。
    fn selected_text_range(
        &mut self,
        _ignore_disabled_input: bool,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<UTF16Selection> {
        Some(UTF16Selection {
            range: self.controller.ime_selected_range(),
            reversed: false,
        })
    }

    /// 当前输入法组合区（UTF-16）；无组合时为 None。
    fn marked_text_range(
        &self,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<Range<usize>> {
        self.controller.ime_marked_range()
    }

    /// 结束组合并保留现有文本；若原来处于组合中则按最终文本通知宿主搜索。
    fn unmark_text(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.controller.ime_unmark() {
            window.invalidate_character_coordinates();
            self.finish(cx);
        }
    }

    /// 提交文本：真实 Windows 的 WM_CHAR、输入法 GCS_RESULTSTR 与合成按键都汇聚到这里。
    ///
    /// 视图从不读取系统剪贴板，因此覆盖默认 `paste` 实现为空操作；粘贴内容由宿主在收到
    /// `PasteRequested` 后通过受控通道读取并调用 `set_context` 提供。
    fn paste(&mut self, _item: ClipboardItem, _window: &mut Window, _cx: &mut Context<Self>) {}

    /// 提交文本到当前组合区/选区，并触发查询变更事件。
    fn replace_text_in_range(
        &mut self,
        range_utf16: Option<Range<usize>>,
        new_text: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.controller.ime_replace_text(range_utf16, new_text) {
            window.invalidate_character_coordinates();
            self.finish(cx);
        }
    }

    /// 更新输入法预编辑文本；组合期间不发送查询事件，提交或取消后再统一触发。
    fn replace_and_mark_text_in_range(
        &mut self,
        range_utf16: Option<Range<usize>>,
        new_text: &str,
        new_selected_range_utf16: Option<Range<usize>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self
            .controller
            .ime_replace_and_mark(range_utf16, new_text, new_selected_range_utf16)
        {
            window.invalidate_character_coordinates();
            self.finish(cx);
        }
    }

    /// 输入法候选/组合区在窗口坐标中的位置：用最近一次绘制记录的光标位置换算。
    ///
    /// 平台用该方法把 IME 候选窗放到光标附近；返回窄矩形即可让候选窗跟随输入区。
    fn bounds_for_range(
        &mut self,
        _range_utf16: Range<usize>,
        element_bounds: Bounds<Pixels>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<Bounds<Pixels>> {
        let metrics = self.field_metrics.borrow();
        if metrics.height <= 0.0 {
            return Some(Bounds::new(element_bounds.origin, size(px(1.0), px(24.0))));
        }
        Some(Bounds::new(
            point(
                element_bounds.origin.x + px(metrics.caret_x),
                element_bounds.origin.y + px(metrics.y),
            ),
            size(px(1.0), px(metrics.height)),
        ))
    }

    /// 按窗口坐标反查 UTF-16 字符索引，供系统输入法/宿主点击定位光标复用同一几何。
    fn character_index_for_point(
        &mut self,
        point: gpui_kit::Point<Pixels>,
        window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<usize> {
        let byte = self.byte_for_window_x(window, point.x.as_f32())?;
        Some(utf16_from_byte(self.controller.query(), byte))
    }

    /// 只有输入框真正持有焦点且没有弹出菜单时才接受文本输入，避免菜单期间的 WM_CHAR 改写查询。
    fn accepts_text_input(&self, window: &mut Window, _cx: &mut Context<Self>) -> bool {
        self.focus_handle.is_focused(window)
            && self.controller.brand_menu().is_none()
            && self.controller.action_menu().is_none()
    }

    /// 报告文档长度，供部分平台判断输入焦点是否具有可编辑文本。
    fn text_length_utf16(
        &mut self,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<usize> {
        Some(self.controller.ime_text_length())
    }
}

impl Render for LauncherView {
    /// 按已配置的逻辑宽度与内容高度同步真实窗口内容尺寸；顶部锚点因此保持不动。
    ///
    /// 只调整尺寸不改位置：Windows 无边框浮层的客户区可能比创建时请求的小一圈边框，
    /// 下一帧按 `LauncherLayout` 的目标尺寸校正后再由本函数稳定收敛；连续不匹配时只挂一次
    /// next-frame 回调，避免每帧重复调度。
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let viewport = window.viewport_size();
        let groups = self.controller.build_groups();
        let layout = self.controller.layout_for(&groups);
        let theme = ThemePalette::for_kind(self.controller.theme());
        let target_height = self.desired_window_height();
        let width_mismatch = (viewport.width.as_f32() - layout.width).abs() > 0.5;
        let height_mismatch = (viewport.height.as_f32() - target_height).abs() > 0.5;
        if width_mismatch || height_mismatch {
            let target = size(px(layout.width), px(target_height));
            if self.controller.motion_enabled() {
                window.on_next_frame(move |window, _cx| {
                    let current = window.viewport_size();
                    if (current.width.as_f32() - target.width.as_f32()).abs() > 0.5
                        || (current.height.as_f32() - target.height.as_f32()).abs() > 0.5
                    {
                        window.resize(target);
                    }
                });
            } else {
                // 关闭动效时直接同步尺寸，避免额外下一帧过渡；"减弱动效"因此有可观察差异。
                window.resize(target);
            }
        }
        if self.panel.is_some() {
            self.build_panel_root(theme, cx)
        } else {
            self.build_root(layout, groups, theme, cx)
        }
    }
}

// -------------------------------------------------------------------------
// 元素构建
// -------------------------------------------------------------------------

impl LauncherView {
    /// 构建整窗根元素与菜单浮层；几何尺寸全部来自 `LauncherLayout`，保证绘制与键盘导航一致。
    fn build_root(
        &self,
        layout: LauncherLayout,
        groups: Vec<GroupRender>,
        theme: ThemePalette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let mut children: Vec<AnyElement> = Vec::new();

        // 1. 顶部输入区：固定 66 高，查询画布 + 清除按钮 + 品牌入口。
        children.push(self.build_topbar(&layout, theme, cx));

        // 2. 上下文标签行（仅在拖入/粘贴后出现）。
        if let Some(context) = self.controller.context() {
            children.push(self.build_context_row(context, theme, cx));
        }

        // 3. 内容视口：固定高度、裁剪与自绘滚动条；内部内容按滚动偏移上移。
        children.push(self.build_content_viewport(&layout, &groups, theme, cx));

        // 4. 拖入悬停提示层。
        if self.controller.is_drag_hover() {
            children.push(
                div()
                    .absolute()
                    .top(px(8.0))
                    .left(px(8.0))
                    .right(px(8.0))
                    .bottom(px(8.0))
                    .rounded(px(RADIUS_TILE))
                    .border_1()
                    .border_dashed()
                    .border_color(theme.accent_line)
                    .bg::<Hsla>(if theme.kind == ThemeKind::Dark {
                        rgba(0x15161AE6).into()
                    } else {
                        rgba(0xFAFAFBEE).into()
                    })
                    .flex()
                    .items_center()
                    .justify_center()
                    .text_color(theme.accent)
                    .font(ui_font(550.0))
                    .text_size(px(13.0))
                    .child("释放以处理内容")
                    .into_any_element(),
            );
        }

        // 5. 菜单浮层：先铺全窗透明遮罩关闭菜单，再绘制菜单本体（后绘制者接收命中）。
        if let Some(menu) = self.controller.brand_menu() {
            let entries = self.controller.brand_menu_entries();
            let placement = self.controller.brand_menu_placement();
            let active = menu.active;
            children.push(self.build_menu_backdrop(theme, cx));
            children.push(self.build_brand_menu(&entries, active, placement, theme, cx));
        } else if let Some(menu) = self.controller.action_menu() {
            let entries = self.controller.item_menu_entries();
            let placement = menu.placement;
            let active = menu.active;
            let target_title = self
                .controller
                .visible_items()
                .into_iter()
                .find(|item| item.key == menu.target_key)
                .map(|item| item.title)
                .unwrap_or_default();
            children.push(self.build_menu_backdrop(theme, cx));
            children.push(self.build_action_menu(
                &entries,
                active,
                placement,
                &target_title,
                theme,
                cx,
            ));
        }

        div()
            .id("runba-launcher-root")
            .size_full()
            .relative()
            .flex()
            .flex_col()
            .overflow_hidden()
            .rounded(px(RADIUS_WINDOW))
            .border_1()
            .border_color(theme.border)
            .bg(linear_gradient(
                180.0,
                linear_color_stop(theme.win_top, 0.0),
                linear_color_stop(theme.win_bottom, 1.0),
            ))
            .font(ui_font(450.0))
            .text_color(theme.text)
            .track_focus(&self.focus_handle)
            .key_context("runba-launcher")
            .on_key_down(cx.listener(Self::on_key_down))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _event: &MouseDownEvent, window, cx| {
                    window.focus(&this.focus_handle, cx);
                }),
            )
            .on_scroll(cx.listener(|this, event: &ScrollEvent, _window, cx| {
                this.on_scroll(event, cx);
            }))
            .on_drop::<ExternalPaths>(cx.listener(Self::on_paths_dropped))
            .on_drag_move::<ExternalPaths>(cx.listener(
                |this, event: &DragMoveEvent<ExternalPaths>, _window, cx| {
                    this.on_paths_drag_move(event, cx);
                },
            ))
            .children(children)
            .into_any_element()
    }

    /// 面板外壳：顶栏提供返回、插件标题与关闭，下方嵌入真实插件视图。
    ///
    /// 根节点不在面板模式下抢占鼠标/键盘焦点，避免内嵌 NSH AppView 输入被启动器
    /// 输入框偷走；返回动作统一交给宿主清理实例并恢复启动器焦点。
    fn build_panel_root(&self, theme: ThemePalette, cx: &mut Context<Self>) -> AnyElement {
        let Some(panel) = &self.panel else {
            return div().into_any_element();
        };
        let back_button = div()
            .id("runba-panel-back")
            .size(px(30.0))
            .rounded(px(8.0))
            .flex()
            .items_center()
            .justify_center()
            .cursor_pointer()
            .hover(move |style| style.bg(theme.hover))
            .on_click(cx.listener(|this, _event: &ClickEvent, _window, cx| {
                this.request_panel_back(cx);
            }))
            .child(mono_icon("back", 15.0, theme.text2));
        let close_button = div()
            .id("runba-panel-close")
            .size(px(30.0))
            .rounded(px(8.0))
            .flex()
            .items_center()
            .justify_center()
            .cursor_pointer()
            .hover(move |style| style.bg(theme.hover))
            .on_click(cx.listener(|this, _event: &ClickEvent, _window, cx| {
                this.request_panel_back(cx);
            }))
            .child(mono_icon("close", 13.0, theme.muted));
        let mut title_block = div().min_w(px(0.0)).flex_1().flex().flex_col();
        title_block = title_block.child(
            div()
                .font(ui_font(600.0))
                .text_size(px(13.0))
                .text_color(theme.text)
                .overflow_hidden()
                .whitespace_nowrap()
                .text_ellipsis()
                .child(panel.title.clone()),
        );
        if let Some(subtitle) = &panel.subtitle {
            title_block = title_block.child(
                div()
                    .font(ui_font(450.0))
                    .text_size(px(10.5))
                    .text_color(theme.muted)
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .text_ellipsis()
                    .child(subtitle.clone()),
            );
        }
        let panel_view = panel.view.clone();
        div()
            .id("runba-panel-root")
            .size_full()
            .relative()
            .flex()
            .flex_col()
            .overflow_hidden()
            .rounded(px(RADIUS_WINDOW))
            .border_1()
            .border_color(theme.border)
            .bg(theme.win_bottom)
            .font(ui_font(450.0))
            .text_color(theme.text)
            .on_key_down(cx.listener(Self::on_key_down))
            .child(
                div()
                    .flex_none()
                    .h(px(PANEL_TOPBAR_HEIGHT))
                    .flex()
                    .items_center()
                    .gap(px(10.0))
                    .px(px(12.0))
                    .border_b_1()
                    .border_color(theme.line)
                    .bg(theme.card)
                    .child(back_button)
                    .child(title_block)
                    .child(close_button),
            )
            .child(
                div()
                    .flex_1()
                    .min_h(px(0.0))
                    .w_full()
                    .overflow_hidden()
                    .child(panel_view),
            )
            .into_any_element()
    }

    /// 顶部输入区：输入画布、清除按钮与圆形品牌入口，左右内距与原型一致。
    fn build_topbar(
        &self,
        layout: &LauncherLayout,
        theme: ThemePalette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let _ = layout;
        let show_clear = !self.controller.query().is_empty() || self.controller.context().is_some();
        let clear_button = show_clear.then(|| {
            div()
                .id("runba-clear")
                .absolute()
                .right(px(2.0))
                .top(px(10.0))
                .size(px(24.0))
                .rounded(px(12.0))
                .bg(theme.card)
                .flex()
                .items_center()
                .justify_center()
                .cursor_pointer()
                .hover(move |style| style.bg(theme.card_strong))
                .on_click(cx.listener(|this, _event: &ClickEvent, window, cx| {
                    this.controller.clear_input();
                    window.focus(&this.focus_handle, cx);
                    this.finish(cx);
                }))
                .child(mono_icon("close", 10.0, theme.muted))
                .into_any_element()
        });

        div()
            .flex_none()
            .h(px(TOPBAR_HEIGHT))
            .w_full()
            .flex()
            .items_center()
            .gap(px(12.0))
            .pt(px(10.0))
            .pb(px(6.0))
            .pl(px(CONTENT_PAD_X))
            .pr(px(16.0))
            .child(
                div()
                    .relative()
                    .flex_1()
                    .h(px(44.0))
                    .flex()
                    .items_center()
                    .cursor_text()
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, event: &MouseDownEvent, window, cx| {
                            window.focus(&this.focus_handle, cx);
                            let extend = event.modifiers.shift;
                            if let Some(byte) =
                                this.byte_for_window_x(window, event.position.x.as_f32())
                                && this.controller.set_text_caret(byte, extend)
                            {
                                window.invalidate_character_coordinates();
                                this.finish(cx);
                            }
                        }),
                    )
                    .child(self.build_query_canvas(theme, cx))
                    .children(clear_button),
            )
            .child(self.build_brand_button(theme, cx))
            .into_any_element()
    }

    /// 把窗口横向坐标映射到最近的原文字节边界；没有有效绘制几何时返回 None。
    ///
    /// 这里用当前查询文本与最新光标重新排版计算边界，而不是直接读取上一次绘制保存的
    /// `boundaries`：输入后、下一帧绘制前发生鼠标点击时，缓存仍是旧文本的宽度，
    /// 会让点击落回旧字符位置（P10 曾复现 `xayb`）。重新排版只读文本系统度量，
    /// 不修改状态，仍按最近边界选择，避免中文/表情落到半字符位置。
    fn byte_for_window_x(&self, window: &mut Window, window_x: f32) -> Option<usize> {
        let metrics = self.field_metrics.borrow().clone();
        if metrics.height <= 0.0 {
            return None;
        }
        let text = self.controller.query();
        if text.is_empty() {
            return Some(0);
        }
        let font_size = px(23.0 * self.controller.font_scale());
        let run = TextRun {
            len: text.len(),
            font: display_font(460.0),
            color: rgba(0x00000000).into(),
            background_color: None,
            underline: None,
            strikethrough: None,
        };
        let line = window.text_system().shape_line(
            SharedString::from(text.to_owned()),
            font_size,
            std::slice::from_ref(&run),
            None,
        );
        let available = metrics.available.max(24.0);
        let caret_byte = floor_char_boundary(text, self.controller.text_caret());
        let caret_raw = line.x_for_index(caret_byte).as_f32();
        let total_width = line.width().as_f32();
        let max_scroll = (total_width - (available - 6.0)).max(0.0);
        let scroll_x = (caret_raw - (available - 10.0)).clamp(0.0, max_scroll);
        let raw_x = window_x - metrics.origin_x + scroll_x;
        let mut best_byte = 0usize;
        let mut best_distance = (raw_x - line.x_for_index(0).as_f32()).abs();
        for (byte, _) in text.char_indices().skip(1) {
            let boundary_x = line.x_for_index(byte).as_f32();
            let distance = (raw_x - boundary_x).abs();
            if distance < best_distance {
                best_byte = byte;
                best_distance = distance;
            }
        }
        let end_x = line.x_for_index(text.len()).as_f32();
        if (raw_x - end_x).abs() < best_distance {
            best_byte = text.len();
        }
        Some(best_byte)
    }

    /// 构建输入画布：预编辑、选区、光标与占位文本都用 GPUI 文本系统直接绘制，
    /// 同时注册 `ElementInputHandler` 使真实 IME 与 WM_CHAR 事件进入本视图。
    fn build_query_canvas(&self, theme: ThemePalette, cx: &mut Context<Self>) -> AnyElement {
        let entity = cx.entity();
        let focus = self.focus_handle.clone();
        let metrics = self.field_metrics.clone();
        let scale = self.controller.font_scale();
        let placeholder = match self.controller.language() {
            LanguageKind::ZhCn => "搜索应用、插件和文件夹…",
            LanguageKind::EnUs => "Search apps, plugins, and folders…",
        };
        let text = self.controller.query().to_owned();
        let selection = self.controller.text_selection();
        let marked = self.controller.text_marked();
        canvas(
            |_bounds, _window, _cx| {},
            move |bounds, _prepaint, window, cx| {
                window.handle_input(
                    &focus,
                    gpui_kit::ElementInputHandler::new(bounds, entity.clone()),
                    cx,
                );
                let focused = focus.is_focused(window);
                let font_size = px(23.0 * scale);
                let line_height = px(30.0 * scale);
                let available = (bounds.size.width.as_f32() - 34.0).max(24.0);
                let text_top = ((bounds.size.height.as_f32() - 30.0) / 2.0).max(0.0);
                if text.is_empty() {
                    let runs = [TextRun {
                        len: placeholder.len(),
                        font: display_font(400.0),
                        color: theme.placeholder,
                        background_color: None,
                        underline: None,
                        strikethrough: None,
                    }];
                    let line = window.text_system().shape_line(
                        SharedString::from(placeholder),
                        font_size,
                        &runs,
                        None,
                    );
                    let origin = point(bounds.origin.x, bounds.origin.y + px(text_top));
                    line.paint(origin, line_height, TextAlign::Left, None, window, cx)
                        .ok();
                    *metrics.borrow_mut() = FieldMetrics {
                        caret_x: 0.0,
                        y: text_top + 3.0 * scale,
                        height: 24.0 * scale,
                        origin_x: bounds.origin.x.as_f32(),
                        available,
                    };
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
                        font: display_font(460.0),
                        color: theme.text,
                        background_color: in_selection.then_some(theme.accent_soft),
                        underline: in_marked.then_some(UnderlineStyle {
                            thickness: px(1.5),
                            color: Some(theme.accent),
                            wavy: false,
                        }),
                        strikethrough: None,
                    });
                }
                if runs.is_empty() {
                    runs.push(TextRun {
                        len: safe_len,
                        font: display_font(460.0),
                        color: theme.text,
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
                let caret_byte = sel_end.min(safe_len);
                let caret_byte = floor_char_boundary(&text, caret_byte);
                let caret_raw = line.x_for_index(caret_byte).as_f32();
                let total_width = line.width().as_f32();
                let max_scroll = (total_width - (available - 6.0)).max(0.0);
                let scroll_x = (caret_raw - (available - 10.0)).clamp(0.0, max_scroll);
                let origin_x = bounds.origin.x - px(scroll_x);
                let origin = point(origin_x, bounds.origin.y + px(text_top));
                let clip = Bounds::new(
                    point(bounds.origin.x, bounds.origin.y),
                    size(px(available), bounds.size.height),
                );
                window.paint_layer(clip, |window| {
                    line.paint(origin, line_height, TextAlign::Left, None, window, cx)
                        .ok();
                });
                if focused && selection.is_empty() {
                    let caret_x = bounds.origin.x + px(caret_raw - scroll_x);
                    let caret_bounds = Bounds::new(
                        point(caret_x, bounds.origin.y + px(text_top + 3.0 * scale)),
                        size(px(2.0), px(24.0 * scale)),
                    );
                    window.paint_quad(fill(caret_bounds, theme.accent).corner_radii(px(1.0)));
                }
                *metrics.borrow_mut() = FieldMetrics {
                    caret_x: caret_raw - scroll_x,
                    y: text_top + 3.0 * scale,
                    height: 24.0 * scale,
                    origin_x: bounds.origin.x.as_f32(),
                    available,
                };
            },
        )
        .w_full()
        .h(px(44.0))
        .into_any_element()
    }

    /// 右上角圆形品牌入口：渐变底、星芒标记与可更新提示点，点击打开品牌菜单。
    fn build_brand_button(&self, theme: ThemePalette, cx: &mut Context<Self>) -> AnyElement {
        let mut button = div()
            .id("runba-brand")
            .relative()
            .flex_none()
            .size(px(38.0))
            .rounded(px(19.0))
            .border_1()
            .border_color(theme.brand_border)
            .bg(linear_gradient(
                150.0,
                linear_color_stop(theme.brand_top, 0.0),
                linear_color_stop(theme.brand_bottom, 1.0),
            ))
            .shadow(vec![
                BoxShadow::new(px(0.0), px(6.0), theme.brand_shadow)
                    .blur_radius(px(16.0))
                    .spread_radius(px(-8.0)),
            ])
            .flex()
            .items_center()
            .justify_center()
            .cursor_pointer()
            .child(mono_icon_svg(BRAND_LOGO_SVG, 20.0, theme.white))
            .on_click(cx.listener(|this, _event: &ClickEvent, window, cx| {
                window.focus(&this.focus_handle, cx);
                if this.controller.brand_menu().is_some() {
                    this.controller.close_brand_menu();
                } else {
                    this.controller.open_brand_menu();
                }
                this.finish(cx);
            }));
        if self.controller.update_available() {
            button = button.child(
                div()
                    .absolute()
                    .top(px(6.0))
                    .right(px(6.0))
                    .size(px(7.0))
                    .rounded(px(3.5))
                    .bg(theme.match_color)
                    .border_1()
                    .border_color(theme.win_top),
            );
        }
        button.into_any_element()
    }

    /// 上下文标签行：内容类型图标、截断预览、类型标签与移除按钮。
    fn build_context_row(
        &self,
        context: &LauncherContext,
        theme: ThemePalette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let scale = self.controller.font_scale();
        let label = context.label.clone();
        let kind_label = context.kind.label();
        let icon = context.icon;
        div()
            .flex_none()
            .h(px(CHIPS_HEIGHT))
            .w_full()
            .px(px(CONTENT_PAD_X))
            .pb(px(8.0))
            .flex()
            .items_center()
            .child(
                div()
                    .h(px(30.0))
                    .max_w(px(560.0))
                    .flex()
                    .items_center()
                    .gap(px(7.0))
                    .pl(px(9.0))
                    .pr(px(5.0))
                    .rounded(px(8.0))
                    .border_1()
                    .border_color(theme.line)
                    .bg(theme.card)
                    .text_size(px(11.5 * scale))
                    .text_color(theme.text2)
                    .child(mono_icon(icon, 14.0, theme.accent))
                    .child(
                        div()
                            .max_w(px(380.0))
                            .min_w(px(0.0))
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .text_ellipsis()
                            .child(label),
                    )
                    .child(
                        div()
                            .flex_none()
                            .text_size(px(10.0 * scale))
                            .text_color(theme.faint)
                            .child(kind_label),
                    )
                    .child(
                        div()
                            .id("runba-context-remove")
                            .size(px(20.0))
                            .rounded(px(5.0))
                            .flex()
                            .items_center()
                            .justify_center()
                            .cursor_pointer()
                            .hover(move |style| style.bg(theme.hover))
                            .on_click(cx.listener(|this, _event: &ClickEvent, window, cx| {
                                this.controller.clear_context();
                                window.focus(&this.focus_handle, cx);
                                this.finish(cx);
                            }))
                            .child(mono_icon("close", 10.0, theme.muted)),
                    ),
            )
            .into_any_element()
    }

    /// 内容视口：固定可见高度，内部按滚动偏移上移；溢出时绘制细滚动条。
    fn build_content_viewport(
        &self,
        layout: &LauncherLayout,
        groups: &[GroupRender],
        theme: ThemePalette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let scale = self.controller.font_scale();
        let mut content: Vec<AnyElement> = Vec::new();
        // 启动失败提示固定展示在内容顶部，失败原因与重试/重扫/诊断放在同一张卡上。
        if let Some(error) = self.controller.launch_error() {
            content.push(self.build_notice(error, theme, cx));
        }
        if layout.first_note {
            content.push(
                div()
                    .h(px(FIRST_NOTE_HEIGHT))
                    .pb(px(7.0))
                    .px(px(2.0))
                    .flex()
                    .items_center()
                    .gap(px(8.0))
                    .text_size(px(11.0 * scale))
                    .text_color(theme.faint)
                    .child(mono_icon("sparkle", 15.0, theme.match_color))
                    .child(
                        div().flex().items_center().gap(px(4.0)).child(
                            StyledText::new(
                                "全新安装 · 输入应用名或拼音首字母开始搜索；插件可从市场按需安装。",
                            )
                            .with_runs(vec![
                                TextRun {
                                    len: "全新安装".len(),
                                    font: ui_font(550.0),
                                    color: theme.text2,
                                    background_color: None,
                                    underline: None,
                                    strikethrough: None,
                                },
                                TextRun {
                                    len:
                                        " · 输入应用名或拼音首字母开始搜索；插件可从市场按需安装。"
                                            .len(),
                                    font: ui_font(450.0),
                                    color: theme.faint,
                                    background_color: None,
                                    underline: None,
                                    strikethrough: None,
                                },
                            ]),
                        ),
                    )
                    .into_any_element(),
            );
        }
        if let Some(kind) = layout.empty_kind {
            content.push(self.build_empty_state(kind, theme, cx));
        }
        let selected = self.controller.selected_key().map(str::to_owned);
        for (index, group) in groups.iter().enumerate() {
            if index > 0 {
                content.push(div().flex_none().h(px(GROUP_GAP)).into_any_element());
            }
            let laid_out = layout.groups.get(index);
            // 分组头：标题、副标题与展开/收起/全部动作。
            let head = div()
                .flex_none()
                .h(px(GROUP_HEAD_HEIGHT))
                .pt(px(3.0))
                .pb(px(5.0))
                .px(px(2.0))
                .flex()
                .items_center()
                .justify_between()
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(8.0))
                        .child(
                            div()
                                .font(ui_font(610.0))
                                .text_size(px(13.0 * scale))
                                .text_color(theme.text)
                                .child(group.title),
                        )
                        .children(group.subtitle.map(|subtitle| {
                            div()
                                .font(ui_font(400.0))
                                .text_size(px(11.0 * scale))
                                .text_color(theme.faint)
                                .child(subtitle)
                                .into_any_element()
                        })),
                );
            let action = group.action.clone().map(|action| {
                let kind = group.kind;
                let label = action.label.clone();
                div()
                    .id(SharedString::from(format!("group-action-{}", kind.key())))
                    .h(px(24.0))
                    .px(px(7.0))
                    .rounded(px(6.0))
                    .flex()
                    .items_center()
                    .cursor_pointer()
                    .font(ui_font(500.0))
                    .text_size(px(12.0 * scale))
                    .text_color(theme.muted)
                    .hover(move |style| style.bg(theme.hover).text_color(theme.text))
                    .on_click(cx.listener(move |this, _event: &ClickEvent, window, cx| {
                        window.focus(&this.focus_handle, cx);
                        this.controller.toggle_group(kind);
                        this.finish(cx);
                    }))
                    .child(label)
                    .into_any_element()
            });
            content.push(head.children(action).into_any_element());

            // 分组主体：即时结果整行，其余按固定列数的行布局，避免小数列宽触发换行误差。
            if group.kind == GroupKind::Instant {
                for item in &group.items {
                    let rect = laid_out
                        .and_then(|group| group.items.iter().find(|entry| entry.key == item.key))
                        .map(|entry| entry.rect)
                        .unwrap_or(RectF::new(
                            CONTENT_PAD_X,
                            0.0,
                            layout.content_width,
                            INSTANT_ROW_HEIGHT,
                        ));
                    content.push(self.build_instant_row(
                        item,
                        rect,
                        selected.as_deref() == Some(item.key.as_str()),
                        theme,
                        cx,
                    ));
                }
            } else {
                let columns = layout.columns.max(1);
                for row_start in (0..group.items.len()).step_by(columns) {
                    let row_items =
                        &group.items[row_start..(row_start + columns).min(group.items.len())];
                    let mut row = div()
                        .flex_none()
                        .w_full()
                        .h(px(CELL_HEIGHT))
                        .flex()
                        .items_center();
                    for item in row_items {
                        let rect = laid_out
                            .and_then(|group| {
                                group.items.iter().find(|entry| entry.key == item.key)
                            })
                            .map(|entry| entry.rect)
                            .unwrap_or(RectF::new(
                                CONTENT_PAD_X,
                                0.0,
                                layout.content_width / columns as f32,
                                CELL_HEIGHT,
                            ));
                        row = row.child(self.build_cell(
                            item,
                            rect,
                            selected.as_deref() == Some(item.key.as_str()),
                            theme,
                            cx,
                        ));
                    }
                    content.push(row.into_any_element());
                }
            }
        }
        content.push(
            div()
                .flex_none()
                .h(px(CONTENT_PAD_BOTTOM))
                .into_any_element(),
        );

        let viewport = div()
            .relative()
            .flex_none()
            .w_full()
            .h(px(layout.viewport_height))
            .overflow_hidden()
            .child(
                div()
                    .relative()
                    .top(px(-layout.scroll_top))
                    .px(px(CONTENT_PAD_X))
                    .w_full()
                    .flex()
                    .flex_col()
                    .children(content),
            );
        let max_scroll = (layout.content_height - layout.viewport_height).max(0.0);
        let viewport = if max_scroll > 0.5 {
            let track = layout.viewport_height;
            let thumb_height = ((track * track) / layout.content_height).max(28.0);
            let thumb_top = ((track - thumb_height) * (layout.scroll_top / max_scroll))
                .clamp(0.0, (track - thumb_height).max(0.0));
            viewport.child(
                div()
                    .absolute()
                    .top(px(2.0 + thumb_top))
                    .right(px(4.0))
                    .w(px(6.0))
                    .h(px(thumb_height))
                    .rounded(px(3.0))
                    .bg(theme.scroll),
            )
        } else {
            viewport
        };
        viewport.into_any_element()
    }

    /// 构建单个图标网格单元：图标图片、至多两行居中标题与命中高亮。
    ///
    /// 选中底色使用完整圆角块（原型 `--sel` + 细边），悬停只在真实指针位于该格时出现，
    /// 键盘移动选择不会触发悬停样式。点击选中并执行，右键选中并打开操作菜单。
    fn build_cell(
        &self,
        rendered: &RenderedItem,
        rect: RectF,
        selected: bool,
        theme: ThemePalette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let scale = self.controller.font_scale();
        let title = rendered.item.title.clone();
        let runs = cell_title_runs(&title, &rendered.highlights, theme, selected);
        let name_color = if selected { theme.text } else { theme.text2 };
        let key = rendered.key.clone();
        let key_right = rendered.key.clone();
        let hover_key = rendered.key.clone();
        let hovered = self.controller.hovered_key() == Some(rendered.key.as_str());
        let icon_el = render_item_icon(&rendered.item.icon);
        let mut cell = div()
            .id(SharedString::from(format!("cell-{}", rendered.key)))
            .flex()
            .flex_col()
            .items_center()
            .flex_none()
            .w(px(rect.width))
            .h(px(rect.height))
            .pt(px(8.0))
            .pb(px(6.0))
            .px(px(4.0))
            .rounded(px(RADIUS_TILE))
            .border_1()
            .border_color(if selected {
                theme.sel_border
            } else {
                clear_color()
            })
            .child(icon_el)
            .child(
                div()
                    .w_full()
                    .line_clamp(2)
                    .text_align(TextAlign::Center)
                    .font(ui_font(450.0))
                    .text_size(px(13.0 * scale))
                    .line_height(px(16.0 * scale))
                    .text_color(name_color)
                    .child(StyledText::new(title).with_runs(runs)),
            );
        cell = if selected {
            cell.bg(theme.sel)
        } else if hovered {
            cell.bg(theme.hover)
        } else {
            cell
        };
        cell.hover_listener_mode(HoverListenerMode::InputModalityIndependent)
            .on_hover(cx.listener(move |this, hovered: &bool, _window, cx| {
                if *hovered {
                    this.controller.set_hover(Some(hover_key.clone()));
                } else if this.controller.hovered_key() == Some(hover_key.as_str()) {
                    this.controller.set_hover(None);
                }
                cx.notify();
            }))
            .on_click(cx.listener(move |this, _event: &ClickEvent, window, cx| {
                window.focus(&this.focus_handle, cx);
                if this.controller.click_select(&key) {
                    this.controller.execute_selected();
                }
                this.finish(cx);
            }))
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(move |this, _event: &MouseDownEvent, window, cx| {
                    window.focus(&this.focus_handle, cx);
                    this.controller.select_key(&key_right);
                    this.controller.open_item_menu_at(&key_right);
                    this.finish(cx);
                }),
            )
            .into_any_element()
    }

    /// 即时结果整行：表达式、等号、答案与“打开稿纸”提示，明确触发后由宿主打开计算稿纸。
    fn build_instant_row(
        &self,
        rendered: &RenderedItem,
        rect: RectF,
        selected: bool,
        theme: ThemePalette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let Some(instant) = &rendered.instant else {
            return self.build_cell(rendered, rect, selected, theme, cx);
        };
        let scale = self.controller.font_scale();
        let expression = instant.expression.clone();
        let result = instant.result.clone();
        let key = rendered.key.clone();
        let key_right = rendered.key.clone();
        let mut row = div()
            .id(SharedString::from(format!("instant-{}", rendered.key)))
            .flex()
            .flex_none()
            .items_center()
            .w(px(rect.width))
            .h(px(rect.height))
            .px(px(10.0))
            .gap(px(12.0))
            .rounded(px(RADIUS_TILE))
            .border_1()
            .border_color(if selected {
                theme.sel_border
            } else {
                clear_color()
            })
            .child(
                div()
                    .flex_none()
                    .size(px(38.0))
                    .rounded(px(10.0))
                    .child(render_item_icon_tile(&rendered.item.icon)),
            )
            .child(
                div()
                    .min_w(px(0.0))
                    .flex_1()
                    .flex()
                    .items_center()
                    .gap(px(7.0))
                    .child(
                        div()
                            .font(mono_font(450.0))
                            .text_size(px(14.0 * scale))
                            .text_color(theme.text)
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .text_ellipsis()
                            .child(expression),
                    )
                    .child(
                        div()
                            .flex_none()
                            .font(ui_font(450.0))
                            .text_size(px(10.5 * scale))
                            .text_color(theme.faint)
                            .child("即时结果"),
                    ),
            )
            .child(
                div()
                    .flex_none()
                    .flex()
                    .items_baseline()
                    .gap(px(7.0))
                    .child(
                        div()
                            .font(ui_font(450.0))
                            .text_size(px(12.0 * scale))
                            .text_color(theme.faint)
                            .child("="),
                    )
                    .child(
                        div()
                            .font(mono_font(600.0))
                            .text_size(px(21.0 * scale))
                            .text_color(theme.text)
                            .child(result),
                    ),
            )
            .child(
                div()
                    .flex_none()
                    .flex()
                    .items_center()
                    .gap(px(5.0))
                    .text_size(px(10.5 * scale))
                    .text_color(theme.faint)
                    .child(mono_icon("arrow-right", 13.0, theme.faint))
                    .child("打开稿纸"),
            );
        row = if selected {
            row.bg(theme.sel)
        } else {
            row.hover(move |style| style.bg(theme.hover))
        };
        row.on_click(cx.listener(move |this, _event: &ClickEvent, window, cx| {
            window.focus(&this.focus_handle, cx);
            if this.controller.click_select(&key) {
                this.controller.execute_selected();
            }
            this.finish(cx);
        }))
        .on_mouse_down(
            MouseButton::Right,
            cx.listener(move |this, _event: &MouseDownEvent, window, cx| {
                window.focus(&this.focus_handle, cx);
                this.controller.select_key(&key_right);
                this.controller.open_item_menu_at(&key_right);
                this.finish(cx);
            }),
        )
        .into_any_element()
    }

    /// 启动失败提示卡：原因、实际失败项、重试、重新扫描与查看诊断就地呈现。
    fn build_notice(
        &self,
        error: &crate::model::LaunchError,
        theme: ThemePalette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let scale = self.controller.font_scale();
        let title = format!("无法启动“{}”", error.title);
        let reason = error.reason.clone();
        div()
            .flex_none()
            .h(px(NOTICE_HEIGHT))
            .mb(px(NOTICE_GAP))
            .px(px(12.0))
            .flex()
            .items_center()
            .gap(px(11.0))
            .rounded(px(11.0))
            .border_1()
            .border_color(theme.danger_border)
            .bg(theme.danger_soft)
            .child(
                div()
                    .flex_none()
                    .size(px(28.0))
                    .rounded(px(8.0))
                    .bg(theme.danger_soft)
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(mono_icon("warning", 15.0, theme.danger)),
            )
            .child(
                div()
                    .min_w(px(0.0))
                    .flex_1()
                    .flex()
                    .flex_col()
                    .gap(px(2.0))
                    .child(
                        div()
                            .font(ui_font(600.0))
                            .text_size(px(12.5 * scale))
                            .text_color(theme.text)
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .text_ellipsis()
                            .child(title),
                    )
                    .child(
                        div()
                            .font(ui_font(450.0))
                            .text_size(px(11.5 * scale))
                            .text_color(theme.muted)
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .text_ellipsis()
                            .child(reason),
                    ),
            )
            .child(
                div()
                    .flex_none()
                    .flex()
                    .items_center()
                    .gap(px(4.0))
                    .child(
                        div()
                            .id("notice-retry")
                            .h(px(24.0))
                            .px(px(8.0))
                            .rounded(px(6.0))
                            .border_1()
                            .border_color(theme.line)
                            .bg(theme.card)
                            .flex()
                            .items_center()
                            .cursor_pointer()
                            .font(ui_font(500.0))
                            .text_size(px(10.5 * scale))
                            .text_color(theme.text2)
                            .hover(move |style| style.bg(theme.card_strong).text_color(theme.text))
                            .on_click(cx.listener(|this, _event: &ClickEvent, _window, cx| {
                                this.controller.retry_launch();
                                this.finish(cx);
                            }))
                            .child("重试"),
                    )
                    .child(
                        div()
                            .id("notice-rescan")
                            .h(px(24.0))
                            .px(px(8.0))
                            .rounded(px(6.0))
                            .flex()
                            .items_center()
                            .cursor_pointer()
                            .font(ui_font(500.0))
                            .text_size(px(10.5 * scale))
                            .text_color(theme.muted)
                            .hover(move |style| style.bg(theme.hover).text_color(theme.text))
                            .on_click(cx.listener(|this, _event: &ClickEvent, _window, cx| {
                                this.controller.rescan_after_failure();
                                this.finish(cx);
                            }))
                            .child("重新扫描"),
                    )
                    .child(
                        div()
                            .id("notice-diagnose")
                            .size(px(24.0))
                            .rounded(px(6.0))
                            .flex()
                            .items_center()
                            .justify_center()
                            .cursor_pointer()
                            .hover(move |style| style.bg(theme.hover))
                            .on_click(cx.listener(|this, _event: &ClickEvent, _window, cx| {
                                this.controller.diagnose();
                                this.finish(cx);
                            }))
                            .child(mono_icon("bug", 14.0, theme.muted)),
                    ),
            )
            .into_any_element()
    }

    /// 空态与搜索中状态：保留查询词、明确下一步操作与 Esc 提示，不把通用插件冒充结果。
    fn build_empty_state(
        &self,
        kind: crate::controller::EmptyKind,
        theme: ThemePalette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let scale = self.controller.font_scale();
        let height = if kind == EmptyKind::SearchPending {
            96.0
        } else {
            crate::theme::EMPTY_STATE_HEIGHT
        };
        if kind == EmptyKind::SearchPending {
            return div()
                .flex_none()
                .h(px(height))
                .w_full()
                .flex()
                .items_center()
                .justify_center()
                .font(ui_font(450.0))
                .text_size(px(12.0 * scale))
                .text_color(theme.faint)
                .child("正在搜索…")
                .into_any_element();
        }
        let query = self.controller.query().trim().to_owned();
        let (title, description, primary, secondary) = match kind {
            EmptyKind::NoResults => (
                format!("没有找到“{query}”"),
                "换个关键词，或到插件中心寻找能处理它的工具。".to_owned(),
                (EmptyAction::SearchMarket(query), "在插件中心搜索"),
                Some((EmptyAction::ClearQuery, "清除搜索")),
            ),
            EmptyKind::NoContextMatch => (
                "还没有能处理这段内容的插件".to_owned(),
                "到插件中心看看，或先移除当前内容回到搜索。".to_owned(),
                (EmptyAction::OpenCenter, "打开插件中心"),
                Some((EmptyAction::RemoveContext, "移除内容")),
            ),
            EmptyKind::HomeEmpty => (
                "首页现在是空的".to_owned(),
                "最近使用和固定项都为空。可以在设置中重新显示，或安装一个插件开始使用。".to_owned(),
                (EmptyAction::OpenSettings, "打开设置"),
                Some((EmptyAction::OpenCenter, "插件中心")),
            ),
            EmptyKind::SearchPending => unreachable!(),
        };
        let hint = match kind {
            EmptyKind::NoResults => "Esc 清空搜索",
            EmptyKind::NoContextMatch => "Esc 移除内容",
            _ => "Esc 隐藏窗口",
        };
        div()
            .flex_none()
            .h(px(height))
            .w_full()
            .flex()
            .flex_col()
            .items_center()
            .justify_center()
            .pt(px(8.0))
            .child(
                img(ImageSource::Image(cached_empty_art(
                    theme.kind == ThemeKind::Dark,
                )))
                .w(px(118.0))
                .h(px(92.0))
                .mb(px(2.0)),
            )
            .child(
                div()
                    .mt(px(6.0))
                    .font(ui_font(600.0))
                    .text_size(px(15.0 * scale))
                    .text_color(theme.text)
                    .child(title),
            )
            .child(
                div()
                    .mt(px(5.0))
                    .max_w(px(360.0))
                    .text_align(TextAlign::Center)
                    .font(ui_font(450.0))
                    .text_size(px(12.0 * scale))
                    .line_height(px(19.0 * scale))
                    .text_color(theme.muted)
                    .child(description),
            )
            .child(
                div()
                    .mt(px(15.0))
                    .flex()
                    .items_center()
                    .gap(px(8.0))
                    .child(empty_action_button(primary, true, theme, cx))
                    .children(secondary.map(|(action, label)| {
                        empty_action_button((action, label), false, theme, cx)
                    })),
            )
            .child(
                div()
                    .mt(px(13.0))
                    .flex()
                    .items_center()
                    .gap(px(6.0))
                    .child(
                        div()
                            .px(px(5.0))
                            .py(px(1.0))
                            .rounded(px(4.0))
                            .border_1()
                            .border_color(theme.line)
                            .bg(theme.kbd_bg)
                            .font(mono_font(450.0))
                            .text_size(px(9.5 * scale))
                            .text_color(theme.muted)
                            .child("Esc"),
                    )
                    .child(
                        div()
                            .font(ui_font(450.0))
                            .text_size(px(11.0 * scale))
                            .text_color(theme.faint)
                            .child(hint),
                    ),
            )
            .into_any_element()
    }

    /// 全窗透明遮罩：点击任意菜单外区域关闭菜单并把焦点还给输入框。
    fn build_menu_backdrop(&self, _theme: ThemePalette, cx: &mut Context<Self>) -> AnyElement {
        div()
            .id("runba-menu-backdrop")
            .absolute()
            .top(px(0.0))
            .left(px(0.0))
            .right(px(0.0))
            .bottom(px(0.0))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _event: &MouseDownEvent, window, cx| {
                    this.controller.close_brand_menu();
                    this.controller.close_item_menu();
                    window.focus(&this.focus_handle, cx);
                    this.finish(cx);
                }),
            )
            .into_any_element()
    }

    /// 品牌菜单浮层：标题、五项动作、分隔线与快捷键/更新提示。
    fn build_brand_menu(
        &self,
        entries: &[MenuEntryView<BrandMenuAction>],
        active: usize,
        placement: crate::controller::MenuPlacement,
        theme: ThemePalette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let scale = self.controller.font_scale();
        let mut items: Vec<AnyElement> = Vec::new();
        items.push(
            div()
                .h(px(24.0))
                .px(px(9.0))
                .pt(px(4.0))
                .flex()
                .items_center()
                .font(ui_font(600.0))
                .text_size(px(9.5 * scale))
                .text_color(theme.faint)
                .child("RUNBA")
                .into_any_element(),
        );
        for (index, entry) in entries.iter().enumerate() {
            if entry.separator_before {
                items.push(
                    div()
                        .h(px(1.0))
                        .my(px(5.0))
                        .mx(px(7.0))
                        .bg(theme.line)
                        .into_any_element(),
                );
            }
            let is_active = index == active;
            let danger = entry.danger;
            let icon_color = if danger { theme.danger } else { theme.muted };
            let mut row = div()
                .id(SharedString::from(format!("brand-menu-item-{index}")))
                .h(px(34.0))
                .w_full()
                .px(px(9.0))
                .rounded(px(7.0))
                .flex()
                .items_center()
                .gap(px(9.0))
                .cursor_pointer()
                .font(ui_font(450.0))
                .text_size(px(12.5 * scale))
                .text_color(if danger { theme.danger } else { theme.text2 })
                .child(mono_icon(entry.icon, 15.0, icon_color))
                .child(div().flex_1().child(entry.label.clone()));
            if let Some(shortcut) = &entry.shortcut {
                row = row.child(
                    div()
                        .flex_none()
                        .font(mono_font(450.0))
                        .text_size(px(10.5 * scale))
                        .text_color(theme.faint)
                        .child(shortcut.clone()),
                );
            }
            if entry.dot {
                row = row.child(
                    div()
                        .flex_none()
                        .size(px(6.0))
                        .rounded(px(3.0))
                        .bg(theme.match_color),
                );
            }
            row = if is_active {
                row.bg(theme.hover)
                    .text_color(if danger { theme.danger } else { theme.text })
            } else {
                row.hover(move |style| {
                    style
                        .bg(theme.hover)
                        .text_color(if danger { theme.danger } else { theme.text })
                })
            };
            items.push(
                row.on_click(cx.listener(move |this, _event: &ClickEvent, window, cx| {
                    window.focus(&this.focus_handle, cx);
                    this.controller.brand_menu_click(index);
                    this.finish(cx);
                }))
                .into_any_element(),
            );
        }
        div()
            .id("runba-brand-menu")
            .occlude()
            .absolute()
            .left(px(placement.left))
            .top(px(placement.top))
            .w(px(placement.width))
            .rounded(px(12.0))
            .border_1()
            .border_color(theme.line_strong)
            .bg(theme.popover)
            .shadow(vec![
                BoxShadow::new(px(0.0), px(22.0), rgba(0x000000CC).into())
                    .blur_radius(px(60.0))
                    .spread_radius(px(-18.0)),
                BoxShadow::new(px(0.0), px(2.0), rgba(0x00000059).into()).blur_radius(px(10.0)),
            ])
            .p(px(6.0))
            .flex()
            .flex_col()
            .children(items)
            .into_any_element()
    }

    /// 当前项操作菜单浮层：顶部显示被操作项名称，六项动作按可用状态置灰。
    fn build_action_menu(
        &self,
        entries: &[MenuEntryView<ItemMenuAction>],
        active: usize,
        placement: crate::controller::MenuPlacement,
        target_title: &str,
        theme: ThemePalette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let scale = self.controller.font_scale();
        let mut items: Vec<AnyElement> = Vec::new();
        items.push(
            div()
                .h(px(24.0))
                .px(px(9.0))
                .pt(px(4.0))
                .flex()
                .items_center()
                .font(ui_font(600.0))
                .text_size(px(10.0 * scale))
                .text_color(theme.faint)
                .overflow_hidden()
                .whitespace_nowrap()
                .text_ellipsis()
                .child(target_title.to_owned())
                .into_any_element(),
        );
        for (index, entry) in entries.iter().enumerate() {
            let is_active = index == active && entry.enabled;
            let enabled = entry.enabled;
            let mut row = div()
                .id(SharedString::from(format!("item-menu-item-{index}")))
                .h(px(33.0))
                .w_full()
                .px(px(9.0))
                .rounded(px(7.0))
                .flex()
                .items_center()
                .gap(px(9.0))
                .font(ui_font(450.0))
                .text_size(px(12.5 * scale))
                .text_color(theme.text2)
                .child(mono_icon(entry.icon, 15.0, theme.muted))
                .child(div().flex_1().child(entry.label.clone()));
            if let Some(shortcut) = &entry.shortcut {
                row = row.child(
                    div()
                        .flex_none()
                        .font(mono_font(450.0))
                        .text_size(px(10.5 * scale))
                        .text_color(theme.faint)
                        .child(shortcut.clone()),
                );
            }
            if !enabled {
                row = row.opacity(0.38);
            } else if is_active {
                row = row.bg(theme.hover).text_color(theme.text);
            } else {
                row = row
                    .cursor_pointer()
                    .hover(move |style| style.bg(theme.hover).text_color(theme.text));
            }
            if enabled {
                row = row.on_click(cx.listener(move |this, _event: &ClickEvent, window, cx| {
                    window.focus(&this.focus_handle, cx);
                    this.controller.item_menu_click(index);
                    this.finish(cx);
                }));
            }
            items.push(row.into_any_element());
        }
        div()
            .id("runba-action-menu")
            .occlude()
            .absolute()
            .left(px(placement.left))
            .top(px(placement.top))
            .w(px(placement.width))
            .rounded(px(11.0))
            .border_1()
            .border_color(theme.line_strong)
            .bg(theme.popover)
            .shadow(vec![
                BoxShadow::new(px(0.0), px(22.0), rgba(0x000000CC).into())
                    .blur_radius(px(60.0))
                    .spread_radius(px(-18.0)),
                BoxShadow::new(px(0.0), px(2.0), rgba(0x00000059).into()).blur_radius(px(10.0)),
            ])
            .p(px(6.0))
            .flex()
            .flex_col()
            .children(items)
            .into_any_element()
    }
}

/// 空态按钮动作；点击后由视图或事件交给宿主。
#[derive(Clone, Debug)]
enum EmptyAction {
    SearchMarket(String),
    ClearQuery,
    OpenCenter,
    RemoveContext,
    OpenSettings,
}

/// 空态按钮：主操作使用强调色实心按钮，次操作使用透明安静按钮。
fn empty_action_button(
    (action, label): (EmptyAction, &str),
    primary: bool,
    theme: ThemePalette,
    cx: &mut Context<LauncherView>,
) -> AnyElement {
    let label = label.to_owned();
    let button = div()
        .id(SharedString::from(format!("empty-action-{label}")))
        .h(px(36.0))
        .px(px(16.0))
        .rounded(px(9.0))
        .border_1()
        .border_color(clear_color())
        .flex()
        .items_center()
        .justify_center()
        .cursor_pointer()
        .font(ui_font(if primary { 550.0 } else { 500.0 }))
        .text_size(px(12.5))
        .on_click(cx.listener(move |this, _event: &ClickEvent, window, cx| {
            window.focus(&this.focus_handle, cx);
            match &action {
                EmptyAction::SearchMarket(query) => {
                    let query = query.trim();
                    this.controller
                        .emit_open_plugin_center((!query.is_empty()).then(|| query.to_owned()));
                }
                EmptyAction::ClearQuery => this.controller.clear_input(),
                EmptyAction::OpenCenter => this.controller.emit_open_plugin_center(None),
                EmptyAction::RemoveContext => this.controller.clear_context(),
                EmptyAction::OpenSettings => this.controller.emit_open_settings(),
            }
            this.finish(cx);
        }))
        .child(label);
    if primary {
        button
            .bg(theme.accent)
            .text_color(theme.white)
            .shadow(vec![
                BoxShadow::new(px(0.0), px(4.0), rgba(0x526DFF8C).into())
                    .blur_radius(px(12.0))
                    .spread_radius(px(-4.0)),
            ])
            .hover(move |style| style.bg(theme.accent_hover))
            .into_any_element()
    } else {
        button
            .bg(clear_color())
            .text_color(theme.muted)
            .hover(move |style| style.bg(theme.hover).text_color(theme.text))
            .into_any_element()
    }
}

/// 用 GPUI 单色 SVG 元素绘制线性界面图标，颜色由主题 token 决定。
fn mono_icon(name: &str, size: f32, color: Hsla) -> AnyElement {
    let svg_data = mono_svg(name);
    mono_icon_svg(&svg_data, size, color)
}

/// 以原始 SVG 字节绘制单色图标；`BRAND_LOGO_SVG` 也走此路径，填充色由 `text_color` 决定。
fn mono_icon_svg(svg_data: &str, size: f32, color: Hsla) -> AnyElement {
    svg()
        .data(svg_data.as_bytes())
        .w(px(size))
        .h(px(size))
        .flex_none()
        .text_color(color)
        .into_any_element()
}

/// 绘制条目图标：应用图标使用内嵌 PNG 瓦片（含阴影留白共 46 逻辑像素），
/// 宿主提供的 PNG 字节走同一 GPUI 图片管线，未知图标回退到中性文件图标。
fn render_item_icon(icon: &crate::model::IconSpec) -> AnyElement {
    let image: std::sync::Arc<Image> = match icon {
        crate::model::IconSpec::Named(name) => cached_icon_image(name),
        crate::model::IconSpec::Png(bytes) => custom_png_image(bytes),
    };
    img(ImageSource::Image(image))
        .w(px(ICON_BOX))
        .h(px(ICON_BOX))
        .flex_none()
        .into_any_element()
}

/// 即时结果行左侧 38px 图标：与网格图标共用资产，外围容器负责圆角裁切。
fn render_item_icon_tile(icon: &crate::model::IconSpec) -> AnyElement {
    let image: std::sync::Arc<Image> = match icon {
        crate::model::IconSpec::Named(name) => cached_icon_image(name),
        crate::model::IconSpec::Png(bytes) => custom_png_image(bytes),
    };
    img(ImageSource::Image(image))
        .w(px(44.0))
        .h(px(44.0))
        .flex_none()
        .into_any_element()
}

/// 生成网格标题的文本 run：命中字符使用暖橙命中色，其余沿用正文色；字体与行高保持一致。
fn cell_title_runs(
    title: &str,
    highlights: &[crate::model::TextHighlight],
    theme: ThemePalette,
    selected: bool,
) -> Vec<TextRun> {
    let base_color = if selected { theme.text } else { theme.text2 };
    let mut byte_ranges: Vec<Range<usize>> = highlights
        .iter()
        .filter_map(|highlight| highlight.byte_range(title))
        .collect();
    byte_ranges.sort_by_key(|range| range.start);
    let mut runs = Vec::new();
    let mut cursor = 0usize;
    for range in byte_ranges {
        if range.start < cursor || range.end > title.len() {
            continue;
        }
        if range.start > cursor {
            runs.push(TextRun {
                len: range.start - cursor,
                font: ui_font(450.0),
                color: base_color,
                background_color: None,
                underline: None,
                strikethrough: None,
            });
        }
        let color = theme.match_color;
        runs.push(TextRun {
            len: range.end - range.start,
            font: ui_font(450.0),
            color,
            background_color: None,
            underline: None,
            strikethrough: None,
        });
        cursor = range.end;
    }
    if cursor < title.len() || runs.is_empty() {
        runs.push(TextRun {
            len: title.len().saturating_sub(cursor),
            font: ui_font(450.0),
            color: base_color,
            background_color: None,
            underline: None,
            strikethrough: None,
        });
    }
    runs
}

/// 把字节位置夹到合法字符边界（向字符起点回退），避免文本 run 与光标索引切坏 UTF-8。
fn floor_char_boundary(text: &str, byte: usize) -> usize {
    let mut byte = byte.min(text.len());
    while byte > 0 && !text.is_char_boundary(byte) {
        byte -= 1;
    }
    byte
}
