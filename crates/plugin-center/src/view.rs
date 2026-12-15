// @author kongweiguang

//! 插件中心 GPUI 视图：独立可调整窗口、搜索筛选、列表/详情、确认弹层与后台任务进度。
//!
//! UI 线程只处理绘制与状态转发；网络下载、签名校验、ZIP 解包、P11 事务和启停动作都在
//! 工作线程执行，通过标准通道回传进度与结果，再由前台定时轮询更新实体，避免阻塞窗口消息泵。

use std::cell::Cell;
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::time::Duration;

use gpui_kit::{
    AnyElement, Bounds, BoxShadow, ClickEvent, ClipboardEntry, ClipboardItem, ClipboardReadError,
    Context, DragMoveEvent, EntityInputHandler, EventEmitter, ExternalPaths, FocusHandle, Hsla,
    InteractiveElement, IntoElement, KeyDownEvent, MouseButton, MouseDownEvent, ParentElement,
    Pixels, Render, SharedString, StatefulInteractiveElement, Styled, TextAlign, TextRun,
    UTF16Selection, UnderlineStyle, Window, canvas, div, fill, linear_color_stop, linear_gradient,
    point, px, rgba,
};
use runba_launcher_view::controller::TextField;
use runba_launcher_view::theme::ThemeKind;
use runba_plugin_manager::{InstallApproval, SourceKind};

use crate::backend::{
    CenterError, ConfirmOutcome, InitialData, InstallMode, ManagementOutcome, PluginCenterBackend,
    PreparedInstall, RefreshOutcome,
};
use crate::controller::{
    LocalImportDispatchOutcome, LocalImportQueueOutcome, ManagementAction, PluginCenterController,
};
use crate::market::{now_unix_ms, relative_time_text};
use crate::model::{
    CenterTab, InstallConfirmation, InstallStatus, JobKind, Notice, NoticeAction, NoticeKind,
    PluginCenterEvent, PluginCenterState, PluginEntryView, permission_description,
    permission_policy_labels,
};
use crate::theme::{
    CenterTheme, category_icon, display_font, mono_font, mono_icon, permission_icon, plugin_icon,
    ui_font,
};

/// 左侧导航行构建参数；集中传递标签/图标/计数/目标页签，避免位置参数过多错位。
struct NavSpec<'a> {
    id: &'a str,
    label: &'a str,
    icon: &'a str,
    active: bool,
    count: Option<usize>,
    badge: Option<usize>,
    tab: CenterTab,
}

/// 顶栏高度，与原型 `.ws-top` 58px 对齐。
pub const TOPBAR_HEIGHT: f32 = 58.0;
/// 左侧导航宽度，与原型 `.ws-nav` 196px 对齐。
pub const NAV_WIDTH: f32 = 196.0;
/// 中间列表宽度，保证名称/摘要/状态三列在 1120 宽窗口内完整显示。
pub const LIST_WIDTH: f32 = 336.0;
/// 列表头部高度。
pub const LIST_HEAD_HEIGHT: f32 = 46.0;
/// 列表行高度；验收点击坐标与渲染共用同一常量。
pub const LIST_ROW_HEIGHT: f32 = 58.0;
/// 列表状态提示条（未配置/离线/失败）高度。
pub const STATUS_BAR_HEIGHT: f32 = 54.0;
/// 详情面板内边距。
pub const DETAIL_PAD: f32 = 24.0;
/// 详情 Hero 区域高度。
pub const DETAIL_HERO_HEIGHT: f32 = 112.0;
/// 详情主操作行距离顶栏的顶部偏移（22 内距 + Hero 112 + 18 间距）。
pub const DETAIL_ACTIONS_TOP: f32 = 58.0 + 22.0 + DETAIL_HERO_HEIGHT + 18.0;
/// 操作按钮高度。
pub const ACTION_BUTTON_HEIGHT: f32 = 34.0;
/// 确认弹层宽度与高度；居中坐标由视口尺寸与这两个常量算出。
pub const MODAL_WIDTH: f32 = 680.0;
/// 确认弹层高度。
pub const MODAL_HEIGHT: f32 = 560.0;
/// 清除数据二次确认弹层宽度；验收点击坐标与渲染布局共用。
pub const CLEAR_DATA_MODAL_WIDTH: f32 = 560.0;
/// 清除数据二次确认弹层高度，固定后取消/确认按钮坐标可精确验收。
pub const CLEAR_DATA_MODAL_HEIGHT: f32 = 300.0;
/// 确认弹层底部按钮中心距窗口底部的公式常量：按钮高度的一半与内边距。
pub const MODAL_FOOTER_PAD: f32 = 20.0;
/// 右下角提示浮层宽度、高度与边距。
pub const TOAST_WIDTH: f32 = 380.0;
/// 提示浮层高度。
pub const TOAST_HEIGHT: f32 = 86.0;
/// 提示浮层距窗口边缘间距。
pub const TOAST_MARGIN: f32 = 20.0;

/// 插件中心视图创建选项：主题与是否自动刷新市场。
#[derive(Clone, Debug)]
pub struct PluginCenterViewOptions {
    pub theme: CenterTheme,
    pub auto_refresh: bool,
}

impl Default for PluginCenterViewOptions {
    /// 默认暗色并允许在宿主配置市场后自动刷新一次。
    fn default() -> Self {
        Self {
            theme: CenterTheme::default(),
            auto_refresh: true,
        }
    }
}

/// 搜索输入框光标位置，供 IME 候选窗在窗口坐标中定位。
#[derive(Clone, Copy, Debug, Default)]
struct FieldMetrics {
    caret_x: f32,
    y: f32,
    height: f32,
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

/// 后台线程回传消息；每个完成事件携带 job_id 以便丢弃过期结果。
enum WorkerEvent {
    RefreshDone {
        job_id: u64,
        result: Result<Box<RefreshOutcome>, CenterError>,
    },
    JobProgress {
        job_id: u64,
        progress: f32,
        stage: String,
    },
    PrepareDone {
        job_id: u64,
        plugin_id: Option<String>,
        version: Option<String>,
        local: bool,
        // 预检报告/确认结果体积较大，装箱避免跨线程事件通道和枚举整体被放大。
        result: Result<Box<PreparedInstall>, CenterError>,
    },
    ConfirmDone {
        job_id: u64,
        plugin_id: Option<String>,
        version: Option<String>,
        local_import: bool,
        result: Result<Box<ConfirmOutcome>, CenterError>,
        failure_snapshot: Option<
            Box<(
                Vec<runba_plugin_manager::PluginDetails>,
                Vec<runba_plugin_manager::RetainedDataInfo>,
            )>,
        >,
    },
    ManagementDone {
        job_id: u64,
        plugin_id: String,
        action: ManagementAction,
        result: Result<Box<ManagementOutcome>, CenterError>,
    },
}

/// 插件中心 GPUI 实体；控制器与后台句柄共同决定可渲染状态。
pub struct PluginCenterView {
    controller: PluginCenterController,
    backend: PluginCenterBackend,
    options: PluginCenterViewOptions,
    query_field: TextField,
    /// 当前本地预检/确认对应的包路径；用于忙碌时同路径去重而不丢新请求。
    active_local_import_path: Option<PathBuf>,
    /// 当前本地预检任务的 job_id；确认弹层出现后转为 None 但保留路径直到取消/确认结束。
    active_local_import_job: Option<u64>,
    /// 显式粘贴请求代次；按键、文本编辑或弹层变化后使尚未完成的异步剪贴板结果失效。
    paste_generation: u64,
    focus_handle: FocusHandle,
    field_metrics: Rc<Cell<FieldMetrics>>,
    drag_generation: u64,
    auto_refresh_started: bool,
    _activation_subscription: Option<gpui_kit::Subscription>,
}

impl EventEmitter<PluginCenterEvent> for PluginCenterView {}

impl PluginCenterView {
    /// 使用初始后台快照创建视图；初始数据只读取内存与已完成的缓存加载，不发起网络请求。
    pub fn new(
        backend: PluginCenterBackend,
        initial: InitialData,
        options: PluginCenterViewOptions,
        cx: &mut Context<Self>,
    ) -> Self {
        Self {
            controller: PluginCenterController::new(initial),
            backend,
            options,
            query_field: TextField::default(),
            active_local_import_path: None,
            active_local_import_job: None,
            paste_generation: 0,
            focus_handle: cx.focus_handle(),
            field_metrics: Rc::new(Cell::new(FieldMetrics::default())),
            drag_generation: 0,
            auto_refresh_started: false,
            _activation_subscription: None,
        }
    }

    /// 附着窗口：聚焦搜索框，并在配置市场且尚未刷新时安排一次后台刷新。
    pub fn attach_window(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.invalidate_pending_paste();
        window.focus(&self.focus_handle, cx);
        self._activation_subscription =
            Some(cx.observe_window_activation(window, |this, window, cx| {
                if window.is_window_active() && !this.has_active_modal() {
                    window.focus(&this.focus_handle, cx);
                    cx.notify();
                }
            }));
        if self.options.auto_refresh && !self.auto_refresh_started {
            self.auto_refresh_started = true;
            cx.spawn(async move |weak, cx| {
                cx.background_executor()
                    .timer(Duration::from_millis(20))
                    .await;
                let _ = weak.update(cx, |view, cx| {
                    if view.controller.state().job.is_none()
                        && view.backend.market_status().configured
                    {
                        view.refresh_market(cx);
                    }
                });
            })
            .detach();
        }
        cx.notify();
    }

    /// 只读控制器，供桌面接线和验收断言读取状态。
    pub fn controller(&self) -> &PluginCenterController {
        &self.controller
    }

    /// 当前可渲染状态快照。
    pub fn state(&self) -> &PluginCenterState {
        self.controller.state()
    }

    /// 后台服务句柄，供桌面端在没有窗口时复用缓存/插件动作。
    pub fn backend(&self) -> &PluginCenterBackend {
        &self.backend
    }

    /// 搜索框焦点句柄，宿主重新显示窗口后可再次聚焦。
    pub fn focus_handle(&self) -> &FocusHandle {
        &self.focus_handle
    }

    /// 切换亮暗主题；只改绘制色板，不影响选中项或查询。
    pub fn set_theme(&mut self, kind: ThemeKind, cx: &mut Context<Self>) {
        self.options.theme = CenterTheme::new(kind);
        cx.notify();
    }

    /// 当前主题，供验收切换与截图报告标注。
    pub fn theme(&self) -> CenterTheme {
        self.options.theme
    }

    /// 程序化设置查询文本（例如从启动器关键字进入插件中心）；与真实输入共用控制器。
    pub fn set_query_text(&mut self, text: &str, cx: &mut Context<Self>) {
        self.invalidate_pending_paste();
        self.query_field.set_text(text);
        self.controller
            .set_query(self.query_field.text().to_owned());
        cx.notify();
    }

    /// 切换页签并让选中项回落到可见列表。
    pub fn select_tab(&mut self, tab: CenterTab, cx: &mut Context<Self>) {
        self.controller.set_tab(tab);
        cx.notify();
    }

    /// 选中指定插件；不存在于当前筛选结果时保持原选中并返回 false。
    pub fn select_plugin(&mut self, plugin_id: &str, cx: &mut Context<Self>) -> bool {
        let selected = self.controller.select_plugin(plugin_id);
        cx.notify();
        selected
    }

    /// 当前是否存在阻塞背景交互的确认弹层（安装确认或清除数据二次确认）。
    fn has_active_modal(&self) -> bool {
        self.controller.state().confirmation.is_some()
            || self.controller.state().clear_data_confirmation.is_some()
    }

    /// 在后台刷新签名目录；当前已有任务时拒绝并提示先完成或取消。
    pub fn refresh_market(&mut self, cx: &mut Context<Self>) {
        if self.has_active_modal() {
            return;
        }
        if self.controller.state().job.is_some() {
            self.controller.set_notice(Notice::new(
                NoticeKind::Warning,
                "请等待当前任务结束",
                "同一时间只执行一个安装、刷新或插件动作，可先取消进行中的任务。",
                None,
                None,
            ));
            cx.notify();
            return;
        }
        let (job_id, cancel) = self.controller.begin_job(
            JobKind::Refresh,
            None,
            "市场目录",
            "正在连接市场",
            0.0,
            true,
        );
        let backend = self.backend.clone();
        let (tx, rx) = mpsc::channel();
        let tx_progress = tx.clone();
        std::thread::spawn(move || {
            let result = backend.refresh_catalog(&cancel, &mut |progress, stage| {
                let _ = tx_progress.send(WorkerEvent::JobProgress {
                    job_id,
                    progress,
                    stage: stage.to_owned(),
                });
            });
            let _ = tx.send(WorkerEvent::RefreshDone {
                job_id,
                result: result.map(Box::new),
            });
        });
        self.poll_worker(rx, cx);
        cx.notify();
    }

    /// 在后台下载并预检市场版本；完成后只打开确认弹层，不自动安装。
    pub fn start_market_install(&mut self, plugin_id: &str, version: &str, cx: &mut Context<Self>) {
        if self.has_active_modal() {
            return;
        }
        if self.controller.state().job.is_some() {
            self.controller.set_notice(Notice::new(
                NoticeKind::Warning,
                "请等待当前任务结束",
                "请完成或取消正在进行的安装/刷新后再开始新的下载。",
                None,
                None,
            ));
            cx.notify();
            return;
        }
        let plugin_name = self
            .controller
            .entries()
            .into_iter()
            .find(|entry| entry.id == plugin_id)
            .map(|entry| entry.name)
            .unwrap_or_else(|| plugin_id.to_owned());
        let (job_id, cancel) = self.controller.begin_job(
            JobKind::InstallPrepare,
            Some(plugin_id.to_owned()),
            plugin_name,
            "正在下载插件包",
            2.0,
            true,
        );
        let backend = self.backend.clone();
        let plugin_id_owned = plugin_id.to_owned();
        let version_owned = version.to_owned();
        let (tx, rx) = mpsc::channel();
        let tx_progress = tx.clone();
        std::thread::spawn(move || {
            let result = backend.prepare_market_install(
                &plugin_id_owned,
                &version_owned,
                &cancel,
                &mut |progress, stage| {
                    let _ = tx_progress.send(WorkerEvent::JobProgress {
                        job_id,
                        progress,
                        stage: stage.to_owned(),
                    });
                },
            );
            let _ = tx.send(WorkerEvent::PrepareDone {
                job_id,
                plugin_id: Some(plugin_id_owned),
                version: Some(version_owned),
                local: false,
                result: result.map(Box::new),
            });
        });
        self.poll_worker(rx, cx);
        cx.notify();
    }

    /// 本地打开路径展示名；只取文件名，不把完整目录写进提示或日志。
    fn local_import_display_name(path: &Path) -> String {
        crate::model::QueuedLocalImport::from_path(path.to_path_buf()).display_name
    }

    /// 判断当前是否存在会阻止立即预检的忙碌状态：后台任务、安装/清除确认、恢复提示。
    ///
    /// 恢复提示按“修复模态”同等对待，避免打开请求在用户尚未确认恢复结论时
    /// 抢占界面；所有这些状态解除后由 drain_queued_imports 自动继续队列。
    fn import_queue_busy(&self) -> bool {
        self.has_active_modal()
            || self.controller.state().job.is_some()
            || self.controller.state().recovery.is_some()
    }

    /// 当前路径是否正在预检或等待确认；用于同一路径重复打开时只回复执不重复排队。
    fn local_import_active(&self, path: &Path) -> bool {
        self.active_local_import_path.as_deref() == Some(path)
    }

    /// 提示当前路径正在处理或已在队列中，避免重复请求覆盖当前确认。
    fn notify_local_import_duplicate_active(&mut self, path: &Path, cx: &mut Context<Self>) {
        let display_name = Self::local_import_display_name(path);
        self.controller.set_notice(Notice::new(
            NoticeKind::Info,
            "该插件包正在处理中",
            format!("「{display_name}」正在预检或等待确认，未重复加入打开队列。"),
            None,
            None,
        ));
        cx.notify();
    }

    /// 仅在提示内容变化时写入，避免后台重试或重复请求反复刷新同一 toast。
    fn set_notice_if_changed(&mut self, kind: NoticeKind, title: &str, message: String) -> bool {
        let unchanged = self
            .controller
            .state()
            .notice
            .as_ref()
            .is_some_and(|notice| {
                notice.kind == kind && notice.title == title && notice.message == message
            });
        if !unchanged {
            self.controller
                .set_notice(Notice::new(kind, title, message, None, None));
        }
        !unchanged
    }

    /// 把忙碌时收到的路径加入有界队列并给出明确回执；重复/满额也分别提示。
    fn queue_local_import(
        &mut self,
        path: PathBuf,
        cx: &mut Context<Self>,
    ) -> LocalImportQueueOutcome {
        let display_name = Self::local_import_display_name(&path);
        let outcome = self.controller.enqueue_local_import(path);
        let changed = match &outcome {
            LocalImportQueueOutcome::Queued { position } => self.set_notice_if_changed(
                NoticeKind::Info,
                "已加入打开队列",
                format!(
                    "当前有任务或确认弹层进行中；「{display_name}」已排在第 {position} 位，空闲后将自动预检并逐个确认。"
                ),
            ),
            LocalImportQueueOutcome::Duplicate { position } => self.set_notice_if_changed(
                NoticeKind::Info,
                "已在打开队列中",
                format!("「{display_name}」已在队列第 {position} 位，重复请求不会重复预检。"),
            ),
            LocalImportQueueOutcome::Full { limit } => self.set_notice_if_changed(
                NoticeKind::Warning,
                "打开队列已满",
                format!(
                    "当前最多排队 {limit} 个插件包，未加入「{display_name}」；请等待当前任务或确认结束后重试。"
                ),
            ),
        };
        if changed {
            cx.notify();
        }
        outcome
    }

    /// 立即启动一个本地包预检并记录其路径与任务号，供去重和后续队列自动推进。
    fn start_local_import(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        let display_name = Self::local_import_display_name(&path);
        let (job_id, cancel) = self.controller.begin_job(
            JobKind::InstallPrepare,
            None,
            display_name,
            "正在预检本地插件包",
            10.0,
            true,
        );
        self.active_local_import_path = Some(path.clone());
        self.active_local_import_job = Some(job_id);
        let backend = self.backend.clone();
        let (tx, rx) = mpsc::channel();
        let tx_progress = tx.clone();
        std::thread::spawn(move || {
            let result = backend.prepare_local_import(&path, &cancel, &mut |progress, stage| {
                let _ = tx_progress.send(WorkerEvent::JobProgress {
                    job_id,
                    progress,
                    stage: stage.to_owned(),
                });
            });
            let _ = tx.send(WorkerEvent::PrepareDone {
                job_id,
                plugin_id: None,
                version: None,
                local: true,
                result: result.map(Box::new),
            });
        });
        self.poll_worker(rx, cx);
        cx.notify();
    }

    /// 在无任务、无弹层且无恢复提示时按 FIFO 启动下一个排队本地包；只预检，不自动确认。
    fn drain_queued_imports(&mut self, cx: &mut Context<Self>) {
        if self.import_queue_busy() || self.active_local_import_path.is_some() {
            return;
        }
        let Some(path) = self.controller.pop_queued_local_import() else {
            return;
        };
        self.start_local_import(path, cx);
    }

    /// 关闭恢复提示后推进等待中的打开队列；只清提示不触碰 P11 状态。
    fn dismiss_recovery_and_continue(&mut self, cx: &mut Context<Self>) {
        self.controller.dismiss_recovery();
        let _ = self.backend.take_recovery_report();
        self.drain_queued_imports(cx);
        cx.notify();
    }

    /// 在后台预检本地 `.runba` 包；拖入、文件选择与测试共用同一入口。
    ///
    /// 当前忙碌时不丢弃请求：同路径去重，新路径进入有界 FIFO 队列并显示回执；
    /// 空闲后自动逐个预检，每个包仍需用户单独确认，绝不自动安装。
    pub fn import_local_path(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        let _ = self.try_import_local_path(path, cx);
    }

    /// 尝试接收本地打开请求并返回可判断回执；运行时仅在确认入队/启动后移除在途路径。
    pub fn try_import_local_path(
        &mut self,
        path: PathBuf,
        cx: &mut Context<Self>,
    ) -> LocalImportDispatchOutcome {
        if self.local_import_active(&path) {
            self.notify_local_import_duplicate_active(&path, cx);
            return LocalImportDispatchOutcome::DuplicateActive;
        }
        if self.import_queue_busy() {
            return match self.queue_local_import(path, cx) {
                LocalImportQueueOutcome::Queued { position } => {
                    LocalImportDispatchOutcome::Queued { position }
                }
                LocalImportQueueOutcome::Duplicate { position } => {
                    LocalImportDispatchOutcome::DuplicateQueued { position }
                }
                LocalImportQueueOutcome::Full { limit } => {
                    LocalImportDispatchOutcome::RejectedFull { limit }
                }
            };
        }
        if !self.controller.state().queued_local_imports.is_empty() {
            let outcome = self.queue_local_import(path, cx);
            self.drain_queued_imports(cx);
            return match outcome {
                LocalImportQueueOutcome::Queued { position } => {
                    LocalImportDispatchOutcome::Queued { position }
                }
                LocalImportQueueOutcome::Duplicate { position } => {
                    LocalImportDispatchOutcome::DuplicateQueued { position }
                }
                LocalImportQueueOutcome::Full { limit } => {
                    LocalImportDispatchOutcome::RejectedFull { limit }
                }
            };
        }
        self.start_local_import(path, cx);
        LocalImportDispatchOutcome::Started
    }

    /// 公开拖入入口：真实 OS 拖放与验收都走这里，只接受 `.runba` 文件并立即进入预检。
    pub fn drop_paths<P: AsRef<std::path::Path>>(
        &mut self,
        paths: &[P],
        cx: &mut Context<Self>,
    ) -> bool {
        self.controller.set_drag_hover(false);
        let package = paths.iter().map(|path| path.as_ref()).find(|path| {
            path.extension()
                .and_then(|ext| ext.to_str())
                .is_some_and(|ext| ext.eq_ignore_ascii_case("runba"))
        });
        match package {
            Some(path) => {
                self.import_local_path(path.to_path_buf(), cx);
                true
            }
            None => {
                self.controller.set_notice(Notice::new(
                    NoticeKind::Warning,
                    "未找到 .runba 插件包",
                    "请拖入 .runba 文件，或在插件中心点击“导入本地包”选择文件。",
                    None,
                    None,
                ));
                cx.notify();
                false
            }
        }
    }

    /// 打开系统文件选择器选择本地包；选择结果在后台预检。
    pub fn pick_local_file(&mut self, cx: &mut Context<Self>) {
        if self.has_active_modal() {
            return;
        }
        let receiver = cx.prompt_for_paths(gpui_kit::PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some("选择 .runba 插件包".into()),
        });
        cx.spawn(async move |weak, cx| {
            if let Ok(Ok(Some(paths))) = receiver.await
                && let Some(path) = paths.into_iter().next()
            {
                let _ = weak.update(cx, |view, cx| {
                    view.import_local_path(path, cx);
                });
            }
        })
        .detach();
    }

    /// 用户点击确认弹层的确认按钮：调用 P11 可取消事务，弹层保留为进度视图直到结束。
    pub fn confirm_install(&mut self, cx: &mut Context<Self>) {
        let Some(confirmation) = self.controller.state().confirmation.clone() else {
            return;
        };
        if self.controller.state().job.is_some() {
            return;
        }
        let report = confirmation.report.clone();
        let plugin_id = report.manifest.id.as_str().to_owned();
        let version = report.manifest.version.as_str().to_owned();
        let plugin_name = report.manifest.name.clone();
        let local_import = confirmation.local;
        let preflight_id = confirmation.preflight_id.clone();
        let approval = InstallApproval {
            approved_permissions: report.required_approval.clone(),
        };
        let (job_id, cancel) = self.controller.begin_job(
            JobKind::InstallConfirm,
            Some(plugin_id.clone()),
            plugin_name,
            "正在复核包摘要并写入插件版本",
            10.0,
            true,
        );
        let backend = self.backend.clone();
        let (tx, rx) = mpsc::channel();
        let tx_progress = tx.clone();
        std::thread::spawn(move || {
            let result = backend.confirm_preflight(
                &preflight_id,
                &approval,
                &cancel,
                &mut |progress, stage| {
                    let _ = tx_progress.send(WorkerEvent::JobProgress {
                        job_id,
                        progress,
                        stage: stage.to_owned(),
                    });
                },
            );
            // P11 在全新安装健康失败时会保留 Failed 记录并允许修复，错误返回不携带快照；
            // 视图必须回读权威列表，否则用户看不到修复入口。
            let failure_snapshot = if result.is_err() {
                let snapshot = backend.installed_snapshot();
                Some(Box::new((snapshot.installed, snapshot.retained)))
            } else {
                None
            };
            let _ = tx.send(WorkerEvent::ConfirmDone {
                job_id,
                plugin_id: Some(plugin_id),
                version: Some(version),
                local_import,
                result: result.map(Box::new),
                failure_snapshot,
            });
        });
        self.poll_worker(rx, cx);
        cx.notify();
    }

    /// 取消待确认安装：关闭弹层并让后台丢弃临时包与 P11 待确认令牌。
    pub fn cancel_confirmation(&mut self, cx: &mut Context<Self>) {
        let Some(confirmation) = self.controller.dismiss_confirmation() else {
            return;
        };
        let was_local = confirmation.local;
        let backend = self.backend.clone();
        let preflight_id = confirmation.preflight_id;
        std::thread::spawn(move || backend.discard_preflight(&preflight_id));
        if was_local {
            self.active_local_import_job = None;
            self.active_local_import_path = None;
        }
        self.drain_queued_imports(cx);
        self.controller.set_notice(Notice::new(
            NoticeKind::Warning,
            "已取消安装",
            "未写入任何插件版本，临时下载包已清理。",
            None,
            None,
        ));
        cx.notify();
    }

    /// 请求取消当前后台任务；下载与切换前的确认阶段会协作停止并清理临时文件。
    pub fn cancel_active_job(&mut self, cx: &mut Context<Self>) {
        if self.controller.request_cancel() {
            cx.notify();
        }
    }

    /// 执行后台管理动作：禁用、启用、修复、卸载或清除独立数据。
    ///
    /// 清除数据是破坏性不可撤销动作，必须先经 UI 二次确认；直接请求同样只打开确认弹层。
    pub fn management_action(
        &mut self,
        plugin_id: &str,
        action: ManagementAction,
        cx: &mut Context<Self>,
    ) {
        if action == ManagementAction::ClearData {
            self.request_clear_data_confirmation(plugin_id, cx);
            return;
        }
        self.run_management_action(plugin_id, action, cx);
    }

    /// 打开清除插件数据二次确认弹层；不调用后台删除。
    pub fn request_clear_data_confirmation(&mut self, plugin_id: &str, cx: &mut Context<Self>) {
        if self.has_active_modal() {
            return;
        }
        if self.controller.state().job.is_some() {
            self.controller.set_notice(Notice::new(
                NoticeKind::Warning,
                "请等待当前任务结束",
                "请先完成或取消当前任务再清理插件数据。",
                None,
                None,
            ));
            cx.notify();
            return;
        }
        let name = self
            .controller
            .entries()
            .into_iter()
            .find(|entry| entry.id == plugin_id)
            .map(|entry| entry.name)
            .or_else(|| {
                self.controller
                    .state()
                    .retained
                    .iter()
                    .find(|entry| entry.info.plugin_id == plugin_id)
                    .map(|entry| entry.name.clone())
            })
            .unwrap_or_else(|| plugin_id.to_owned());
        if !self
            .controller
            .request_clear_data_confirmation(plugin_id, name)
        {
            self.controller.set_notice(Notice::new(
                NoticeKind::Warning,
                "无法清除数据",
                "该插件没有可清理的独立数据目录。",
                None,
                None,
            ));
        }
        cx.notify();
    }

    /// 取消清除数据确认：只关闭弹层，不调用后台且不修改任何数据。
    pub fn cancel_clear_data_confirmation(&mut self, cx: &mut Context<Self>) {
        if self.controller.cancel_clear_data_confirmation().is_some() {
            self.drain_queued_imports(cx);
            self.controller.set_notice(Notice::new(
                NoticeKind::Info,
                "已取消清除数据",
                "未删除任何插件数据，插件与数据保持不变。",
                None,
                None,
            ));
            cx.notify();
        }
    }

    /// 用户明确点击确认后才执行清除数据；确认状态一次性取出，取消或关闭均不会误删。
    pub fn confirm_clear_data_confirmation(&mut self, cx: &mut Context<Self>) {
        if self.controller.state().job.is_some() {
            return;
        }
        let Some(confirmation) = self.controller.take_clear_data_confirmation() else {
            return;
        };
        self.run_management_action(&confirmation.plugin_id, ManagementAction::ClearData, cx);
    }

    /// 已确认管理动作的后台执行主体；清除数据只从二次确认入口进入这里。
    fn run_management_action(
        &mut self,
        plugin_id: &str,
        action: ManagementAction,
        cx: &mut Context<Self>,
    ) {
        if self.has_active_modal() {
            return;
        }
        if self.controller.state().job.is_some() {
            self.controller.set_notice(Notice::new(
                NoticeKind::Warning,
                "请等待当前任务结束",
                "请先完成或取消当前任务再操作插件状态。",
                None,
                None,
            ));
            cx.notify();
            return;
        }
        let name = self
            .controller
            .entries()
            .into_iter()
            .find(|entry| entry.id == plugin_id)
            .map(|entry| entry.name)
            .unwrap_or_else(|| plugin_id.to_owned());
        let stage = match action {
            ManagementAction::Disable => "正在停止插件实例并禁用",
            ManagementAction::Enable => "正在启用插件并执行健康检查",
            ManagementAction::Repair => "正在重新校验并修复插件",
            ManagementAction::Uninstall => "正在停止插件并卸载",
            ManagementAction::ClearData => "正在清除插件独立数据",
        };
        let (job_id, _cancel) = self.controller.begin_job(
            JobKind::PluginAction,
            Some(plugin_id.to_owned()),
            name,
            stage,
            20.0,
            false,
        );
        let backend = self.backend.clone();
        let plugin_id_owned = plugin_id.to_owned();
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            let result = match action {
                ManagementAction::Disable => backend.disable_plugin(&plugin_id_owned),
                ManagementAction::Enable => backend.enable_plugin(&plugin_id_owned),
                ManagementAction::Repair => backend.repair_plugin(&plugin_id_owned),
                ManagementAction::Uninstall => backend.uninstall_plugin(&plugin_id_owned),
                ManagementAction::ClearData => backend.clear_plugin_data(&plugin_id_owned),
            };
            let _ = tx.send(WorkerEvent::ManagementDone {
                job_id,
                plugin_id: plugin_id_owned,
                action,
                result: result.map(Box::new),
            });
        });
        self.poll_worker(rx, cx);
        cx.notify();
    }

    /// 触发当前选中插件的主操作：安装/更新、立即使用、启用或修复。
    pub fn trigger_primary_for_selected(&mut self, cx: &mut Context<Self>) {
        if self.has_active_modal() {
            return;
        }
        let Some(entry) = self.controller.selected_entry() else {
            return;
        };
        self.trigger_primary(&entry, cx);
    }

    /// 按条目状态执行唯一主操作；与详情按钮点击共用同一实现，避免键盘和鼠标分歧。
    fn trigger_primary(&mut self, entry: &PluginEntryView, cx: &mut Context<Self>) {
        if self.controller.state().job.is_some() {
            return;
        }
        if let Some(installed) = &entry.installed {
            match installed.summary.state {
                runba_plugin_manager::PluginState::Failed => {
                    self.management_action(&entry.id, ManagementAction::Repair, cx);
                    return;
                }
                runba_plugin_manager::PluginState::Disabled => {
                    self.management_action(&entry.id, ManagementAction::Enable, cx);
                    return;
                }
                runba_plugin_manager::PluginState::Active => {
                    if let Some(version) = &entry.update_version {
                        self.start_market_install(&entry.id, version, cx);
                        return;
                    }
                    self.emit_use_plugin(&entry.id, &installed.summary.version, cx);
                    return;
                }
            }
        }
        if let Some(target) = &entry.target {
            self.start_market_install(&entry.id, target.version.as_str(), cx);
        }
    }

    /// 发出立即使用事件，供桌面宿主关闭插件中心并打开对应插件面板/命令。
    fn emit_use_plugin(&mut self, plugin_id: &str, version: &str, cx: &mut Context<Self>) {
        cx.emit(PluginCenterEvent::UsePlugin {
            plugin_id: plugin_id.to_owned(),
            version: version.to_owned(),
        });
        self.controller.dismiss_notice();
        cx.notify();
    }

    /// 执行提示条动作：重试市场刷新、重试安装、立即使用或关闭中断恢复提示。
    pub fn activate_notice_action(&mut self, action: NoticeAction, cx: &mut Context<Self>) {
        if self.has_active_modal() {
            return;
        }
        match action {
            NoticeAction::RefreshMarket => {
                self.controller.dismiss_notice();
                self.refresh_market(cx);
            }
            NoticeAction::RetryInstall { plugin_id, version } => {
                self.controller.dismiss_notice();
                if let Some(entry) = self
                    .controller
                    .entries()
                    .into_iter()
                    .find(|entry| entry.id == plugin_id)
                {
                    if entry.local_only() {
                        self.controller.set_notice(Notice::new(
                            NoticeKind::Warning,
                            "本地插件包需要重新选择",
                            "本地来源不会保存原始路径；请重新拖入或点击“导入本地包”。",
                            None,
                            None,
                        ));
                    } else if let Some(version) = version.or(entry.update_version) {
                        self.start_market_install(&entry.id, &version, cx);
                    }
                }
            }
            NoticeAction::UsePlugin { plugin_id } => {
                let version = self
                    .controller
                    .state()
                    .installed
                    .iter()
                    .find(|details| details.summary.id == plugin_id)
                    .map(|details| details.summary.version.clone())
                    .unwrap_or_default();
                self.emit_use_plugin(&plugin_id, &version, cx);
            }
            NoticeAction::DismissRecovery => {
                self.dismiss_recovery_and_continue(cx);
            }
        }
    }

    /// 前台定时轮询后台通道，把进度与完成事件交给实体更新；收到完成事件后退出循环。
    fn poll_worker(&mut self, rx: Receiver<WorkerEvent>, cx: &mut Context<Self>) {
        cx.spawn(async move |weak, cx| {
            loop {
                cx.background_executor()
                    .timer(Duration::from_millis(20))
                    .await;
                let mut events = Vec::new();
                let mut done = false;
                loop {
                    match rx.try_recv() {
                        Ok(event) => {
                            if matches!(
                                event,
                                WorkerEvent::RefreshDone { .. }
                                    | WorkerEvent::PrepareDone { .. }
                                    | WorkerEvent::ConfirmDone { .. }
                                    | WorkerEvent::ManagementDone { .. }
                            ) {
                                done = true;
                            }
                            events.push(event);
                        }
                        Err(TryRecvError::Empty) => break,
                        Err(TryRecvError::Disconnected) => {
                            done = true;
                            break;
                        }
                    }
                }
                let alive = weak
                    .update(cx, |view, cx| {
                        for event in events {
                            view.apply_worker_event(event, cx);
                        }
                    })
                    .is_ok();
                if !alive || done {
                    break;
                }
            }
        })
        .detach();
    }

    /// 应用单条后台事件；只处理当前 job_id 的进度与结果，过期回调直接丢弃。
    fn apply_worker_event(&mut self, event: WorkerEvent, cx: &mut Context<Self>) {
        match event {
            WorkerEvent::JobProgress {
                job_id,
                progress,
                stage,
            } => {
                if self.controller.update_job_stage(job_id, progress, stage) {
                    cx.notify();
                }
            }
            WorkerEvent::RefreshDone { job_id, result } => {
                let status = self.backend.market_status();
                let catalog = self.backend.current_catalog();
                let was_current = self
                    .controller
                    .state()
                    .job
                    .as_ref()
                    .is_some_and(|job| job.id == job_id && job.kind == JobKind::Refresh);
                if was_current {
                    self.controller
                        .apply_refresh(result.map(|outcome| *outcome), status, catalog);
                    cx.notify();
                }
            }
            WorkerEvent::PrepareDone {
                job_id,
                plugin_id,
                version,
                local,
                result,
            } => {
                let current_local_job = local && self.active_local_import_job == Some(job_id);
                let local_path = if current_local_job {
                    self.active_local_import_path.clone()
                } else {
                    None
                };
                let mut confirmed_local = false;
                let mut requeue_local = None;
                match result {
                    Ok(prepared) => {
                        let applied = self.controller.apply_prepare_success(job_id, *prepared);
                        if applied && current_local_job {
                            self.active_local_import_job = None;
                            self.active_local_import_path = local_path;
                            confirmed_local = true;
                        } else if !applied && current_local_job {
                            requeue_local = local_path;
                        }
                    }
                    Err(error) => {
                        self.controller
                            .apply_prepare_error(job_id, plugin_id, version, error);
                    }
                }
                if current_local_job && !confirmed_local {
                    self.active_local_import_job = None;
                    self.active_local_import_path = None;
                    if let Some(path) = requeue_local {
                        let _ = self.queue_local_import(path, cx);
                    }
                }
                cx.notify();
            }
            WorkerEvent::ConfirmDone {
                job_id,
                plugin_id,
                version,
                local_import,
                result,
                failure_snapshot,
            } => {
                let settled = match result {
                    Ok(outcome) => {
                        let outcome = *outcome;
                        let changed_id = outcome.receipt.plugin_id.clone();
                        let applied =
                            self.controller
                                .apply_confirm_success(job_id, outcome, local_import);
                        if applied {
                            cx.emit(PluginCenterEvent::PluginsChanged {
                                plugin_id: changed_id,
                            });
                        }
                        applied
                    }
                    Err(error) => {
                        if let Some(snapshot) = failure_snapshot {
                            let (installed, retained) = *snapshot;
                            self.controller.set_installed(installed, retained);
                        }
                        self.controller.apply_confirm_error(
                            job_id,
                            plugin_id,
                            version,
                            local_import,
                            error,
                        )
                    }
                };
                if settled && local_import {
                    self.active_local_import_job = None;
                    self.active_local_import_path = None;
                }
                cx.notify();
            }
            WorkerEvent::ManagementDone {
                job_id,
                plugin_id,
                action,
                result,
            } => {
                match result {
                    Ok(outcome) => {
                        let uninstalled = action == ManagementAction::Uninstall;
                        if self
                            .controller
                            .apply_management_success(job_id, &plugin_id, action, *outcome)
                        {
                            cx.emit(PluginCenterEvent::PluginsChanged {
                                plugin_id: plugin_id.clone(),
                            });
                            if uninstalled {
                                cx.emit(PluginCenterEvent::Uninstalled {
                                    plugin_id: plugin_id.clone(),
                                });
                            }
                        }
                    }
                    Err(error) => {
                        self.controller
                            .apply_management_error(job_id, action, error);
                    }
                }
                cx.notify();
            }
        }
        // 任一后台任务的当前 job 完成/失败后，如果没有弹层或恢复提示则自动推进排队预检。
        self.drain_queued_imports(cx);
    }

    /// 同步查询文本缓冲到控制器；只在文本实际变化时刷新筛选结果。
    fn sync_query_from_field(&mut self) {
        let text = self.query_field.text().to_owned();
        self.controller.set_query(text);
    }

    /// 使尚未完成的异步剪贴板读取失效；任何按键或输入编辑都会改变粘贴目标。
    fn invalidate_pending_paste(&mut self) {
        self.paste_generation = self.paste_generation.wrapping_add(1);
    }

    /// 将剪贴板纯文本写入搜索框当前选区并同步筛选；组合态或弹层打开时不触碰输入。
    ///
    /// 单行清洗与选区归并沿用 `TextField`，反馈只使用固定文案，不回显剪贴板正文。
    fn apply_paste_text(
        &mut self,
        text: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if text.is_empty() || self.has_active_modal() || self.query_field.is_composing() {
            return false;
        }
        let outcome = self.query_field.replace_text_in_range(None, text);
        if outcome.text_changed {
            self.sync_query_from_field();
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
        item: &ClipboardItem,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.has_active_modal() || self.query_field.is_composing() {
            return;
        }
        let Some(text) = clipboard_item_plain_text(item) else {
            self.report_paste_issue(ClipboardPasteIssue::Unsupported, cx);
            return;
        };
        if text.is_empty() {
            self.report_paste_issue(ClipboardPasteIssue::Empty, cx);
            return;
        }
        self.apply_paste_text(&text, window, cx);
    }

    /// 用户显式 Ctrl/⌘+V 时读取剪贴板；同步读取为空时回退异步读取，并丢弃过期响应。
    fn request_clipboard_paste(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if self.has_active_modal() || self.query_field.is_composing() {
            return false;
        }
        self.invalidate_pending_paste();
        let generation = self.paste_generation;
        if let Some(item) = cx.read_from_clipboard() {
            self.paste_clipboard_item(&item, window, cx);
            return true;
        }
        let read = cx.read_from_clipboard_async();
        cx.spawn_in(window, async move |view, cx| {
            let result = read.await;
            let _ = cx.update(|window, app| {
                let _ = view.update(app, |view, cx| {
                    if view.paste_generation != generation
                        || view.has_active_modal()
                        || view.query_field.is_composing()
                    {
                        return;
                    }
                    match result {
                        Ok(Some(item)) => view.paste_clipboard_item(&item, window, cx),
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

    /// 显示不包含剪贴板正文的固定粘贴反馈；不读取、不记录剪贴板内容。
    fn report_paste_issue(&mut self, issue: ClipboardPasteIssue, cx: &mut Context<Self>) {
        let (kind, title, message) = match issue {
            ClipboardPasteIssue::Empty => (
                NoticeKind::Warning,
                "剪贴板没有可粘贴的文本",
                "搜索框保持不变，可复制文本后再次按 Ctrl/⌘+V 重试，或继续输入。",
            ),
            ClipboardPasteIssue::Unsupported => (
                NoticeKind::Warning,
                "剪贴板内容不是文本",
                "当前仅支持粘贴纯文本，搜索框保持不变。",
            ),
            ClipboardPasteIssue::Unavailable => (
                NoticeKind::Error,
                "无法读取剪贴板",
                "当前环境无法访问剪贴板，搜索框保持不变，可继续输入或稍后重试。",
            ),
            ClipboardPasteIssue::Denied => (
                NoticeKind::Error,
                "剪贴板访问被拒绝",
                "未读取剪贴板内容，搜索框保持不变；请允许访问或继续手动输入。",
            ),
        };
        self.controller
            .set_notice(Notice::new(kind, title, message, None, None));
        cx.notify();
    }

    /// 键盘处理：搜索编辑优先，方向键切换列表，Esc 逐层退出，Enter 触发主操作。
    /// 输入法组合期间候选键、回车、Esc 与粘贴全部交给平台输入法，不切换或确认任何条目。
    fn on_key_down(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let key = event.keystroke.key.as_str();
        let key_lower = key.to_ascii_lowercase();
        let modifiers = event.keystroke.modifiers;
        let has_modal = self.has_active_modal();
        let composing = self.query_field.is_composing();
        self.invalidate_pending_paste();
        let mut handled = false;
        let mut query_changed = false;
        match key_lower.as_str() {
            "escape" if !composing => {
                if self.controller.state().clear_data_confirmation.is_some() {
                    self.cancel_clear_data_confirmation(cx);
                } else if self.controller.state().confirmation.is_some() {
                    if self.controller.state().job.is_none() {
                        self.cancel_confirmation(cx);
                    }
                } else if !self.query_field.text().is_empty() {
                    self.query_field.clear();
                    query_changed = true;
                } else {
                    cx.emit(PluginCenterEvent::BackRequested);
                }
                handled = true;
            }
            "enter" if !has_modal && !composing => {
                self.trigger_primary_for_selected(cx);
                handled = true;
            }
            "up" if !has_modal && !composing => {
                self.controller.move_selection(-1);
                handled = true;
            }
            "down" if !has_modal && !composing => {
                self.controller.move_selection(1);
                handled = true;
            }
            "backspace" if !has_modal && !composing => {
                if self.query_field.backspace() {
                    query_changed = true;
                }
                handled = true;
            }
            "delete" if !has_modal && !composing => {
                if self.query_field.delete_forward() {
                    query_changed = true;
                }
                handled = true;
            }
            "left" if !has_modal && !composing => {
                self.query_field.move_left(modifiers.shift);
                handled = true;
            }
            "right" if !has_modal && !composing => {
                self.query_field.move_right(modifiers.shift);
                handled = true;
            }
            "home" if !has_modal && !composing => {
                self.query_field.move_home(modifiers.shift);
                handled = true;
            }
            "end" if !has_modal && !composing => {
                self.query_field.move_end(modifiers.shift);
                handled = true;
            }
            "a" if !has_modal && !composing && modifiers.control => {
                self.query_field.select_all();
                handled = true;
            }
            "v" if !has_modal && !composing && is_paste_shortcut(&key_lower, modifiers) => {
                handled = self.request_clipboard_paste(window, cx);
            }
            _ => {}
        }
        if query_changed {
            self.sync_query_from_field();
            window.invalidate_character_coordinates();
        }
        if handled {
            cx.stop_propagation();
            cx.notify();
        }
    }

    /// 文件拖入：只识别 `.runba` 并立即进入本地预检，不读取其他文件内容。
    fn on_paths_dropped(
        &mut self,
        paths: &ExternalPaths,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.drag_generation = self.drag_generation.wrapping_add(1);
        self.controller.set_drag_hover(false);
        self.drop_paths(paths.paths(), cx);
        window.focus(&self.focus_handle, cx);
        cx.notify();
    }

    /// 拖拽经过窗口时点亮虚线提示层，240ms 无新移动自动熄灭防止残留。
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
                .timer(Duration::from_millis(240))
                .await;
            let _ = weak.update(cx, |this, cx| {
                if this.drag_generation == generation && this.controller.state().drag_hover {
                    this.controller.set_drag_hover(false);
                    cx.notify();
                }
            });
        })
        .detach();
    }

    /// 滚轮滚动列表/详情由 GPUI 的 overflow_y_scroll 容器处理，不需要整窗状态。
    fn build_root(&self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let theme = self.options.theme;
        let palette = theme.palette();
        let state = self.controller.state().clone();
        let entries = self.controller.visible_entries();
        let selected = self.controller.selected_entry();
        let counts = self.controller.nav_counts();
        let categories = self.controller.categories();
        let viewport = window.viewport_size();
        let mut children: Vec<AnyElement> = Vec::new();
        children.push(self.build_topbar(&state, palette, cx));
        children.push(
            div()
                .flex()
                .flex_1()
                .min_h(px(0.0))
                .w_full()
                .child(self.build_nav(&state, &counts, &categories, palette, cx))
                .child(self.build_list(&state, &entries, &categories, palette, cx))
                .child(self.build_detail(&state, selected.as_ref(), palette, cx))
                .into_any_element(),
        );
        if theme.is_dark() {
            // 暗色保持原型石墨背景，额外不需要装饰层。
        }
        if let Some(confirmation) = &state.confirmation {
            children.push(self.build_modal(confirmation, &state, palette, viewport, cx));
        } else if let Some(clear_confirmation) = &state.clear_data_confirmation {
            children.push(self.build_clear_data_modal(clear_confirmation, palette, cx));
        } else if let Some(notice) = &state.notice {
            children.push(self.build_toast(notice, palette, viewport, cx));
        }
        if state.drag_hover {
            children.push(
                div()
                    .absolute()
                    .top(px(8.0))
                    .left(px(8.0))
                    .right(px(8.0))
                    .bottom(px(8.0))
                    .rounded(px(12.0))
                    .border_1()
                    .border_dashed()
                    .border_color(palette.accent_line)
                    .bg::<Hsla>(if theme.is_dark() {
                        rgba(0x15161AE6).into()
                    } else {
                        rgba(0xFAFAFBEE).into()
                    })
                    .flex()
                    .items_center()
                    .justify_center()
                    .text_color(palette.accent)
                    .font(ui_font(550.0))
                    .text_size(px(13.0))
                    .child("松开以预检并导入 .runba 插件包")
                    .into_any_element(),
            );
        }

        div()
            .id("runba-plugin-center-root")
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
            .key_context("runba-plugin-center")
            .on_key_down(cx.listener(Self::on_key_down))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _event: &MouseDownEvent, window, cx| {
                    if !this.has_active_modal() {
                        window.focus(&this.focus_handle, cx);
                    }
                    cx.notify();
                }),
            )
            .on_drop::<ExternalPaths>(cx.listener(Self::on_paths_dropped))
            .on_drag_move::<ExternalPaths>(cx.listener(
                |this, event: &DragMoveEvent<ExternalPaths>, _window, cx| {
                    this.on_paths_drag_move(event, cx);
                },
            ))
            .children(children)
            .into_any_element()
    }

    /// 顶栏：返回、标题/序号、搜索输入框、刷新与关闭，布局对应原型 `.ws-top`。
    fn build_topbar(
        &self,
        state: &PluginCenterState,
        palette: runba_launcher_view::theme::ThemePalette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let refreshing = state
            .job
            .as_ref()
            .is_some_and(|job| job.kind == JobKind::Refresh);
        let mut subtitle = if !state.market.configured {
            "正式市场未配置 · 仅本地导入".to_owned()
        } else if state.market.is_isolated_snapshot() {
            match state.market.sequence {
                Some(sequence) => format!("隔离测试快照（非正式发布）· 序号 {sequence}"),
                None => "隔离测试快照（非正式发布）".to_owned(),
            }
        } else if let Some(error) = &state.market.refresh_error {
            if state.market.offline {
                "离线缓存".to_owned()
            } else {
                format!("目录更新失败：{}", truncate_text(error, 26))
            }
        } else if let Some(sequence) = state.market.sequence {
            format!("已签名目录 · 序号 {sequence}")
        } else {
            "已签名目录 · 等待同步".to_owned()
        };
        if state.queued_local_import_count() > 0 {
            subtitle = format!(
                "{subtitle} · 待打开 {} 个",
                state.queued_local_import_count()
            );
        }
        div()
            .flex_none()
            .h(px(TOPBAR_HEIGHT))
            .w_full()
            .flex()
            .items_center()
            .gap(px(10.0))
            .pl(px(14.0))
            .pr(px(14.0))
            .border_b_1()
            .border_color(palette.line)
            .child(
                div()
                    .id("plugin-center-back")
                    .size(px(28.0))
                    .rounded(px(7.0))
                    .flex()
                    .items_center()
                    .justify_center()
                    .cursor_pointer()
                    .hover(move |style| style.bg(palette.hover))
                    .on_click(cx.listener(|_this, _event: &ClickEvent, _window, cx| {
                        cx.emit(PluginCenterEvent::BackRequested);
                    }))
                    .child(mono_icon("back", 17.0, palette.muted)),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.0))
                    .min_w(px(0.0))
                    .child(
                        div()
                            .font(ui_font(620.0))
                            .text_size(px(14.0))
                            .text_color(palette.text)
                            .whitespace_nowrap()
                            .child("插件中心"),
                    )
                    .child(
                        div()
                            .font(ui_font(420.0))
                            .text_size(px(10.5))
                            .text_color(palette.faint)
                            .whitespace_nowrap()
                            .overflow_hidden()
                            .text_ellipsis()
                            .child(subtitle),
                    ),
            )
            .child(div().flex_1())
            .child(self.build_search_box(palette, cx))
            .child(
                div()
                    .id("plugin-center-refresh")
                    .size(px(28.0))
                    .rounded(px(7.0))
                    .flex()
                    .items_center()
                    .justify_center()
                    .cursor_pointer()
                    .hover(move |style| style.bg(palette.hover))
                    .on_click(cx.listener(|this, _event: &ClickEvent, _window, cx| {
                        this.refresh_market(cx);
                    }))
                    .child(mono_icon(
                        "refresh",
                        16.0,
                        if refreshing {
                            palette.accent
                        } else {
                            palette.muted
                        },
                    )),
            )
            .child(
                div()
                    .id("plugin-center-close")
                    .size(px(28.0))
                    .rounded(px(7.0))
                    .flex()
                    .items_center()
                    .justify_center()
                    .cursor_pointer()
                    .hover(move |style| style.bg(palette.hover))
                    .on_click(cx.listener(|_this, _event: &ClickEvent, _window, cx| {
                        cx.emit(PluginCenterEvent::CloseRequested);
                    }))
                    .child(mono_icon("close", 16.0, palette.muted)),
            )
            .into_any_element()
    }

    /// 搜索框：固定 250×31，内含画布输入处理器，支持真实键盘/输入法与光标绘制。
    fn build_search_box(
        &self,
        palette: runba_launcher_view::theme::ThemePalette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        div()
            .relative()
            .w(px(250.0))
            .h(px(31.0))
            .flex_none()
            .rounded(px(8.0))
            .border_1()
            .border_color(palette.line)
            .bg(palette.card)
            .flex()
            .items_center()
            .gap(px(6.0))
            .pl(px(9.0))
            .pr(px(8.0))
            .cursor_text()
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _event: &MouseDownEvent, window, cx| {
                    window.focus(&this.focus_handle, cx);
                    cx.notify();
                }),
            )
            .child(mono_icon("search", 14.0, palette.faint))
            .child(self.build_query_canvas(palette, cx))
            .into_any_element()
    }

    /// 构建搜索画布：绘制占位符/文本/选区/组合区/光标，同时注册 GPUI 输入处理器。
    fn build_query_canvas(
        &self,
        palette: runba_launcher_view::theme::ThemePalette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let entity = cx.entity();
        let focus = self.focus_handle.clone();
        let metrics = self.field_metrics.clone();
        let text = self.query_field.text().to_owned();
        let selection = self.query_field.selection();
        let marked = self.query_field.marked();
        canvas(
            |_bounds, _window, _cx| {},
            move |bounds, _prepaint, window, cx| {
                window.handle_input(
                    &focus,
                    gpui_kit::ElementInputHandler::new(bounds, entity.clone()),
                    cx,
                );
                let focused = focus.is_focused(window);
                let font_size = px(11.5);
                let line_height = px(16.0);
                let available = bounds.size.width.as_f32().max(24.0);
                let text_top = ((bounds.size.height.as_f32() - 16.0) / 2.0).max(0.0);
                if text.is_empty() {
                    let placeholder = "搜索插件、能力或作者…";
                    let runs = [TextRun {
                        len: placeholder.len(),
                        font: ui_font(420.0),
                        color: palette.placeholder,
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
                    metrics.set(FieldMetrics {
                        caret_x: 0.0,
                        y: text_top,
                        height: 16.0,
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

    /// 左侧导航：发现/已安装/可更新、分类计数、本地导入按钮与同步状态脚注。
    fn build_nav(
        &self,
        state: &PluginCenterState,
        counts: &crate::controller::NavCounts,
        categories: &[crate::controller::CategoryInfo],
        palette: runba_launcher_view::theme::ThemePalette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let mut nav = div()
            .flex_none()
            .w(px(NAV_WIDTH))
            .h_full()
            .border_r_1()
            .border_color(palette.line)
            .flex()
            .flex_col()
            .py(px(12.0))
            .px(px(9.0));
        nav = nav.child(self.nav_item(
            NavSpec {
                id: "plugin-center-nav-discover",
                label: "发现",
                icon: "sparkle",
                active: state.tab == CenterTab::Discover,
                count: None,
                badge: None,
                tab: CenterTab::Discover,
            },
            palette,
            cx,
        ));
        nav = nav.child(self.nav_item(
            NavSpec {
                id: "plugin-center-nav-installed",
                label: "已安装",
                icon: "check",
                active: state.tab == CenterTab::Installed,
                count: Some(counts.installed),
                badge: None,
                tab: CenterTab::Installed,
            },
            palette,
            cx,
        ));
        nav = nav.child(self.nav_item(
            NavSpec {
                id: "plugin-center-nav-updates",
                label: "可更新",
                icon: "download",
                active: state.tab == CenterTab::Updates,
                count: None,
                badge: (counts.updates > 0).then_some(counts.updates),
                tab: CenterTab::Updates,
            },
            palette,
            cx,
        ));
        nav = nav.child(
            div()
                .mt(px(10.0))
                .mb(px(5.0))
                .px(px(9.0))
                .pb(px(4.0))
                .pt(px(12.0))
                .font(ui_font(600.0))
                .text_size(px(9.5))
                .text_color(palette.faint)
                .child("分类"),
        );
        let catalog_count = self
            .controller
            .entries()
            .iter()
            .filter(|entry| entry.catalog.is_some())
            .count();
        nav = nav.child(self.nav_item(
            NavSpec {
                id: "plugin-center-nav-all",
                label: "全部",
                icon: "grid",
                active: matches!(state.tab, CenterTab::Discover) && state.query.is_empty(),
                count: Some(catalog_count),
                badge: None,
                tab: CenterTab::Discover,
            },
            palette,
            cx,
        ));
        for category in categories {
            let tab = CenterTab::Category(category.id.clone());
            let active = state.tab == tab;
            let id = format!("plugin-center-nav-category-{}", category.id);
            let item = self.nav_item(
                NavSpec {
                    id: &id,
                    label: &category.name,
                    icon: category_icon(&category.id),
                    active,
                    count: Some(category.count),
                    badge: None,
                    tab,
                },
                palette,
                cx,
            );
            nav = nav.child(item);
        }
        nav = nav.child(div().flex_1());
        nav = nav.child(
            div()
                .id("plugin-center-import")
                .h(px(33.0))
                .mb(px(8.0))
                .w_full()
                .rounded(px(7.0))
                .border_1()
                .border_color(palette.line)
                .bg(palette.card)
                .flex()
                .items_center()
                .justify_center()
                .gap(px(7.0))
                .cursor_pointer()
                .hover(move |style| style.bg(palette.card_strong))
                .on_click(cx.listener(|this, _event: &ClickEvent, window, cx| {
                    window.focus(&this.focus_handle, cx);
                    this.pick_local_file(cx);
                }))
                .child(mono_icon("upload", 14.0, palette.text2))
                .child(
                    div()
                        .font(ui_font(520.0))
                        .text_size(px(11.5))
                        .text_color(palette.text2)
                        .child("导入本地包"),
                ),
        );
        let sync_text = sync_footer_text(state);
        nav = nav.child(
            div()
                .border_t_1()
                .border_color(palette.line)
                .pt(px(10.0))
                .px(px(4.0))
                .flex()
                .items_start()
                .gap(px(6.0))
                .child(div().mt(px(5.0)).size(px(5.0)).rounded(px(2.5)).bg(
                    if state.market.offline || !state.market.configured {
                        palette.warning
                    } else {
                        palette.success
                    },
                ))
                .child(
                    div()
                        .font(ui_font(420.0))
                        .text_size(px(9.5))
                        .line_height(px(14.0))
                        .text_color(palette.faint)
                        .child(sync_text),
                ),
        );
        nav.into_any_element()
    }

    /// 单个导航行：图标、标签与右侧数量/更新徽标。
    fn nav_item(
        &self,
        spec: NavSpec<'_>,
        palette: runba_launcher_view::theme::ThemePalette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let NavSpec {
            id,
            label,
            icon,
            active,
            count,
            badge,
            tab,
        } = spec;
        let mut row = div()
            .id(SharedString::from(id.to_owned()))
            .h(px(33.0))
            .w_full()
            .mb(px(2.0))
            .px(px(9.0))
            .rounded(px(7.0))
            .flex()
            .items_center()
            .gap(px(9.0))
            .cursor_pointer()
            .font(ui_font(480.0))
            .text_size(px(12.0))
            .text_color(if active { palette.text } else { palette.muted });
        row = if active {
            row.bg(palette.sel)
        } else {
            row.hover(move |style| style.bg(palette.hover).text_color(palette.text2))
        };
        row = row
            .child(mono_icon(
                icon,
                15.0,
                if active {
                    palette.accent
                } else {
                    palette.muted
                },
            ))
            .child(
                div()
                    .flex_1()
                    .min_w(px(0.0))
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .text_ellipsis()
                    .child(label.to_owned()),
            );
        if let Some(badge) = badge {
            row = row.child(
                div()
                    .min_w(px(17.0))
                    .h(px(16.0))
                    .px(px(5.0))
                    .rounded(px(8.0))
                    .bg(palette.accent)
                    .flex()
                    .items_center()
                    .justify_center()
                    .font(ui_font(600.0))
                    .text_size(px(9.0))
                    .text_color(palette.white)
                    .child(badge.to_string()),
            );
        } else if let Some(count) = count {
            row = row.child(
                div()
                    .font(ui_font(450.0))
                    .text_size(px(10.0))
                    .text_color(palette.faint)
                    .child(count.to_string()),
            );
        }
        row.on_click(cx.listener(move |this, _event: &ClickEvent, window, cx| {
            window.focus(&this.focus_handle, cx);
            this.controller.set_tab(tab.clone());
            cx.notify();
        }))
        .into_any_element()
    }

    /// 中间列表区：头部、状态提示条（未配置/离线/失败/缓存损坏）与可滚动插件列表。
    fn build_list(
        &self,
        state: &PluginCenterState,
        entries: &[PluginEntryView],
        categories: &[crate::controller::CategoryInfo],
        palette: runba_launcher_view::theme::ThemePalette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let list_title = match &state.tab {
            CenterTab::Category(id) => categories
                .iter()
                .find(|category| category.id == *id)
                .map(|category| category.name.clone())
                .unwrap_or_else(|| crate::controller::category_label(id).to_owned()),
            CenterTab::Discover => "发现".to_owned(),
            CenterTab::Installed => "已安装".to_owned(),
            CenterTab::Updates => "可更新".to_owned(),
        };
        let mut column = div()
            .flex_none()
            .w(px(LIST_WIDTH))
            .h_full()
            .border_r_1()
            .border_color(palette.line)
            .flex()
            .flex_col()
            .min_h(px(0.0))
            .child(
                div()
                    .flex_none()
                    .h(px(LIST_HEAD_HEIGHT))
                    .px(px(15.0))
                    .pt(px(14.0))
                    .pb(px(6.0))
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(
                        div()
                            .font(ui_font(600.0))
                            .text_size(px(12.5))
                            .text_color(palette.text)
                            .child(list_title),
                    )
                    .child(
                        div()
                            .font(ui_font(420.0))
                            .text_size(px(10.0))
                            .text_color(palette.faint)
                            .child(format!("{} 个插件", entries.len())),
                    ),
            );
        if let Some((kind, title, message, show_retry)) = list_status_bar(state) {
            column = column
                .child(self.build_status_bar(kind, &title, &message, show_retry, palette, cx));
        }
        let mut list = div()
            .id("plugin-center-list-scroll")
            .flex_1()
            .min_h(px(0.0))
            .overflow_y_scroll()
            .px(px(8.0))
            .pb(px(10.0));
        if entries.is_empty() {
            list = list.child(self.build_list_empty(state, palette, cx));
        } else {
            let selected_id = state.selected_id.clone();
            for entry in entries {
                list = list.child(self.build_list_row(
                    entry,
                    selected_id.as_deref() == Some(entry.id.as_str()),
                    palette,
                    cx,
                ));
            }
        }
        if state.tab == CenterTab::Installed {
            let orphan: Vec<_> = state
                .retained
                .iter()
                .filter(|entry| !entry.info.installed)
                .collect();
            for entry in orphan {
                list = list.child(self.build_retained_row(entry, palette, cx));
            }
        }
        column.child(list).into_any_element()
    }

    /// 构建列表状态提示条：未配置、离线、验签/刷新失败或缓存损坏都在此就地显示恢复入口。
    fn build_status_bar(
        &self,
        kind: NoticeKind,
        title: &str,
        message: &str,
        show_retry: bool,
        palette: runba_launcher_view::theme::ThemePalette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let (fg, bg, border) = match kind {
            NoticeKind::Warning => (
                palette.warning,
                rgba(0xFFC46B14).into(),
                rgba(0xFFC46B3D).into(),
            ),
            NoticeKind::Error => (palette.danger, palette.danger_soft, palette.danger_border),
            NoticeKind::Info => (palette.accent, palette.accent_soft, palette.accent_line),
            NoticeKind::Success => (
                palette.success,
                rgba(0x64D6A41A).into(),
                rgba(0x64D6A43D).into(),
            ),
        };
        let mut bar = div()
            .flex_none()
            .h(px(STATUS_BAR_HEIGHT))
            .mx(px(10.0))
            .mt(px(6.0))
            .mb(px(4.0))
            .px(px(10.0))
            .py(px(7.0))
            .rounded(px(8.0))
            .border_1()
            .border_color(border)
            .bg::<Hsla>(bg)
            .flex()
            .items_start()
            .gap(px(8.0))
            .child(mono_icon("warning", 14.0, fg))
            .child(
                div()
                    .flex_1()
                    .min_w(px(0.0))
                    .flex()
                    .flex_col()
                    .gap(px(1.0))
                    .child(
                        div()
                            .font(ui_font(560.0))
                            .text_size(px(10.5))
                            .text_color(palette.text2)
                            .whitespace_nowrap()
                            .overflow_hidden()
                            .text_ellipsis()
                            .child(title.to_owned()),
                    )
                    .child(
                        div()
                            .font(ui_font(420.0))
                            .text_size(px(9.5))
                            .line_height(px(13.0))
                            .text_color(palette.muted)
                            .line_clamp(2)
                            .child(message.to_owned()),
                    ),
            );
        if show_retry {
            bar = bar.child(
                div()
                    .id("plugin-center-status-retry")
                    .flex_none()
                    .h(px(22.0))
                    .px(px(7.0))
                    .rounded(px(6.0))
                    .border_1()
                    .border_color(palette.accent_line)
                    .bg(palette.accent_soft)
                    .flex()
                    .items_center()
                    .cursor_pointer()
                    .font(ui_font(540.0))
                    .text_size(px(10.0))
                    .text_color(palette.accent)
                    .hover(move |style| style.bg(palette.card_strong))
                    .on_click(cx.listener(|this, _event: &ClickEvent, _window, cx| {
                        this.refresh_market(cx);
                    }))
                    .child("重试"),
            );
        }
        bar.into_any_element()
    }

    /// 列表空态：区分未配置市场/离线空库与搜索无结果，提供本地导入或清除搜索操作。
    fn build_list_empty(
        &self,
        state: &PluginCenterState,
        palette: runba_launcher_view::theme::ThemePalette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let (title, message) = if !state.query.is_empty() {
            ("没有匹配的插件", "换个关键词，或清除筛选后再看。")
        } else if state.tab == CenterTab::Installed {
            (
                "还没有安装插件",
                "从“发现”安装市场插件，或导入本地 .runba 包。",
            )
        } else if state.tab == CenterTab::Updates {
            ("全部已是最新", "已安装插件与可信目录版本一致。")
        } else if !state.market.configured {
            (
                "正式市场尚未配置",
                "可选择或拖入本地 .runba 插件包进行安装。",
            )
        } else {
            (
                "已签名目录为空",
                "当前目录没有插件条目，可重试刷新或本地导入。",
            )
        };
        let mut empty = div()
            .pt(px(56.0))
            .px(px(18.0))
            .flex()
            .flex_col()
            .items_center()
            .text_align(TextAlign::Center)
            .gap(px(7.0))
            .child(
                div()
                    .font(ui_font(580.0))
                    .text_size(px(12.5))
                    .text_color(palette.text2)
                    .child(title),
            )
            .child(
                div()
                    .font(ui_font(430.0))
                    .text_size(px(10.5))
                    .line_height(px(16.0))
                    .text_color(palette.faint)
                    .child(message),
            );
        if !state.query.is_empty() {
            empty = empty.child(
                div()
                    .id("plugin-center-clear-search")
                    .mt(px(6.0))
                    .h(px(28.0))
                    .px(px(10.0))
                    .rounded(px(7.0))
                    .border_1()
                    .border_color(palette.line)
                    .bg(palette.card)
                    .flex()
                    .items_center()
                    .cursor_pointer()
                    .font(ui_font(520.0))
                    .text_size(px(11.0))
                    .text_color(palette.text2)
                    .on_click(cx.listener(|this, _event: &ClickEvent, window, cx| {
                        this.query_field.clear();
                        this.sync_query_from_field();
                        window.focus(&this.focus_handle, cx);
                        cx.notify();
                    }))
                    .child("清除搜索"),
            );
        } else if state.tab == CenterTab::Discover && !state.market.configured {
            empty = empty.child(
                div()
                    .id("plugin-center-empty-import")
                    .mt(px(6.0))
                    .h(px(28.0))
                    .px(px(10.0))
                    .rounded(px(7.0))
                    .border_1()
                    .border_color(palette.accent_line)
                    .bg(palette.accent_soft)
                    .flex()
                    .items_center()
                    .cursor_pointer()
                    .font(ui_font(540.0))
                    .text_size(px(11.0))
                    .text_color(palette.accent)
                    .on_click(cx.listener(|this, _event: &ClickEvent, _window, cx| {
                        this.pick_local_file(cx);
                    }))
                    .child("导入本地包"),
            );
        }
        empty.into_any_element()
    }

    /// 单个列表行：彩色图标、名称/官方标签、摘要、右侧状态胶囊与版本。
    fn build_list_row(
        &self,
        entry: &PluginEntryView,
        selected: bool,
        palette: runba_launcher_view::theme::ThemePalette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let entry_id = entry.id.clone();
        let name = entry.name.clone();
        let summary = entry.summary.clone();
        let icon = plugin_icon(&entry.icon_key, 42.0);
        let official = entry.official;
        let status = entry.status;
        let version_text = if let Some(update) = &entry.update_version {
            format!("→ {update}")
        } else if let Some(installed) = &entry.installed_version {
            format!("v{installed}")
        } else if let Some(latest) = &entry.latest_version {
            format!("v{latest}")
        } else {
            "—".to_owned()
        };
        let (pill_fg, pill_bg) = status_colors(status, palette);
        let mut row = div()
            .id(SharedString::from(format!("plugin-row-{}", entry.id)))
            .h(px(LIST_ROW_HEIGHT))
            .w_full()
            .mb(px(2.0))
            .px(px(10.0))
            .rounded(px(9.0))
            .border_1()
            .border_color(if selected {
                palette.sel_border
            } else {
                rgba(0x00000000).into()
            })
            .flex()
            .items_center()
            .gap(px(11.0))
            .cursor_pointer();
        row = if selected {
            row.bg(palette.sel)
        } else {
            row.hover(move |style| style.bg(palette.hover))
        };
        row = row
            .child(icon)
            .child(
                div()
                    .flex_1()
                    .min_w(px(0.0))
                    .flex()
                    .flex_col()
                    .gap(px(2.0))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(6.0))
                            .child(
                                div()
                                    .font(ui_font(560.0))
                                    .text_size(px(12.0))
                                    .text_color(palette.text)
                                    .whitespace_nowrap()
                                    .overflow_hidden()
                                    .text_ellipsis()
                                    .child(name),
                            )
                            .child(
                                div()
                                    .flex_none()
                                    .h(px(15.0))
                                    .px(px(4.0))
                                    .rounded(px(4.0))
                                    .border_1()
                                    .border_color(palette.line)
                                    .flex()
                                    .items_center()
                                    .font(ui_font(560.0))
                                    .text_size(px(8.5))
                                    .text_color(if entry.test_source {
                                        palette.warning
                                    } else {
                                        palette.muted
                                    })
                                    .child(if entry.test_source {
                                        "测试快照"
                                    } else if official {
                                        "官方"
                                    } else if entry.local_only() {
                                        "本地"
                                    } else {
                                        "社区"
                                    }),
                            ),
                    )
                    .child(
                        div()
                            .font(ui_font(420.0))
                            .text_size(px(10.0))
                            .line_height(px(14.0))
                            .text_color(palette.faint)
                            .whitespace_nowrap()
                            .overflow_hidden()
                            .text_ellipsis()
                            .child(summary),
                    ),
            )
            .child(
                div()
                    .flex_none()
                    .flex()
                    .flex_col()
                    .items_end()
                    .gap(px(3.0))
                    .child(
                        div()
                            .h(px(17.0))
                            .px(px(6.0))
                            .rounded(px(5.0))
                            .bg(pill_bg)
                            .flex()
                            .items_center()
                            .font(ui_font(600.0))
                            .text_size(px(8.5))
                            .text_color(pill_fg)
                            .child(status.label()),
                    )
                    .child(
                        div()
                            .font(mono_font(430.0))
                            .text_size(px(8.5))
                            .text_color(palette.faint)
                            .child(version_text),
                    ),
            );
        row.on_click(cx.listener(move |this, _event: &ClickEvent, window, cx| {
            this.controller.select_plugin(&entry_id);
            window.focus(&this.focus_handle, cx);
            cx.notify();
        }))
        .into_any_element()
    }

    /// 已卸载但保留数据目录的条目，位于“已安装”列表底部并可主动清除。
    fn build_retained_row(
        &self,
        entry: &crate::model::RetentionEntry,
        palette: runba_launcher_view::theme::ThemePalette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let plugin_id = entry.info.plugin_id.clone();
        div()
            .mt(px(8.0))
            .pt(px(8.0))
            .border_t_1()
            .border_color(palette.line)
            .flex()
            .items_center()
            .gap(px(8.0))
            .px(px(8.0))
            .child(mono_icon("layers", 14.0, palette.faint))
            .child(
                div()
                    .flex_1()
                    .min_w(px(0.0))
                    .flex()
                    .flex_col()
                    .child(
                        div()
                            .font(ui_font(520.0))
                            .text_size(px(10.5))
                            .text_color(palette.text2)
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .text_ellipsis()
                            .child(format!("保留数据 · {}", entry.name)),
                    )
                    .child(
                        div()
                            .font(mono_font(400.0))
                            .text_size(px(8.5))
                            .text_color(palette.faint)
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .text_ellipsis()
                            .child(plugin_id.clone()),
                    ),
            )
            .child(
                div()
                    .id(SharedString::from(format!(
                        "retained-clear-{}",
                        entry.info.plugin_id
                    )))
                    .h(px(24.0))
                    .px(px(7.0))
                    .rounded(px(6.0))
                    .border_1()
                    .border_color(palette.line)
                    .bg(palette.card)
                    .flex()
                    .items_center()
                    .cursor_pointer()
                    .font(ui_font(500.0))
                    .text_size(px(9.5))
                    .text_color(palette.muted)
                    .hover(move |style| style.bg(palette.card_strong))
                    .on_click(cx.listener(move |this, _event: &ClickEvent, _window, cx| {
                        this.request_clear_data_confirmation(&plugin_id, cx);
                    }))
                    .child("清除数据"),
            )
            .into_any_element()
    }

    /// 右侧详情：Hero、主操作、进度卡、失败诊断、权限/版本/来源与已装状态操作。
    fn build_detail(
        &self,
        state: &PluginCenterState,
        selected: Option<&PluginEntryView>,
        palette: runba_launcher_view::theme::ThemePalette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let mut detail = div()
            .id("plugin-center-detail-scroll")
            .flex_1()
            .min_w(px(0.0))
            .h_full()
            .overflow_y_scroll()
            .px(px(DETAIL_PAD))
            .pt(px(22.0))
            .pb(px(20.0));
        let Some(entry) = selected else {
            return detail
                .child(
                    div()
                        .pt(px(92.0))
                        .flex()
                        .flex_col()
                        .items_center()
                        .gap(px(8.0))
                        .child(mono_icon("package", 34.0, palette.faint))
                        .child(
                            div()
                                .font(ui_font(580.0))
                                .text_size(px(13.0))
                                .text_color(palette.text2)
                                .child("这里还没有插件"),
                        )
                        .child(
                            div()
                                .font(ui_font(430.0))
                                .text_size(px(11.0))
                                .text_color(palette.faint)
                                .child("换个分类、清空搜索，或导入本地插件包。"),
                        ),
                )
                .into_any_element();
        };
        if let Some(recovery) = &state.recovery {
            detail = detail.child(self.build_recovery_banner(recovery, palette, cx));
        }
        if let Some(cache_error) = &state.market.cache_error {
            detail = detail.child(
                div()
                    .mb(px(12.0))
                    .p(px(10.0))
                    .rounded(px(8.0))
                    .border_1()
                    .border_color(palette.warning)
                    .bg(palette.card)
                    .font(ui_font(430.0))
                    .text_size(px(10.5))
                    .text_color(palette.muted)
                    .child(format!("缓存提示：{cache_error}")),
            );
        }
        detail = detail.child(self.build_detail_hero(entry, palette));
        detail = detail.child(self.build_detail_actions(entry, state, palette, cx));
        if let Some(job) = &state.job {
            let modal_has_job = state
                .confirmation
                .as_ref()
                .is_some_and(|_| job.kind == JobKind::InstallConfirm);
            if job.kind != JobKind::Refresh && !modal_has_job {
                detail = detail.child(self.build_job_card(job, palette, cx));
            }
        }
        if let Some(failure) = entry.last_failure() {
            detail = detail.child(
                div()
                    .mb(px(14.0))
                    .p(px(10.0))
                    .rounded(px(8.0))
                    .border_1()
                    .border_color(palette.danger_border)
                    .bg(palette.danger_soft)
                    .flex()
                    .flex_col()
                    .gap(px(3.0))
                    .child(
                        div()
                            .font(ui_font(580.0))
                            .text_size(px(11.0))
                            .text_color(palette.danger)
                            .child(format!("上次激活失败（{}）", failure.code)),
                    )
                    .child(
                        div()
                            .font(ui_font(430.0))
                            .text_size(px(10.5))
                            .line_height(px(16.0))
                            .text_color(palette.text2)
                            .child(failure.message.clone()),
                    ),
            );
        }
        detail = detail.child(self.build_detail_description(entry, palette));
        detail = detail.child(self.build_detail_permissions(entry, palette));
        detail = detail.child(self.build_detail_versions(entry, state, palette));
        detail = detail.child(self.build_detail_changes(entry, palette));
        detail = detail.child(self.build_detail_source(entry, state, palette));
        detail = detail.child(self.build_detail_footer(state, palette));
        detail.into_any_element()
    }

    /// 中断恢复提示：只展示一次，告知上次安装被中断后的实际回滚/失败结论。
    fn build_recovery_banner(
        &self,
        recovery: &runba_plugin_manager::RecoveryReport,
        palette: runba_launcher_view::theme::ThemePalette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        div()
            .mb(px(12.0))
            .p(px(10.0))
            .rounded(px(8.0))
            .border_1()
            .border_color(palette.accent_line)
            .bg(palette.accent_soft)
            .flex()
            .items_start()
            .gap(px(8.0))
            .child(mono_icon("info", 14.0, palette.accent))
            .child(
                div()
                    .flex_1()
                    .min_w(px(0.0))
                    .flex()
                    .flex_col()
                    .gap(px(2.0))
                    .child(
                        div()
                            .font(ui_font(560.0))
                            .text_size(px(10.5))
                            .text_color(palette.text2)
                            .child("检测到上次安装被中断，已按事务日志恢复"),
                    )
                    .child(
                        div()
                            .font(ui_font(420.0))
                            .text_size(px(10.0))
                            .line_height(px(15.0))
                            .text_color(palette.muted)
                            .child(recovery.detail.clone()),
                    ),
            )
            .child(
                div()
                    .id("plugin-center-recovery-dismiss")
                    .cursor_pointer()
                    .on_click(cx.listener(|this, _event: &ClickEvent, _window, cx| {
                        this.activate_notice_action(NoticeAction::DismissRecovery, cx);
                    }))
                    .child(mono_icon("close", 13.0, palette.muted)),
            )
            .into_any_element()
    }

    /// 详情 Hero：58px 图标、名称、摘要与官方/发布者/分类/已装状态元信息。
    fn build_detail_hero(
        &self,
        entry: &PluginEntryView,
        palette: runba_launcher_view::theme::ThemePalette,
    ) -> AnyElement {
        let authority_label = if entry.test_source {
            "测试快照（非正式发布）"
        } else if entry.official {
            "官方插件"
        } else if entry.local_only() {
            "本地导入插件"
        } else {
            "社区插件"
        };
        let authority_color = if entry.official && !entry.test_source {
            palette.accent
        } else {
            palette.warning
        };
        let mut meta = div().flex().items_center().gap(px(7.0)).flex_wrap().child(
            div()
                .flex()
                .items_center()
                .gap(px(4.0))
                .font(ui_font(600.0))
                .text_size(px(9.5))
                .text_color(authority_color)
                .child(mono_icon("shield", 12.0, authority_color))
                .child(authority_label),
        );
        if let Some(publisher) = &entry.publisher_name {
            meta = meta
                .child(
                    div()
                        .text_size(px(9.0))
                        .text_color(palette.faint)
                        .child("·"),
                )
                .child(
                    div()
                        .font(ui_font(430.0))
                        .text_size(px(9.5))
                        .text_color(palette.faint)
                        .child(publisher.clone()),
                );
        }
        for category in &entry.categories {
            meta = meta
                .child(
                    div()
                        .text_size(px(9.0))
                        .text_color(palette.faint)
                        .child("·"),
                )
                .child(
                    div()
                        .font(ui_font(430.0))
                        .text_size(px(9.5))
                        .text_color(palette.faint)
                        .child(crate::controller::category_label(category).to_owned()),
                );
        }
        if let Some(installed) = &entry.installed {
            let label = match installed.summary.state {
                runba_plugin_manager::PluginState::Active => "已安装",
                runba_plugin_manager::PluginState::Disabled => "已禁用",
                runba_plugin_manager::PluginState::Failed => "需修复",
            };
            meta = meta
                .child(
                    div()
                        .text_size(px(9.0))
                        .text_color(palette.faint)
                        .child("·"),
                )
                .child(
                    div()
                        .h(px(17.0))
                        .px(px(6.0))
                        .rounded(px(5.0))
                        .bg(palette.card)
                        .flex()
                        .items_center()
                        .font(ui_font(560.0))
                        .text_size(px(8.5))
                        .text_color(palette.muted)
                        .child(label),
                );
        }
        div()
            .relative()
            .h(px(DETAIL_HERO_HEIGHT))
            .mb(px(18.0))
            .p(px(14.0))
            .rounded(px(12.0))
            .border_1()
            .border_color(palette.line)
            .bg(palette.card)
            .flex()
            .items_start()
            .gap(px(15.0))
            .overflow_hidden()
            .child(plugin_icon(&entry.icon_key, 58.0))
            .child(
                div()
                    .flex_1()
                    .min_w(px(0.0))
                    .flex()
                    .flex_col()
                    .pt(px(1.0))
                    .child(
                        div()
                            .font(display_font(620.0))
                            .text_size(px(20.0))
                            .text_color(palette.text)
                            .whitespace_nowrap()
                            .overflow_hidden()
                            .text_ellipsis()
                            .child(entry.name.clone()),
                    )
                    .child(
                        div()
                            .mt(px(4.0))
                            .font(ui_font(430.0))
                            .text_size(px(11.5))
                            .line_height(px(17.0))
                            .text_color(palette.muted)
                            .line_clamp(2)
                            .child(entry.summary.clone()),
                    )
                    .child(div().mt(px(7.0)).child(meta)),
            )
            .into_any_element()
    }

    /// 详情主操作行：主按钮、立即使用次级按钮与右对齐禁用/清除数据/卸载入口。
    fn build_detail_actions(
        &self,
        entry: &PluginEntryView,
        state: &PluginCenterState,
        palette: runba_launcher_view::theme::ThemePalette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let busy = state.job.is_some();
        let installed_active = entry.installed.as_ref().is_some_and(|details| {
            details.summary.state == runba_plugin_manager::PluginState::Active
        });
        let (primary_label, primary_icon, primary_enabled) = match entry.status {
            InstallStatus::UpdateAvailable => (
                format!(
                    "更新到 {}",
                    entry.update_version.as_deref().unwrap_or("最新版本")
                ),
                "download",
                entry.target.is_some(),
            ),
            InstallStatus::NotInstalled => (
                if entry.target.is_some() {
                    "安装".to_owned()
                } else {
                    "暂无可用版本".to_owned()
                },
                "download",
                entry.target.is_some(),
            ),
            InstallStatus::Installed => ("立即使用".to_owned(), "external", !busy),
            InstallStatus::Disabled => ("启用".to_owned(), "check", !busy),
            InstallStatus::Failed => ("修复".to_owned(), "refresh", !busy),
        };
        let entry_for_primary = entry.clone();
        let primary = div()
            .id("plugin-center-primary")
            .h(px(ACTION_BUTTON_HEIGHT))
            .min_w(px(110.0))
            .px(px(14.0))
            .rounded(px(8.0))
            .bg(if primary_enabled && !busy {
                palette.accent
            } else {
                palette.card_strong
            })
            .flex()
            .items_center()
            .justify_center()
            .gap(px(6.0))
            .cursor_pointer()
            .font(ui_font(560.0))
            .text_size(px(11.5))
            .text_color(if primary_enabled && !busy {
                palette.white
            } else {
                palette.muted
            })
            .hover(move |style| {
                if primary_enabled && !busy {
                    style.bg(palette.accent_hover)
                } else {
                    style
                }
            })
            .on_click(cx.listener(move |this, _event: &ClickEvent, window, cx| {
                window.focus(&this.focus_handle, cx);
                this.trigger_primary(&entry_for_primary, cx);
            }))
            .child(mono_icon(
                primary_icon,
                13.0,
                if primary_enabled && !busy {
                    palette.white
                } else {
                    palette.muted
                },
            ))
            .child(primary_label);
        let mut actions = div()
            .h(px(ACTION_BUTTON_HEIGHT))
            .mb(px(18.0))
            .flex()
            .items_center()
            .gap(px(8.0))
            .child(primary);
        if entry.status == InstallStatus::UpdateAvailable && installed_active {
            let plugin_id = entry.id.clone();
            let version = entry.installed_version.clone().unwrap_or_default();
            actions = actions.child(
                div()
                    .id("plugin-center-use")
                    .h(px(ACTION_BUTTON_HEIGHT))
                    .px(px(12.0))
                    .rounded(px(8.0))
                    .border_1()
                    .border_color(palette.line)
                    .bg(palette.card)
                    .flex()
                    .items_center()
                    .cursor_pointer()
                    .font(ui_font(520.0))
                    .text_size(px(11.5))
                    .text_color(palette.text2)
                    .hover(move |style| style.bg(palette.card_strong))
                    .on_click(cx.listener(move |this, _event: &ClickEvent, window, cx| {
                        window.focus(&this.focus_handle, cx);
                        this.emit_use_plugin(&plugin_id, &version, cx);
                    }))
                    .child("立即使用"),
            );
        }
        actions = actions.child(div().flex_1());
        if let Some(installed) = &entry.installed {
            let can_disable = matches!(
                installed.summary.state,
                runba_plugin_manager::PluginState::Active
                    | runba_plugin_manager::PluginState::Failed
            );
            let pinned_id = entry.id.clone();
            if can_disable {
                actions = actions.child(
                    div()
                        .id("plugin-center-disable")
                        .h(px(28.0))
                        .px(px(8.0))
                        .rounded(px(7.0))
                        .flex()
                        .items_center()
                        .cursor_pointer()
                        .font(ui_font(500.0))
                        .text_size(px(10.5))
                        .text_color(palette.muted)
                        .hover(move |style| style.bg(palette.hover).text_color(palette.text))
                        .on_click(cx.listener(move |this, _event: &ClickEvent, _window, cx| {
                            this.management_action(&pinned_id, ManagementAction::Disable, cx);
                        }))
                        .child("禁用"),
                );
            }
            let clear_id = entry.id.clone();
            let has_retained = state
                .retained
                .iter()
                .any(|retention| retention.info.plugin_id == entry.id);
            if has_retained
                && matches!(
                    installed.summary.state,
                    runba_plugin_manager::PluginState::Disabled
                        | runba_plugin_manager::PluginState::Failed
                )
            {
                actions = actions.child(
                    div()
                        .id("plugin-center-clear-data")
                        .h(px(28.0))
                        .px(px(8.0))
                        .rounded(px(7.0))
                        .flex()
                        .items_center()
                        .cursor_pointer()
                        .font(ui_font(500.0))
                        .text_size(px(10.5))
                        .text_color(palette.muted)
                        .hover(move |style| style.bg(palette.hover).text_color(palette.text))
                        .on_click(cx.listener(move |this, _event: &ClickEvent, _window, cx| {
                            this.request_clear_data_confirmation(&clear_id, cx);
                        }))
                        .child("清除数据"),
                );
            }
            let uninstall_id = entry.id.clone();
            actions = actions.child(
                div()
                    .id("plugin-center-uninstall")
                    .h(px(28.0))
                    .px(px(8.0))
                    .rounded(px(7.0))
                    .flex()
                    .items_center()
                    .cursor_pointer()
                    .font(ui_font(500.0))
                    .text_size(px(10.5))
                    .text_color(palette.muted)
                    .hover(move |style| style.bg(palette.danger_soft).text_color(palette.danger))
                    .on_click(cx.listener(move |this, _event: &ClickEvent, _window, cx| {
                        this.management_action(&uninstall_id, ManagementAction::Uninstall, cx);
                    }))
                    .child("卸载"),
            );
        }
        actions.into_any_element()
    }

    /// 后台任务进度卡：阶段、百分比、进度条与可点击取消链接。
    fn build_job_card(
        &self,
        job: &crate::model::JobView,
        palette: runba_launcher_view::theme::ThemePalette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let percent = job.percent();
        let cancellable = job.cancellable;
        div()
            .mb(px(14.0))
            .p(px(11.0))
            .rounded(px(9.0))
            .border_1()
            .border_color(palette.line)
            .bg(palette.card)
            .flex()
            .flex_col()
            .gap(px(7.0))
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(10.0))
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.0))
                            .font(ui_font(450.0))
                            .text_size(px(10.5))
                            .text_color(palette.muted)
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .text_ellipsis()
                            .child(format!("{} · {}%", job.stage, percent)),
                    )
                    .children(cancellable.then(|| {
                        div()
                            .id("plugin-center-cancel-job")
                            .cursor_pointer()
                            .font(ui_font(450.0))
                            .text_size(px(10.5))
                            .text_color(palette.accent)
                            .hover(move |style| style.text_color(palette.accent_hover))
                            .on_click(cx.listener(|this, _event: &ClickEvent, _window, cx| {
                                this.cancel_active_job(cx);
                            }))
                            .child("取消")
                            .into_any_element()
                    })),
            )
            .child(
                div()
                    .h(px(4.0))
                    .w_full()
                    .rounded(px(2.0))
                    .bg(palette.card_strong)
                    .overflow_hidden()
                    .child(
                        div()
                            .h_full()
                            .w(px((job.progress.clamp(0.0, 100.0) / 100.0) * 420.0))
                            .max_w_full()
                            .rounded(px(2.0))
                            .bg(palette.accent),
                    ),
            )
            .into_any_element()
    }

    /// “说明”区块：展示插件描述与已安装本地来源补充。
    fn build_detail_description(
        &self,
        entry: &PluginEntryView,
        palette: runba_launcher_view::theme::ThemePalette,
    ) -> AnyElement {
        div()
            .mb(px(18.0))
            .flex()
            .flex_col()
            .gap(px(9.0))
            .child(section_title("说明", palette))
            .child(
                div()
                    .font(ui_font(430.0))
                    .text_size(px(11.5))
                    .line_height(px(19.0))
                    .text_color(palette.text2)
                    .child(entry.description.clone()),
            )
            .into_any_element()
    }

    /// “权限”区块：按契约权限目录展示说明、授予时机与已撤销状态。
    fn build_detail_permissions(
        &self,
        entry: &PluginEntryView,
        palette: runba_launcher_view::theme::ThemePalette,
    ) -> AnyElement {
        let permissions = entry.permission_names();
        let revoked: Vec<String> = entry
            .installed
            .as_ref()
            .map(|details| details.summary.authorization.revoked.clone())
            .unwrap_or_default();
        let mut section = div()
            .mb(px(18.0))
            .flex()
            .flex_col()
            .gap(px(8.0))
            .child(section_title("权限", palette));
        if permissions.is_empty() {
            section = section.child(
                div()
                    .p(px(9.0))
                    .rounded(px(8.0))
                    .bg(palette.card)
                    .font(ui_font(430.0))
                    .text_size(px(10.5))
                    .text_color(palette.faint)
                    .child("该插件未声明额外权限，仅使用隔离运行环境。"),
            );
        } else {
            let mut list = div().flex().flex_col().gap(px(4.0));
            for permission in &permissions {
                let (grant, mediation) = permission_policy_labels(permission);
                let is_revoked = revoked.contains(permission);
                list = list.child(
                    div()
                        .p(px(8.0))
                        .rounded(px(8.0))
                        .border_1()
                        .border_color(if is_revoked {
                            palette.danger_border
                        } else {
                            palette.line
                        })
                        .bg(palette.card)
                        .flex()
                        .items_center()
                        .gap(px(9.0))
                        .child(mono_icon(
                            permission_icon(permission),
                            14.0,
                            if is_revoked {
                                palette.danger
                            } else {
                                palette.muted
                            },
                        ))
                        .child(
                            div()
                                .flex_1()
                                .min_w(px(0.0))
                                .flex()
                                .flex_col()
                                .gap(px(1.0))
                                .child(
                                    div()
                                        .font(ui_font(520.0))
                                        .text_size(px(10.5))
                                        .text_color(palette.text2)
                                        .child(permission.clone()),
                                )
                                .child(
                                    div()
                                        .font(ui_font(410.0))
                                        .text_size(px(9.5))
                                        .line_height(px(13.0))
                                        .text_color(palette.faint)
                                        .child(permission_description(permission)),
                                ),
                        )
                        .child(
                            div()
                                .flex_none()
                                .flex()
                                .flex_col()
                                .items_end()
                                .gap(px(1.0))
                                .child(
                                    div()
                                        .font(ui_font(450.0))
                                        .text_size(px(9.0))
                                        .text_color(if is_revoked {
                                            palette.danger
                                        } else {
                                            palette.faint
                                        })
                                        .child(if is_revoked {
                                            "已撤销".to_owned()
                                        } else {
                                            grant
                                        }),
                                )
                                .child(
                                    div()
                                        .font(ui_font(410.0))
                                        .text_size(px(8.5))
                                        .text_color(palette.faint)
                                        .child(mediation),
                                ),
                        ),
                );
            }
            section = section.child(list);
        }
        section = section.child(
            div()
                .font(ui_font(410.0))
                .text_size(px(9.5))
                .line_height(px(14.0))
                .text_color(palette.faint)
                .child(if entry.installed.is_some() {
                    "可在设置中查看和管理已授权项目；运行时权限首次使用时仍需单独确认。"
                } else {
                    "安装时再次确认全部权限；首次使用权限在真正调用前还会单独授权。"
                }),
        );
        section.into_any_element()
    }

    /// “版本与兼容性”区块：版本变化、包大小、API/宿主下限与最近日期。
    fn build_detail_versions(
        &self,
        entry: &PluginEntryView,
        state: &PluginCenterState,
        palette: runba_launcher_view::theme::ThemePalette,
    ) -> AnyElement {
        let version_text = match (&entry.installed_version, &entry.target) {
            (Some(installed), Some(target)) if installed != target.version.as_str() => {
                format!("{installed} → {}", target.version.as_str())
            }
            (Some(installed), _) => installed.clone(),
            (None, Some(target)) => target.version.as_str().to_owned(),
            _ => "—".to_owned(),
        };
        let size_text = if let Some(version) = &entry.target {
            format_bytes(u64::from(version.download.size))
        } else if entry.installed.is_some() {
            "已安装 · 见插件数据".to_owned()
        } else {
            "—".to_owned()
        };
        let api_text = entry
            .target
            .as_ref()
            .map(|version| {
                format!(
                    "v{} · 宿主 {}+",
                    version.api_version,
                    version.min_host_version.as_str()
                )
            })
            .or_else(|| {
                entry.installed.as_ref().map(|details| {
                    format!(
                        "v{} · 宿主 {}+",
                        details.manifest.api_version,
                        details.manifest.min_host_version.as_str()
                    )
                })
            })
            .unwrap_or_else(|| "—".to_owned());
        let updated_text = entry
            .target
            .as_ref()
            .map(|version| date_prefix(version.published_at.as_str()))
            .or_else(|| {
                entry
                    .installed
                    .as_ref()
                    .map(|details| format_unix_date(details.summary.updated_at_unix_ms))
            })
            .unwrap_or_else(|| "—".to_owned());
        let _ = state;
        let pair = |title: &'static str, value: String, mono: bool| {
            let value_el = div()
                .font(if mono {
                    mono_font(450.0)
                } else {
                    ui_font(450.0)
                })
                .text_size(px(10.5))
                .text_color(palette.text2)
                .child(value);
            div()
                .p(px(8.0))
                .rounded(px(8.0))
                .bg(palette.card)
                .flex()
                .flex_col()
                .gap(px(3.0))
                .child(
                    div()
                        .font(ui_font(420.0))
                        .text_size(px(9.0))
                        .text_color(palette.faint)
                        .child(title),
                )
                .child(value_el)
                .into_any_element()
        };
        div()
            .mb(px(18.0))
            .flex()
            .flex_col()
            .gap(px(9.0))
            .child(section_title("版本与兼容性", palette))
            .child(
                div()
                    .flex()
                    .gap(px(10.0))
                    .child(div().flex_1().child(pair("版本", version_text, true)))
                    .child(div().flex_1().child(pair("安装包大小", size_text, false))),
            )
            .child(
                div()
                    .flex()
                    .gap(px(10.0))
                    .child(div().flex_1().child(pair("API 版本", api_text, true)))
                    .child(div().flex_1().child(pair("最近更新", updated_text, false))),
            )
            .into_any_element()
    }

    /// “更新说明”区块：依据可信目录的目标版本给出如实更新要点，不编造 changelog。
    fn build_detail_changes(
        &self,
        entry: &PluginEntryView,
        palette: runba_launcher_view::theme::ThemePalette,
    ) -> AnyElement {
        let lines: Vec<String> = if let Some(update) = &entry.update_version {
            vec![
                format!(
                    "目标版本 v{update} 已登记在可信签名目录中，下载后将重新核对 SHA-256 与大小。"
                ),
                "更新前会先展示新增、移除与曾撤销权限的差异，确认后才写入新版本。".to_owned(),
                "新版本激活失败时自动回滚旧版本与对应插件数据，并在详情中保留失败原因。".to_owned(),
            ]
        } else if entry.local_only() {
            vec![
                "该插件来自本地导入，不匹配可信市场目录；来源与发布者身份未经签名验证。".to_owned(),
                "本地包与市场包共用 P11 预检、权限确认、旁路安装与失败回滚事务。".to_owned(),
            ]
        } else if entry.status == InstallStatus::Failed {
            vec![
                "失败版本仍保留安装目录，可点击“修复”重新执行静态与运行时健康检查。".to_owned(),
                "修复前不会注册命令或授予任何有效权限；也可重新安装覆盖当前失败记录。".to_owned(),
            ]
        } else {
            vec![
                "安装或更新前会展示完整权限说明与新增授权差异。".to_owned(),
                "下载与解包在后台线程完成，切换活动版本前可取消任务。".to_owned(),
            ]
        };
        let mut list = div().flex().flex_col().gap(px(5.0));
        for line in lines {
            list = list.child(
                div()
                    .flex()
                    .items_start()
                    .gap(px(7.0))
                    .child(
                        div()
                            .mt(px(6.0))
                            .size(px(3.0))
                            .rounded(px(1.5))
                            .bg(palette.faint),
                    )
                    .child(
                        div()
                            .flex_1()
                            .font(ui_font(420.0))
                            .text_size(px(10.5))
                            .line_height(px(16.5))
                            .text_color(palette.muted)
                            .child(line),
                    ),
            );
        }
        div()
            .mb(px(18.0))
            .flex()
            .flex_col()
            .gap(px(8.0))
            .child(section_title("更新与恢复", palette))
            .child(list)
            .into_any_element()
    }

    /// “来源”区块：区分目录发布者/签名序号与已安装版本的真实来源，本地来源明确提示。
    fn build_detail_source(
        &self,
        entry: &PluginEntryView,
        state: &PluginCenterState,
        palette: runba_launcher_view::theme::ThemePalette,
    ) -> AnyElement {
        let mut section = div()
            .mb(px(16.0))
            .flex()
            .flex_col()
            .gap(px(8.0))
            .child(section_title("来源", palette));
        let host = state
            .market
            .source_url
            .clone()
            .unwrap_or_else(|| "未配置站点".to_owned());
        let test_snapshot = state.market.is_isolated_snapshot()
            || entry.test_source
            || entry
                .installed_source()
                .is_some_and(|source| source.kind == SourceKind::MarketTest);
        if entry.catalog.is_some() {
            let sequence = state.market.sequence.unwrap_or(0);
            let key = state
                .market
                .key_id_hex
                .as_deref()
                .map(|key| format!(" · 密钥 {}", truncate_text(key, 12)))
                .unwrap_or_default();
            let catalog_source = if test_snapshot {
                format!(
                    "隔离测试快照（非正式发布） · {} · 序号 {} · Ed25519 已验证{}",
                    host, sequence, key
                )
            } else {
                format!("{} · 序号 {} · Ed25519 已验证{}", host, sequence, key)
            };
            let source_color = if test_snapshot {
                palette.warning
            } else {
                palette.muted
            };
            let source_icon_color = if test_snapshot {
                palette.warning
            } else {
                palette.success
            };
            section = section.child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(6.0))
                    .font(ui_font(430.0))
                    .text_size(px(10.0))
                    .line_height(px(15.0))
                    .text_color(source_color)
                    .child(mono_icon(
                        if test_snapshot { "warning" } else { "shield" },
                        13.0,
                        source_icon_color,
                    ))
                    .child(catalog_source),
            );
        }
        if let Some(installed) = &entry.installed {
            let source = &installed.summary.source;
            let text = match source.kind {
                SourceKind::Local => format!(
                    "已安装来自本地文件 {} · 未匹配可信市场目录，发布者身份未验证",
                    source.origin
                ),
                SourceKind::Market | SourceKind::MarketTest if test_snapshot => format!(
                    "已安装来自隔离测试快照（非正式发布） {} · 发布者 {} · 目录序号 {}",
                    source.origin,
                    source.publisher_name.clone().unwrap_or_else(|| source
                        .publisher_id
                        .clone()
                        .unwrap_or_else(|| "未知".to_owned())),
                    source
                        .catalog_sequence
                        .map(|sequence| sequence.to_string())
                        .unwrap_or_else(|| "?".to_owned()),
                ),
                SourceKind::MarketTest => format!(
                    "已安装来自隔离测试快照（非正式发布） {} · 发布者 {} · 目录序号 {}",
                    source.origin,
                    source.publisher_name.clone().unwrap_or_else(|| source
                        .publisher_id
                        .clone()
                        .unwrap_or_else(|| "未知".to_owned())),
                    source
                        .catalog_sequence
                        .map(|sequence| sequence.to_string())
                        .unwrap_or_else(|| "?".to_owned()),
                ),
                SourceKind::Market => format!(
                    "已安装来自市场 {} · 发布者 {} · 目录序号 {}{}",
                    source.origin,
                    source.publisher_name.clone().unwrap_or_else(|| source
                        .publisher_id
                        .clone()
                        .unwrap_or_else(|| "未知".to_owned())),
                    source
                        .catalog_sequence
                        .map(|sequence| sequence.to_string())
                        .unwrap_or_else(|| "?".to_owned()),
                    if source.official { " · 官方" } else { "" }
                ),
            };
            section = section.child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(6.0))
                    .font(ui_font(430.0))
                    .text_size(px(10.0))
                    .line_height(px(15.0))
                    .text_color(if source.kind == SourceKind::Local || test_snapshot {
                        palette.warning
                    } else {
                        palette.muted
                    })
                    .child(mono_icon(
                        if source.kind == SourceKind::Local {
                            "local"
                        } else if test_snapshot {
                            "warning"
                        } else {
                            "shield"
                        },
                        13.0,
                        if source.kind == SourceKind::Local || test_snapshot {
                            palette.warning
                        } else {
                            palette.success
                        },
                    ))
                    .child(text),
            );
        }
        if test_snapshot {
            section = section.child(
                div()
                    .p(px(8.0))
                    .rounded(px(8.0))
                    .border_1()
                    .border_color(palette.warning)
                    .bg(palette.card)
                    .font(ui_font(420.0))
                    .text_size(px(9.5))
                    .line_height(px(14.0))
                    .text_color(palette.muted)
                    .child("隔离测试快照不是已发布市场：保留原 ID 与签名校验，但来源固定标记为测试来源，不能作为正式发布结论。"),
            );
        } else if !entry.official && entry.catalog.is_some() {
            section = section.child(
                div()
                    .font(ui_font(410.0))
                    .text_size(px(9.5))
                    .line_height(px(14.0))
                    .text_color(palette.faint)
                    .child("社区插件经登记审核与签名校验，不代表与 Runba 官方共同维护。"),
            );
        }
        if entry.local_only() {
            section = section.child(
                div()
                    .p(px(8.0))
                    .rounded(px(8.0))
                    .border_1()
                    .border_color(palette.warning)
                    .bg(palette.card)
                    .font(ui_font(420.0))
                    .text_size(px(9.5))
                    .line_height(px(14.0))
                    .text_color(palette.muted)
                    .child("本地来源不会保存原始路径；重装需重新选择或拖入同一个 .runba 文件。"),
            );
        }
        section.into_any_element()
    }

    /// 详情底栏：签名/摘要校验与未配置市场时的本地导入说明。
    fn build_detail_footer(
        &self,
        state: &PluginCenterState,
        palette: runba_launcher_view::theme::ThemePalette,
    ) -> AnyElement {
        let text = if state.market.is_isolated_snapshot() {
            "隔离测试快照（非正式发布） · 安装时重新校验 SHA-256"
        } else if state.market.configured {
            "目录签名已验证 · 安装时重新校验 SHA-256 · 网络与解包在后台线程"
        } else {
            "正式市场未配置 · 本地包同样经过 P11 预检、权限确认与失败回滚"
        };
        div()
            .pt(px(12.0))
            .border_t_1()
            .border_color(palette.line)
            .flex()
            .items_center()
            .gap(px(6.0))
            .font(ui_font(410.0))
            .text_size(px(9.5))
            .line_height(px(14.0))
            .text_color(palette.faint)
            .child(mono_icon("check", 12.0, palette.success))
            .child(text)
            .into_any_element()
    }

    /// 确认弹层：展示真实来源、权限差异、警告与 P11 完整权限确认，并承载确认中进度。
    fn build_modal(
        &self,
        confirmation: &InstallConfirmation,
        state: &PluginCenterState,
        palette: runba_launcher_view::theme::ThemePalette,
        viewport: gpui_kit::Size<Pixels>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let report = &confirmation.report;
        let is_update = confirmation.mode == InstallMode::Update;
        let title = if is_update {
            match report
                .existing
                .as_ref()
                .map(|existing| existing.version.as_str())
            {
                Some(old) => format!(
                    "确认更新 · {} {} → {}",
                    report.manifest.name,
                    old,
                    report.manifest.version.as_str()
                ),
                None => format!(
                    "确认更新 · {} {}",
                    report.manifest.name,
                    report.manifest.version.as_str()
                ),
            }
        } else {
            format!(
                "确认安装 · {} {}",
                report.manifest.name,
                report.manifest.version.as_str()
            )
        };
        let test_snapshot = !confirmation.local
            && (state.market.is_isolated_snapshot()
                || report.source.kind == SourceKind::MarketTest
                || report
                    .warnings
                    .iter()
                    .any(|warning| warning.contains("隔离测试快照来源")));
        let source_label = if confirmation.local {
            "本地来源 · 未匹配可信目录".to_owned()
        } else if test_snapshot {
            format!(
                "隔离测试快照 · 非正式发布 · 目录序号 {}",
                report.source.catalog_sequence.unwrap_or(0)
            )
        } else if report.source.official {
            format!(
                "官方市场 · 目录序号 {}",
                report.source.catalog_sequence.unwrap_or(0)
            )
        } else {
            format!(
                "社区市场 · {} · 目录序号 {}",
                report
                    .source
                    .publisher_name
                    .clone()
                    .unwrap_or_else(|| "未知发布者".to_owned()),
                report.source.catalog_sequence.unwrap_or(0)
            )
        };
        let busy = state
            .job
            .as_ref()
            .is_some_and(|job| job.kind == JobKind::InstallConfirm);
        let progress_job = state.job.clone();

        let mut body = div()
            .id("plugin-center-modal-body")
            .flex_1()
            .min_h(px(0.0))
            .overflow_y_scroll()
            .px(px(20.0))
            .py(px(10.0))
            .flex()
            .flex_col()
            .gap(px(10.0));
        body = body.child(
            div()
                .flex()
                .items_center()
                .gap(px(8.0))
                .flex_wrap()
                .child(
                    div()
                        .h(px(20.0))
                        .px(px(7.0))
                        .rounded(px(5.0))
                        .bg(if confirmation.local || test_snapshot {
                            rgba(0xFFC46B1A).into()
                        } else {
                            palette.accent_soft
                        })
                        .flex()
                        .items_center()
                        .font(ui_font(560.0))
                        .text_size(px(9.5))
                        .text_color(if confirmation.local || test_snapshot {
                            palette.warning
                        } else {
                            palette.accent
                        })
                        .child(source_label),
                )
                .child(
                    div()
                        .font(mono_font(420.0))
                        .text_size(px(9.0))
                        .text_color(palette.faint)
                        .child(format!(
                            "{} · SHA-256 {}…",
                            format_bytes(report.package.size),
                            truncate_text(&report.package.sha256, 16)
                        )),
                ),
        );
        if confirmation.local {
            body = body.child(
                div()
                    .p(px(9.0))
                    .rounded(px(8.0))
                    .border_1()
                    .border_color(rgba(0xFFC46B3D))
                    .bg(rgba(0xFFC46B1A))
                    .font(ui_font(430.0))
                    .text_size(px(10.0))
                    .line_height(px(15.0))
                    .text_color(palette.text2)
                    .child("本地来源无法验证发布者身份；确认后将按 P11 真实来源记录为本地导入，不会伪装成市场包。"),
            );
        } else if test_snapshot {
            body = body.child(
                div()
                    .p(px(9.0))
                    .rounded(px(8.0))
                    .border_1()
                    .border_color(rgba(0xFFC46B3D))
                    .bg(rgba(0xFFC46B1A))
                    .font(ui_font(430.0))
                    .text_size(px(10.0))
                    .line_height(px(15.0))
                    .text_color(palette.text2)
                    .child("当前安装来自隔离测试快照（测试公钥与本地包，非正式发布）；确认后来源将标记为测试来源，不会显示为已发布来源。"),
            );
        }
        let diff = &report.permission_diff;
        if !diff.added.is_empty() || !diff.removed.is_empty() || !diff.previously_revoked.is_empty()
        {
            let mut diff_box = div()
                .p(px(10.0))
                .rounded(px(8.0))
                .border_1()
                .border_color(palette.line)
                .bg(palette.card)
                .flex()
                .flex_col()
                .gap(px(4.0));
            if !diff.added.is_empty() {
                diff_box = diff_box.child(diff_line(
                    "新增授权",
                    diff.added.join("、"),
                    palette.accent,
                    palette,
                ));
            }
            if !diff.removed.is_empty() {
                diff_box = diff_box.child(diff_line(
                    "移除权限",
                    diff.removed.join("、"),
                    palette.muted,
                    palette,
                ));
            }
            if !diff.previously_revoked.is_empty() {
                diff_box = diff_box.child(diff_line(
                    "重新确认曾撤销权限",
                    diff.previously_revoked.join("、"),
                    palette.warning,
                    palette,
                ));
            }
            body = body.child(diff_box);
        }
        body = body.child(section_title("权限与授权变化", palette));
        let mut permissions = div().flex().flex_col().gap(px(4.0));
        for permission in &report.permissions {
            let is_added = diff.added.contains(&permission.permission);
            let is_revoked = diff.previously_revoked.contains(&permission.permission);
            permissions = permissions.child(
                div()
                    .p(px(8.0))
                    .rounded(px(8.0))
                    .border_1()
                    .border_color(if is_added {
                        palette.accent_line
                    } else {
                        palette.line
                    })
                    .bg(palette.card)
                    .flex()
                    .items_center()
                    .gap(px(9.0))
                    .child(mono_icon(
                        permission_icon(&permission.permission),
                        14.0,
                        if is_added {
                            palette.accent
                        } else {
                            palette.muted
                        },
                    ))
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.0))
                            .flex()
                            .flex_col()
                            .gap(px(1.0))
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(px(6.0))
                                    .child(
                                        div()
                                            .font(ui_font(530.0))
                                            .text_size(px(10.5))
                                            .text_color(palette.text2)
                                            .child(permission.permission.clone()),
                                    )
                                    .child(
                                        div()
                                            .font(ui_font(600.0))
                                            .text_size(px(8.5))
                                            .text_color(if is_added {
                                                palette.accent
                                            } else if is_revoked {
                                                palette.warning
                                            } else {
                                                palette.faint
                                            })
                                            .child(if is_added {
                                                "新增"
                                            } else if is_revoked {
                                                "曾撤销·需重新确认"
                                            } else {
                                                "保留"
                                            }),
                                    ),
                            )
                            .child(
                                div()
                                    .font(ui_font(410.0))
                                    .text_size(px(9.5))
                                    .line_height(px(13.0))
                                    .text_color(palette.faint)
                                    .child(permission.description.clone()),
                            ),
                    )
                    .child(
                        div()
                            .flex_none()
                            .font(ui_font(420.0))
                            .text_size(px(8.5))
                            .text_color(palette.faint)
                            .child(format!(
                                "{} · {}",
                                grant_label(permission.grant),
                                mediation_label(permission.mediation)
                            )),
                    ),
            );
        }
        body = body.child(permissions);
        if diff.removed.is_empty() && diff.added.is_empty() {
            body = body.child(
                div()
                    .font(ui_font(420.0))
                    .text_size(px(9.5))
                    .text_color(palette.faint)
                    .child("权限集合与已安装版本一致；仍需显式确认全部清单权限。"),
            );
        }
        for warning in &report.warnings {
            body = body.child(diff_line("提示", warning.clone(), palette.warning, palette));
        }
        if let Some(job) = &progress_job
            && busy
        {
            let percent = job.percent();
            body = body.child(
                div()
                    .p(px(10.0))
                    .rounded(px(8.0))
                    .border_1()
                    .border_color(palette.accent_line)
                    .bg(palette.accent_soft)
                    .flex()
                    .flex_col()
                    .gap(px(6.0))
                    .child(
                        div()
                            .font(ui_font(450.0))
                            .text_size(px(10.5))
                            .text_color(palette.text2)
                            .child(format!("{} · {}%", job.stage, percent)),
                    )
                    .child(
                        div()
                            .h(px(4.0))
                            .w_full()
                            .rounded(px(2.0))
                            .bg(palette.card_strong)
                            .overflow_hidden()
                            .child(
                                div()
                                    .h_full()
                                    .w(px((percent as f32 / 100.0) * 600.0))
                                    .max_w_full()
                                    .bg(palette.accent),
                            ),
                    ),
            );
        }

        let cancel_id = "plugin-center-modal-cancel";
        let confirm_id = "plugin-center-modal-confirm";
        let footer = div()
            .flex_none()
            .h(px(72.0))
            .px(px(20.0))
            .border_t_1()
            .border_color(palette.line)
            .flex()
            .items_center()
            .justify_between()
            .child(
                div()
                    .font(ui_font(410.0))
                    .text_size(px(9.5))
                    .text_color(palette.faint)
                    .child(if busy {
                        "取消只在切换活动版本前生效；切换后由健康检查或回滚决定最终版本。"
                    } else {
                        "确认后会重新核对包摘要与来源；文件变化将要求重新预检。"
                    }),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.0))
                    .child(
                        div()
                            .id(cancel_id)
                            .h(px(ACTION_BUTTON_HEIGHT))
                            .w(px(84.0))
                            .rounded(px(8.0))
                            .border_1()
                            .border_color(palette.line)
                            .bg(palette.card)
                            .flex()
                            .items_center()
                            .justify_center()
                            .cursor_pointer()
                            .font(ui_font(520.0))
                            .text_size(px(11.5))
                            .text_color(palette.text2)
                            .hover(move |style| style.bg(palette.card_strong))
                            .on_click(cx.listener(move |this, _event: &ClickEvent, _window, cx| {
                                if this
                                    .controller
                                    .state()
                                    .job
                                    .as_ref()
                                    .is_some_and(|job| job.kind == JobKind::InstallConfirm)
                                {
                                    this.cancel_active_job(cx);
                                } else {
                                    this.cancel_confirmation(cx);
                                }
                            }))
                            .child(if busy { "取消安装" } else { "取消" }),
                    )
                    .child(
                        div()
                            .id(confirm_id)
                            .h(px(ACTION_BUTTON_HEIGHT))
                            .min_w(px(118.0))
                            .px(px(14.0))
                            .rounded(px(8.0))
                            .bg(if busy {
                                palette.card_strong
                            } else {
                                palette.accent
                            })
                            .flex()
                            .items_center()
                            .justify_center()
                            .cursor_pointer()
                            .font(ui_font(560.0))
                            .text_size(px(11.5))
                            .text_color(if busy { palette.muted } else { palette.white })
                            .hover(move |style| {
                                if busy {
                                    style
                                } else {
                                    style.bg(palette.accent_hover)
                                }
                            })
                            .on_click(cx.listener(|this, _event: &ClickEvent, _window, cx| {
                                this.confirm_install(cx);
                            }))
                            .child(if busy {
                                if is_update {
                                    "正在更新…"
                                } else {
                                    "正在安装…"
                                }
                            } else if is_update {
                                "确认更新"
                            } else {
                                "确认安装"
                            }),
                    ),
            );
        let card = div()
            .w(px(MODAL_WIDTH))
            .h(px(MODAL_HEIGHT))
            .rounded(px(14.0))
            .border_1()
            .border_color(palette.line_strong)
            .bg(palette.popover)
            .shadow(vec![
                BoxShadow::new(px(0.0), px(18.0), rgba(0x000000A6).into())
                    .blur_radius(px(50.0))
                    .spread_radius(px(-16.0)),
            ])
            .overflow_hidden()
            .flex()
            .flex_col()
            .child(
                div()
                    .flex_none()
                    .h(px(64.0))
                    .px(px(20.0))
                    .flex()
                    .items_center()
                    .justify_between()
                    .border_b_1()
                    .border_color(palette.line)
                    .child(
                        div()
                            .font(display_font(610.0))
                            .text_size(px(16.0))
                            .text_color(palette.text)
                            .child(title),
                    )
                    .child(
                        div()
                            .font(ui_font(450.0))
                            .text_size(px(10.0))
                            .text_color(palette.faint)
                            .child(format!(
                                "{} · {}",
                                report.manifest.runtime.as_str(),
                                if confirmation.local {
                                    "本地来源"
                                } else if test_snapshot {
                                    "隔离测试快照"
                                } else {
                                    "签名目录"
                                }
                            )),
                    ),
            )
            .child(body)
            .child(footer);
        let _ = viewport;
        div()
            .id("plugin-center-modal-backdrop")
            .occlude()
            .absolute()
            .top(px(0.0))
            .left(px(0.0))
            .right(px(0.0))
            .bottom(px(0.0))
            .bg(rgba(0x07080B8C))
            .flex()
            .items_center()
            .justify_center()
            .child(card)
            .into_any_element()
    }

    /// 清除插件数据二次确认弹层：明确显示插件与不可恢复影响，取消不调用后台。
    fn build_clear_data_modal(
        &self,
        confirmation: &crate::model::ClearDataConfirmation,
        palette: runba_launcher_view::theme::ThemePalette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let card = div()
            .w(px(CLEAR_DATA_MODAL_WIDTH))
            .h(px(CLEAR_DATA_MODAL_HEIGHT))
            .rounded(px(14.0))
            .border_1()
            .border_color(palette.line_strong)
            .bg(palette.popover)
            .shadow(vec![
                BoxShadow::new(px(0.0), px(18.0), rgba(0x000000A6).into())
                    .blur_radius(px(50.0))
                    .spread_radius(px(-16.0)),
            ])
            .overflow_hidden()
            .flex()
            .flex_col()
            .child(
                div()
                    .h(px(60.0))
                    .px(px(20.0))
                    .flex()
                    .items_center()
                    .border_b_1()
                    .border_color(palette.line)
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(8.0))
                            .child(mono_icon("warning", 17.0, palette.danger))
                            .child(
                                div()
                                    .font(display_font(610.0))
                                    .text_size(px(15.0))
                                    .text_color(palette.text)
                                    .child("确认清除插件数据"),
                            ),
                    ),
            )
            .child(
                div()
                    .flex_1()
                    .min_h(px(0.0))
                    .px(px(20.0))
                    .py(px(16.0))
                    .flex()
                    .flex_col()
                    .gap(px(10.0))
                    .child(
                        div()
                            .font(ui_font(450.0))
                            .text_size(px(11.0))
                            .line_height(px(18.0))
                            .text_color(palette.text2)
                            .child(format!(
                                "将永久删除“{}”（{}）的独立数据目录，删除后无法恢复。插件本体、权限和其他数据不会被删除。",
                                confirmation.plugin_name, confirmation.plugin_id
                            )),
                    )
                    .child(
                        div()
                            .p(px(8.0))
                            .rounded(px(8.0))
                            .border_1()
                            .border_color(palette.danger_border)
                            .bg(palette.danger_soft)
                            .font(ui_font(420.0))
                            .text_size(px(9.5))
                            .line_height(px(14.0))
                            .text_color(palette.danger)
                            .child("此操作不可撤销；点击“取消”不会删除任何插件数据。"),
                    ),
            )
            .child(
                div()
                    .h(px(64.0))
                    .px(px(20.0))
                    .border_t_1()
                    .border_color(palette.line)
                    .flex()
                    .items_center()
                    .justify_end()
                    .gap(px(8.0))
                    .child(
                        div()
                            .id("plugin-center-clear-data-cancel")
                            .h(px(ACTION_BUTTON_HEIGHT))
                            .w(px(88.0))
                            .rounded(px(8.0))
                            .border_1()
                            .border_color(palette.line)
                            .bg(palette.card)
                            .flex()
                            .items_center()
                            .justify_center()
                            .cursor_pointer()
                            .font(ui_font(520.0))
                            .text_size(px(11.5))
                            .text_color(palette.text2)
                            .hover(move |style| style.bg(palette.card_strong))
                            .on_click(cx.listener(|this, _event: &ClickEvent, _window, cx| {
                                this.cancel_clear_data_confirmation(cx);
                            }))
                            .child("取消"),
                    )
                    .child(
                        div()
                            .id("plugin-center-clear-data-confirm")
                            .h(px(ACTION_BUTTON_HEIGHT))
                            .min_w(px(132.0))
                            .px(px(14.0))
                            .rounded(px(8.0))
                            .bg(palette.danger)
                            .flex()
                            .items_center()
                            .justify_center()
                            .cursor_pointer()
                            .font(ui_font(560.0))
                            .text_size(px(11.5))
                            .text_color(palette.white)
                            .on_click(cx.listener(|this, _event: &ClickEvent, _window, cx| {
                                this.confirm_clear_data_confirmation(cx);
                            }))
                            .child("确认清除数据"),
                    ),
            );
        div()
            .id("plugin-center-clear-data-backdrop")
            .occlude()
            .absolute()
            .top(px(0.0))
            .left(px(0.0))
            .right(px(0.0))
            .bottom(px(0.0))
            .bg(rgba(0x07080B8C))
            .flex()
            .items_center()
            .justify_center()
            .child(card)
            .into_any_element()
    }

    /// 右下角提示浮层：展示成功/取消/失败信息与“立即使用/重试”动作，不遮挡主操作区。
    fn build_toast(
        &self,
        notice: &Notice,
        palette: runba_launcher_view::theme::ThemePalette,
        _viewport: gpui_kit::Size<Pixels>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let (icon, color) = match notice.kind {
            NoticeKind::Info => ("info", palette.accent),
            NoticeKind::Success => ("check-circle", palette.success),
            NoticeKind::Warning => ("warning", palette.warning),
            NoticeKind::Error => ("alert", palette.danger),
        };
        let action = notice.action.clone();
        let label = notice.action_label.clone();
        let close_action = notice.action.clone();
        let mut toast = div()
            .absolute()
            .bottom(px(TOAST_MARGIN))
            .right(px(TOAST_MARGIN))
            .w(px(TOAST_WIDTH))
            .h(px(TOAST_HEIGHT))
            .p(px(12.0))
            .rounded(px(11.0))
            .border_1()
            .border_color(match notice.kind {
                NoticeKind::Error => palette.danger_border,
                NoticeKind::Warning => rgba(0xFFC46B3D).into(),
                _ => palette.line_strong,
            })
            .bg(palette.toast_bg)
            .shadow(vec![
                BoxShadow::new(px(0.0), px(10.0), rgba(0x00000066).into())
                    .blur_radius(px(26.0))
                    .spread_radius(px(-8.0)),
            ])
            .flex()
            .items_center()
            .gap(px(10.0))
            .child(mono_icon(icon, 18.0, color))
            .child(
                div()
                    .flex_1()
                    .min_w(px(0.0))
                    .flex()
                    .flex_col()
                    .gap(px(2.0))
                    .child(
                        div()
                            .font(ui_font(590.0))
                            .text_size(px(11.5))
                            .text_color(palette.text)
                            .whitespace_nowrap()
                            .overflow_hidden()
                            .text_ellipsis()
                            .child(notice.title.clone()),
                    )
                    .child(
                        div()
                            .font(ui_font(420.0))
                            .text_size(px(10.0))
                            .line_height(px(14.0))
                            .text_color(palette.muted)
                            .line_clamp(2)
                            .child(notice.message.clone()),
                    ),
            );
        if let (Some(action), Some(label)) = (action, label) {
            toast = toast.child(
                div()
                    .id("plugin-center-toast-action")
                    .flex_none()
                    .h(px(28.0))
                    .px(px(10.0))
                    .rounded(px(7.0))
                    .bg(palette.accent)
                    .flex()
                    .items_center()
                    .cursor_pointer()
                    .font(ui_font(550.0))
                    .text_size(px(10.5))
                    .text_color(palette.white)
                    .hover(move |style| style.bg(palette.accent_hover))
                    .on_click(cx.listener(move |this, _event: &ClickEvent, _window, cx| {
                        this.activate_notice_action(action.clone(), cx);
                    }))
                    .child(label),
            );
        } else {
            toast = toast.child(
                div()
                    .id("plugin-center-toast-dismiss")
                    .flex_none()
                    .size(px(22.0))
                    .rounded(px(6.0))
                    .flex()
                    .items_center()
                    .justify_center()
                    .cursor_pointer()
                    .hover(move |style| style.bg(palette.hover))
                    .on_click(cx.listener(move |this, _event: &ClickEvent, _window, cx| {
                        this.controller.dismiss_notice();
                        if let Some(NoticeAction::DismissRecovery) = close_action {
                            this.dismiss_recovery_and_continue(cx);
                        }
                        cx.notify();
                    }))
                    .child(mono_icon("close", 12.0, palette.muted)),
            );
        }
        toast.into_any_element()
    }
}

/// 权限差异行：标签 + 权限列表，用于确认弹层高亮新增/移除/曾撤销。
fn diff_line(
    label: &str,
    value: String,
    color: Hsla,
    palette: runba_launcher_view::theme::ThemePalette,
) -> AnyElement {
    div()
        .flex()
        .items_start()
        .gap(px(6.0))
        .font(ui_font(430.0))
        .text_size(px(10.0))
        .line_height(px(15.0))
        .child(
            div()
                .flex_none()
                .font(ui_font(580.0))
                .text_color(color)
                .child(format!("{label}：")),
        )
        .child(div().flex_1().text_color(palette.text2).child(value))
        .into_any_element()
}

/// 权限授予时机中文标签，供确认弹层右侧展示。
fn grant_label(grant: runba_contracts::PermissionGrant) -> &'static str {
    match grant {
        runba_contracts::PermissionGrant::Install => "安装时确认",
        runba_contracts::PermissionGrant::Runtime => "首次使用授权",
    }
}

/// 权限执行位置中文标签，供确认弹层右侧展示。
fn mediation_label(mediation: runba_contracts::PermissionMediation) -> &'static str {
    match mediation {
        runba_contracts::PermissionMediation::Isolated => "隔离数据",
        runba_contracts::PermissionMediation::Host => "宿主受控",
        runba_contracts::PermissionMediation::User => "用户选择",
        runba_contracts::PermissionMediation::Target => "目标插件",
    }
}

/// 列表状态胶囊的图标/文字颜色与底色。
fn status_colors(
    status: InstallStatus,
    palette: runba_launcher_view::theme::ThemePalette,
) -> (Hsla, Hsla) {
    match status {
        InstallStatus::UpdateAvailable => (palette.accent, palette.accent_soft),
        InstallStatus::Installed => (palette.muted, palette.card),
        InstallStatus::Disabled => (palette.warning, rgba(0xFFC46B1A).into()),
        InstallStatus::Failed => (palette.danger, palette.danger_soft),
        InstallStatus::NotInstalled => (palette.faint, rgba(0x00000000).into()),
    }
}

/// 详情分节标题统一样式。
fn section_title(title: &str, palette: runba_launcher_view::theme::ThemePalette) -> AnyElement {
    div()
        .font(ui_font(600.0))
        .text_size(px(11.5))
        .text_color(palette.text)
        .child(title.to_owned())
        .into_any_element()
}

/// 根据市场状态生成列表提示条内容；返回 (类别, 标题, 说明, 是否显示重试)。
fn list_status_bar(state: &PluginCenterState) -> Option<(NoticeKind, String, String, bool)> {
    let market = &state.market;
    if !market.configured {
        return Some((
            NoticeKind::Warning,
            "正式市场尚未配置".to_owned(),
            "缺少站点或内置公钥；本地导入与已安装插件仍可正常使用。".to_owned(),
            false,
        ));
    }
    if market.is_isolated_snapshot() {
        return Some((
            NoticeKind::Warning,
            "隔离测试快照（非正式发布）".to_owned(),
            "当前目录来自显式隔离测试源（测试公钥/本地包），不是已发布市场；界面按测试来源展示，不得作为正式发布结论。"
                .to_owned(),
            false,
        ));
    }
    if market.offline {
        return Some((
            NoticeKind::Warning,
            "无法连接市场".to_owned(),
            format!(
                "正在显示 {} 前的缓存；旧目录保持可用。",
                market.cache_time_text()
            ),
            true,
        ));
    }
    if let Some(error) = &market.refresh_error {
        return Some((
            NoticeKind::Error,
            "目录更新失败，已保留上次有效内容".to_owned(),
            error.clone(),
            true,
        ));
    }
    if let Some(error) = &market.cache_error {
        return Some((
            NoticeKind::Warning,
            "本地目录缓存未通过校验".to_owned(),
            error.clone(),
            true,
        ));
    }
    if state
        .job
        .as_ref()
        .is_some_and(|job| job.kind == JobKind::Refresh)
    {
        return Some((
            NoticeKind::Info,
            "正在刷新签名目录".to_owned(),
            "下载 catalog.json 与签名后将重新验签并检查序号回退。".to_owned(),
            false,
        ));
    }
    None
}

/// 导航底部同步状态文案：未配置、离线、验签失败、缓存或同步时间。
fn sync_footer_text(state: &PluginCenterState) -> String {
    let market = &state.market;
    if !market.configured {
        return "未配置市场 · 仅本地导入可用".to_owned();
    }
    if market.is_isolated_snapshot() {
        return "隔离测试快照 · 非正式发布".to_owned();
    }
    if state
        .job
        .as_ref()
        .is_some_and(|job| job.kind == JobKind::Refresh)
    {
        return "正在刷新签名目录…".to_owned();
    }
    if market.offline {
        return format!("离线缓存 · {}", market.cache_time_text());
    }
    if let Some(error) = &market.refresh_error {
        return format!("目录未更新 · {}", truncate_text(error, 24));
    }
    if market.has_catalog() {
        let time = relative_time_text(market.fetched_at_unix_ms, now_unix_ms());
        if market.from_cache && !market.offline {
            format!("缓存校验通过 · {time}")
        } else {
            format!("已同步 · {time}")
        }
    } else {
        "等待刷新目录".to_owned()
    }
}

/// 字节数格式化：使用二进制 KiB/MiB 保留易读大小，避免详情展示原始字节数。
fn format_bytes(bytes: u64) -> String {
    if bytes >= 1024 * 1024 {
        format!("{:.1} MB", bytes as f64 / (1024.0 * 1024.0))
    } else if bytes >= 1024 {
        format!("{:.0} KB", bytes as f64 / 1024.0)
    } else {
        format!("{bytes} B")
    }
}

/// 文本截断辅助：按字符数安全截断，避免 UTF-8 字节切片破坏中文。
fn truncate_text(text: &str, max_chars: usize) -> String {
    let mut result: String = text.chars().take(max_chars).collect();
    if text.chars().count() > max_chars {
        result.push('…');
    }
    result
}

/// ISO 日期时间取前 10 位日期，目录契约已是 UTC 固定格式。
fn date_prefix(date_time: &str) -> String {
    date_time.chars().take(10).collect()
}

/// Unix 毫秒日期粗略格式化为 YYYY-MM-DD（UTC），仅用于详情“最近更新”展示。
fn format_unix_date(unix_ms: u64) -> String {
    let days = unix_ms / 86_400_000;
    let (year, month, day) = civil_from_days(days as i64);
    format!("{year:04}-{month:02}-{day:02}")
}

/// Howard Hinnant 民用历算法：把 1970-01-01 起天数转为年月日，不引入日期依赖。
fn civil_from_days(days: i64) -> (i64, i64, i64) {
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    (y + if m <= 2 { 1 } else { 0 }, m, d)
}

/// 向下取整到字符边界，供输入法光标索引在 UTF-8 文本上安全定位。
fn floor_char_boundary(text: &str, index: usize) -> usize {
    let mut boundary = index.min(text.len());
    while boundary > 0 && !text.is_char_boundary(boundary) {
        boundary -= 1;
    }
    boundary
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

impl EntityInputHandler for PluginCenterView {
    /// 读取 UTF-16 范围文本并回填实际范围；输入法用它同步搜索框上下文。
    fn text_for_range(
        &mut self,
        range_utf16: Range<usize>,
        adjusted_range: &mut Option<Range<usize>>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<String> {
        let (text, adjusted) = self.query_field.text_for_range(range_utf16);
        *adjusted_range = Some(adjusted);
        Some(text)
    }

    /// 当前选区 UTF-16 范围；本视图不实现鼠标拖选，方向由 TextField 统一维护。
    fn selected_text_range(
        &mut self,
        _ignore_disabled_input: bool,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<UTF16Selection> {
        if self.has_active_modal() {
            return None;
        }
        Some(UTF16Selection {
            range: self.query_field.selection_utf16(),
            reversed: false,
        })
    }

    /// 输入法组合区范围；组合期间 Enter 不触发主操作。
    fn marked_text_range(
        &self,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<Range<usize>> {
        self.query_field.marked_range_utf16()
    }

    /// 结束组合并保留最终文本；组合结束按一次普通文本提交同步查询。
    fn unmark_text(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.invalidate_pending_paste();
        if self.query_field.unmark_text() {
            self.sync_query_from_field();
            window.invalidate_character_coordinates();
            cx.notify();
        }
    }

    /// 平台主动投递的粘贴回退：仅将纯文本写入搜索框选区并同步筛选，弹层或组合态保持原样。
    ///
    /// 此处不主动读取系统剪贴板；空内容或二进制内容只显示固定提示，不回显剪贴板正文。
    fn paste(&mut self, item: ClipboardItem, window: &mut Window, cx: &mut Context<Self>) {
        if self.has_active_modal() || self.query_field.is_composing() {
            return;
        }
        self.invalidate_pending_paste();
        self.paste_clipboard_item(&item, window, cx);
    }

    /// 提交文本到搜索框并同步查询；确认弹层打开时不接受文本输入。
    fn replace_text_in_range(
        &mut self,
        range_utf16: Option<Range<usize>>,
        new_text: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.invalidate_pending_paste();
        if self.has_active_modal() {
            return;
        }
        let outcome = self
            .query_field
            .replace_text_in_range(range_utf16, new_text);
        if outcome.text_changed {
            self.sync_query_from_field();
        }
        if outcome.text_changed || outcome.composition_ended || outcome.caret_moved {
            window.invalidate_character_coordinates();
            cx.notify();
        }
    }

    /// 更新输入法预编辑文本；组合期间不立即筛选，提交或取消后统一触发。
    fn replace_and_mark_text_in_range(
        &mut self,
        range_utf16: Option<Range<usize>>,
        new_text: &str,
        new_selected_range_utf16: Option<Range<usize>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.invalidate_pending_paste();
        if self.has_active_modal() {
            return;
        }
        let outcome = self.query_field.replace_and_mark_text_in_range(
            range_utf16,
            new_text,
            new_selected_range_utf16,
        );
        if outcome.text_changed {
            self.sync_query_from_field();
            window.invalidate_character_coordinates();
            cx.notify();
        }
    }

    /// 输入法候选窗定位：用最近一次绘制的光标坐标映射到搜索框内。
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

    /// 点击搜索框只负责聚焦，不提供按坐标反查字符；视觉光标始终跟随 TextField。
    fn character_index_for_point(
        &mut self,
        _point: gpui_kit::Point<Pixels>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<usize> {
        None
    }

    /// 只在搜索框持焦且没有确认弹层时接受文本输入，防止后台动作被输入误触。
    fn accepts_text_input(&self, window: &mut Window, _cx: &mut Context<Self>) -> bool {
        self.focus_handle.is_focused(window) && !self.has_active_modal()
    }

    /// 报告文档 UTF-16 长度，帮助平台正确维护输入法上下文。
    fn text_length_utf16(
        &mut self,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<usize> {
        Some(self.query_field.text_utf16_len())
    }
}

impl Render for PluginCenterView {
    /// 渲染整窗：根背景固定填满可调整窗口，列表/详情各自滚动，弹层绝对覆盖全窗。
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.build_root(window, cx)
    }
}

/// 隔离测试快照状态必须持续显示测试来源提示，不能伪装为正式已发布市场。
#[cfg(test)]
mod tests {
    use super::*;
    use crate::market::MarketSourceKind;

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

    /// 测试快照状态的提示条和底栏必须明确写出“测试快照/非正式发布”。
    #[test]
    fn isolated_snapshot_ui_marks_test_source_as_unpublished() {
        let mut state = PluginCenterState::empty();
        state.market.configured = true;
        state.market.source_kind = MarketSourceKind::IsolatedSnapshot;
        state.market.sequence = Some(1);
        let (_, title, message, _) = list_status_bar(&state).expect("隔离测试快照必须有提示条");
        assert!(title.contains("测试快照"), "{title}");
        assert!(title.contains("非正式发布"), "{title}");
        assert!(message.contains("不是已发布市场"), "{message}");
        let footer = sync_footer_text(&state);
        assert!(footer.contains("隔离测试快照"), "{footer}");
        assert!(footer.contains("非正式发布"), "{footer}");
    }
}
