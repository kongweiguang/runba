// @author kongweiguang

//! 桌面嵌入式 NSH 面板宿主：复用 `runba-nsh-runtime` 的实例、策略与受控宿主通道，
//! 直接持有真实 `nsh-platform-gpui::AppView`，并在主线程渲染到启动器窗口。
//!
//! 不复制插件协议或权限逻辑：实例创建、入口校验、逐次 host.call 与生命周期停止
//! 都走同一个 `NshRuntime`；这里只负责 GPUI 实体创建、错误展示、主题/焦点与停止，
//! 使插件面板能安全嵌入启动器并在返回时保留原查询、选中与滚动状态。

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use gpui_kit::{
    AnyElement, AppContext as _, Context, Entity, EntityInputHandler as _, Focusable as _,
    IntoElement, ParentElement, Render, Styled, Window, div,
};
use nsh_engine::{Bundle, StorageBackend, StorageChange};
use nsh_platform_gpui::{App, AppError, AppOptions, AppView, Appearance};
use runba_nsh_runtime::{NshError, NshLaunch, NshRuntime, NshSession, NshStopReason, build_policy};
use runba_plugin_manager::RuntimeDescriptor;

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

/// 可嵌入启动器的真实 NSH 面板实体。
pub struct PanelHost {
    runtime: Option<NshRuntime>,
    descriptor: Option<RuntimeDescriptor>,
    launch: Option<NshLaunch>,
    session: Option<NshSession>,
    app: Option<Entity<AppView>>,
    appearance: Appearance,
    error: Option<String>,
    shared_error: Arc<Mutex<Option<String>>>,
    poll_started: bool,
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
            error: None,
            shared_error: Arc::new(Mutex::new(None)),
            poll_started: false,
        }
    }

    /// 在给定窗口内创建 NSH 实例与 AppView；失败保留错误文本供面板直接展示。
    pub fn open(
        &mut self,
        runtime: NshRuntime,
        descriptor: RuntimeDescriptor,
        launch: NshLaunch,
        options: PanelOpenOptions,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        let session = runtime
            .open_instance(&descriptor, &launch)
            .map_err(|error: NshError| format!("{}（{}）", error.message(), error.code()))?;
        let appearance = options.appearance;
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
        self.runtime = Some(runtime);
        self.descriptor = Some(descriptor);
        self.launch = Some(launch);
        self.session = Some(session);
        self.app = Some(app);
        self.appearance = appearance;
        self.error = None;
        self.shared_error = shared_error;
        if let Some(runtime) = &self.runtime {
            runtime.set_theme_dark(matches!(appearance, Appearance::Dark));
        }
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
        }
    }

    /// 读取最近错误文本；验收用来确认打开失败/实例停止后界面有可见状态。
    pub fn error(&self) -> Option<&str> {
        self.error.as_deref()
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

    /// 面板当前是否可以输入；打开失败或已停止时返回 false。
    pub fn is_open(&self) -> bool {
        self.app.is_some() && self.error.is_none()
    }

    /// 启动主线程轮询：同步核心停止/失败状态并检查 AppView 错误回调。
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

    /// 单次轮询：发现核心实例停用或致命加载错误时释放 AppView 并显示原因。
    fn tick(&mut self, cx: &mut Context<Self>) {
        let shared_error = self
            .shared_error
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone();
        let mut changed = false;
        if self.error.is_none() {
            if let Some(message) = shared_error {
                self.error = Some(message);
                self.stop_local_app(cx);
                changed = true;
            } else if let (Some(runtime), Some(session)) = (&self.runtime, &self.session) {
                let live = runtime
                    .instance_status(&session.token.instance_id)
                    .is_some_and(|(status, _)| status.is_live());
                if !live && self.app.is_some() {
                    self.error =
                        Some("插件实例已停止（插件可能被禁用、更新、卸载或撤销权限）".to_owned());
                    self.stop_local_app(cx);
                    changed = true;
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

impl Drop for PanelHost {
    /// 面板实体从 GPUI 释放时释放实例记录，避免遗留 HostChannel 处理器。
    fn drop(&mut self) {
        if let (Some(runtime), Some(session)) = (&self.runtime, &self.session) {
            runtime.release_instance(&session.token.instance_id);
        }
    }
}

impl Render for PanelHost {
    /// 就绪时嵌入真实 AppView；失败或停止显示可读状态，不静默空白。
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let content: AnyElement = if let Some(error) = &self.error {
            div()
                .size_full()
                .flex()
                .items_center()
                .justify_center()
                .p_6()
                .child(format!("插件面板无法显示：{error}"))
                .into_any_element()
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
