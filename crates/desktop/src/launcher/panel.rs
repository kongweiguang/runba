// @author kongweiguang

//! 桌面嵌入式 NSH 面板宿主：复用 `runba-nsh-runtime` 的实例、策略与受控宿主通道，
//! 直接持有真实 `nsh-platform-gpui::AppView`，并在主线程渲染到启动器窗口。
//!
//! 不复制插件协议或权限逻辑：实例创建、入口校验、逐次 host.call 与生命周期停止
//! 都走同一个 `NshRuntime`；这里负责 GPUI 实体创建、错误恢复入口、主题/焦点与停止，
//! 使插件面板能安全嵌入启动器或转移到独立可缩放窗口，并在返回时保留原查询、选中
//! 与滚动状态。独立窗口复用同一 `PanelHost` 实体，避免重新创建实例丢失面板内输入。

use std::collections::{BTreeMap, VecDeque};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use gpui_kit::{
    AnyElement, AppContext as _, AsyncApp, Bounds, ClickEvent, Context, Entity,
    EntityInputHandler as _, Focusable as _, InteractiveElement, IntoElement, KeyDownEvent,
    ParentElement, Pixels, Render, StatefulInteractiveElement, Styled, Window,
    WindowBackgroundAppearance, WindowBounds, WindowHandle, WindowKind, WindowOptions, div, px,
    rgba, size, svg,
};
use nsh_engine::{App, Bundle, StorageBackend, StorageChange};
use nsh_platform_gpui::{AppError, AppOptions, AppView, Appearance};
use runba_launcher_view::icons::mono_svg;
use runba_launcher_view::theme::{ThemeKind, ThemePalette, ui_font};
use runba_nsh_runtime::{
    NshLaunch, NshRuntime, NshSession, NshStopReason, PanelActionKind, build_policy,
};
use runba_plugin_manager::RuntimeDescriptor;

/// 面板顶栏高度，与 `runba-launcher-view` 的嵌入式顶栏保持一致。
pub const DETACHED_PANEL_TOPBAR_HEIGHT: f32 = 48.0;

/// 面板错误操作按钮的固定布局；绘制与私有桌面真实点击验收共用同一坐标。
pub const PANEL_ERROR_ACTION_TOP: f32 = 132.0;
pub const PANEL_ERROR_ACTION_LEFT: f32 = 24.0;
pub const PANEL_ERROR_BUTTON_WIDTH: f32 = 132.0;
pub const PANEL_ERROR_BUTTON_HEIGHT: f32 = 34.0;
pub const PANEL_ERROR_BUTTON_GAP: f32 = 8.0;

/// 面板错误操作按钮；顺序与绘制顺序一致，也供验收按同一几何点击。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PanelErrorAction {
    Retry,
    Reload,
    Diagnostics,
    Disable,
}

impl PanelErrorAction {
    /// 固定顺序列表；错误页与验收共用，避免新增按钮后坐标漂移。
    pub fn all() -> [Self; 4] {
        [Self::Retry, Self::Reload, Self::Diagnostics, Self::Disable]
    }

    /// 按钮 ID；GPUI 命中区域与窗口坐标验收都按同一稳定标签定位。
    pub fn button_id(self) -> &'static str {
        match self {
            Self::Retry => "runba-panel-error-retry",
            Self::Reload => "runba-panel-error-reload",
            Self::Diagnostics => "runba-panel-error-diagnostics",
            Self::Disable => "runba-panel-error-disable",
        }
    }

    /// 双语按钮文案；不依赖额外语言状态，宿主错误页始终可直接理解。
    pub fn label(self) -> &'static str {
        match self {
            Self::Retry => "重试 / Retry",
            Self::Reload => "重新加载 / Reload",
            Self::Diagnostics => "诊断 / Diagnostics",
            Self::Disable => "禁用插件 / Disable",
        }
    }
}

/// 面板向主线程 runtime 提出的宿主动作。
///
/// 重试/重新加载需要重新解析当前授权描述符；禁用插件需要后台调用插件中心；
/// Hide/Detach 来自 NSH `window.hide`/`window.detach` 的面板动作队列。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PanelHostAction {
    Retry,
    Reload,
    Disable,
    Hide,
    Detach,
}

/// 面板失败阶段；用于错误页文案、诊断与安全模式阈值判断，不参与权限决策。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PanelFailureStage {
    Open,
    Load,
    Reload,
    Stopped,
    SafeMode,
    Disable,
}

impl PanelFailureStage {
    /// 稳定的诊断阶段名称，附在错误消息前避免把停止误报成加载失败。
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Open => "open",
            Self::Load => "load",
            Self::Reload => "reload",
            Self::Stopped => "stopped",
            Self::SafeMode => "safe-mode",
            Self::Disable => "disable",
        }
    }
}

/// 面板错误快照；用户可据操作按钮恢复，诊断区展示脱敏后的实例信息。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PanelFailure {
    pub stage: PanelFailureStage,
    pub message: String,
}

/// 仅存在于面板生命周期的原生 NSH 存储占位：拒绝落盘，持久化只能走受控 host.call。
struct PanelEphemeralStorage;

impl StorageBackend for PanelEphemeralStorage {
    /// 每次面板加载都从空状态开始，不读取正式数据目录里的原生存储文档。
    fn load(&self) -> Result<BTreeMap<String, String>, String> {
        Ok(BTreeMap::new())
    }

    /// 拒绝原生存储写入，避免绕过 P03 `storage` 权限与宿主审计。
    fn write(&self, _change: StorageChange) -> Result<(), String> {
        Err("原生 nsh/storage 不持久化；请使用受控 host.call 的 storage 权限".to_owned())
    }
}

/// 面板打开参数；只包含宿主主题，不把查询/输入内容混入渲染配置。
#[derive(Clone)]
pub struct PanelOpenOptions {
    pub appearance: Appearance,
}

impl Default for PanelOpenOptions {
    /// 默认亮色；实际打开时由启动器当前主题显式覆盖。
    fn default() -> Self {
        Self {
            appearance: Appearance::Light,
        }
    }
}

/// 描述符不可用时的面板上下文；集中承载错误页所需的关闭参数，避免函数参数过多。
///
/// 该结构只描述无法创建实例的错误页，不伪造 `NshSession`/token，也不放宽任何
/// 权限或 epoch 校验；调用方仍保留重试与禁用入口。
pub struct PanelUnavailable {
    pub runtime: Option<NshRuntime>,
    pub plugin_id: String,
    pub command_id: String,
    pub launch: NshLaunch,
    pub options: PanelOpenOptions,
    pub message: String,
}

/// 可嵌入启动器或独立窗口的真实 NSH 面板实体。
pub struct PanelHost {
    runtime: Option<NshRuntime>,
    descriptor: Option<RuntimeDescriptor>,
    launch: Option<NshLaunch>,
    session: Option<NshSession>,
    app: Option<Entity<AppView>>,
    appearance: Appearance,
    plugin_id: String,
    command_id: String,
    error: Option<PanelFailure>,
    failures: u32,
    diagnostics_visible: bool,
    pending_actions: VecDeque<PanelHostAction>,
    shared_error: Arc<Mutex<Option<String>>>,
    poll_started: bool,
    last_stop_reason: Option<String>,
    /// 由 command.invoke 打开时绑定的祖先调用链；重试/重建后由 runtime 重新绑定新实例。
    invocation_chain: Option<Vec<String>>,
}

impl PanelHost {
    /// 创建尚未打开的空面板实体；随后由主线程调用 `open` 完成真实实例创建。
    ///
    /// 两段式构造让 `open_instance`/磁盘入口失败可以显示可恢复错误页而不是在
    /// `cx.new` 构造闭包中 panic，返回启动器后可继续重试或修复插件。
    pub fn new(_cx: &mut Context<Self>) -> Self {
        Self {
            runtime: None,
            descriptor: None,
            launch: None,
            session: None,
            app: None,
            appearance: Appearance::Light,
            plugin_id: String::new(),
            command_id: String::new(),
            error: None,
            failures: 0,
            diagnostics_visible: false,
            pending_actions: VecDeque::new(),
            shared_error: Arc::new(Mutex::new(None)),
            poll_started: false,
            last_stop_reason: None,
            invocation_chain: None,
        }
    }

    /// 在给定窗口内创建 NSH 实例与 AppView；失败保留错误状态供面板直接展示。
    ///
    /// 即使实例创建失败也会保存运行时与描述符，让同一错误页可执行重试/诊断/禁用；
    /// 返回值仍为 Err 以便调用方在需要时记录反馈，但实体本身已可渲染。
    pub fn open(
        &mut self,
        runtime: NshRuntime,
        descriptor: RuntimeDescriptor,
        launch: NshLaunch,
        options: PanelOpenOptions,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        self.runtime = Some(runtime);
        self.descriptor = Some(descriptor.clone());
        self.launch = Some(launch.clone());
        self.plugin_id = descriptor.plugin_id.clone();
        self.command_id = launch.command_id.clone();
        self.appearance = options.appearance;
        self.open_live(window, cx)
    }

    /// 描述符解析失败时设置错误面板上下文，让用户看到插件不可用并保留禁用入口。
    ///
    /// 该路径没有真实 NSH 实例，重试会由 runtime 重新解析描述符；只保存必要元数据，
    /// 不伪造 session/token 或成功回执。
    pub fn mark_unavailable(&mut self, unavailable: PanelUnavailable, cx: &mut Context<Self>) {
        let PanelUnavailable {
            runtime,
            plugin_id,
            command_id,
            launch,
            options,
            message,
        } = unavailable;
        self.runtime = runtime;
        self.descriptor = None;
        self.plugin_id = plugin_id;
        self.command_id = command_id;
        self.launch = Some(launch);
        self.appearance = options.appearance;
        self.error = Some(PanelFailure {
            stage: PanelFailureStage::Open,
            message,
        });
        self.failures = self.failures.saturating_add(1);
        cx.notify();
    }

    /// 用重新解析的描述符与当前运行时重试打开：先释放旧实例，再加载磁盘入口。
    ///
    /// 旧 HostChannel 必须先停止并移除，避免迟到回调写入新一轮 `shared_error`；
    /// 成功后失败计数清零并退出安全模式，失败则按阈值进入 SafeMode。
    pub fn retry_open(
        &mut self,
        runtime: NshRuntime,
        descriptor: RuntimeDescriptor,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        self.release_live(cx);
        self.runtime = Some(runtime);
        self.descriptor = Some(descriptor.clone());
        self.plugin_id = descriptor.plugin_id.clone();
        if self
            .descriptor
            .as_ref()
            .is_some_and(|current| current.plugin_id == descriptor.plugin_id)
            && let Some(launch) = &self.launch
            && launch.command_id.is_empty()
        {
            self.command_id = descriptor
                .manifest
                .commands
                .first()
                .map(|command| command.id.as_str().to_owned())
                .unwrap_or_default();
        }
        self.open_live(window, cx)
    }

    /// 在已有 AppView 上重新读取磁盘入口；仅在实例仍存活时可用。
    ///
    /// 复用原 `shared_error` 槽位，确保 `AppView::on_app_error` 闭包仍把新错误写回当前
    /// 面板；读盘失败会进入错误页并由用户选择重试或禁用，不静默保留旧界面。
    pub fn reload(&mut self, cx: &mut Context<Self>) -> Result<(), String> {
        let Some(runtime) = &self.runtime else {
            return Err("面板运行时尚未就绪".to_owned());
        };
        let Some(descriptor) = &self.descriptor else {
            return Err("面板描述符不可用".to_owned());
        };
        let Some(app) = &self.app else {
            return Err("面板没有可重新加载的视图".to_owned());
        };
        if self.failure_stage() == Some(PanelFailureStage::SafeMode) {
            return Err("安全模式下请先重试重新创建实例".to_owned());
        }
        let source = match runtime.read_entry_source(descriptor) {
            Ok(source) => source,
            Err(error) => {
                let message = format!("{}（{}）", error.message(), error.code());
                self.record_failure(PanelFailureStage::Reload, message.clone(), cx);
                return Err(message);
            }
        };
        let plugin_id = self.plugin_id.clone();
        app.update(cx, |view, cx| {
            view.load(App::Js(
                Bundle::source(source)
                    .with_app_id(Some(&plugin_id))
                    .with_policy(build_policy()),
            ));
            cx.notify();
        });
        if let Ok(mut slot) = self.shared_error.lock() {
            *slot = None;
        }
        self.error = None;
        self.failures = 0;
        self.last_stop_reason = None;
        cx.notify();
        Ok(())
    }

    /// 当前面板是否适合直接转移实体到独立窗口（保留全部已输入数据）。
    ///
    /// 只有真实存活实例且没有进行中的 IME 组合时才原地转移；错误、已停止或组合输入
    /// 期间转移可能把半成品输入/旧窗口焦点带到新窗口，改由宿主显示提示与选择。
    pub fn can_transfer_in_place(&self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        self.error.is_none()
            && self.app.is_some()
            && self.session.as_ref().is_some_and(|session| {
                self.runtime
                    .as_ref()
                    .and_then(|runtime| runtime.instance_status(&session.token.instance_id))
                    .is_some_and(|(status, _)| status.is_live())
            })
            && !self.has_ime_composition(window, cx)
    }

    /// 当前 AppView 是否可原地重新加载磁盘入口。
    pub fn can_reload(&self) -> bool {
        self.error
            .as_ref()
            .is_none_or(|failure| failure.stage != PanelFailureStage::SafeMode)
            && self.app.is_some()
            && self.session.as_ref().is_some_and(|session| {
                self.runtime
                    .as_ref()
                    .and_then(|runtime| runtime.instance_status(&session.token.instance_id))
                    .is_some_and(|(status, _)| status.is_live())
            })
    }

    /// 执行一次真实实例创建与 AppView 构造；失败时保留可操作错误页。
    fn open_live(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Result<(), String> {
        let Some(runtime) = self.runtime.clone() else {
            let message = "面板运行时尚未就绪".to_owned();
            self.record_failure(PanelFailureStage::Open, message.clone(), cx);
            return Err(message);
        };
        let Some(descriptor) = self.descriptor.clone() else {
            let message = "插件描述符不可用（可能已禁用、卸载或撤销权限）".to_owned();
            self.record_failure(PanelFailureStage::Open, message.clone(), cx);
            return Err(message);
        };
        let Some(launch) = self.launch.clone() else {
            let message = "面板命令上下文缺失".to_owned();
            self.record_failure(PanelFailureStage::Open, message.clone(), cx);
            return Err(message);
        };
        self.plugin_id = descriptor.plugin_id.clone();
        self.command_id = launch.command_id.clone();
        let session = match runtime.open_instance(&descriptor, &launch) {
            Ok(session) => session,
            Err(error) => {
                let message = format!("{}（{}）", error.message(), error.code());
                self.record_failure(PanelFailureStage::Open, message.clone(), cx);
                return Err(message);
            }
        };
        let appearance = self.appearance;
        let shared_error = Arc::new(Mutex::new(None));
        let error_slot = Arc::clone(&shared_error);
        let app_options = AppOptions {
            app_id: descriptor.plugin_id.clone(),
            title: format!("{} · Runba", descriptor.plugin_name),
            inline_root: true,
            background: true,
            host: session.channel.clone(),
            data_dir: Some(session.nsh_data_dir.clone()),
            cache: nsh_engine::CacheOptions::off(),
            storage: Some(Arc::new(PanelEphemeralStorage)),
            limits: runtime.nsh_limits(),
            // 插件自身声明不覆盖宿主主题，亮暗通过宿主外观通道切换。
            appearance: Appearance::System,
            ..AppOptions::default()
        };
        let source = session.source.clone();
        let plugin_id = descriptor.plugin_id.clone();
        let app = cx.new(|app_cx| {
            let view = AppView::new(app_options, window, app_cx);
            view.on_app_error(move |error: &AppError| {
                let message = format!("{:?}: {}", error.kind, error.message);
                if let Ok(mut slot) = error_slot.lock() {
                    *slot = Some(message);
                }
            });
            view.set_appearance(appearance, app_cx);
            view.load(App::Js(
                Bundle::source(source)
                    .with_app_id(Some(&plugin_id))
                    .with_policy(build_policy()),
            ));
            view
        });
        self.descriptor = Some(descriptor);
        self.session = Some(session);
        self.app = Some(app);
        self.error = None;
        self.failures = 0;
        self.diagnostics_visible = false;
        self.last_stop_reason = None;
        self.shared_error = shared_error;
        runtime.set_theme_dark(matches!(appearance, Appearance::Dark));
        self.start_poller(cx);
        cx.notify();
        Ok(())
    }

    /// 把键盘焦点交给当前 AppView；面板失败状态保持宿主返回按钮可用。
    pub fn focus(&self, window: &mut Window, cx: &mut Context<Self>) {
        let _ = self.focus_app(window, cx);
    }

    /// 尝试把焦点交给真实 AppView；返回 false 表示面板尚未就绪或已停止。
    ///
    /// 启动器视图在窗口失焦再激活/重新显示时通过此方法恢复内嵌面板焦点，
    /// 而不是聚焦保留的启动器查询框；没有 AppView 时不伪造焦点目标。
    pub(crate) fn focus_app(&self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let Some(app) = &self.app else {
            return false;
        };
        let handle = app.read(cx).focus_handle(cx);
        window.focus(&handle, cx);
        true
    }

    /// 读取嵌入 AppView 当前真实的 IME 组合状态。
    ///
    /// 面板打开后焦点在内嵌插件的输入框里，启动器保留的查询框 controller
    /// 不会收到组合；这里直接查询 AppView 的 EntityInputHandler 标记区，
    /// 让宿主捕获阶段据此决定 Esc 交给输入法还是关闭面板。
    pub(crate) fn has_ime_composition(&self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let Some(app) = &self.app else {
            return false;
        };
        app.update(cx, |view, cx| view.marked_text_range(window, cx).is_some())
    }

    /// 同步宿主亮暗外观，并更新同一实例的 `theme.current` 与主题事件。
    pub fn set_appearance(&mut self, appearance: Appearance, cx: &mut Context<Self>) {
        self.appearance = appearance;
        if let Some(app) = &self.app {
            app.update(cx, |view, cx| view.set_appearance(appearance, cx));
        }
        if let Some(runtime) = &self.runtime {
            runtime.set_theme_dark(matches!(appearance, Appearance::Dark));
        }
        cx.notify();
    }

    /// 停止当前 AppView 与核心实例；面板关闭/退出时调用，旧实例回调随之被拒绝。
    pub fn stop(&mut self, cx: &mut Context<Self>) {
        if let Some(app) = self.app.take() {
            app.update(cx, |view, cx| {
                view.stop();
                cx.notify();
            });
        }
        if let (Some(runtime), Some(session)) = (&self.runtime, &self.session) {
            runtime.mark_hidden(&session.token.instance_id);
            runtime.stop_instance(&session.token.instance_id, NshStopReason::Manual);
            runtime.release_instance(&session.token.instance_id);
        }
        self.pending_actions.clear();
        self.invocation_chain = None;
    }

    /// 释放旧实例与 AppView 但保留元数据，供重试/切换描述符前清理旧回调通道。
    ///
    /// 不清 `invocation_chain`：重试失败时还需把祖先链留给下一次重开绑定。
    fn release_live(&mut self, cx: &mut Context<Self>) {
        if let Some(app) = self.app.take() {
            app.update(cx, |view, cx| {
                view.stop();
                cx.notify();
            });
        }
        if let (Some(runtime), Some(session)) = (&self.runtime, &self.session) {
            runtime.stop_instance(&session.token.instance_id, NshStopReason::Manual);
            runtime.release_instance(&session.token.instance_id);
        }
        self.session = None;
        self.pending_actions.clear();
    }

    /// 取走一个待 runtime 处理的宿主动作；按钮点击与 NSH 面板动作共用有界队列。
    pub fn take_pending_action(&mut self) -> Option<PanelHostAction> {
        self.pending_actions.pop_front()
    }

    /// 清空尚未处理的宿主动作；关闭/停用面板时避免迟到点击触发旧实例重建。
    pub fn clear_pending_actions(&mut self) {
        self.pending_actions.clear();
    }

    /// 由 runtime 写入外部操作失败（描述符重解析失败、禁用失败等）；保留错误页操作入口。
    pub fn set_failure(
        &mut self,
        stage: PanelFailureStage,
        message: impl Into<String>,
        cx: &mut Context<Self>,
    ) {
        self.error = Some(PanelFailure {
            stage,
            message: message.into(),
        });
        cx.notify();
    }

    /// 由 retry 路径记录一次真实失败并应用安全模式阈值；与 open_live 失败计数一致。
    pub fn record_external_failure(
        &mut self,
        stage: PanelFailureStage,
        message: impl Into<String>,
        cx: &mut Context<Self>,
    ) {
        self.record_failure(stage, message.into(), cx);
    }

    /// 记录一次面板失败并按运行时阈值决定普通失败或安全模式。
    fn record_failure(
        &mut self,
        stage: PanelFailureStage,
        message: String,
        cx: &mut Context<Self>,
    ) {
        self.failures = self.failures.saturating_add(1);
        let threshold = self
            .runtime
            .as_ref()
            .map(|runtime| runtime.config().safe_mode_threshold)
            .unwrap_or(2)
            .max(1);
        let effective_stage = if stage != PanelFailureStage::Stopped && self.failures >= threshold {
            PanelFailureStage::SafeMode
        } else {
            stage
        };
        self.error = Some(PanelFailure {
            stage: effective_stage,
            message,
        });
        cx.notify();
    }

    /// 在错误页切换诊断区，展示插件/命令/实例与停止原因等可核对信息。
    fn toggle_diagnostics(&mut self, cx: &mut Context<Self>) {
        self.diagnostics_visible = !self.diagnostics_visible;
        cx.notify();
    }

    /// 用户点击错误页动作；诊断直接本地切换，其余交给 runtime 主线程处理。
    fn request_error_action(&mut self, action: PanelErrorAction, cx: &mut Context<Self>) {
        match action {
            PanelErrorAction::Diagnostics => self.toggle_diagnostics(cx),
            PanelErrorAction::Retry => {
                self.pending_actions.push_back(PanelHostAction::Retry);
                cx.notify();
            }
            PanelErrorAction::Reload => {
                if self.can_reload() {
                    let _ = self.reload(cx);
                } else {
                    self.pending_actions.push_back(PanelHostAction::Reload);
                }
                cx.notify();
            }
            PanelErrorAction::Disable => {
                self.pending_actions.push_back(PanelHostAction::Disable);
                cx.notify();
            }
        }
    }

    /// 读取最近错误文本；验收用来确认打开失败/实例停止后界面有可见状态。
    pub fn error(&self) -> Option<&str> {
        self.error.as_ref().map(|failure| failure.message.as_str())
    }

    /// 结构化错误阶段；供诊断与验收区分加载失败、停止与安全模式。
    pub fn failure_stage(&self) -> Option<PanelFailureStage> {
        self.error.as_ref().map(|failure| failure.stage)
    }

    /// 连续失败计数；用于验证重试/重新加载恢复与安全模式阈值。
    pub fn failure_count(&self) -> u32 {
        self.failures
    }

    /// 当前诊断区是否展开。
    pub fn diagnostics_visible(&self) -> bool {
        self.diagnostics_visible
    }

    /// 当前失败/诊断可读行；不包含剪贴板或插件输入正文。
    pub fn diagnostics_lines(&self) -> Vec<String> {
        let mut lines = Vec::new();
        lines.push(format!("插件 Plugin: {}", self.plugin_id));
        if let Some(descriptor) = &self.descriptor {
            lines.push(format!(
                "版本 Version: {} ({})",
                descriptor.version, descriptor.plugin_name
            ));
        }
        lines.push(format!("命令 Command: {}", self.command_id));
        if let Some(session) = &self.session {
            lines.push(format!(
                "实例 Instance: {} / generation {}",
                session.token.instance_id, session.token.generation
            ));
        } else {
            lines.push("实例 Instance: 未创建 / none".to_owned());
        }
        if let Some(runtime) = &self.runtime
            && let Some(session) = &self.session
            && let Some((status, reason)) = runtime.instance_status(&session.token.instance_id)
        {
            lines.push(format!(
                "状态 Status: {} / {}",
                status.as_str(),
                reason.map(NshStopReason::as_str).unwrap_or("none")
            ));
        }
        if let Some(reason) = &self.last_stop_reason {
            lines.push(format!("停止原因 Stop: {reason}"));
        }
        lines.push(format!("失败次数 Failures: {}", self.failures));
        if let Some(failure) = &self.error {
            lines.push(format!(
                "最近错误 Last error [{}]: {}",
                failure.stage.as_str(),
                failure.message
            ));
        }
        lines
    }

    /// 当前实例冻结的 v1 请求；验收据此确认上下文与代次实际进入面板。
    pub fn request(&self) -> Option<&runba_contracts::Request> {
        self.session.as_ref().map(|session| &session.request)
    }

    /// 底层 AppView 实体；供验收读取内容高度/发送宿主事件。
    pub fn app_entity(&self) -> Option<Entity<AppView>> {
        self.app.clone()
    }

    /// 底层实例级 HostChannel；供验收/调试向当前面板发送宿主事件。
    pub fn host_channel(&self) -> Option<nsh_engine::HostChannel> {
        self.session.as_ref().map(|session| session.channel.clone())
    }

    /// 面板所属插件 ID；错误描述符解析失败时也保留请求中的稳定 ID。
    pub fn plugin_id(&self) -> &str {
        &self.plugin_id
    }

    /// 面板命令 ID；用于重新打开与诊断展示。
    pub fn command_id(&self) -> &str {
        &self.command_id
    }

    /// 当前实例 ID；未创建实例时返回 None。
    pub fn instance_id(&self) -> Option<&str> {
        self.session
            .as_ref()
            .map(|session| session.token.instance_id.as_str())
    }

    /// 记录跨插件调用链；重试或新实例创建后由 runtime 迁移到队列的新实例键。
    pub(crate) fn set_invocation_chain(&mut self, chain: Option<Vec<String>>) {
        self.invocation_chain = chain;
    }

    /// 读取面板保存的调用链副本；即使实例创建失败也可保留给下一次重试迁移。
    pub(crate) fn invocation_chain(&self) -> Option<Vec<String>> {
        self.invocation_chain.clone()
    }

    /// 面板当前是否可以输入；打开失败或已停止时返回 false。
    pub fn is_open(&self) -> bool {
        self.app.is_some() && self.error.is_none()
    }

    /// 启动主线程轮询：同步核心停止/失败状态与 NSH 面板动作。
    fn start_poller(&mut self, cx: &mut Context<Self>) {
        if self.poll_started {
            return;
        }
        self.poll_started = true;
        cx.spawn(async move |weak, cx| {
            loop {
                cx.background_executor()
                    .timer(Duration::from_millis(80))
                    .await;
                if weak
                    .update(cx, |host, cx| {
                        host.tick(cx);
                    })
                    .is_err()
                {
                    break;
                }
            }
        })
        .detach();
    }

    /// 单次轮询：同步 AppView 错误、核心实例停止与 NSH hide/detach 动作。
    ///
    /// 移除 AppView 前先记录停止原因并释放实例处理器；面板错误页保留重试/诊断/禁用
    /// 入口，面板动作则交给 runtime 主线程执行真实窗口隐藏或独立窗口分离。
    fn tick(&mut self, cx: &mut Context<Self>) {
        let shared_error = self
            .shared_error
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone();
        let mut changed = false;
        if self.error.is_none() {
            if let Some(message) = shared_error {
                self.stop_local_app(cx);
                self.record_failure(PanelFailureStage::Load, message, cx);
                changed = true;
            } else if let Some(instance_id) = self
                .session
                .as_ref()
                .map(|session| session.token.instance_id.clone())
            {
                let status = self
                    .runtime
                    .as_ref()
                    .and_then(|runtime| runtime.instance_status(&instance_id));
                match status {
                    Some((instance_status, reason)) if !instance_status.is_live() => {
                        self.last_stop_reason = reason.map(|value| value.as_str().to_owned());
                        let message = format!(
                            "插件实例已停止（{}，插件可能被禁用、更新、卸载或撤销权限）",
                            self.last_stop_reason.as_deref().unwrap_or("unknown")
                        );
                        self.stop_local_app(cx);
                        if let Some(runtime) = &self.runtime {
                            runtime.release_instance(&instance_id);
                        }
                        record_panel_stop_failure(self, message, cx);
                        changed = true;
                    }
                    _ => {}
                }
                let actions = self
                    .runtime
                    .as_ref()
                    .map(|runtime| runtime.take_panel_actions(&instance_id))
                    .unwrap_or_default();
                for action in actions {
                    match action.kind {
                        PanelActionKind::Hide => {
                            self.pending_actions.push_back(PanelHostAction::Hide);
                            changed = true;
                        }
                        PanelActionKind::Detach => {
                            self.pending_actions.push_back(PanelHostAction::Detach);
                            changed = true;
                        }
                        PanelActionKind::Stop { reason } => {
                            self.last_stop_reason = Some(reason.clone());
                            let message = format!("插件实例已停止（{reason}），请重试或禁用插件");
                            self.stop_local_app(cx);
                            record_panel_stop_failure(self, message, cx);
                            changed = true;
                        }
                        PanelActionKind::Reclaim => {
                            self.last_stop_reason = Some("reclaimed".to_owned());
                            let message = "插件实例已被回收，请重试重新打开面板".to_owned();
                            self.stop_local_app(cx);
                            record_panel_stop_failure(self, message, cx);
                            changed = true;
                        }
                    }
                }
            }
        }
        if changed {
            cx.notify();
        }
    }

    /// 只停止并丢弃 AppView，不重复推进生命周期，供失败/核心停止统一收口。
    fn stop_local_app(&mut self, cx: &mut Context<Self>) {
        if let Some(app) = self.app.take() {
            app.update(cx, |view, cx| {
                view.stop();
                cx.notify();
            });
        }
    }
}

/// 把面板运行期停止记录为 Stopped 阶段；不递增安全模式阈值（停止不是重复加载失败）。
fn record_panel_stop_failure(host: &mut PanelHost, message: String, cx: &mut Context<PanelHost>) {
    host.error = Some(PanelFailure {
        stage: PanelFailureStage::Stopped,
        message,
    });
    cx.notify();
}

impl Drop for PanelHost {
    /// 面板实体从 GPUI 释放时释放实例记录，避免遗留 HostChannel 处理器。
    fn drop(&mut self) {
        if let (Some(runtime), Some(session)) = (&self.runtime, &self.session) {
            runtime.release_instance(&session.token.instance_id);
        }
    }
}

impl Render for PanelHost {
    /// 就绪时嵌入真实 AppView；失败或停止显示可操作错误页，不静默空白。
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let content: AnyElement = if let Some(failure) = &self.error {
            let dark = matches!(self.appearance, Appearance::Dark);
            let theme = ThemePalette::for_kind(if dark {
                ThemeKind::Dark
            } else {
                ThemeKind::Light
            });
            let message = failure.message.clone();
            let stage = failure.stage.as_str();
            let diagnostics = self.diagnostics_visible;
            let diagnostics_text = if diagnostics {
                self.diagnostics_lines().join("\n")
            } else {
                String::new()
            };
            let mut actions = div()
                .absolute()
                .left(px(PANEL_ERROR_ACTION_LEFT))
                .top(px(PANEL_ERROR_ACTION_TOP))
                .flex()
                .gap(px(PANEL_ERROR_BUTTON_GAP));
            for action in PanelErrorAction::all() {
                let active = action == PanelErrorAction::Diagnostics && diagnostics;
                let button = div()
                    .id(action.button_id())
                    .w(px(PANEL_ERROR_BUTTON_WIDTH))
                    .h(px(PANEL_ERROR_BUTTON_HEIGHT))
                    .rounded(px(8.0))
                    .border_1()
                    .border_color(theme.line)
                    .bg(if active {
                        theme.accent_soft
                    } else {
                        theme.card
                    })
                    .text_color(if action == PanelErrorAction::Disable {
                        theme.danger
                    } else {
                        theme.text2
                    })
                    .flex()
                    .items_center()
                    .justify_center()
                    .cursor_pointer()
                    .hover(move |style| style.bg(theme.hover))
                    .on_click(cx.listener(move |host, _event: &ClickEvent, _window, cx| {
                        host.request_error_action(action, cx);
                    }))
                    .child(action.label());
                actions = actions.child(button);
            }
            let mut root = div()
                .size_full()
                .relative()
                .p(px(24.0))
                .flex()
                .flex_col()
                .gap(px(8.0))
                .bg(theme.win_bottom)
                .font(ui_font(450.0))
                .text_color(theme.text)
                .child(
                    div()
                        .font(ui_font(600.0))
                        .text_size(px(16.0))
                        .child("插件面板无法显示 / Plugin panel unavailable"),
                )
                .child(
                    div()
                        .text_size(px(12.0))
                        .text_color(theme.muted)
                        .child(format!("阶段 / Stage: {stage}")),
                )
                .child(
                    div()
                        .text_size(px(12.5))
                        .text_color(theme.text2)
                        .child(message),
                )
                .child(actions);
            if diagnostics {
                root = root.child(
                    div()
                        .absolute()
                        .left(px(PANEL_ERROR_ACTION_LEFT))
                        .top(px(PANEL_ERROR_ACTION_TOP
                            + PANEL_ERROR_BUTTON_HEIGHT
                            + 16.0))
                        .right(px(24.0))
                        .bottom(px(24.0))
                        .p(px(10.0))
                        .rounded(px(8.0))
                        .border_1()
                        .border_color(theme.line)
                        .bg(theme.card)
                        .overflow_hidden()
                        .text_size(px(11.0))
                        .text_color(theme.text2)
                        .child(diagnostics_text),
                );
            }
            root.into_any_element()
        } else if let Some(app) = &self.app {
            div().size_full().child(app.clone()).into_any_element()
        } else {
            div()
                .size_full()
                .flex()
                .items_center()
                .justify_center()
                .child("正在打开插件面板…")
                .into_any_element()
        };
        let _ = cx;
        div().size_full().child(content)
    }
}

/// 独立面板窗口事件；视图只排队，由 runtime 主线程消费并更新窗口/实例状态。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DetachedPanelEvent {
    CloseRequested,
    PinChanged(bool),
}

/// 独立可缩放面板窗口根视图：顶栏保留固定/关闭图标，主体复用同一 `PanelHost`。
///
/// 复用 `Entity<PanelHost>` 让面板内 JS 状态与已输入内容在分离后仍然存在；视图只在
/// 本窗口渲染该实体，不复制权限或实例逻辑，关闭由 runtime 统一停止并回收。
pub struct DetachedPanelView {
    host: Entity<PanelHost>,
    title: String,
    subtitle: Option<String>,
    pinned: bool,
    theme: ThemeKind,
    pending_events: Vec<DetachedPanelEvent>,
}

impl DetachedPanelView {
    /// 创建独立窗口根视图并绑定待渲染的真实面板实体。
    pub fn new(
        host: Entity<PanelHost>,
        title: String,
        subtitle: Option<String>,
        pinned: bool,
        theme: ThemeKind,
        _cx: &mut Context<Self>,
    ) -> Self {
        Self {
            host,
            title,
            subtitle,
            pinned,
            theme,
            pending_events: Vec::new(),
        }
    }

    /// 底层面板实体；runtime 用它轮询错误动作与回收实例。
    pub fn host(&self) -> Entity<PanelHost> {
        self.host.clone()
    }

    /// 同步主题并重绘独立窗口。
    pub fn set_theme(&mut self, theme: ThemeKind, cx: &mut Context<Self>) {
        if self.theme != theme {
            self.theme = theme;
            cx.notify();
        }
    }

    /// 取走视图排队的关闭/固定事件；仅在 GPUI 主线程调用。
    pub fn take_events(&mut self) -> Vec<DetachedPanelEvent> {
        std::mem::take(&mut self.pending_events)
    }

    /// 窗口创建后把焦点交给真实 AppView；面板错误页不伪造焦点目标。
    pub fn attach_window(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let _ = self.host.update(cx, |host, cx| host.focus_app(window, cx));
    }

    /// 独立窗口 Esc：无 IME 组合时请求宿主关闭面板，组合中放行输入法。
    fn on_key_down(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let modifiers = event.keystroke.modifiers;
        let plain_escape = event.keystroke.key == "escape"
            && !modifiers.control
            && !modifiers.alt
            && !modifiers.shift
            && !modifiers.platform;
        if !plain_escape || event.prefer_character_input {
            return;
        }
        let composing = self
            .host
            .update(cx, |host, cx| host.has_ime_composition(window, cx));
        if composing {
            return;
        }
        self.pending_events.push(DetachedPanelEvent::CloseRequested);
        cx.stop_propagation();
        window.prevent_default();
        cx.notify();
    }
}

/// 用 GPUI 单色 SVG 绘制独立窗口顶栏图标，颜色随主题 token。
fn detached_icon(name: &str, size: f32, color: gpui_kit::Hsla) -> AnyElement {
    let data = mono_svg(name);
    svg()
        .data(data.as_bytes())
        .w(px(size))
        .h(px(size))
        .flex_none()
        .text_color(color)
        .into_any_element()
}

impl Render for DetachedPanelView {
    /// 渲染独立可缩放窗口：顶栏简洁双语图标（固定/关闭）与复用的真实面板主体。
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = ThemePalette::for_kind(self.theme);
        let pinned = self.pinned;
        let title = self.title.clone();
        let subtitle = self.subtitle.clone();
        let mut title_block = div().min_w(px(0.0)).flex_1().flex().flex_col().child(
            div()
                .font(ui_font(600.0))
                .text_size(px(13.0))
                .text_color(theme.text)
                .overflow_hidden()
                .whitespace_nowrap()
                .text_ellipsis()
                .child(title),
        );
        if let Some(subtitle) = subtitle {
            title_block = title_block.child(
                div()
                    .font(ui_font(450.0))
                    .text_size(px(10.5))
                    .text_color(theme.muted)
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .text_ellipsis()
                    .child(subtitle),
            );
        }
        let pin_background: gpui_kit::Hsla = if pinned {
            theme.accent_soft
        } else {
            rgba(0x00000000).into()
        };
        let pin_button = div()
            .id("runba-detached-pin")
            .size(px(30.0))
            .rounded(px(8.0))
            .flex()
            .items_center()
            .justify_center()
            .cursor_pointer()
            .bg(pin_background)
            .hover(move |style| style.bg(theme.hover))
            .on_click(cx.listener(|view, _event: &ClickEvent, _window, cx| {
                view.pinned = !view.pinned;
                view.pending_events
                    .push(DetachedPanelEvent::PinChanged(view.pinned));
                cx.notify();
            }))
            .child(detached_icon(
                "pin",
                14.0,
                if pinned { theme.accent } else { theme.muted },
            ));
        let close_button = div()
            .id("runba-detached-close")
            .size(px(30.0))
            .rounded(px(8.0))
            .flex()
            .items_center()
            .justify_center()
            .cursor_pointer()
            .hover(move |style| style.bg(theme.hover))
            .on_click(cx.listener(|view, _event: &ClickEvent, _window, cx| {
                view.pending_events.push(DetachedPanelEvent::CloseRequested);
                cx.notify();
            }))
            .child(detached_icon("close", 13.0, theme.muted));
        div()
            .id("runba-detached-panel-root")
            .size_full()
            .relative()
            .flex()
            .flex_col()
            .overflow_hidden()
            .bg(theme.win_bottom)
            .font(ui_font(450.0))
            .text_color(theme.text)
            .capture_key_down(cx.listener(Self::on_key_down))
            .child(
                div()
                    .flex_none()
                    .h(px(DETACHED_PANEL_TOPBAR_HEIGHT))
                    .flex()
                    .items_center()
                    .gap(px(10.0))
                    .px(px(12.0))
                    .border_b_1()
                    .border_color(theme.line)
                    .bg(theme.card)
                    .child(title_block)
                    .child(pin_button)
                    .child(close_button),
            )
            .child(
                div()
                    .flex_1()
                    .min_h(px(0.0))
                    .w_full()
                    .overflow_hidden()
                    .child(self.host.clone()),
            )
    }
}

/// 构造独立面板窗口选项：普通原生可缩放/可移动/可最小化窗口，不抢后台验收焦点。
pub fn detached_panel_window_options(
    bounds: Bounds<Pixels>,
    title: String,
    show: bool,
    focus: bool,
) -> WindowOptions {
    WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(bounds)),
        titlebar: Some(gpui_kit::TitlebarOptions {
            title: Some(format!("{title} · Runba").into()),
            appears_transparent: false,
            ..Default::default()
        }),
        focus,
        show,
        kind: WindowKind::Normal,
        window_background: WindowBackgroundAppearance::Opaque,
        app_id: Some("runba-panel".to_owned()),
        is_movable: true,
        is_resizable: true,
        is_minimizable: true,
        window_min_size: Some(size(px(520.0), px(360.0))),
        ..Default::default()
    }
}

/// 打开独立面板窗口并附着焦点；窗口实体复用同一 `PanelHost`，不重建插件实例。
pub async fn open_detached_panel_window(
    cx: &mut AsyncApp,
    view: Entity<DetachedPanelView>,
    bounds: Bounds<Pixels>,
    title: String,
    show: bool,
    focus: bool,
) -> Result<WindowHandle<DetachedPanelView>, String> {
    let options = detached_panel_window_options(bounds, title, show, focus);
    let opening = cx.update(|app| {
        app.open_window(options, move |window, cx| {
            view.update(cx, |view, cx| view.attach_window(window, cx));
            view
        })
    });
    opening
        .await
        .map_err(|error| format!("打开独立面板窗口失败：{error}"))
}
