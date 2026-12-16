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
use std::sync::Arc;

use gpui_kit::{
    AnyElement, AnyView, App, AppContext as _, Bounds, BoxShadow, ClickEvent, ClipboardItem,
    Context, DragMoveEvent, EntityInputHandler, EventEmitter, ExternalPaths, FocusHandle,
    HoverListenerMode, Hsla, ImageSource, InteractiveElement, IntoElement, KeyDownEvent,
    MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, ObjectFit, ParentElement, Pixels,
    Point, Render, ScrollDelta, ScrollEvent, SharedString, StatefulInteractiveElement, Styled,
    StyledImage as _, StyledText, TextAlign, TextRun, UTF16Selection, UnderlineStyle, Window,
    canvas, div, fill, img, linear_color_stop, linear_gradient, point, px, rgba, size, svg,
};

use crate::controller::{
    AliasEditorState, EmptyKind, GroupKind, GroupRender, KeyChord, LauncherController,
    LauncherLayout, LauncherOptions, MenuEntryView, PINNED_ALIAS_BUTTON_WIDTH, PINNED_BUTTON_GAP,
    PINNED_COLLAPSE_BUTTON_WIDTH, PINNED_MOVE_BUTTON_WIDTH, PINNED_SHORTCUT_BUTTON_WIDTH,
    PINNED_UNPIN_BUTTON_WIDTH, PinnedDragPayload, PinnedManageAction, PinnedManageButton, RectF,
    RenderedItem, utf16_from_byte,
};
use crate::icons::{
    BRAND_LOGO_SVG, cached_empty_art, cached_icon_image, custom_png_image, mono_svg,
};
use crate::layout;
use crate::model::{
    ActionFeedback, BrandMenuAction, FeedbackAction, FeedbackKind, ItemMenuAction, LauncherContext,
    LauncherData, LauncherEvent, LauncherItem, PanelCompositionProbe, PanelState, SearchOutcome,
};
use crate::platform_glass::{self, SurfaceMode, SurfacePlan};
use crate::theme::{
    CELL_HEIGHT, CHIPS_HEIGHT, CONTENT_PAD_BOTTOM, CONTENT_PAD_X, GROUP_GAP, GROUP_HEAD_HEIGHT,
    ICON_BOX, ICON_VISIBLE, INSTANT_ROW_HEIGHT, LanguageKind, LauncherSurface, NOTICE_GAP,
    NOTICE_HEIGHT, RADIUS_TILE, RADIUS_WINDOW, TOPBAR_HEIGHT, ThemeKind, ThemePalette,
    display_font, mono_font, ui_font,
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

/// 固定项拖动预视图：仅显示条目名称的小卡片，不拦截真实拖拽/落点事件。
struct PinnedDragPreview {
    title: String,
    theme: ThemePalette,
}

impl Render for PinnedDragPreview {
    /// 绘制轻量拖动预览，提示正在移动的条目且不读取或修改启动器状态。
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .px(px(10.0))
            .h(px(30.0))
            .rounded(px(8.0))
            .border_1()
            .border_color(self.theme.line_strong)
            .bg(self.theme.popover)
            .flex()
            .items_center()
            .font(ui_font(550.0))
            .text_size(px(11.5))
            .text_color(self.theme.text)
            .child(self.title.clone())
    }
}

/// 面板顶栏高度；返回按钮、名称与关闭按钮共用同一几何，验收点击坐标可直接复用。
pub const PANEL_TOPBAR_HEIGHT: f32 = 48.0;
/// 嵌入式插件面板默认逻辑高度，受工作区最大高度约束。
pub const PANEL_WINDOW_HEIGHT: f32 = 600.0;

/// 真实绘制帧内容快照：在 GPUI 绘制阶段、D3D 帧提交前由视图回报。
///
/// P22 性能基准与真实帧可见性验收需要区分“后端状态已变”和“包含该内容的
/// 帧已完成绘制”，同时不能把后台耗时冒充首帧。快照只带查询与计数，供隔离
/// 测试匹配目标帧；观察器默认关闭，正常产品不安装也不增加绘制元素。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FrameInfo {
    pub query: String,
    pub result_count: usize,
    pub match_count: usize,
    pub instant: bool,
    pub visible_items: usize,
    pub groups: usize,
    pub panel: bool,
}

/// 帧观察回调类型：由宿主显式安装，在绘制线程同步调用，不能阻塞或访问系统能力。
pub type FrameObserver = Arc<dyn Fn(FrameInfo) + Send + Sync>;

/// 嵌入面板焦点恢复回调类型；返回是否找到了可聚焦的真实面板 AppView。
type PanelFocusRestorer = Arc<dyn Fn(&mut Window, &mut App) -> bool + 'static>;

/// 面板顶栏可悬停图标；用于在无原生 tooltip 时显示简洁双语含义。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PanelTopbarButton {
    Back,
    Detach,
    Pin,
    Close,
}

impl PanelTopbarButton {
    /// 返回简洁中文提示；去掉双语斜杠小字，降低悬停时的视觉干扰。
    fn label(self, pinned: bool) -> &'static str {
        match self {
            Self::Back => "返回",
            Self::Detach => "独立打开",
            Self::Pin if pinned => "取消固定",
            Self::Pin => "固定",
            Self::Close => "关闭",
        }
    }
}

/// 面板分离提示卡片与按钮的固定几何；绘制与真实窗口点击验收共用同一坐标。
const PANEL_DETACH_CARD_WIDTH: f32 = 440.0;
const PANEL_DETACH_CARD_HEIGHT: f32 = 156.0;
const PANEL_DETACH_BUTTON_WIDTH: f32 = 148.0;
const PANEL_DETACH_BUTTON_HEIGHT: f32 = 34.0;
const PANEL_DETACH_CARD_PAD: f32 = 18.0;
const PANEL_DETACH_BUTTON_GAP: f32 = 10.0;

/// 空白区域按住拖动时的状态：记录按下位置、抓取客户区坐标与是否已越过阈值。
///
/// 每次移动只施加当前客户区位置相对抓取点的差值，由平台按外矩形平移窗口，
/// 因此不依赖 GPUI 缓存的窗口原点，也不会在多步拖动中丢失边框偏移或累积漂移。
#[derive(Clone, Copy, Debug)]
struct WindowDragState {
    start_client: Point<Pixels>,
    grab_client: Point<Pixels>,
    active: bool,
}

/// 启动器视图实体；宿主通过公开方法喂入真实数据，并订阅 `LauncherEvent` 执行动作。
pub struct LauncherView {
    controller: LauncherController,
    focus_handle: FocusHandle,
    field_metrics: Rc<RefCell<FieldMetrics>>,
    drag_generation: u64,
    feedback_generation: u64,
    panel: Option<PanelState>,
    panel_focus_restorer: Option<PanelFocusRestorer>,
    hovered_panel_button: Option<PanelTopbarButton>,
    window_was_active: bool,
    frame_observer: Option<FrameObserver>,
    _activation_subscription: Option<gpui_kit::Subscription>,
    _focus_redirect_subscription: Option<gpui_kit::Subscription>,
    surface_plan: SurfacePlan,
    surface_applied_theme: Option<ThemeKind>,
    window_drag: Option<WindowDragState>,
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
            feedback_generation: 0,
            panel: None,
            panel_focus_restorer: None,
            hovered_panel_button: None,
            window_was_active: false,
            frame_observer: None,
            _activation_subscription: None,
            _focus_redirect_subscription: None,
            surface_plan: SurfacePlan {
                mode: SurfaceMode::Solid,
                rounded: false,
                reason: "uninitialized",
            },
            surface_applied_theme: None,
            window_drag: None,
        }
    }

    /// 安装或移除真实绘制帧观察器。
    ///
    /// 仅在显式启用时向根节点追加无交互画布探针，在 GPUI 完成布局与绘制时
    /// 同步回报当前帧的查询/结果计数；关闭时完全不创建该元素，保证生产窗口
    /// 的布局、焦点与性能路径不变。
    pub fn set_frame_observer(&mut self, observer: Option<FrameObserver>, cx: &mut Context<Self>) {
        self.frame_observer = observer;
        cx.notify();
    }

    /// 附着窗口：按当前模式把键盘焦点交给面板 AppView 或启动器输入框，并监听激活与焦点回落。
    ///
    /// 面板模式下适配器仍可能按 `focus_handle()` 把焦点还给启动器隐藏查询框；视图在
    /// 该句柄收到焦点时立即通过面板恢复回调转交真实 AppView，并在重新激活/重新显示时
    /// 只恢复当前输入目标。菜单高亮仍由状态绘制，不创建独立焦点句柄。
    pub fn attach_window(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // 重新附着/重建窗口时重置表面与拖动状态，确保新 HWND 重新套用 DWM 属性，
        // 并重新读取系统透明开关；旧窗口的拖动候选不能延续到新窗口。
        self.surface_applied_theme = None;
        self.window_drag = None;
        let _ = self.focus_active_target(window, cx);
        self.window_was_active = window.is_window_active();
        self._activation_subscription =
            Some(cx.observe_window_activation(window, |this, window, cx| {
                let active = window.is_window_active();
                if active {
                    this.window_was_active = true;
                    // 系统透明效果可能在应用运行期间被切换，重新激活时重查一次；
                    // 渲染阶段会按新的降级策略重绘根背景，不改变前景透明度。
                    this.surface_applied_theme = None;
                    let _ = this.focus_active_target(window, cx);
                    cx.notify();
                } else {
                    // 只在真实 active→inactive 转折且无浮层/固定态时发一次失焦事件，
                    // 避免隐藏窗口、程序化移除窗口或弹层期间反复触发自动隐藏。
                    this.window_drag = None;
                    let was_active = this.window_was_active;
                    this.window_was_active = false;
                    if was_active && !this.window_focus_loss_suppressed() {
                        cx.emit(LauncherEvent::WindowFocusLost);
                    }
                }
            }));
        let focus_handle = self.focus_handle.clone();
        // 面板根节点也注册了同一个焦点句柄作为焦点路径锚点；AppView 聚焦时它已在
        // focus path 中，必须用 on_focus 监听“该句柄自身成为最后焦点”，不能用
        // on_focus_in（否则重显示后适配器重新聚焦启动器句柄会被误判为已在焦点内）。
        self._focus_redirect_subscription =
            Some(cx.on_focus(&focus_handle, window, |this, window, cx| {
                if this.panel.is_some() {
                    let _ = this.focus_active_target(window, cx);
                }
            }));
        cx.notify();
    }

    /// 按当前主题同步窗口表面策略；只在窗口重新附着、主题变化或重新激活时执行。
    ///
    /// 应用策略会查询系统透明开关并写入 DWM 圆角/背景类型；实际背景色板在当帧
    /// 渲染时按返回的 `surface_plan` 选择，因此降级切换不会残留半透明画面。
    fn sync_window_surface(&mut self, window: &mut Window) {
        let theme = self.controller.theme();
        if self.surface_applied_theme == Some(theme) {
            return;
        }
        self.surface_plan = platform_glass::apply_surface(window, theme);
        self.surface_applied_theme = Some(theme);
    }

    /// 在非交互区域按下鼠标左键时登记窗口拖动候选。
    ///
    /// 只在位移超过阈值后才移动窗口，所以普通点击仍能聚焦输入框或关闭浮层；
    /// macOS/Linux 直接交给合成器原生移动，Windows 由全局鼠标移动监听驱动窗口平移。
    fn begin_window_drag(&mut self, event: &MouseDownEvent, window: &mut Window) {
        if event.button != MouseButton::Left {
            return;
        }
        if !platform_glass::uses_app_owned_drag() {
            window.start_window_move();
            return;
        }
        self.window_drag = Some(WindowDragState {
            start_client: event.position,
            grab_client: event.position,
            active: false,
        });
    }

    /// 输入栏按下时判断是否落在可拖动空白区。
    ///
    /// 查询为空时整栏视为空白，点击仍会聚焦并在抬起前不移动窗口；有正文时按
    /// 实际排版宽度测出正文右边界，只放开右侧空白并避开清除按钮，保证文本定位
    /// 与选择不被拖动抢占。
    fn input_click_allows_window_drag(&self, position: Point<Pixels>, window: &mut Window) -> bool {
        let query = self.controller.query();
        let width = self.controller.width();
        let input_left = CONTENT_PAD_X;
        let input_right = input_left + layout::topbar_input_width(width);
        let query_empty = query.is_empty();
        let text_width = if query_empty {
            0.0
        } else {
            let run = TextRun {
                len: query.len(),
                font: display_font(460.0),
                color: rgba(0x00000000).into(),
                background_color: None,
                underline: None,
                strikethrough: None,
            };
            let line = window.text_system().shape_line(
                SharedString::from(query.to_owned()),
                px(23.0 * self.controller.font_scale()),
                std::slice::from_ref(&run),
                None,
            );
            line.width().as_f32()
        };
        let has_clear = !query_empty || self.controller.context().is_some();
        layout::is_blank_input_drag(
            query_empty,
            position.x.as_f32(),
            input_left,
            input_right,
            text_width,
            has_clear,
        )
    }

    /// 全局鼠标移动回调：达到阈值后按抓取点平移真实窗口。
    ///
    /// 每次事件相对抓取客户区坐标的差就是本次需要施加的窗口位移；窗口移动后
    /// 客户区坐标随之回落，仍能把指针固定在按下位置，连续多步拖动也不会累积漂移。
    fn handle_window_drag_move(&mut self, event: &MouseMoveEvent, window: &mut Window) {
        if event.pressed_button != Some(MouseButton::Left) {
            self.window_drag = None;
            return;
        }
        let Some(state) = self.window_drag.as_mut() else {
            return;
        };
        if !state.active {
            let dx = (event.position.x - state.start_client.x).as_f32();
            let dy = (event.position.y - state.start_client.y).as_f32();
            if dx.hypot(dy) < layout::WINDOW_DRAG_THRESHOLD {
                return;
            }
            state.active = true;
        }
        let dx = (event.position.x - state.grab_client.x).as_f32();
        let dy = (event.position.y - state.grab_client.y).as_f32();
        let _ = platform_glass::move_window_by(window, dx, dy);
    }

    /// 鼠标抬起时结束窗口拖动状态，避免旧的候选影响后续点击与文本选择。
    fn finish_window_drag(&mut self, _event: &MouseUpEvent) {
        self.window_drag = None;
    }

    /// 为当前嵌入式面板绑定真实焦点恢复回调。
    ///
    /// 回调由宿主绑定到当前 PanelHost 的 AppView；窗口失焦再激活或隐藏后重新显示时，
    /// 视图优先把焦点交回该目标，而不是写回隐藏的启动器查询框。hide_panel 时释放
    /// 回调，避免旧面板实例在后续窗口激活中被误引用。
    pub fn set_panel_focus_restorer(
        &mut self,
        restorer: impl Fn(&mut Window, &mut App) -> bool + 'static,
    ) {
        self.panel_focus_restorer = Some(Arc::new(restorer));
    }

    /// 把焦点交给当前真实输入目标：面板模式恢复真实 AppView，否则聚焦启动器查询框。
    ///
    /// 返回 false 表示面板当前没有可聚焦的 AppView（加载/错误态）；此时不把焦点
    /// 落回启动器查询句柄，也不允许启动器输入处理器修改保留的 query。供宿主与适配器
    /// 在显示/重新激活窗口后统一调用。
    pub fn focus_active_input(&self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        self.focus_active_target(window, cx)
    }

    /// 内部焦点分流：面板存在时只尝试恢复面板 AppView，绝不把输入交给隐藏查询框。
    fn focus_active_target(&self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if self.panel.is_some() {
            return self
                .panel_focus_restorer
                .as_ref()
                .is_some_and(|restorer| restorer(window, cx));
        }
        window.focus(&self.focus_handle, cx);
        true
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

    /// 应用宿主回填的动作反馈；成功/信息提示定时消退，错误保留到用户重试、关闭或下次输入。
    pub fn apply_feedback(&mut self, feedback: ActionFeedback, cx: &mut Context<Self>) {
        let timer_feedback = feedback.clone();
        self.controller.show_feedback(feedback);
        self.schedule_feedback_dismiss(&timer_feedback, cx);
        self.finish(cx);
    }

    /// 应用粘贴成功结果：上下文与撤销反馈由状态机原子校验，过期/隐藏/重新键入后的响应整组丢弃。
    pub fn apply_paste_success(
        &mut self,
        token: u64,
        context: LauncherContext,
        feedback: ActionFeedback,
        cx: &mut Context<Self>,
    ) -> bool {
        let timer_feedback = feedback.clone();
        let applied = self
            .controller
            .accept_paste_success(token, context, feedback);
        if applied {
            self.schedule_feedback_dismiss(&timer_feedback, cx);
            self.finish(cx);
        }
        applied
    }

    /// 应用粘贴失败/空剪贴板反馈；仅在令牌匹配当前请求时显示，避免迟到错误遮住新输入。
    pub fn apply_paste_failure(
        &mut self,
        token: u64,
        feedback: ActionFeedback,
        cx: &mut Context<Self>,
    ) -> bool {
        let applied = self.controller.accept_paste_failure(token, feedback);
        if applied {
            self.finish(cx);
        }
        applied
    }

    /// 窗口隐藏/失焦时取消待处理粘贴；已显示的上下文与查询保持不变，下一次显式粘贴重新建立请求。
    pub fn cancel_pending_host_ui_actions(&mut self) {
        self.controller.invalidate_pending_paste();
    }

    /// 为成功/信息反馈安排定时消退；调用方负责先把反馈写入状态机并递增代次。
    fn schedule_feedback_dismiss(&mut self, feedback: &ActionFeedback, cx: &mut Context<Self>) {
        let auto_dismiss = matches!(feedback.kind, FeedbackKind::Success | FeedbackKind::Info);
        let delay_ms = if feedback.action.is_some() {
            5000
        } else {
            3200
        };
        self.feedback_generation = self.feedback_generation.wrapping_add(1);
        let generation = self.feedback_generation;
        if !auto_dismiss {
            return;
        }
        cx.spawn(async move |weak, cx| {
            cx.background_executor()
                .timer(std::time::Duration::from_millis(delay_ms))
                .await;
            let _ = weak.update(cx, |this, cx| {
                if this.feedback_generation == generation && this.controller.feedback().is_some() {
                    this.controller.dismiss_feedback();
                    cx.notify();
                }
            });
        })
        .detach();
    }

    /// 触发反馈条上的恢复动作（重试/撤销）；实际系统动作仍由控制器事件交回宿主执行。
    pub fn activate_feedback_action(&mut self, cx: &mut Context<Self>) -> bool {
        let activated = self.controller.activate_feedback_action();
        self.feedback_generation = self.feedback_generation.wrapping_add(1);
        self.finish(cx);
        activated
    }

    /// 关闭当前反馈条并取消其定时消退代次。
    pub fn dismiss_feedback(&mut self, cx: &mut Context<Self>) {
        self.controller.dismiss_feedback();
        self.feedback_generation = self.feedback_generation.wrapping_add(1);
        self.finish(cx);
    }

    /// 同步“有可用更新”提示点，显示在品牌按钮和菜单中（旧布尔兼容接口）。
    pub fn set_update_available(&mut self, available: bool, cx: &mut Context<Self>) {
        self.controller.set_update_available(available);
        self.finish(cx);
    }

    /// 同步宿主可信更新检查状态；仅在 Available 显示提示点并清空过期的旧状态。
    pub fn set_update_check_state(
        &mut self,
        state: crate::model::UpdateCheckState,
        cx: &mut Context<Self>,
    ) {
        if self.controller.set_update_check_state(state) {
            self.finish(cx);
        }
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
        // 切页/新建面板时清掉旧标题栏的拖动候选，避免旧抓取坐标在新页面里生效。
        self.window_drag = None;
        self.panel = Some(PanelState {
            title: title.into(),
            subtitle,
            view,
            composition_probe: None,
            pinned: false,
            detach_prompt: None,
        });
        self.hovered_panel_button = None;
        // 新面板尚未绑定真实焦点回调；避免沿用上一个面板的实体引用。
        self.panel_focus_restorer = None;
        cx.notify();
    }

    /// 为当前嵌入面板绑定真实输入法组合状态探针。
    ///
    /// 宿主在打开 NSH 面板后直接查询真实 AppView 的标记区；探针随 PanelState
    /// 在 hide_panel 时释放，避免旧面板实例被后续 Esc 判断错误引用。
    pub fn set_panel_composition_probe(&mut self, probe: PanelCompositionProbe) {
        if let Some(panel) = &mut self.panel {
            panel.composition_probe = Some(probe);
        }
    }

    /// 关闭嵌入式面板，回到启动器原有查询/选中/展开/滚动状态。
    ///
    /// 返回主窗口前必须清掉面板标题栏可能留下的拖动状态；否则随后在搜索正文里
    /// 按下并移动时，会沿用旧面板的抓取坐标让窗口突然跳动。
    pub fn hide_panel(&mut self, cx: &mut Context<Self>) {
        self.window_drag = None;
        self.panel_focus_restorer = None;
        self.hovered_panel_button = None;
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
        // 返回意图发出即结束拖动，宿主异步关闭面板期间也不会残留候选坐标。
        self.window_drag = None;
        if self.panel.is_some() {
            cx.emit(LauncherEvent::PanelBackRequested);
        }
    }

    /// 判断当前是否应抑制失焦自动隐藏。
    ///
    /// 菜单、内联别名编辑、分离确认弹层、主窗口固定与面板固定都必须保留父窗口；
    /// 子窗口/原生对话框等宿主侧条件由 runtime 在看到失焦事件后再统一复核。
    pub fn window_focus_loss_suppressed(&self) -> bool {
        self.controller.overlay_open()
            || self.controller.window_pinned()
            || self
                .panel
                .as_ref()
                .is_some_and(|panel| panel.pinned || panel.detach_prompt.is_some())
    }

    /// 同步宿主权威主窗口固定态；仅影响品牌菜单文案与失焦抑制。
    pub fn set_window_pinned(&mut self, pinned: bool, cx: &mut Context<Self>) {
        if self.controller.set_window_pinned(pinned) {
            self.finish(cx);
        }
    }

    /// 从面板顶栏切换固定态并发出事件；本地先更新以便即时反馈。
    fn toggle_panel_pin(&mut self, cx: &mut Context<Self>) {
        let Some(panel) = self.panel.as_mut() else {
            return;
        };
        let pinned = !panel.pinned;
        panel.pinned = pinned;
        cx.emit(LauncherEvent::PanelPinChanged { pinned });
        cx.notify();
    }

    /// 同步宿主权威面板固定态；面板已关闭时忽略。
    pub fn set_panel_pinned(&mut self, pinned: bool, cx: &mut Context<Self>) -> bool {
        let Some(panel) = self.panel.as_mut() else {
            return false;
        };
        if panel.pinned == pinned {
            return false;
        }
        panel.pinned = pinned;
        cx.notify();
        true
    }

    /// 当前嵌入面板是否处于固定态；未打开时为 false。
    pub fn panel_pinned(&self) -> bool {
        self.panel.as_ref().is_some_and(|panel| panel.pinned)
    }

    /// 显示无法安全转移时的确认弹层；文案由宿主根据真实阻塞原因给出。
    pub fn show_panel_detach_prompt(&mut self, reason: impl Into<String>, cx: &mut Context<Self>) {
        if let Some(panel) = self.panel.as_mut() {
            panel.detach_prompt = Some(reason.into());
            cx.notify();
        }
    }

    /// 读取当前分离提示文案；无提示时为 None。
    pub fn panel_detach_prompt(&self) -> Option<&str> {
        self.panel
            .as_ref()
            .and_then(|panel| panel.detach_prompt.as_deref())
    }

    /// 关闭分离提示弹层并可选地把选择结果发给宿主。
    pub fn choose_panel_detach(&mut self, proceed: bool, cx: &mut Context<Self>) {
        let Some(panel) = self.panel.as_mut() else {
            return;
        };
        if panel.detach_prompt.take().is_none() {
            return;
        }
        cx.emit(LauncherEvent::PanelDetachChoice { proceed });
        cx.notify();
    }

    /// 计算分离提示弹层按钮中心点，供真实窗口验收按同一布局坐标点击。
    pub fn panel_detach_prompt_button_center(&self, confirm: bool) -> Option<(f32, f32)> {
        self.panel.as_ref()?.detach_prompt.as_ref()?;
        let width = self.controller.width();
        let height = self.panel_window_height();
        let card_left = (width - PANEL_DETACH_CARD_WIDTH) / 2.0;
        let card_top = (height - PANEL_DETACH_CARD_HEIGHT) / 2.0;
        let confirm_center_x = card_left + PANEL_DETACH_CARD_WIDTH
            - PANEL_DETACH_CARD_PAD
            - PANEL_DETACH_BUTTON_WIDTH / 2.0;
        let cancel_center_x =
            confirm_center_x - PANEL_DETACH_BUTTON_WIDTH - PANEL_DETACH_BUTTON_GAP;
        let center_y = card_top + PANEL_DETACH_CARD_HEIGHT
            - PANEL_DETACH_CARD_PAD
            - PANEL_DETACH_BUTTON_HEIGHT / 2.0;
        Some((
            if confirm {
                confirm_center_x
            } else {
                cancel_center_x
            },
            center_y,
        ))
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

    /// 判断当前按键是否应作为面板返回键处理。
    ///
    /// 只接受无修饰键的普通 Esc；`prefer_character_input` 或宿主探针报告真实
    /// 嵌入式 AppView 正处于 IME 组合态时放行给平台输入法与内嵌视图处理，避免
    /// 用启动器查询框 controller 的状态代替面板输入上下文而误关面板。
    fn panel_escape_requested(
        &self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(panel) = &self.panel else {
            return false;
        };
        let modifiers = event.keystroke.modifiers;
        let plain_escape = event.keystroke.key == "escape"
            && !modifiers.control
            && !modifiers.alt
            && !modifiers.shift
            && !modifiers.platform;
        if !plain_escape || event.prefer_character_input {
            return false;
        }
        if let Some(probe) = &panel.composition_probe
            && probe(window, cx)
        {
            return false;
        }
        true
    }

    /// 面板捕获阶段统一处理 Esc 返回。
    ///
    /// 内嵌 NSH AppView 聚焦时会在冒泡阶段消费 Escape 并停止传播或令输入框失焦，
    /// 启动器根节点收不到事件；在宿主根节点捕获阶段先收口为唯一的面板返回事件，
    /// 随后由宿主关闭面板并恢复启动器焦点。输入法优先由真实 AppView 组合态探针
    /// 守卫保证：组合输入中的 Esc 放行给内嵌视图与输入法，不由宿主拦截。
    fn on_panel_capture_key_down(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.panel_escape_requested(event, window, cx) {
            return;
        }
        // Esc 返回或取消弹层时同样清理拖动候选，避免键盘切页后残留鼠标抓取状态。
        self.window_drag = None;
        if self
            .panel
            .as_ref()
            .is_some_and(|panel| panel.detach_prompt.is_some())
        {
            self.choose_panel_detach(false, cx);
        } else {
            cx.emit(LauncherEvent::PanelBackRequested);
        }
        cx.stop_propagation();
        window.prevent_default();
        window.invalidate_character_coordinates();
    }

    /// 键盘事件入口：面板模式下不消费任何按键，避免插件输入被启动器查询状态机
    /// 误消费；面板 Esc 只由根节点捕获阶段处理，组合态放行后即使冒泡到根节点也
    /// 不会在这里二次关闭面板。
    fn on_key_down(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        if self.panel.is_some() {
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
    ///
    /// 面板模式下真实输入上下文属于内嵌 AppView，启动器不再向平台暴露查询框文本，
    /// 避免焦点过渡帧把隐藏的启动器查询重新注册为 IME 客户端。
    fn text_for_range(
        &mut self,
        range_utf16: Range<usize>,
        adjusted_range: &mut Option<Range<usize>>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<String> {
        if self.panel.is_some() {
            return None;
        }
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
        if self.panel.is_some() {
            return None;
        }
        Some(UTF16Selection {
            range: self.controller.ime_selected_range(),
            reversed: false,
        })
    }

    /// 当前输入法组合区（UTF-16）；无组合或面板模式下为 None。
    fn marked_text_range(
        &self,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<Range<usize>> {
        if self.panel.is_some() {
            return None;
        }
        self.controller.ime_marked_range()
    }

    /// 结束组合并保留现有文本；若原来处于组合中则按最终文本通知宿主搜索。
    fn unmark_text(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.panel.is_some() {
            return;
        }
        if self.controller.ime_unmark() {
            window.invalidate_character_coordinates();
            self.finish(cx);
        }
    }

    /// 提交文本：真实 Windows 的 WM_CHAR、输入法 GCS_RESULTSTR 与合成按键都汇聚到这里。
    ///
    /// 视图从不读取系统剪贴板，因此覆盖默认 `paste` 实现为空操作；粘贴内容由宿主在收到
    /// `PasteRequested` 后通过受控通道读取，并由主线程驱动投递到 `set_context`。
    fn paste(&mut self, _item: ClipboardItem, _window: &mut Window, _cx: &mut Context<Self>) {}

    /// 提交文本到当前组合区/选区，并触发查询变更事件；面板模式下拒绝写入保留查询。
    fn replace_text_in_range(
        &mut self,
        range_utf16: Option<Range<usize>>,
        new_text: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.panel.is_some() {
            return;
        }
        if self.controller.ime_replace_text(range_utf16, new_text) {
            window.invalidate_character_coordinates();
            self.finish(cx);
        }
    }

    /// 更新输入法预编辑文本；组合期间不发送查询事件，提交或取消后再统一触发。
    /// 面板模式下真实组合属于内嵌 AppView，启动器忽略平台误投递的预编辑事件。
    fn replace_and_mark_text_in_range(
        &mut self,
        range_utf16: Option<Range<usize>>,
        new_text: &str,
        new_selected_range_utf16: Option<Range<usize>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.panel.is_some() {
            return;
        }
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
        if self.panel.is_some() {
            return None;
        }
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
        if self.panel.is_some() {
            return None;
        }
        let byte = self.byte_for_window_x(window, point.x.as_f32())?;
        Some(utf16_from_byte(self.controller.query(), byte))
    }

    /// 只有未打开面板、输入框真正持有焦点且没有弹出菜单时才接受文本输入，
    /// 避免面板失焦再激活/重显示过渡期间 WM_CHAR 写入启动器保留查询。
    fn accepts_text_input(&self, window: &mut Window, _cx: &mut Context<Self>) -> bool {
        self.panel.is_none()
            && self.focus_handle.is_focused(window)
            && self.controller.brand_menu().is_none()
            && self.controller.action_menu().is_none()
    }

    /// 报告文档长度，供部分平台判断输入焦点是否具有可编辑文本；面板模式返回 None。
    fn text_length_utf16(
        &mut self,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<usize> {
        if self.panel.is_some() {
            return None;
        }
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
        self.sync_window_surface(window);
        let viewport = window.viewport_size();
        let groups = self.controller.build_groups();
        let layout = self.controller.layout_for(&groups);
        let theme = ThemePalette::for_kind(self.controller.theme());
        let surface = theme.launcher_surface(self.surface_plan.is_glass());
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
        // 帧快照与 build_groups 使用同一查询和结果；只有安装观察器的基准/验收
        // 才计算，避免正常路径多复制字符串。
        let frame_info = self.frame_observer.as_ref().map(|_| {
            let query = self.controller.query().trim();
            let search = self
                .controller
                .data()
                .search
                .as_ref()
                .filter(|outcome| outcome.query == query);
            FrameInfo {
                query: query.to_owned(),
                result_count: search.map_or(0, |outcome| outcome.results.len()),
                match_count: search.map_or(0, |outcome| outcome.matches.len()),
                instant: search.is_some_and(|outcome| outcome.instant.is_some()),
                visible_items: groups.iter().map(|group| group.items.len()).sum(),
                groups: groups.len(),
                panel: self.panel.is_some(),
            }
        });
        if self.panel.is_some() {
            self.build_panel_root(theme, frame_info, cx)
        } else {
            self.build_root(layout, groups, theme, surface, frame_info, cx)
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
        surface: LauncherSurface,
        frame_info: Option<FrameInfo>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let mut children: Vec<AnyElement> = Vec::new();
        // 0. 非交互区域拖动底板：绘制在最底层，交互控件用 occlude 阻断命中后，
        // 顶栏留白、分组间隙与底部留白都通过同一个拖动入口响应。
        children.push(self.build_window_drag_surface(cx));

        // 1. 顶部输入区：固定高度，查询画布 + 清除按钮 + 品牌入口。
        children.push(self.build_topbar(&layout, theme, cx));

        // 2. 上下文标签行（仅在拖入/粘贴后出现）。
        if let Some(context) = self.controller.context() {
            children.push(self.build_context_row(context, theme, cx));
        }

        // 3. 内容视口：固定高度、裁剪与自绘滚动条；内部内容按滚动偏移上移。
        children.push(self.build_content_viewport(&layout, &groups, theme, cx));

        // 4. 动作反馈浮层：固定底部绘制，不改变内容区高度与网格坐标。
        if let Some(feedback) = self.controller.feedback() {
            children.push(self.build_feedback_toast(feedback, theme, cx));
        }

        // 5. 拖入悬停提示层。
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

        // 6. 内联别名编辑浮层：位于内容之上、菜单之下；遮罩点击只取消草稿，保留查询与焦点。
        if let Some(editor) = self.controller.alias_editor() {
            children.push(self.build_alias_backdrop(theme, cx));
            children.push(self.build_alias_editor(editor, theme, cx));
        }

        // 7. 菜单浮层：先铺全窗透明遮罩关闭菜单，再绘制菜单本体（后绘制者接收命中）。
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

        if let (Some(observer), Some(info)) = (&self.frame_observer, frame_info) {
            children.push(self.build_frame_probe(observer.clone(), info));
        }
        // 拖动监听画布只注册全局鼠标监听，不拦截任何命中；放在最后不影响视觉顺序。
        children.push(self.build_window_drag_listeners(cx));

        div()
            .id("runba-launcher-root")
            .size_full()
            .relative()
            .flex()
            .flex_col()
            .overflow_hidden()
            .rounded(px(RADIUS_WINDOW))
            .border_1()
            .border_color(surface.border)
            .bg(linear_gradient(
                180.0,
                linear_color_stop(surface.top, 0.0),
                linear_color_stop(surface.bottom, 1.0),
            ))
            .font(ui_font(450.0))
            .text_color(theme.text)
            .track_focus(&self.focus_handle)
            .key_context("runba-launcher")
            .on_key_down(cx.listener(Self::on_key_down))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _event: &MouseDownEvent, window, cx| {
                    if this.controller.set_pinned_drag_target(None) {
                        cx.notify();
                    }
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

    /// 构建底层窗口拖动底板：无视觉、绝对覆盖整窗，被上层交互控件阻挡后才失效。
    ///
    /// 底板本身不绘制任何元素，不会影响透明/玻璃观感；只有上层没有 occlude 的
    /// 空白区域才会命中它并开始记录拖动候选。
    fn build_window_drag_surface(&self, cx: &mut Context<Self>) -> AnyElement {
        div()
            .id("runba-window-drag-surface")
            .absolute()
            .top(px(0.0))
            .left(px(0.0))
            .right(px(0.0))
            .bottom(px(0.0))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, event: &MouseDownEvent, window, _cx| {
                    this.begin_window_drag(event, window);
                }),
            )
            .into_any_element()
    }

    /// 注册全局鼠标移动/抬起监听，处理窗口拖动并覆盖指针移出客户区后的持续拖动。
    ///
    /// 监听在绘制阶段登记、下一帧重建；使用实体弱引用更新视图状态，不创建额外
    /// 焦点或命中元素，避免影响键盘与输入法路径。
    fn build_window_drag_listeners(&self, cx: &mut Context<Self>) -> AnyElement {
        let entity = cx.entity();
        div()
            .absolute()
            .top(px(0.0))
            .left(px(0.0))
            .size_full()
            .child(canvas(
                |_bounds, _window, _cx| {},
                move |_bounds, _state, window, _cx| {
                    let move_entity = entity.clone();
                    window.on_mouse_event(move |event: &MouseMoveEvent, phase, window, app| {
                        if phase == gpui_kit::DispatchPhase::Bubble
                            && move_entity.read_with(app, |view, _| view.window_drag.is_some())
                        {
                            move_entity.update(app, |view, _cx| {
                                view.handle_window_drag_move(event, window);
                            });
                        }
                    });
                    window.on_mouse_event(move |event: &MouseUpEvent, phase, _window, app| {
                        if phase == gpui_kit::DispatchPhase::Bubble
                            && entity.read_with(app, |view, _| view.window_drag.is_some())
                        {
                            entity.update(app, |view, _cx| {
                                view.finish_window_drag(event);
                            });
                        }
                    });
                },
            ))
            .into_any_element()
    }

    /// 构造无交互帧探针：绘制阶段（present 之前）同步通知观察器并携带帧内容快照。
    ///
    /// 使用覆盖全窗的绝对定位层但不注册鼠标/键盘监听，因此不参与命中测试；
    /// 画布自身不绘制像素，只把真实 GPUI 帧完成信号回传给隔离基准。
    fn build_frame_probe(&self, observer: FrameObserver, info: FrameInfo) -> AnyElement {
        div()
            .absolute()
            .top(px(0.0))
            .left(px(0.0))
            .size_full()
            .child(canvas(
                |_bounds, _window, _cx| {},
                move |_bounds, _state, _window, _cx| observer(info.clone()),
            ))
            .into_any_element()
    }

    /// 面板外壳：顶栏提供返回、插件标题、独立打开、固定与关闭，下方嵌入真实插件视图。
    ///
    /// 按钮采用紧凑线性图标，悬停显示简洁双语说明；顶栏不改变网格、查询与选中状态。
    /// 根节点不在面板模式下抢占鼠标/键盘焦点，避免内嵌 NSH AppView 输入被启动器
    /// 输入框偷走；返回动作统一交给宿主清理实例并恢复启动器焦点。
    fn build_panel_root(
        &self,
        theme: ThemePalette,
        frame_info: Option<FrameInfo>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let Some(panel) = &self.panel else {
            return div().into_any_element();
        };
        let pinned = panel.pinned;
        let title = panel.title.clone();
        let detach_prompt = panel.detach_prompt.clone();
        let has_detach_prompt = detach_prompt.is_some();
        let panel_view = panel.view.clone();
        let back_button = div()
            .id("runba-panel-back")
            .size(px(30.0))
            .rounded(px(8.0))
            .flex()
            .items_center()
            .justify_center()
            .cursor_pointer()
            .hover(move |style| style.bg(theme.hover))
            .on_hover(cx.listener(|this, hovered: &bool, _window, cx| {
                let next = hovered.then_some(PanelTopbarButton::Back);
                if this.hovered_panel_button != next {
                    this.hovered_panel_button = next;
                    cx.notify();
                }
            }))
            .on_click(cx.listener(|this, _event: &ClickEvent, _window, cx| {
                this.request_panel_back(cx);
            }))
            .child(mono_icon("back", 15.0, theme.text2));
        let detach_button = div()
            .id("runba-panel-detach")
            .size(px(30.0))
            .rounded(px(8.0))
            .flex()
            .items_center()
            .justify_center()
            .cursor_pointer()
            .hover(move |style| style.bg(theme.hover))
            .on_hover(cx.listener(|this, hovered: &bool, _window, cx| {
                let next = hovered.then_some(PanelTopbarButton::Detach);
                if this.hovered_panel_button != next {
                    this.hovered_panel_button = next;
                    cx.notify();
                }
            }))
            .on_click(cx.listener(|this, _event: &ClickEvent, _window, cx| {
                if this
                    .panel
                    .as_ref()
                    .is_some_and(|panel| panel.detach_prompt.is_none())
                {
                    cx.emit(LauncherEvent::PanelDetachRequested);
                }
            }))
            .child(mono_icon("external", 14.0, theme.muted));
        let pin_button = div()
            .id("runba-panel-pin")
            .size(px(30.0))
            .rounded(px(8.0))
            .flex()
            .items_center()
            .justify_center()
            .cursor_pointer()
            .bg(if pinned {
                theme.accent_soft
            } else {
                clear_color()
            })
            .hover(move |style| style.bg(theme.hover))
            .on_hover(cx.listener(|this, hovered: &bool, _window, cx| {
                let next = hovered.then_some(PanelTopbarButton::Pin);
                if this.hovered_panel_button != next {
                    this.hovered_panel_button = next;
                    cx.notify();
                }
            }))
            .on_click(cx.listener(|this, _event: &ClickEvent, _window, cx| {
                this.toggle_panel_pin(cx);
            }))
            .child(mono_icon(
                "pin",
                14.0,
                if pinned { theme.accent } else { theme.muted },
            ));
        let close_button = div()
            .id("runba-panel-close")
            .size(px(30.0))
            .rounded(px(8.0))
            .flex()
            .items_center()
            .justify_center()
            .cursor_pointer()
            .hover(move |style| style.bg(theme.hover))
            .on_hover(cx.listener(|this, hovered: &bool, _window, cx| {
                let next = hovered.then_some(PanelTopbarButton::Close);
                if this.hovered_panel_button != next {
                    this.hovered_panel_button = next;
                    cx.notify();
                }
            }))
            .on_click(cx.listener(|this, _event: &ClickEvent, _window, cx| {
                this.request_panel_back(cx);
            }))
            .child(mono_icon("close", 13.0, theme.muted));
        // 面板顶栏只保留插件/命令标题；重复的插件名或功能说明副标题不再绘制，
        // 标题区域铺满顶栏高度，整条空白标题栏都可按住拖动，不与右侧按钮冲突。
        let title_block = div()
            .min_w(px(0.0))
            .flex_1()
            .h(px(PANEL_TOPBAR_HEIGHT))
            .flex()
            .items_center()
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, event: &MouseDownEvent, window, _cx| {
                    this.begin_window_drag(event, window);
                }),
            )
            .child(
                div()
                    .min_w(px(0.0))
                    .font(ui_font(600.0))
                    .text_size(px(13.0))
                    .text_color(theme.text)
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .text_ellipsis()
                    .child(title),
            );
        let mut root = div()
            .id("runba-panel-root")
            .size_full()
            .relative()
            .flex()
            .flex_col()
            .overflow_hidden()
            .rounded(px(RADIUS_WINDOW))
            .border_1()
            .border_color(theme.solid_border)
            .bg(theme.win_bottom)
            .font(ui_font(450.0))
            .text_color(theme.text)
            // 根节点不主动夺取焦点；注册启动器焦点句柄作为面板模式焦点回落锚点，
            // 保证适配器短暂聚焦或面板加载态下 Esc 捕获仍可达，输入处理器由面板
            // 模式守卫拒绝改写查询。
            .track_focus(&self.focus_handle)
            .capture_key_down(cx.listener(Self::on_panel_capture_key_down))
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
                    .child(back_button)
                    .child(title_block)
                    .child(detach_button)
                    .child(pin_button)
                    .child(close_button),
            )
            .child(
                div()
                    .flex_1()
                    .min_h(px(0.0))
                    .w_full()
                    .overflow_hidden()
                    .child(panel_view),
            );
        if let Some(reason) = detach_prompt {
            let width = self.controller.width();
            let height = self.panel_window_height();
            let card_left = (width - PANEL_DETACH_CARD_WIDTH) / 2.0;
            let card_top = (height - PANEL_DETACH_CARD_HEIGHT) / 2.0;
            let button_bottom =
                PANEL_DETACH_CARD_HEIGHT - PANEL_DETACH_CARD_PAD - PANEL_DETACH_BUTTON_HEIGHT;
            let confirm_left =
                PANEL_DETACH_CARD_WIDTH - PANEL_DETACH_CARD_PAD - PANEL_DETACH_BUTTON_WIDTH;
            let cancel_left = confirm_left - PANEL_DETACH_BUTTON_WIDTH - PANEL_DETACH_BUTTON_GAP;
            let card = div()
                .id("runba-panel-detach-prompt")
                .occlude()
                .absolute()
                .left(px(card_left))
                .top(px(card_top))
                .w(px(PANEL_DETACH_CARD_WIDTH))
                .h(px(PANEL_DETACH_CARD_HEIGHT))
                .rounded(px(12.0))
                .border_1()
                .border_color(theme.line_strong)
                .bg(theme.popover)
                .p(px(PANEL_DETACH_CARD_PAD))
                .font(ui_font(450.0))
                .text_size(px(12.0))
                .text_color(theme.text2)
                .child(
                    div()
                        .font(ui_font(600.0))
                        .text_size(px(13.0))
                        .text_color(theme.text)
                        .child("无法分离面板"),
                )
                .child(div().mt(px(8.0)).child(reason));
            let prompt_buttons = div()
                .absolute()
                .left(px(card_left + cancel_left))
                .top(px(card_top + button_bottom))
                .flex()
                .gap(px(PANEL_DETACH_BUTTON_GAP))
                .child(
                    div()
                        .id("runba-panel-detach-cancel")
                        .w(px(PANEL_DETACH_BUTTON_WIDTH))
                        .h(px(PANEL_DETACH_BUTTON_HEIGHT))
                        .rounded(px(8.0))
                        .border_1()
                        .border_color(theme.line)
                        .bg(theme.card)
                        .flex()
                        .items_center()
                        .justify_center()
                        .cursor_pointer()
                        .hover(move |style| style.bg(theme.hover))
                        .on_click(cx.listener(|this, _event: &ClickEvent, _window, cx| {
                            this.choose_panel_detach(false, cx);
                        }))
                        .child("取消"),
                )
                .child(
                    div()
                        .id("runba-panel-detach-confirm")
                        .w(px(PANEL_DETACH_BUTTON_WIDTH))
                        .h(px(PANEL_DETACH_BUTTON_HEIGHT))
                        .rounded(px(8.0))
                        .bg(theme.accent)
                        .text_color(theme.white)
                        .flex()
                        .items_center()
                        .justify_center()
                        .cursor_pointer()
                        .hover(move |style| style.bg(theme.accent_hover))
                        .on_click(cx.listener(|this, _event: &ClickEvent, _window, cx| {
                            this.choose_panel_detach(true, cx);
                        }))
                        .child("重新打开"),
                );
            root = root
                .child(
                    div()
                        .absolute()
                        .top(px(0.0))
                        .left(px(0.0))
                        .right(px(0.0))
                        .bottom(px(0.0))
                        .bg(rgba(0x00000066)),
                )
                .child(card)
                .child(prompt_buttons);
        }
        if let Some(button) = self.hovered_panel_button
            && !has_detach_prompt
        {
            root = root.child(
                div()
                    .absolute()
                    .top(px(PANEL_TOPBAR_HEIGHT + 6.0))
                    .right(px(12.0))
                    .px(px(8.0))
                    .py(px(3.0))
                    .rounded(px(6.0))
                    .border_1()
                    .border_color(theme.line)
                    .bg(theme.popover)
                    .text_size(px(10.5))
                    .text_color(theme.text2)
                    .child(button.label(pinned)),
            );
        }
        if let (Some(observer), Some(info)) = (&self.frame_observer, frame_info) {
            root = root.child(self.build_frame_probe(observer.clone(), info));
        }
        // 面板帧同样注册全局鼠标移动/抬起监听：标题栏拖动在 Windows 上由
        // SetWindowPos 驱动，松开鼠标必须结束候选，不能把状态带回主窗口。
        root = root.child(self.build_window_drag_listeners(cx));
        root.into_any_element()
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
                .block_mouse_except_scroll()
                .absolute()
                .right(px(layout::CLEAR_BUTTON_RIGHT))
                .top(px(layout::CLEAR_BUTTON_TOP))
                .size(px(layout::CLEAR_BUTTON_SIZE))
                .rounded(px(layout::CLEAR_BUTTON_SIZE / 2.0))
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
            .items_start()
            .gap(px(layout::TOPBAR_GAP))
            .pt(px(layout::TOPBAR_PAD_TOP))
            .pl(px(CONTENT_PAD_X))
            .pr(px(layout::TOPBAR_PAD_RIGHT))
            .child(
                div()
                    .id("runba-input")
                    .block_mouse_except_scroll()
                    .relative()
                    .flex_1()
                    .h(px(layout::INPUT_HEIGHT))
                    .flex()
                    .items_center()
                    .cursor_text()
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, event: &MouseDownEvent, window, cx| {
                            let blank_drag =
                                this.input_click_allows_window_drag(event.position, window);
                            window.focus(&this.focus_handle, cx);
                            let extend = event.modifiers.shift;
                            if let Some(byte) =
                                this.byte_for_window_x(window, event.position.x.as_f32())
                                && this.controller.set_text_caret(byte, extend)
                            {
                                window.invalidate_character_coordinates();
                                this.finish(cx);
                            }
                            if blank_drag {
                                this.begin_window_drag(event, window);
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
                let available =
                    (bounds.size.width.as_f32() - layout::QUERY_TRAILING_INSET).max(24.0);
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

    /// 右上角圆形品牌入口：深石墨渐变底、几何箭头胶囊标记与可更新提示点，点击打开品牌菜单。
    fn build_brand_button(&self, theme: ThemePalette, cx: &mut Context<Self>) -> AnyElement {
        let mut button = div()
            .id("runba-brand")
            .block_mouse_except_scroll()
            .relative()
            .flex_none()
            .mt(px(layout::BRAND_TOP_EXTRA))
            .size(px(layout::BRAND_SIZE))
            .rounded(px(layout::BRAND_SIZE / 2.0))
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
            .child(mono_icon_svg(BRAND_LOGO_SVG, 22.0, theme.white))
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
                    .border_color(theme.glass_border),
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
                            .max_w(px(460.0))
                            .min_w(px(0.0))
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .text_ellipsis()
                            .child(label),
                    )
                    .child(
                        div()
                            .id("runba-context-remove")
                            .block_mouse_except_scroll()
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
        if let Some(kind) = layout.empty_kind {
            content.push(self.build_empty_state(kind, theme, cx));
        }
        let selected = self.controller.selected_key().map(str::to_owned);
        for (index, group) in groups.iter().enumerate() {
            if index > 0 {
                content.push(div().flex_none().h(px(GROUP_GAP)).into_any_element());
            }
            let laid_out = layout.groups.get(index);
            // 分组头只保留标题与动作入口；去掉两侧额外偏移，使标题文字起点与
            // 搜索输入正文、网格首格左沿都落在同一 CONTENT_PAD_X 上。
            let head = div()
                .flex_none()
                .h(px(GROUP_HEAD_HEIGHT))
                .pt(px(layout::GROUP_HEAD_PAD_Y))
                .pb(px(layout::GROUP_HEAD_PAD_Y))
                .flex()
                .items_center()
                .justify_between()
                .child(
                    div().flex().items_center().child(
                        div()
                            .font(ui_font(610.0))
                            .text_size(px(13.0 * scale))
                            .text_color(theme.text)
                            .child(group.title),
                    ),
                );
            let pinned_manage =
                if group.kind == GroupKind::Pinned && self.controller.expanded_pinned() {
                    self.controller.pinned_manage_buttons()
                } else {
                    Vec::new()
                };
            let pinned_expanded =
                group.kind == GroupKind::Pinned && self.controller.expanded_pinned();
            let action = group.action.clone().map(|action| {
                let kind = group.kind;
                let label = action.label.clone();
                let mut el = div()
                    .id(SharedString::from(format!("group-action-{}", kind.key())))
                    .block_mouse_except_scroll()
                    .flex_none()
                    .h(px(GROUP_HEAD_HEIGHT))
                    .rounded(px(6.0))
                    .flex()
                    .items_center()
                    .justify_center()
                    .cursor_pointer()
                    .font(ui_font(500.0))
                    .text_size(px(12.0 * scale))
                    .text_color(theme.muted)
                    .hover(move |style| style.bg(theme.hover).text_color(theme.text));
                if pinned_expanded {
                    el = el.w(px(PINNED_COLLAPSE_BUTTON_WIDTH));
                } else {
                    el = el.px(px(7.0));
                }
                el.on_click(cx.listener(move |this, _event: &ClickEvent, window, cx| {
                    window.focus(&this.focus_handle, cx);
                    this.controller.toggle_group(kind);
                    this.finish(cx);
                }))
                .child(label)
                .into_any_element()
            });
            let mut right_controls = div()
                .flex()
                .flex_none()
                .items_center()
                .gap(px(PINNED_BUTTON_GAP));
            for button in pinned_manage {
                right_controls =
                    right_controls.child(self.build_pinned_manage_button(button, theme, cx));
            }
            if let Some(action) = action {
                right_controls = right_controls.child(action);
            }
            content.push(head.child(right_controls).into_any_element());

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
                            group.kind == GroupKind::Pinned,
                            group.kind == GroupKind::Pinned && self.controller.expanded_pinned(),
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

    /// 构建单个图标网格单元：图标、标题/别名高亮，并在固定组启用拖动与全部管理选择。
    ///
    /// 选中底色使用完整圆角块（原型 `--sel` + 细边），悬停只在真实指针位于该格时出现；
    /// 已固定组支持拖动重排，“全部”展开态点击只选中不启动，避免管理时误执行。
    /// 参数虽多但调用点固定且两组布尔标志直接对应固定组权限，拆结构反而增加噪声。
    #[allow(clippy::too_many_arguments)]
    fn build_cell(
        &self,
        rendered: &RenderedItem,
        rect: RectF,
        selected: bool,
        pinned_drag: bool,
        pinned_manage_mode: bool,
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
        let drag_target = self
            .controller
            .pinned_drag_target()
            .is_some_and(|target| target == rendered.item.id);
        let icon_el = render_item_icon(&rendered.item.icon);
        let mut cell = div()
            .id(SharedString::from(format!("cell-{}", rendered.key)))
            .block_mouse_except_scroll()
            .flex()
            .flex_col()
            .items_center()
            .flex_none()
            .w(px(rect.width))
            .h(px(rect.height))
            .pt(px(layout::CELL_PAD_TOP))
            .pb(px(layout::CELL_PAD_BOTTOM))
            .px(px(layout::CELL_PAD_X))
            .rounded(px(RADIUS_TILE))
            .border_1()
            .border_color(if drag_target {
                theme.accent_line
            } else if selected {
                theme.sel_border
            } else {
                clear_color()
            })
            .child(icon_el)
            .child(cell_title_element(
                StyledText::new(title).with_runs(runs),
                rendered.alias.is_some(),
                scale,
                name_color,
            ));
        if let Some(alias) = rendered.alias.clone() {
            let alias_runs = cell_alias_runs(&alias, &rendered.alias_highlights, theme, selected);
            cell = cell.child(
                div()
                    .w_full()
                    .text_align(TextAlign::Center)
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .text_ellipsis()
                    .font(ui_font(500.0))
                    .text_size(px(10.5 * scale))
                    .line_height(px(13.0 * scale))
                    .text_color(if selected { theme.text2 } else { theme.muted })
                    .child(StyledText::new(alias).with_runs(alias_runs)),
            );
        }
        cell = if drag_target {
            cell.bg(theme.accent_soft)
        } else if selected {
            cell.bg(theme.sel)
        } else if hovered {
            cell.bg(theme.hover)
        } else {
            cell
        };
        if pinned_drag {
            let payload = PinnedDragPayload {
                item_id: rendered.item.id.clone(),
                title: rendered.item.title.clone(),
            };
            let drag_theme = theme;
            let move_target = rendered.item.id.clone();
            let drop_target = rendered.item.id.clone();
            cell = cell
                .on_drag(payload, move |drag, _, _, cx| {
                    let title = drag.title.clone();
                    cx.new(move |_| PinnedDragPreview {
                        title,
                        theme: drag_theme,
                    })
                })
                .on_drag_move::<PinnedDragPayload>(cx.listener(
                    move |this, _event: &DragMoveEvent<PinnedDragPayload>, _window, cx| {
                        if this
                            .controller
                            .set_pinned_drag_target(Some(move_target.clone()))
                        {
                            cx.notify();
                        }
                    },
                ))
                .on_drop::<PinnedDragPayload>(cx.listener(
                    move |this, drag: &PinnedDragPayload, _window, cx| {
                        let _ = this
                            .controller
                            .reorder_pinned_drag(&drag.item_id, &drop_target);
                        this.controller.set_pinned_drag_target(None);
                        this.finish(cx);
                    },
                ));
        }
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
                if this.controller.click_select(&key) && !pinned_manage_mode {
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
            return self.build_cell(rendered, rect, selected, false, false, theme, cx);
        };
        let scale = self.controller.font_scale();
        let expression = instant.expression.clone();
        let result = instant.result.clone();
        let key = rendered.key.clone();
        let key_right = rendered.key.clone();
        let mut row = div()
            .id(SharedString::from(format!("instant-{}", rendered.key)))
            .block_mouse_except_scroll()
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

    /// 动作反馈浮层：显示复制/粘贴/快捷键入口的结果、原因与可点击恢复动作。
    fn build_feedback_toast(
        &self,
        feedback: &ActionFeedback,
        theme: ThemePalette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let scale = self.controller.font_scale();
        let (icon, accent, border) = match feedback.kind {
            FeedbackKind::Info => ("info", theme.accent, theme.accent_line),
            FeedbackKind::Success => ("check", theme.success, theme.line_strong),
            FeedbackKind::Warning => ("warning", theme.warning, theme.danger_border),
            FeedbackKind::Error => ("warning", theme.danger, theme.danger_border),
        };
        let action_label = feedback.action.map(|action| match action {
            FeedbackAction::RetryCopy
            | FeedbackAction::RetryPaste
            | FeedbackAction::RetryShortcut => "重试",
            FeedbackAction::UndoPaste => "撤销",
        });
        let mut card = div()
            .id("runba-feedback")
            .occlude()
            .max_w(px(620.0))
            .min_w(px(0.0))
            .flex()
            .items_center()
            .gap(px(10.0))
            .px(px(12.0))
            .py(px(9.0))
            .rounded(px(11.0))
            .border_1()
            .border_color(border)
            .bg(theme.toast_bg)
            .shadow(vec![
                BoxShadow::new(px(0.0), px(10.0), rgba(0x00000040).into())
                    .blur_radius(px(28.0))
                    .spread_radius(px(-10.0)),
            ])
            .child(mono_icon(icon, 16.0, accent));
        let body = div()
            .min_w(px(0.0))
            .flex_1()
            .flex()
            .flex_col()
            .gap(px(2.0))
            .child(
                div()
                    .font(ui_font(590.0))
                    .text_size(px(12.0 * scale))
                    .text_color(theme.text)
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .text_ellipsis()
                    .child(feedback.title.clone()),
            );
        // 反馈浮层只保留结果标题、操作与关闭入口；不再重复显示长说明小字，
        // 避免成功提示或隐私/失败原因在窗口底部形成第二行干扰。
        card = card.child(body);
        if let Some(label) = action_label {
            card = card.child(
                div()
                    .id("feedback-action")
                    .flex_none()
                    .h(px(26.0))
                    .px(px(10.0))
                    .rounded(px(7.0))
                    .border_1()
                    .border_color(theme.line_strong)
                    .bg(theme.card_strong)
                    .flex()
                    .items_center()
                    .cursor_pointer()
                    .font(ui_font(560.0))
                    .text_size(px(11.0 * scale))
                    .text_color(theme.text)
                    .hover(move |style| style.bg(theme.hover))
                    .on_click(cx.listener(|this, _event: &ClickEvent, _window, cx| {
                        this.activate_feedback_action(cx);
                    }))
                    .child(label),
            );
        }
        card = card.child(
            div()
                .id("feedback-close")
                .flex_none()
                .size(px(24.0))
                .rounded(px(6.0))
                .flex()
                .items_center()
                .justify_center()
                .cursor_pointer()
                .hover(move |style| style.bg(theme.hover))
                .on_click(cx.listener(|this, _event: &ClickEvent, _window, cx| {
                    this.dismiss_feedback(cx);
                }))
                .child(mono_icon("close", 11.0, theme.muted)),
        );
        div()
            .absolute()
            .left(px(12.0))
            .right(px(12.0))
            .bottom(px(12.0))
            .flex()
            .justify_center()
            .child(card)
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
                            .text_size(px(12.0 * scale))
                            .text_color(theme.text2)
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
                            .block_mouse_except_scroll()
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
                            .block_mouse_except_scroll()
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
                            .block_mouse_except_scroll()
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

    /// 空态与搜索中状态：只保留插画、简洁标题和主次操作，不再堆放说明段与小字提示。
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
                .text_size(px(12.5 * scale))
                .text_color(theme.muted)
                .child("搜索中…")
                .into_any_element();
        }
        let query = self.controller.query().trim().to_owned();
        let (title, primary, secondary) = match kind {
            EmptyKind::NoResults => (
                format!("没有找到“{query}”"),
                (EmptyAction::SearchMarket(query), "在插件中心搜索"),
                Some((EmptyAction::ClearQuery, "清除搜索")),
            ),
            EmptyKind::NoContextMatch => (
                "没有可用的处理工具".to_owned(),
                (EmptyAction::OpenCenter, "打开插件中心"),
                Some((EmptyAction::RemoveContext, "移除内容")),
            ),
            EmptyKind::HomeEmpty => (
                "还没有内容".to_owned(),
                (EmptyAction::OpenSettings, "打开设置"),
                Some((EmptyAction::OpenCenter, "插件中心")),
            ),
            EmptyKind::SearchPending => unreachable!(),
        };
        div()
            .flex_none()
            .h(px(height))
            .w_full()
            .flex()
            .flex_col()
            .items_center()
            .justify_center()
            .child(
                img(ImageSource::Image(cached_empty_art(
                    theme.kind == ThemeKind::Dark,
                )))
                .w(px(118.0))
                .h(px(92.0))
                .mb(px(4.0)),
            )
            .child(
                div()
                    .mt(px(4.0))
                    .font(ui_font(600.0))
                    .text_size(px(15.0 * scale))
                    .text_color(theme.text)
                    .child(title),
            )
            .child(
                div()
                    .mt(px(18.0))
                    .flex()
                    .items_center()
                    .gap(px(8.0))
                    .child(empty_action_button(primary, true, theme, cx))
                    .children(secondary.map(|(action, label)| {
                        empty_action_button((action, label), false, theme, cx)
                    })),
            )
            .into_any_element()
    }

    /// 全窗透明遮罩：点击任意菜单外区域关闭菜单并把焦点还给输入框。
    fn build_menu_backdrop(&self, _theme: ThemePalette, cx: &mut Context<Self>) -> AnyElement {
        div()
            .id("runba-menu-backdrop")
            .block_mouse_except_scroll()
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

    /// 绘制“全部”管理栏的紧凑按钮；尺寸与管理栏几何常量一致，禁用项保留位置。
    fn build_pinned_manage_button(
        &self,
        button: PinnedManageButton,
        theme: ThemePalette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let scale = self.controller.font_scale();
        let width = match button.action {
            PinnedManageAction::MoveUp
            | PinnedManageAction::MoveDown
            | PinnedManageAction::MoveLeft
            | PinnedManageAction::MoveRight => PINNED_MOVE_BUTTON_WIDTH,
            PinnedManageAction::SetAlias => PINNED_ALIAS_BUTTON_WIDTH,
            PinnedManageAction::SetShortcut => PINNED_SHORTCUT_BUTTON_WIDTH,
            PinnedManageAction::Unpin => PINNED_UNPIN_BUTTON_WIDTH,
        };
        let action_key = match button.action {
            PinnedManageAction::MoveUp => "move-up",
            PinnedManageAction::MoveDown => "move-down",
            PinnedManageAction::MoveLeft => "move-left",
            PinnedManageAction::MoveRight => "move-right",
            PinnedManageAction::SetAlias => "alias",
            PinnedManageAction::SetShortcut => "shortcut",
            PinnedManageAction::Unpin => "unpin",
        };
        let is_move = matches!(
            button.action,
            PinnedManageAction::MoveUp
                | PinnedManageAction::MoveDown
                | PinnedManageAction::MoveLeft
                | PinnedManageAction::MoveRight
        );
        let action = button.action;
        let enabled = button.enabled;
        let mut el = div()
            .id(SharedString::from(format!("pinned-manage-{action_key}")))
            .flex_none()
            .w(px(width))
            .h(px(24.0))
            .rounded(px(5.0))
            .flex()
            .items_center()
            .justify_center()
            .font(ui_font(if is_move { 560.0 } else { 500.0 }))
            .text_size(px(if is_move { 12.5 } else { 10.5 } * scale))
            .text_color(if enabled { theme.muted } else { theme.faint })
            .child(button.label);
        if enabled {
            el = el
                .block_mouse_except_scroll()
                .cursor_pointer()
                .hover(move |style| style.bg(theme.hover).text_color(theme.text))
                .on_click(cx.listener(move |this, _event: &ClickEvent, window, cx| {
                    window.focus(&this.focus_handle, cx);
                    this.controller.activate_pinned_manage(action);
                    this.finish(cx);
                }));
        } else {
            el = el.opacity(0.38);
        }
        el.into_any_element()
    }

    /// 内联别名编辑浮层遮罩：点击外部只取消草稿并把焦点留在启动器窗口。
    fn build_alias_backdrop(&self, _theme: ThemePalette, cx: &mut Context<Self>) -> AnyElement {
        div()
            .id("runba-alias-backdrop")
            .block_mouse_except_scroll()
            .absolute()
            .top(px(0.0))
            .left(px(0.0))
            .right(px(0.0))
            .bottom(px(0.0))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _event: &MouseDownEvent, window, cx| {
                    this.controller.cancel_alias_editor();
                    window.focus(&this.focus_handle, cx);
                    this.finish(cx);
                }),
            )
            .into_any_element()
    }

    /// 内联别名编辑浮层：标题、单行输入、必要的就地错误与保存/取消入口。
    ///
    /// 正常态不再显示“回车保存 · Esc 取消 · 留空清除”等常驻小字；只有真实校验错误
    /// 才在输入框下方出现一行可读的错误提示，保持低干扰。
    fn build_alias_editor(
        &self,
        editor: &AliasEditorState,
        theme: ThemePalette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let scale = self.controller.font_scale();
        let placement = editor.placement;
        let title = format!("设置别名 · {}", editor.item_title);
        let error_message = editor.error.clone();
        let is_error = error_message.is_some();
        let save_button = div()
            .id("alias-editor-save")
            .h(px(22.0))
            .px(px(8.0))
            .rounded(px(5.0))
            .bg(theme.accent_soft)
            .flex()
            .items_center()
            .cursor_pointer()
            .font(ui_font(550.0))
            .text_size(px(10.5 * scale))
            .text_color(theme.accent)
            .hover(move |style| style.bg(theme.hover))
            .on_click(cx.listener(|this, _event: &ClickEvent, window, cx| {
                window.focus(&this.focus_handle, cx);
                this.controller.submit_alias_editor();
                this.finish(cx);
            }))
            .child("保存");
        let cancel_button = div()
            .id("alias-editor-cancel")
            .size(px(22.0))
            .rounded(px(5.0))
            .flex()
            .items_center()
            .justify_center()
            .cursor_pointer()
            .hover(move |style| style.bg(theme.hover))
            .on_click(cx.listener(|this, _event: &ClickEvent, window, cx| {
                this.controller.cancel_alias_editor();
                window.focus(&this.focus_handle, cx);
                this.finish(cx);
            }))
            .child(mono_icon("close", 10.0, theme.muted));
        div()
            .id("runba-alias-editor")
            .occlude()
            .absolute()
            .left(px(placement.left))
            .top(px(placement.top))
            .w(px(placement.width))
            .h(px(placement.height))
            .p(px(10.0))
            .rounded(px(11.0))
            .border_1()
            .border_color(if is_error {
                theme.danger_border
            } else {
                theme.line_strong
            })
            .bg(theme.popover)
            .shadow(vec![
                BoxShadow::new(px(0.0), px(18.0), rgba(0x000000CC).into())
                    .blur_radius(px(48.0))
                    .spread_radius(px(-16.0)),
                BoxShadow::new(px(0.0), px(2.0), rgba(0x00000059).into()).blur_radius(px(8.0)),
            ])
            .flex()
            .flex_col()
            .justify_center()
            .gap(px(8.0))
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(8.0))
                    .child(
                        div()
                            .min_w(px(0.0))
                            .flex_1()
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .text_ellipsis()
                            .font(ui_font(600.0))
                            .text_size(px(12.0 * scale))
                            .text_color(theme.text)
                            .child(title),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_none()
                            .items_center()
                            .gap(px(4.0))
                            .child(save_button)
                            .child(cancel_button),
                    ),
            )
            .child(
                div()
                    .h(px(34.0))
                    .w_full()
                    .rounded(px(8.0))
                    .border_1()
                    .border_color(if is_error {
                        theme.danger_border
                    } else {
                        theme.accent_line
                    })
                    .bg(theme.card)
                    .px(px(10.0))
                    .child(self.build_alias_input_canvas(editor, theme, cx)),
            )
            .children(error_message.map(|message| {
                div()
                    .flex_none()
                    .flex()
                    .items_center()
                    .gap(px(6.0))
                    .font(ui_font(450.0))
                    .text_size(px(10.5 * scale))
                    .text_color(theme.danger)
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .text_ellipsis()
                    .child(mono_icon("warning", 13.0, theme.danger))
                    .child(message)
                    .into_any_element()
            }))
            .into_any_element()
    }

    /// 内联别名输入画布：独立绘制选区/组合区/光标，并与主查询共用主题字体风格。
    fn build_alias_input_canvas(
        &self,
        editor: &AliasEditorState,
        theme: ThemePalette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let entity = cx.entity();
        let focus = self.focus_handle.clone();
        let metrics = self.field_metrics.clone();
        let scale = self.controller.font_scale();
        let text = editor.input.text().to_owned();
        let selection = editor.input.selection();
        let marked = editor.input.marked();
        canvas(
            |_bounds, _window, _cx| {},
            move |bounds, _prepaint, window, cx| {
                window.handle_input(
                    &focus,
                    gpui_kit::ElementInputHandler::new(bounds, entity.clone()),
                    cx,
                );
                let focused = focus.is_focused(window);
                let font_size = px(13.0 * scale);
                let line_height = px(18.0 * scale);
                let available = bounds.size.width.as_f32().max(24.0);
                let text_top = ((bounds.size.height.as_f32() - 18.0) / 2.0).max(0.0);
                if text.is_empty() {
                    let placeholder = "输入别名…";
                    let runs = [TextRun {
                        len: placeholder.len(),
                        font: ui_font(450.0),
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
                        y: text_top + 2.0 * scale,
                        height: 18.0 * scale,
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
                        font: ui_font(450.0),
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
                        font: ui_font(450.0),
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
                let caret_byte = floor_char_boundary(&text, sel_end.min(safe_len));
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
                        point(caret_x, bounds.origin.y + px(text_top + 2.0 * scale)),
                        size(px(2.0), px(18.0 * scale)),
                    );
                    window.paint_quad(fill(caret_bounds, theme.accent).corner_radii(px(1.0)));
                }
                *metrics.borrow_mut() = FieldMetrics {
                    caret_x: caret_raw - scroll_x,
                    y: text_top + 2.0 * scale,
                    height: 18.0 * scale,
                    origin_x: bounds.origin.x.as_f32(),
                    available,
                };
            },
        )
        .size_full()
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
        .block_mouse_except_scroll()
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

/// 绘制条目图标：内嵌原型资产保持 46px 瓦片尺寸；宿主提供的真实应用 PNG
/// 在 46px 占位内按 38px 可见尺寸居中、保留透明与比例，不额外包裹底色或圆角裁切。
fn render_item_icon(icon: &crate::model::IconSpec) -> AnyElement {
    match icon {
        crate::model::IconSpec::Named(name) => img(ImageSource::Image(cached_icon_image(name)))
            .w(px(ICON_BOX))
            .h(px(ICON_BOX))
            .flex_none()
            .into_any_element(),
        crate::model::IconSpec::Png(bytes) => div()
            .w(px(ICON_BOX))
            .h(px(ICON_BOX))
            .flex()
            .items_center()
            .justify_center()
            .flex_none()
            .child(
                img(ImageSource::Image(custom_png_image(bytes)))
                    .object_fit(ObjectFit::Contain)
                    .w(px(ICON_VISIBLE))
                    .h(px(ICON_VISIBLE))
                    .flex_none(),
            )
            .into_any_element(),
    }
}

/// 即时结果行左侧 38px 图标：内嵌资产沿用原瓦片尺寸，真实应用 PNG 按比例
/// 绘制在 38px 容器内，不叠加额外底色包裹。
fn render_item_icon_tile(icon: &crate::model::IconSpec) -> AnyElement {
    match icon {
        crate::model::IconSpec::Named(name) => img(ImageSource::Image(cached_icon_image(name)))
            .w(px(44.0))
            .h(px(44.0))
            .flex_none()
            .into_any_element(),
        crate::model::IconSpec::Png(bytes) => div()
            .w(px(ICON_VISIBLE))
            .h(px(ICON_VISIBLE))
            .flex()
            .items_center()
            .justify_center()
            .flex_none()
            .child(
                img(ImageSource::Image(custom_png_image(bytes)))
                    .object_fit(ObjectFit::Contain)
                    .w(px(ICON_VISIBLE))
                    .h(px(ICON_VISIBLE))
                    .flex_none(),
            )
            .into_any_element(),
    }
}

/// 构建网格标题元素：`line_clamp` 只限制行数，必须同时设置 `text_ellipsis` 才会在
/// 第二行按容器宽度截断并追加省略号；否则剩余尾行会居中溢出并被左右裁掉。
fn cell_title_element(
    text: StyledText,
    has_alias: bool,
    scale: f32,
    name_color: Hsla,
) -> AnyElement {
    div()
        .w_full()
        .min_w(px(0.0))
        .line_clamp(if has_alias { 1 } else { 2 })
        .text_ellipsis()
        .text_align(TextAlign::Center)
        .font(ui_font(450.0))
        .text_size(px(13.0 * scale))
        .line_height(px(16.0 * scale))
        .text_color(name_color)
        .child(text)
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

/// 生成别名行的文本 run：别名命中用暖橙，其余用低对比度辅助色，保持紧凑层级。
fn cell_alias_runs(
    alias: &str,
    highlights: &[crate::model::TextHighlight],
    theme: ThemePalette,
    selected: bool,
) -> Vec<TextRun> {
    let base_color = if selected { theme.text2 } else { theme.muted };
    let mut byte_ranges: Vec<Range<usize>> = highlights
        .iter()
        .filter_map(|highlight| highlight.byte_range(alias))
        .collect();
    byte_ranges.sort_by_key(|range| range.start);
    let mut runs = Vec::new();
    let mut cursor = 0usize;
    for range in byte_ranges {
        if range.start < cursor || range.end > alias.len() {
            continue;
        }
        if range.start > cursor {
            runs.push(TextRun {
                len: range.start - cursor,
                font: ui_font(500.0),
                color: base_color,
                background_color: None,
                underline: None,
                strikethrough: None,
            });
        }
        runs.push(TextRun {
            len: range.end - range.start,
            font: ui_font(600.0),
            color: theme.match_color,
            background_color: None,
            underline: None,
            strikethrough: None,
        });
        cursor = range.end;
    }
    if cursor < alias.len() || runs.is_empty() {
        runs.push(TextRun {
            len: alias.len().saturating_sub(cursor),
            font: ui_font(500.0),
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::TextHighlight;
    use crate::theme::ThemeKind;
    use gpui_kit::{TestApp, TextLayout};
    use std::cell::RefCell;
    use std::rc::Rc;

    /// 与网格单元实际标题相同的渲染探针：保留 StyledText 布局引用，待测试帧
    /// 测量后检查软换行文本是否按宽度截断并带省略号。
    struct TitleProbe {
        title: String,
        highlights: Vec<TextHighlight>,
        layout: Rc<RefCell<Option<TextLayout>>>,
    }

    impl Render for TitleProbe {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            let theme = ThemePalette::for_kind(ThemeKind::Dark);
            let runs = cell_title_runs(&self.title, &self.highlights, theme, true);
            let styled = StyledText::new(self.title.clone()).with_runs(runs);
            *self.layout.borrow_mut() = Some(styled.layout().clone());
            div()
                .w(px(85.0))
                .child(cell_title_element(styled, false, 1.0, theme.text))
        }
    }

    /// 长英文网格标题两行渲染回归：第一行从开头清晰显示，第二行必须按宽度带
    /// 省略号而不是把剩余整行居中溢出后被左右裁掉；两行都不超过单元格宽度。
    #[test]
    fn long_cell_title_wraps_two_lines_with_ellipsis_and_keeps_highlight() {
        let title = "Openbox Configuration Manager (Ubuntu-22.04)".to_owned();
        let highlights = vec![TextHighlight::new(8, 13)];
        let layout = Rc::new(RefCell::new(None));
        let mut app = TestApp::new();
        let mut window = app.open_window(|_, _| TitleProbe {
            title: title.clone(),
            highlights: highlights.clone(),
            layout: layout.clone(),
        });
        window.draw();
        let measured = layout.borrow().clone().expect("标题已完成布局");
        let wrapped = measured.wrapped_text();
        let lines: Vec<&str> = wrapped.split('\n').collect();
        assert_eq!(lines.len(), 2, "长标题应换为两行：{wrapped:?}");
        assert!(
            lines[0].starts_with("Openbox"),
            "第一行必须从开头清晰显示：{lines:?}"
        );
        assert!(
            !lines[0].starts_with('…') && wrapped.ends_with('…'),
            "截断只能追加在第二行末尾：{lines:?}"
        );
        // Noop 测试文本系统 ASCII 字符宽 13px * 0.6 = 7.8px，85px 宽最多容纳 10 个字符；
        // 旧实现第二行会保留超长剩余字符串（>10 字符）并被左右裁切。
        for line in &lines {
            assert!(
                line.chars().count() <= 10,
                "标题行超出 85px 宽度：{line:?} ({wrapped:?})"
            );
        }
        assert!(
            wrapped.contains("Config") || wrapped.contains("Confi"),
            "第二行应继续显示开头可容纳字符：{wrapped:?}"
        );
        // 高亮 run 仍覆盖原始字节范围并保留命中色，截断由 GPUI 在保留 run 基础上完成。
        let theme = ThemePalette::for_kind(ThemeKind::Dark);
        let runs = cell_title_runs(&title, &highlights, theme, true);
        assert_eq!(runs.iter().map(|run| run.len).sum::<usize>(), title.len());
        let highlight_run = runs
            .iter()
            .find(|run| run.len == 13 && run.color == theme.match_color)
            .expect("命中字符应保留独立暖橙 run");
        assert_eq!(highlight_run.len, "Configuration".len());
    }

    /// 带别名时标题限制为单行，省略号同样由 text_ellipsis 触发，不能只裁切
    /// 行数而保留超宽文本。
    #[test]
    fn aliased_cell_title_clamps_to_single_ellipsized_line() {
        let layout = Rc::new(RefCell::new(None));
        let mut app = TestApp::new();
        let mut window = app.open_window(|_, _| AliasTitleProbe {
            layout: layout.clone(),
        });
        window.draw();
        let measured = window
            .read(|view, _| view.layout.borrow().clone())
            .expect("别名标题已测量");
        let wrapped = measured.wrapped_text();
        assert!(!wrapped.contains('\n'), "别名标题只能一行：{wrapped:?}");
        assert!(wrapped.ends_with('…'), "单行超宽必须省略号：{wrapped:?}");
        assert!(wrapped.chars().count() <= 10, "单行超宽被裁切：{wrapped:?}");
    }

    struct AliasTitleProbe {
        layout: Rc<RefCell<Option<TextLayout>>>,
    }

    impl Render for AliasTitleProbe {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            let theme = ThemePalette::for_kind(ThemeKind::Dark);
            let text =
                StyledText::new("VLC media player - reset preferences and cache files".to_owned());
            *self.layout.borrow_mut() = Some(text.layout().clone());
            div()
                .w(px(85.0))
                .child(cell_title_element(text, true, 1.0, theme.text))
        }
    }
}
