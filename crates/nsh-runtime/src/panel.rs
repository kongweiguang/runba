// @author kongweiguang

//! 可嵌入 GPUI 的 NSH 面板与真实 AppView 控制器。
//!
//! P17 在窗口构建闭包内调用 `NshPanel::open`，把返回的 `Entity<NshPanel>` 放进任意
//! GPUI 容器即可；面板自己持有实例级会话、AppView、错误边界与轮询任务。隐藏只停绘
//! 并保留同一个 JS 实例；超过保留期或显式回收后停止引擎并丢弃 AppView，下一次显示
//! 用新的实例 ID/代次重新从磁盘加载。致命加载错误先尝试回退上次成功源码，连续达到
//! 阈值进入安全模式，由宿主在修复包后调用 `recover` 显式恢复。

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use gpui_kit::{
    AnyElement, AppContext as _, Context, Entity, Focusable as _, IntoElement, ParentElement,
    Render, Styled, Window, div,
};
use nsh_engine::CacheOptions;
use nsh_platform_gpui::{App, AppError, AppOptions, AppView, Appearance, Theme};
use runba_plugin_manager::RuntimeDescriptor;

use crate::core::{InstanceStatus, NshRuntime, NshSession};
use crate::error::{NshBoundaryError, NshError, NshErrorKind, NshPanelStatus, sanitize_message};
use crate::ids::now_unix_ms;
use crate::policy::{NshLaunch, build_bundle};
use crate::services::EphemeralStorage;
use crate::stop::NshStopReason;

/// 面板主题设置；同时保存主题 JSON 与亮暗外观，重启实例后自动重放。
#[derive(Clone)]
pub struct NshThemeOptions {
    pub appearance: Appearance,
    pub theme_json: Option<String>,
}

impl Default for NshThemeOptions {
    /// 默认亮色外观且不覆盖插件自带主题，确保 `theme.current` 初值确定。
    fn default() -> Self {
        Self {
            appearance: Appearance::Light,
            theme_json: None,
        }
    }
}

/// 打开面板时的呈现选项；隐藏创建仍会完成实例加载但停绘。
#[derive(Clone, Default)]
pub struct NshPanelOptions {
    pub theme: NshThemeOptions,
    pub visible: bool,
}

impl NshPanelOptions {
    /// 默认可见面板，便于 P17 直接嵌入窗口渲染。
    pub fn visible() -> Self {
        Self {
            theme: NshThemeOptions::default(),
            visible: true,
        }
    }
}

/// 错误回调与面板轮询共享的边界状态；引擎错误回调在 GPUI 主线程 drain 时写入。
#[derive(Debug, Default)]
struct BoundaryShared {
    last_error: Option<NshBoundaryError>,
    failures: u32,
    revision: u64,
}

/// 可嵌入 GPUI 的 NSH 插件面板。
///
/// 调用方以 `cx.new(|cx| NshPanel::open(..., window, cx))` 创建实体，然后把它作为
/// 普通 GPUI 元素渲染；所有主题/焦点/隐藏/回收/恢复都走本类型方法，不直接接触
/// NSH 引擎线程或 HostChannel。
pub struct NshPanel {
    runtime: NshRuntime,
    descriptor: RuntimeDescriptor,
    launch: NshLaunch,
    options: NshPanelOptions,
    session: Option<NshSession>,
    app: Option<Entity<AppView>>,
    status: NshPanelStatus,
    visible: bool,
    boundary: Arc<Mutex<BoundaryShared>>,
    handled_revision: u64,
    last_good_source: Option<String>,
    current_source: Option<String>,
    loaded_at: Instant,
    poller_started: bool,
}

impl NshPanel {
    /// 从描述符创建真实 AppView 面板；先读盘与校验成功后才返回，失败交宿主展示。
    ///
    /// 必须在 GPUI 主线程、窗口构建闭包中调用；内部为该实例创建独立 HostChannel，
    /// 并将数据目录指向描述符的插件隔离目录下 `nsh-runtime/`。
    pub fn open(
        runtime: NshRuntime,
        descriptor: RuntimeDescriptor,
        launch: NshLaunch,
        options: NshPanelOptions,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<Self, NshError> {
        let theme = options.theme.clone();
        if let Some(json) = &theme.theme_json {
            Theme::from_json(json).map_err(|error| {
                NshError::new(
                    NshErrorKind::InvalidConfig,
                    format!("面板主题 JSON 无效：{error}"),
                )
            })?;
        }
        let session = runtime.open_instance(&descriptor, &launch)?;
        let boundary = Arc::new(Mutex::new(BoundaryShared::default()));
        let app = create_app_view(
            &runtime,
            &descriptor,
            &options.theme,
            &session,
            &boundary,
            window,
            cx,
        )?;
        let visible = options.visible;
        if !visible {
            runtime.mark_hidden(&session.token.instance_id);
        }
        let current_source = Some(session.source.clone());
        let mut panel = Self {
            runtime,
            descriptor,
            launch,
            options,
            session: Some(session),
            app: Some(app),
            status: NshPanelStatus::Loading,
            visible,
            boundary,
            handled_revision: 0,
            last_good_source: None,
            current_source,
            loaded_at: Instant::now(),
            poller_started: false,
        };
        panel.start_poller(cx);
        Ok(panel)
    }

    /// 返回运行时句柄，供宿主轮询动作、读取日志或执行统一停止。
    pub fn runtime(&self) -> &NshRuntime {
        &self.runtime
    }

    /// 返回本面板绑定的 P11 描述符副本。
    pub fn descriptor(&self) -> &RuntimeDescriptor {
        &self.descriptor
    }

    /// 返回当前实例冻结的 v1 请求；尚未创建或已回收待重建时返回 None。
    pub fn request(&self) -> Option<&runba_contracts::Request> {
        self.session.as_ref().map(|session| &session.request)
    }

    /// 返回当前底层 AppView 实体；供宿主焦点/截图/输入测试直接存取，不暴露引擎内部。
    pub fn app_entity(&self) -> Option<Entity<AppView>> {
        self.app.clone()
    }

    /// 返回当前实例级 HostChannel 副本；宿主发送 NSH 事件与 P14 调试复用此通道。
    pub fn host_channel(&self) -> Option<nsh_engine::HostChannel> {
        self.session.as_ref().map(|session| session.channel.clone())
    }

    /// 向当前实例发送 NSH 宿主事件；没有活动会话时返回错误。
    pub fn send_host_event(&self, name: &str, data: serde_json::Value) -> Result<(), NshError> {
        let channel = self.host_channel().ok_or_else(|| {
            NshError::new(NshErrorKind::InstanceStopped, "面板没有可用的 NSH 实例")
        })?;
        channel.send(name, data).map_err(|error| {
            NshError::new(
                NshErrorKind::InvalidRequest,
                format!("发送宿主事件失败：{error}"),
            )
        })
    }

    /// 返回当前面板有效状态；隐藏时 Loading/Ready 统一报告为 Hidden。
    pub fn status(&self) -> NshPanelStatus {
        if !self.visible && matches!(self.status, NshPanelStatus::Loading | NshPanelStatus::Ready) {
            NshPanelStatus::Hidden
        } else {
            self.status
        }
    }

    /// 返回最近一次错误边界记录；Uncaught 非致命错误也会记录但不阻断继续运行。
    pub fn boundary_error(&self) -> Option<NshBoundaryError> {
        self.boundary
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .last_error
            .clone()
    }

    /// 返回客户端是否请求可见；与核心隐藏状态在 tick 中同步。
    pub fn is_visible(&self) -> bool {
        self.visible
    }

    /// 把键盘焦点交给当前 NSH AppView；隐藏或已停止时保持无操作。
    pub fn focus(&self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.visible {
            return;
        }
        if let Some(app) = &self.app {
            let handle = app.read(cx).focus_handle(cx);
            window.focus(&handle, cx);
        }
    }

    /// 隐藏面板但保留当前实例与 JS 状态；核心状态同步为 Hidden 供回收计时。
    pub fn hide(&mut self, cx: &mut Context<Self>) {
        if !self.visible {
            return;
        }
        self.visible = false;
        if let Some(session) = &self.session {
            self.runtime.mark_hidden(&session.token.instance_id);
        }
        cx.notify();
    }

    /// 显示面板；隐藏保留期内复用原 AppView（保留输入与信号状态）。
    ///
    /// 若之前已回收则创建新的实例 ID/代次并从磁盘重新加载，旧实例回调已拒绝。
    pub fn show(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Result<(), NshError> {
        match self.status {
            NshPanelStatus::Stopped => {
                return Err(NshError::new(
                    NshErrorKind::InstanceStopped,
                    "面板实例已停止（禁用/更新/卸载/撤权），需重新解析描述符",
                ));
            }
            NshPanelStatus::Failed | NshPanelStatus::SafeMode => {
                return Err(NshError::new(
                    NshErrorKind::SafeMode,
                    "面板处于错误边界/安全模式，请修复后调用 recover",
                ));
            }
            _ => {}
        }
        let needs_reopen = self.status == NshPanelStatus::Reclaimed
            || self.app.is_none()
            || self.session.as_ref().is_none_or(|session| {
                !matches!(
                    self.runtime.instance_status(&session.token.instance_id),
                    Some((InstanceStatus::Active | InstanceStatus::Hidden, _))
                )
            });
        if needs_reopen {
            self.reopen_fresh(window, cx)?;
        } else {
            self.visible = true;
            if let Some(session) = &self.session {
                self.runtime.mark_shown(&session.token.instance_id);
            }
            if self.status == NshPanelStatus::Hidden {
                self.status = NshPanelStatus::Loading;
            }
            cx.notify();
        }
        Ok(())
    }

    /// 从磁盘重新读取入口并加载到同一个 AppView；读盘失败按致命错误边界处理。
    ///
    /// 成功加载不会重置连续致命失败计数；只有显式 `recover` 才清零并解除安全模式。
    pub fn reload(&mut self, cx: &mut Context<Self>) -> Result<(), NshError> {
        if matches!(
            self.status,
            NshPanelStatus::SafeMode | NshPanelStatus::Stopped | NshPanelStatus::Reclaimed
        ) {
            return Err(NshError::new(
                NshErrorKind::SafeMode,
                "当前状态不能直接重载，请调用 recover 或重新打开实例",
            ));
        }
        let Some(app) = self.app.clone() else {
            return Err(NshError::new(
                NshErrorKind::SafeMode,
                "面板没有可重载的 AppView，请调用 recover",
            ));
        };
        match self.runtime.read_entry_source(&self.descriptor) {
            Ok(source) => {
                app.update(cx, |view, cx| {
                    view.load(App::Js(build_bundle(
                        source.clone(),
                        &self.descriptor.plugin_id,
                    )));
                    cx.notify();
                });
                self.current_source = Some(source);
                self.loaded_at = Instant::now();
                self.status = NshPanelStatus::Loading;
                cx.notify();
                Ok(())
            }
            Err(error) => {
                self.record_synthetic_failure("bundle-io", error.message().to_owned());
                self.sync_boundary(cx);
                Err(error)
            }
        }
    }

    /// 显式恢复：清空失败计数与安全模式，释放旧实例并用新的实例代次重新加载磁盘入口。
    ///
    /// P17 在用户修复插件包/权限并重新请求描述符后调用；成功后旧回调仍被拒绝，新实例
    /// 从磁盘重新读取 JS。若当前磁盘仍损坏，返回错误并保留可见错误边界。
    pub fn recover(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Result<(), NshError> {
        {
            let mut boundary = self
                .boundary
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            boundary.failures = 0;
            boundary.last_error = None;
            boundary.revision = boundary.revision.saturating_add(1);
            self.handled_revision = boundary.revision;
        }
        self.last_good_source = None;
        self.reopen_fresh(window, cx)
    }

    /// 显式回收当前实例：停止 AppView 引擎、移除 HostChannel 并释放 JS 状态。
    pub fn reclaim(&mut self, cx: &mut Context<Self>) {
        self.stop_local_app(cx);
        if let Some(session) = &self.session {
            self.runtime
                .reclaim_instance(&session.token.instance_id, NshStopReason::HiddenReclaimed);
        }
        self.status = NshPanelStatus::Reclaimed;
        self.visible = false;
        cx.notify();
    }

    /// 显式停止面板（手动关闭或宿主退出）；不会自动重建，需重新 open 新面板。
    pub fn stop(&mut self, cx: &mut Context<Self>) {
        self.stop_local_app(cx);
        if let Some(session) = &self.session {
            self.runtime
                .stop_instance(&session.token.instance_id, NshStopReason::Manual);
        }
        self.status = NshPanelStatus::Stopped;
        self.visible = false;
        cx.notify();
    }

    /// 应用宿主主题 JSON；先校验再保存，后续重建实例自动重放。
    pub fn set_theme_json(&mut self, json: &str, cx: &mut Context<Self>) -> Result<(), NshError> {
        Theme::from_json(json).map_err(|error| {
            NshError::new(
                NshErrorKind::InvalidConfig,
                format!("面板主题 JSON 无效：{error}"),
            )
        })?;
        self.options.theme.theme_json = Some(json.to_owned());
        if let Some(app) = &self.app {
            app.update(cx, |view, cx| {
                if let Err(error) = view.set_theme_json(json, cx) {
                    // 已在入口校验通过，这里只保留防御性分支，不回滚已保存主题。
                    let _ = error;
                }
            });
        }
        cx.notify();
        Ok(())
    }

    /// 切换亮暗外观，更新 AppView、核心 theme.current 并广播已订阅的事件。
    pub fn set_appearance(&mut self, appearance: Appearance, cx: &mut Context<Self>) {
        self.options.theme.appearance = appearance;
        if let Some(app) = &self.app {
            app.update(cx, |view, cx| view.set_appearance(appearance, cx));
        }
        self.runtime
            .set_theme_dark(matches!(appearance, Appearance::Dark));
        cx.notify();
    }

    /// 查询当前主题亮暗态；宿主主题选择器与测试共用。
    pub fn theme_dark(&self) -> bool {
        self.runtime.theme_dark()
    }

    /// 启动主线程轮询任务；30ms 粒度足够同步错误边界、引擎就绪与隐藏回收。
    fn start_poller(&mut self, cx: &mut Context<Self>) {
        if self.poller_started {
            return;
        }
        self.poller_started = true;
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor()
                    .timer(Duration::from_millis(30))
                    .await;
                if this.update(cx, |panel, cx| panel.tick(cx)).is_err() {
                    break;
                }
            }
        })
        .detach();
    }

    /// 周期同步：回收到期隐藏实例、检查核心停止/回收状态、处理错误边界与就绪态。
    fn tick(&mut self, cx: &mut Context<Self>) {
        let now = Instant::now();
        let _ = self.runtime.sweep_hidden(now, false);

        let core_status = self
            .session
            .as_ref()
            .and_then(|session| self.runtime.instance_status(&session.token.instance_id));
        if let Some((status, _reason)) = core_status {
            match status {
                InstanceStatus::Stopped
                    if !matches!(
                        self.status,
                        NshPanelStatus::Failed | NshPanelStatus::SafeMode | NshPanelStatus::Stopped
                    ) =>
                {
                    self.stop_local_app(cx);
                    self.status = NshPanelStatus::Stopped;
                    self.visible = false;
                    cx.notify();
                    return;
                }
                InstanceStatus::Reclaimed
                    if !matches!(
                        self.status,
                        NshPanelStatus::Failed
                            | NshPanelStatus::SafeMode
                            | NshPanelStatus::Reclaimed
                    ) =>
                {
                    self.stop_local_app(cx);
                    self.status = NshPanelStatus::Reclaimed;
                    self.visible = false;
                    cx.notify();
                    return;
                }
                InstanceStatus::Hidden if self.visible => {
                    self.visible = false;
                    cx.notify();
                }
                _ => {}
            }
        }

        self.sync_boundary(cx);

        if self.status == NshPanelStatus::Loading
            && self.loaded_at.elapsed() >= Duration::from_millis(40)
            && let Some(app) = &self.app
            && app.read(cx).content_height().is_some()
        {
            self.status = NshPanelStatus::Ready;
            if let Some(source) = &self.current_source {
                self.last_good_source = Some(source.clone());
            }
            cx.notify();
        }
    }

    /// 处理一次新的错误边界记录：致命错误按阈值安全模式或上次成功源码回退。
    fn sync_boundary(&mut self, cx: &mut Context<Self>) {
        let snapshot = {
            let boundary = self
                .boundary
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            (
                boundary.revision,
                boundary.failures,
                boundary.last_error.clone(),
            )
        };
        if snapshot.0 == self.handled_revision {
            return;
        }
        self.handled_revision = snapshot.0;
        let Some(error) = snapshot.2 else {
            return;
        };
        if !error.fatal {
            // Uncaught 等非致命错误记录在错误边界中，但不停止当前可用面板。
            cx.notify();
            return;
        }

        if snapshot.1 >= self.runtime.config().safe_mode_threshold {
            self.enter_terminal_failure(NshPanelStatus::SafeMode, cx);
            return;
        }

        if self.runtime.config().fallback_to_last_good
            && let Some(good) = self.last_good_source.clone()
            && let Some(app) = self.app.clone()
        {
            {
                let mut boundary = self
                    .boundary
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                if let Some(last) = &mut boundary.last_error {
                    last.fallback_used = true;
                }
            }
            app.update(cx, |view, cx| {
                view.load(App::Js(build_bundle(
                    good.clone(),
                    &self.descriptor.plugin_id,
                )));
                cx.notify();
            });
            self.current_source = Some(good);
            self.loaded_at = Instant::now();
            self.status = NshPanelStatus::Loading;
            cx.notify();
            return;
        }

        self.enter_terminal_failure(NshPanelStatus::Failed, cx);
    }

    /// 进入致命错误/安全模式：停止并丢弃 AppView，核心标记失败拒绝旧回调。
    fn enter_terminal_failure(&mut self, status: NshPanelStatus, cx: &mut Context<Self>) {
        self.stop_local_app(cx);
        if let Some(session) = &self.session {
            self.runtime.mark_failed(&session.token.instance_id);
        }
        self.status = status;
        self.visible = false;
        cx.notify();
    }

    /// 记录磁盘读取等运行时侧的致命边界错误；与引擎错误共用同一阈值状态。
    fn record_synthetic_failure(&mut self, kind: &str, message: String) {
        let mut boundary = self
            .boundary
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        boundary.failures = boundary.failures.saturating_add(1);
        let failure = boundary.failures;
        boundary.last_error = Some(NshBoundaryError::new(
            kind,
            sanitize_message(&message),
            true,
            failure,
            false,
            now_unix_ms(),
        ));
        boundary.revision = boundary.revision.saturating_add(1);
    }

    /// 重建全新实例与 AppView：先读盘校验，成功后替换旧会话与引擎。
    fn reopen_fresh(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<(), NshError> {
        let new_session = match self.runtime.open_instance(&self.descriptor, &self.launch) {
            Ok(session) => session,
            Err(error) => {
                self.record_synthetic_failure(error.code(), error.message().to_owned());
                self.enter_terminal_failure(NshPanelStatus::Failed, cx);
                return Err(error);
            }
        };
        let theme = self.options.theme.clone();
        let boundary = Arc::new(Mutex::new(BoundaryShared::default()));
        let new_app = create_app_view(
            &self.runtime,
            &self.descriptor,
            &theme,
            &new_session,
            &boundary,
            window,
            cx,
        )?;
        self.stop_local_app(cx);
        if let Some(old_session) = &self.session {
            self.runtime
                .release_instance(&old_session.token.instance_id);
        }
        self.boundary = boundary;
        self.handled_revision = 0;
        self.session = Some(new_session);
        self.current_source = self.session.as_ref().map(|session| session.source.clone());
        self.app = Some(new_app);
        self.status = NshPanelStatus::Loading;
        self.visible = true;
        self.loaded_at = Instant::now();
        cx.notify();
        Ok(())
    }

    /// 停止当前 AppView；`AppView::stop` 会等待引擎线程退出，随后丢弃实体释放资源。
    fn stop_local_app(&mut self, cx: &mut Context<Self>) {
        if let Some(app) = self.app.take() {
            app.update(cx, |view, cx| {
                view.stop();
                cx.notify();
            });
        }
    }
}

impl Drop for NshPanel {
    /// 面板实体从 GPUI 释放时移除核心实例记录并关闭其处理器，避免遗留旧回调入口。
    fn drop(&mut self) {
        if let Some(session) = &self.session {
            self.runtime.release_instance(&session.token.instance_id);
        }
    }
}

impl Render for NshPanel {
    /// 可见且就绪时嵌入真实 NSH AppView；错误/安全模式显示可诊断文本而非静默空白。
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let content: AnyElement = if !self.visible {
            div().into_any_element()
        } else {
            match self.status {
                NshPanelStatus::Failed | NshPanelStatus::SafeMode => {
                    let detail = self
                        .boundary_error()
                        .map(|error| format!("{}: {}", error.kind, error.message))
                        .unwrap_or_else(|| "插件加载失败".to_owned());
                    let title = if self.status == NshPanelStatus::SafeMode {
                        "NSH 插件已进入安全模式"
                    } else {
                        "NSH 插件加载失败"
                    };
                    div()
                        .size_full()
                        .flex()
                        .flex_col()
                        .gap_2()
                        .p_4()
                        .child(title.to_owned())
                        .child(detail)
                        .into_any_element()
                }
                NshPanelStatus::Reclaimed => div()
                    .size_full()
                    .p_4()
                    .child("NSH 插件实例已回收，重新显示时将从磁盘加载")
                    .into_any_element(),
                NshPanelStatus::Stopped => div()
                    .size_full()
                    .p_4()
                    .child("NSH 插件实例已停止")
                    .into_any_element(),
                NshPanelStatus::Loading | NshPanelStatus::Ready | NshPanelStatus::Hidden => {
                    match &self.app {
                        Some(app) => div().size_full().child(app.clone()).into_any_element(),
                        None => div().into_any_element(),
                    }
                }
            }
        };
        let _ = cx;
        div().size_full().child(content)
    }
}

/// 在 GPUI 上下文中创建真实 AppView，并安装错误边界、隔离数据目录、限额与主题。
fn create_app_view<T: 'static>(
    runtime: &NshRuntime,
    descriptor: &RuntimeDescriptor,
    theme: &NshThemeOptions,
    session: &NshSession,
    boundary: &Arc<Mutex<BoundaryShared>>,
    window: &mut Window,
    cx: &mut Context<T>,
) -> Result<Entity<AppView>, NshError> {
    let shared = boundary.clone();
    let options = AppOptions {
        app_id: descriptor.plugin_id.clone(),
        title: format!("{} · Runba", descriptor.plugin_name),
        inline_root: true,
        background: true,
        host: session.channel.clone(),
        data_dir: Some(session.nsh_data_dir.clone()),
        cache: CacheOptions::off(),
        storage: Some(Arc::new(EphemeralStorage)),
        limits: runtime.nsh_limits(),
        // AppOptions.appearance 是“插件自身声明”的最高优先覆盖；宿主主题必须走
        // AppView::set_appearance 的宿主外观通道，否则后续亮暗切换会被初始值锁死。
        appearance: Appearance::System,
        ..AppOptions::default()
    };
    let source = session.source.clone();
    let theme_json = theme.theme_json.clone();
    let app_id = descriptor.plugin_id.clone();
    let app = cx.new(|app_cx| {
        let view = AppView::new(options, window, app_cx);
        view.on_app_error(move |error| record_app_error(&shared, error));
        if let Some(json) = theme_json.as_deref()
            && let Err(error) = view.set_theme_json(json, app_cx)
        {
            let mut guard = boundary
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            guard.failures = guard.failures.saturating_add(1);
            guard.last_error = Some(NshBoundaryError::new(
                "Theme",
                format!("主题应用失败：{error}"),
                true,
                guard.failures,
                false,
                now_unix_ms(),
            ));
            guard.revision = guard.revision.saturating_add(1);
        }
        view.set_appearance(theme.appearance, app_cx);
        view.load(App::Js(build_bundle(source, &app_id)));
        view
    });
    Ok(app)
}

/// 把 NSH `AppError` 转成边界记录；只有致命错误递增连续失败次数。
fn record_app_error(boundary: &Arc<Mutex<BoundaryShared>>, error: &AppError) {
    let mut guard = boundary
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if error.is_fatal() {
        guard.failures = guard.failures.saturating_add(1);
    }
    guard.last_error = Some(NshBoundaryError::new(
        format!("{:?}", error.kind),
        error.message.clone(),
        error.is_fatal(),
        guard.failures,
        false,
        now_unix_ms(),
    ));
    guard.revision = guard.revision.saturating_add(1);
}
