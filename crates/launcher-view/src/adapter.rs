// @author kongweiguang

//! P05 平台会话与 GPUI 视图之间的非阻塞适配层。
//!
//! `LauncherUiBridge` 实现 `runba_platform::LauncherUi`：平台会话线程调用 `show`/`hide`/
//! `relocate`/`on_notice`/`close` 时只登记意图与可见状态并立即返回，不等待 GPUI、不开窗、
//! 不调用系统 API；主线程通过 `GpuiLauncherDriver::tick` 在 GPUI 前台任务中排空队列，
//! 打开/移除真实窗口并同步内容高度。这样 `PlatformRuntime::poll` 可以在 GPUI 主线程上
//! 周期调用而不会阻塞或抢走 GPUI 消息泵。
//!
//! 平台消息与线程边界：`LauncherUiBridge` 是 `Send + Sync` 的克隆句柄，可放入
//! `Box<dyn LauncherUi>`；`GpuiLauncherDriver` 只能在持有窗口句柄的 GPUI 主线程上创建和
//! 驱动。Unix 的 `SessionUi` 是 `Send + 'static` + `&mut self` 的另一套契约，本机 Windows
//! 未编译验证，后续 P23 可复用同一桥的 `show/hide/close/最新通知` 状态映射。

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use gpui_kit::{App, AppContext as _, AsyncApp, Bounds, DisplayId, Entity, Pixels, WindowHandle};
use runba_platform::placement::{compute_placement, dpi_scale};
use runba_platform::{LauncherUi, Rect, SessionNotice, WindowPlacement};

use crate::controller::LauncherOptions;
use crate::model::LauncherData;
use crate::theme::{MAX_WINDOW_HEIGHT, MIN_WINDOW_HEIGHT};
use crate::view::LauncherView;
#[cfg(target_os = "linux")]
use crate::window::focus_launcher_window;
use crate::window::{launcher_window_options, logical_bounds_from_physical};

/// 桥接队列中的主线程意图；所有尺寸使用平台侧物理像素放置结果。
#[derive(Clone, Debug, PartialEq)]
pub enum UiCommand {
    /// 显示并聚焦窗口；平台已在调用前捕获先前前台窗口用于隐藏时恢复。
    Show(WindowPlacement),
    /// 移除窗口但不销毁视图实体，保留查询、选中、展开与滚动状态。
    Hide,
    /// 屏幕布局/DPI 变化后重新定位；不主动抢焦点。
    Relocate(WindowPlacement),
    /// 会话退出，释放窗口与订阅。
    Close,
}

/// 平台会话共享状态；由桥句柄与 GPUI 驱动共同持有，全部字段用原子或短临界区保护。
struct SharedState {
    commands: Mutex<VecDeque<UiCommand>>,
    visible: AtomicBool,
    visible_rect: Mutex<Option<Rect>>,
    latest_notice: Mutex<Option<SessionNotice>>,
    closed: AtomicBool,
}

/// 无阻塞 `LauncherUi` 实现；克隆共享同一状态，`show/hide` 后 `is_visible` 立即反映逻辑可见性。
#[derive(Clone)]
pub struct LauncherUiBridge {
    shared: Arc<SharedState>,
}

impl LauncherUiBridge {
    /// 创建空桥：初始不可见、无待处理命令、无通知。
    pub fn new() -> Self {
        Self {
            shared: Arc::new(SharedState {
                commands: Mutex::new(VecDeque::new()),
                visible: AtomicBool::new(false),
                visible_rect: Mutex::new(None),
                latest_notice: Mutex::new(None),
                closed: AtomicBool::new(false),
            }),
        }
    }

    /// 取出并清空主线程待处理意图；仅由 `GpuiLauncherDriver::tick` 调用。
    pub fn take_commands(&self) -> Vec<UiCommand> {
        let mut guard = self
            .shared
            .commands
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard.drain(..).collect()
    }

    /// 读取并清除最新会话通知（快捷键冲突、托盘不可用等），供宿主展示改键提示。
    pub fn take_notice(&self) -> Option<SessionNotice> {
        self.shared.shared_notice_take()
    }

    /// 只取走热键生效通知；冲突/托盘不可用等通知保留给宿主处理。
    ///
    /// 驱动 tick 只负责同步隐藏快捷键文案，若沿用 take_notice 会把宿主尚未读取的
    /// 冲突提示吞掉，因此单独按类型读取，不影响其他通知队列语义。
    pub fn take_hotkey_active_notice(&self) -> Option<String> {
        let mut guard = self
            .shared
            .latest_notice
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if matches!(guard.as_ref(), Some(SessionNotice::HotkeyActive { .. })) {
            match guard.take() {
                Some(SessionNotice::HotkeyActive { shortcut }) => Some(shortcut),
                _ => None,
            }
        } else {
            None
        }
    }

    /// 驱动层窗口创建失败时回退逻辑可见性，避免会话状态停留在“已显示但无窗口”。
    pub fn report_open_failure(&self) {
        self.shared.visible.store(false, Ordering::SeqCst);
        *self
            .shared
            .visible_rect
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = None;
    }

    /// 驱动层在真实窗口显示/调整后回写窗口物理矩形；保持 `visible_rect` 与真实窗口一致。
    pub fn set_visible_rect(&self, rect: Option<Rect>) {
        *self
            .shared
            .visible_rect
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = rect;
    }

    /// 是否已经收到退出请求。
    pub fn is_closed(&self) -> bool {
        self.shared.closed.load(Ordering::SeqCst)
    }
}

impl Default for LauncherUiBridge {
    /// 默认桥等价于 `new`。
    fn default() -> Self {
        Self::new()
    }
}

impl SharedState {
    /// 取出并清空最新通知；用内部方法避免外部直接持有锁。
    fn shared_notice_take(&self) -> Option<SessionNotice> {
        self.latest_notice
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .take()
    }
}

impl LauncherUi for LauncherUiBridge {
    /// 登记显示意图：逻辑可见性同步置真，窗口由 GPUI 驱动在下一前台 tick 创建或激活。
    ///
    /// 不在调用线程等待窗口或阻塞消息泵；`visible_rect` 先给出平台放置请求矩形，
    /// 主线程调整内容高度后在下一 tick 回写实际窗口物理矩形。
    fn show(&self, placement: &WindowPlacement) -> Result<(), String> {
        if self.is_closed() {
            return Err("启动器窗口已关闭，不能再次显示".to_owned());
        }
        self.shared.visible.store(true, Ordering::SeqCst);
        *self
            .shared
            .visible_rect
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(placement.rect);
        self.shared
            .commands
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .push_back(UiCommand::Show(*placement));
        Ok(())
    }

    /// 登记隐藏意图：逻辑可见性同步置假并清空可见矩形；真实窗口在下一 tick 移除。
    fn hide(&self) -> Result<(), String> {
        self.shared.visible.store(false, Ordering::SeqCst);
        *self
            .shared
            .visible_rect
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = None;
        self.shared
            .commands
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .push_back(UiCommand::Hide);
        Ok(())
    }

    /// 登记重新定位意图，不抢焦点；隐藏状态下仅记录最新放置，等下次显示时生效。
    fn relocate(&self, placement: &WindowPlacement) -> Result<(), String> {
        if self.shared.visible.load(Ordering::SeqCst) {
            *self
                .shared
                .visible_rect
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(placement.rect);
        }
        self.shared
            .commands
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .push_back(UiCommand::Relocate(*placement));
        Ok(())
    }

    /// 逻辑可见性；真实窗口由主线程在一个前台 tick 内对齐，期间不阻塞平台。
    fn is_visible(&self) -> bool {
        self.shared.visible.load(Ordering::SeqCst)
    }

    /// 最近一次已知的窗口物理矩形（显示请求矩形或驱动回写的实际内容高度矩形）。
    fn visible_rect(&self) -> Option<Rect> {
        *self
            .shared
            .visible_rect
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// 非阻塞记录平台通知；覆盖式保存最新一条，驱动 tick 读取并同步隐藏快捷键文案。
    fn on_notice(&self, notice: &SessionNotice) {
        *self
            .shared
            .latest_notice
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(notice.clone());
    }

    /// 幂等关闭：拒绝后续 show，清空可见状态并投递关闭意图。
    fn close(&self) {
        if self.shared.closed.swap(true, Ordering::SeqCst) {
            return;
        }
        self.shared.visible.store(false, Ordering::SeqCst);
        *self
            .shared
            .visible_rect
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = None;
        self.shared
            .commands
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .push_back(UiCommand::Close);
    }
}

/// GPUI 主线程驱动：持有一个独立视图实体与当前窗口句柄，按桥队列开窗、关窗与回写矩形。
///
/// 视图实体在首次 `Show` 前创建一次；隐藏窗口（`Hide`）只移除原生窗口而不销毁实体，
/// 所以再次 `Show` 会恢复上次查询、选中项、展开状态与滚动位置，输入框重新获得焦点。
pub struct GpuiLauncherDriver {
    bridge: LauncherUiBridge,
    view: Entity<LauncherView>,
    window: Option<WindowHandle<LauncherView>>,
    placement: Option<WindowPlacement>,
    /// 宿主最近一次配置的逻辑宽度；用于窄屏临时收紧后，在宽屏重新唤起时恢复。
    base_logical_width: f32,
    /// 适配器最近一次写入视图的逻辑宽度；用于区分宿主设置变化与自身窄屏收紧。
    applied_logical_width: f32,
    last_error: Option<String>,
}

impl GpuiLauncherDriver {
    /// 在 GPUI 应用上下文内创建驱动与视图实体；视图此时不绘制任何窗口。
    ///
    /// 新会话启动时清空进程级宿主动作队列，避免上一个会话尚未消费的反馈或上下文串入。
    pub fn new(
        bridge: LauncherUiBridge,
        data: LauncherData,
        options: LauncherOptions,
        cx: &mut App,
    ) -> Self {
        crate::host_ui::clear_host_ui_updates();
        let view = cx.new(|cx| LauncherView::new(data, options, cx));
        let base_logical_width = view.read(cx).desired_window_width();
        Self {
            bridge,
            view,
            window: None,
            placement: None,
            base_logical_width,
            applied_logical_width: base_logical_width,
            last_error: None,
        }
    }

    /// 返回共享桥句柄，交给 `PlatformRuntime::start` 作为 `LauncherUi`。
    pub fn bridge(&self) -> LauncherUiBridge {
        self.bridge.clone()
    }

    /// 当前视图实体；集成方可订阅 `LauncherEvent` 执行真实动作并回填数据。
    pub fn view(&self) -> &Entity<LauncherView> {
        &self.view
    }

    /// 当前真实窗口句柄；隐藏窗口后为 `None`。
    pub fn window(&self) -> Option<WindowHandle<LauncherView>> {
        self.window
    }

    /// 最近一次开窗/更新错误；成功路径不覆盖，便于诊断。
    pub fn last_error(&self) -> Option<&str> {
        self.last_error.as_deref()
    }

    /// 主线程 tick：排空桥队列并同步真实窗口；必须在 GPUI 前台任务中调用。
    ///
    /// 打开窗口是异步 GPUI 任务，因此该方法为 `async`；调用方 `await` 后再回到平台轮询。
    /// `Relocate` 无法原地移动 GPUI 窗口时先移除再以 `focus=false` 重新创建，不抢用户焦点。
    pub async fn tick(&mut self, cx: &mut AsyncApp) {
        // 只有命令处理前后都保持可见的窗口才接收后台剪贴板结果；隐藏后重新显示
        // 不能把隐藏期间产生的旧反馈/敏感上下文补交给新界面。
        let visible_before_commands = self.window.is_some();
        let commands = self.bridge.take_commands();
        for command in commands {
            match command {
                UiCommand::Show(placement) => {
                    // 每次唤起都按当前屏幕工作区与真实内容尺寸重新居中；若窗口仍可见
                    // （IPC 重发 show），先移除旧窗口再按最新尺寸创建，避免保留旧坐标。
                    if self.window.is_some() {
                        self.close_window(cx);
                    }
                    let centered = self.prepare_centered_placement(cx, placement);
                    self.placement = Some(centered);
                    self.open_window(cx, centered, true).await;
                    self.sync_visible_rect(cx);
                }
                UiCommand::Hide => {
                    self.close_window(cx);
                }
                UiCommand::Relocate(placement) => {
                    let was_visible = self.window.is_some();
                    if was_visible {
                        self.close_window(cx);
                    }
                    let centered = self.prepare_centered_placement(cx, placement);
                    self.placement = Some(centered);
                    if was_visible {
                        self.open_window(cx, centered, false).await;
                    }
                    self.sync_visible_rect(cx);
                }
                UiCommand::Close => {
                    self.close_window(cx);
                }
            }
        }
        // 冲突/不可用/托盘不可用通知保留给宿主通过桥读取并引导改键；视图只在快捷键
        // 生效时同步品牌菜单文案，不阻塞平台泵，也不吞掉宿主待处理通知。
        if let Some(shortcut) = self.bridge.take_hotkey_active_notice() {
            cx.update(|app| {
                self.view.update(app, |view, cx| {
                    view.set_hide_shortcut(shortcut, cx);
                });
            });
        }
        // 后台剪贴板/快捷键动作只把纯数据排入队列；在此回到 GPUI 主线程应用。
        // 隐藏/刚显示时先丢弃队列并取消待粘贴，防止过时或敏感内容落到新上下文。
        let visible_after_commands = self.window.is_some();
        if visible_before_commands && visible_after_commands {
            let host_updates = crate::host_ui::take_host_ui_updates();
            if !host_updates.is_empty() {
                cx.update(|app| {
                    self.view.update(app, |view, cx| {
                        for update in host_updates {
                            match update {
                                crate::host_ui::HostUiUpdate::PasteSucceeded {
                                    token,
                                    context,
                                    feedback,
                                } => {
                                    view.apply_paste_success(token, context, feedback, cx);
                                }
                                crate::host_ui::HostUiUpdate::PasteFailed { token, feedback } => {
                                    view.apply_paste_failure(token, feedback, cx);
                                }
                                crate::host_ui::HostUiUpdate::Feedback(feedback) => {
                                    view.apply_feedback(feedback, cx);
                                }
                                crate::host_ui::HostUiUpdate::UpdateCheck { state, feedback } => {
                                    view.set_update_check_state(state, cx);
                                    if let Some(feedback) = feedback {
                                        view.apply_feedback(feedback, cx);
                                    }
                                }
                            }
                        }
                    });
                });
            }
        } else {
            crate::host_ui::clear_host_ui_updates();
            cx.update(|app| {
                self.view.update(app, |view, cx| {
                    view.cancel_pending_host_ui_actions();
                    // 隐藏会丢弃尚未消费的宿主更新；把进行中的检查态归零，避免
                    // 重显示后菜单永久停在“检查中…”且无法再次点击。
                    if view.controller().update_check_state()
                        == crate::model::UpdateCheckState::Checking
                    {
                        view.set_update_check_state(crate::model::UpdateCheckState::Initial, cx);
                    }
                });
            });
        }
        self.sync_visible_rect(cx);
    }

    /// 关闭真实窗口并把桥标记为关闭，但不触发 `App::quit`。
    ///
    /// 桌面会话需要先等 `DesktopHost` 完成异步清理并把退出结果写回调用方，再由
    /// 会话外层统一调用 `app.quit()`；否则 GPUI 提前停止前台任务会丢失退出摘要。
    pub async fn shutdown_window(&mut self, cx: &mut AsyncApp) {
        self.close_window(cx);
        self.bridge.close();
        let _ = self.bridge.take_commands();
    }

    /// 退出清理：关闭真实窗口、把桥标记为关闭并请求 GPUI 退出；重复调用无副作用。
    pub async fn shutdown(&mut self, cx: &mut AsyncApp) {
        self.shutdown_window(cx).await;
        cx.update(|app| app.quit());
    }

    /// 只在最大窗口高度实际变化时写入视图，避免每轮同步触发无意义重排。
    fn sync_max_window_height(&self, cx: &mut AsyncApp, height: f32) {
        let next = height.clamp(MIN_WINDOW_HEIGHT, MAX_WINDOW_HEIGHT);
        let current = cx.update(|app| self.view.read(app).controller().max_window_height());
        if (current - next).abs() > 0.5 {
            let view = self.view.clone();
            cx.update(|app| {
                view.update(app, |view, cx| view.set_max_window_height(next, cx));
            });
        }
    }

    /// 按当前工作区逻辑宽度收紧视图宽度，并记住宿主原始宽度以便宽屏唤起时恢复。
    fn fit_view_width(&mut self, cx: &mut AsyncApp, available_logical_width: f32) {
        let current = cx.update(|app| self.view.read(app).desired_window_width());
        if (current - self.applied_logical_width).abs() > 0.5 {
            self.base_logical_width = current;
        }
        let target = self
            .base_logical_width
            .min(available_logical_width.max(1.0))
            .clamp(320.0, 2400.0);
        if (current - target).abs() > 0.5 {
            let view = self.view.clone();
            cx.update(|app| {
                view.update(app, |view, cx| view.set_logical_width(target, cx));
            });
        }
        self.applied_logical_width = target;
    }

    /// 用视图当前真实宽高在当前屏幕工作区内计算双向居中放置。
    ///
    /// 平台传入的 placement.rect 高度来自占位配置，不能直接用于垂直居中；先按
    /// 工作区上限约束视图最大高度并读取实际布局高度，再双向居中。随后把最大高度
    /// 收紧到该居中上沿到工作区底边的空间，使输入变高时保持上沿，只在溢出时由
    /// 视图收紧高度并滚动内容。
    fn prepare_centered_placement(
        &mut self,
        cx: &mut AsyncApp,
        placement: WindowPlacement,
    ) -> WindowPlacement {
        let scale = dpi_scale(placement.dpi) as f32;
        let work = placement.work_area;
        let work_width_logical = work.width.max(1) as f32 / scale;
        self.fit_view_width(cx, work_width_logical);
        let work_height_logical = work.height.max(1) as f32 / scale;
        let centered_cap = (work_height_logical - 24.0).clamp(MIN_WINDOW_HEIGHT, MAX_WINDOW_HEIGHT);
        self.sync_max_window_height(cx, centered_cap);
        let width = cx.update(|app| self.view.read(app).desired_window_width());
        let height = cx.update(|app| self.view.read(app).desired_window_height());
        let mut centered = compute_placement(
            placement.monitor,
            work,
            placement.dpi,
            f64::from(width),
            f64::from(height),
        );
        let work_bottom = work.y.saturating_add(work.height);
        let growth_cap = ((work_bottom - centered.rect.y) as f32 / scale - 12.0)
            .clamp(MIN_WINDOW_HEIGHT, MAX_WINDOW_HEIGHT)
            .min(centered_cap);
        self.sync_max_window_height(cx, growth_cap);
        let height_after_cap = cx.update(|app| self.view.read(app).desired_window_height());
        if (height_after_cap - height).abs() > 0.01 {
            centered = compute_placement(
                placement.monitor,
                work,
                placement.dpi,
                f64::from(width),
                f64::from(height_after_cap),
            );
        }
        centered
    }

    /// 创建真实窗口：按已居中的真实内容物理矩形打开，并选择目标显示器避免跨屏默认落主屏。
    async fn open_window(&mut self, cx: &mut AsyncApp, placement: WindowPlacement, focus: bool) {
        let scale = dpi_scale(placement.dpi) as f32;
        let logical_height = placement.rect.height as f32 / scale;
        let bounds = logical_bounds_from_physical(
            placement.rect.x,
            placement.rect.y,
            placement.rect.width,
            logical_height,
            placement.dpi,
        );
        match open_view_window_on_placement(cx, self.view.clone(), bounds, &placement, focus).await
        {
            Ok(handle) => {
                if focus {
                    #[cfg(target_os = "linux")]
                    Self::ensure_linux_focus(handle, cx).await;
                    #[cfg(not(target_os = "linux"))]
                    {
                        let _ = cx.update(|app| {
                            handle.update(app, |view, window, cx| {
                                window.focus(view.focus_handle(), cx);
                            })
                        });
                    }
                }
                self.window = Some(handle);
            }
            Err(error) => {
                self.last_error = Some(error);
                self.window = None;
                self.bridge.report_open_failure();
            }
        }
    }

    /// Linux 窗口显示后完成 GPUI 内部聚焦并重试原生 X11 `SetInputFocus`。
    ///
    /// GPUI 在 X11 上将 `WindowKind::PopUp` 设为 override-redirect，Openbox 不把
    /// 它作为活动窗口管理，因此仅调用 `focus()`/`activate_window()` 不会让 X 输入
    /// 焦点落到启动器。这里在窗口创建（或已存在窗口重新显示）后立即尝试原生取焦；
    /// 映射尚未完成时按 8ms 间隔最多重试 25 次，Wayland 句柄首次即成功不重试。
    /// 仅 Linux 分支存在此逻辑，Windows/macOS 保持原有激活路径不变。
    #[cfg(target_os = "linux")]
    async fn ensure_linux_focus(handle: WindowHandle<LauncherView>, cx: &mut AsyncApp) {
        use std::time::Duration;

        for attempt in 0..25u8 {
            let result = cx.update(|app| {
                handle.update(app, |view, window, cx| {
                    if attempt == 0 {
                        window.activate_window();
                    }
                    window.focus(view.focus_handle(), cx);
                    focus_launcher_window(window)
                })
            });
            match result {
                Ok(Ok(())) => return,
                _ if attempt < 24 => {
                    cx.background_executor()
                        .timer(Duration::from_millis(8))
                        .await;
                }
                _ => return,
            }
        }
    }

    /// 移除当前真实窗口（保留视图实体与状态）；没有窗口时无操作。
    fn close_window(&mut self, cx: &mut AsyncApp) {
        if let Some(handle) = self.window.take() {
            let _ = cx.update(|app| {
                handle.update(app, |_, window, _| {
                    window.remove_window();
                })
            });
        }
        self.bridge.set_visible_rect(None);
    }

    /// 同步真实窗口物理矩形并按当前上沿收紧可用高度，供状态读取和溢出约束复用。
    ///
    /// 输入改变内容高度时视图自行 resize 且保持上沿；窗口被原生手势拖动后 GPUI 的
    /// bounds 会反映新坐标，这里读取实际 bounds 而不是写回居中请求位置，并在拖动后
    /// 以真实上沿重新计算底部可用高度，避免内容变高越过工作区底边。
    fn sync_visible_rect(&mut self, cx: &mut AsyncApp) {
        let Some(handle) = self.window else {
            return;
        };
        let Some(placement) = self.placement else {
            return;
        };
        let measured = cx.update(|app| {
            handle
                .update(app, |_, window, _| (window.bounds(), window.scale_factor()))
                .ok()
        });
        if let Some((bounds, window_scale)) = measured {
            let scale = if window_scale.is_finite() && window_scale > 0.0 {
                window_scale
            } else {
                dpi_scale(placement.dpi) as f32
            };
            let rect = Rect::new(
                (bounds.origin.x.as_f32() * scale).round() as i32,
                (bounds.origin.y.as_f32() * scale).round() as i32,
                (bounds.size.width.as_f32() * scale)
                    .round()
                    .clamp(1.0, i32::MAX as f32) as i32,
                (bounds.size.height.as_f32() * scale)
                    .round()
                    .clamp(1.0, i32::MAX as f32) as i32,
            );
            let work_bottom = placement
                .work_area
                .y
                .saturating_add(placement.work_area.height);
            let available = (((work_bottom - rect.y) as f32) / scale - 12.0)
                .clamp(MIN_WINDOW_HEIGHT, MAX_WINDOW_HEIGHT);
            self.sync_max_window_height(cx, available);
            self.bridge.set_visible_rect(Some(rect));
            return;
        }
        let logical_height = cx.update(|app| self.view.read(app).desired_window_height());
        let scale = dpi_scale(placement.dpi) as f32;
        let work_bottom = placement
            .work_area
            .y
            .saturating_add(placement.work_area.height);
        let height = ((logical_height * scale).round() as i32)
            .min(work_bottom.saturating_sub(placement.rect.y))
            .max(1);
        self.bridge.set_visible_rect(Some(Rect::new(
            placement.rect.x,
            placement.rect.y,
            placement.rect.width.max(1),
            height,
        )));
    }
}

/// 打开承载启动器视图的真实窗口，并按目标屏幕显式选择 GPUI 显示器。
///
/// GPUI 在未指定 display_id 时会把新窗口默认放到主显示器，负坐标副屏的期望
/// bounds 因不在主屏范围内而被回退；这里复用窗口层统一的外观选项，只补目标屏幕
/// 选择，避免重复维护拖动与外观配置。
async fn open_view_window_on_placement(
    cx: &mut AsyncApp,
    view: Entity<LauncherView>,
    bounds: Bounds<Pixels>,
    placement: &WindowPlacement,
    focus: bool,
) -> Result<WindowHandle<LauncherView>, String> {
    let display_id = cx.update(|app| display_id_for_placement(app, placement));
    let opening = cx.update(|app: &mut App| {
        let mut options = launcher_window_options(bounds, true, focus, false);
        options.display_id = display_id;
        app.open_window(options, move |window, cx| {
            view.update(cx, |view, cx| view.attach_window(window, cx));
            view
        })
    });
    opening
        .await
        .map_err(|error| format!("打开启动器窗口失败：{error}"))
}

/// 把平台放置中的物理显示器矩形匹配到 GPUI 显示器并返回其稳定标识。
///
/// GPUI 的显示器 bounds 使用各自缩放后的逻辑坐标，因此按目标 DPI 比例还原成
/// 物理像素比较；精确匹配失败时退回“目标显示器中心落在该显示器内”，兼容 X11
/// 单 X screen 覆盖多台 xrandr 显示器的情况，仍失败时交给 GPUI 默认选择。
fn display_id_for_placement(app: &App, placement: &WindowPlacement) -> Option<DisplayId> {
    let scale = dpi_scale(placement.dpi);
    let target = placement.monitor;
    let displays = app.displays();
    let close = |actual: f64, expected: i32| (actual - f64::from(expected)).abs() <= 2.0;
    if let Some(display) = displays.iter().find(|display| {
        let bounds = display.bounds();
        let x = f64::from(bounds.origin.x.as_f32()) * scale;
        let y = f64::from(bounds.origin.y.as_f32()) * scale;
        let width = f64::from(bounds.size.width.as_f32()) * scale;
        let height = f64::from(bounds.size.height.as_f32()) * scale;
        close(x, target.x)
            && close(y, target.y)
            && close(width, target.width)
            && close(height, target.height)
    }) {
        return Some(display.id());
    }
    let center_x = f64::from(target.x) + f64::from(target.width) / 2.0;
    let center_y = f64::from(target.y) + f64::from(target.height) / 2.0;
    displays
        .into_iter()
        .find(|display| {
            let bounds = display.bounds();
            let left = f64::from(bounds.origin.x.as_f32()) * scale;
            let top = f64::from(bounds.origin.y.as_f32()) * scale;
            let right = left + f64::from(bounds.size.width.as_f32()) * scale;
            let bottom = top + f64::from(bounds.size.height.as_f32()) * scale;
            center_x >= left && center_x < right && center_y >= top && center_y < bottom
        })
        .map(|display| display.id())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_placement() -> WindowPlacement {
        WindowPlacement {
            rect: Rect::new(560, 83, 800, 560),
            work_area: Rect::new(0, 0, 1920, 1040),
            monitor: Rect::new(0, 0, 1920, 1080),
            dpi: 96,
        }
    }

    /// show/hide/visible_rect 必须同步反映逻辑可见性且只入队不阻塞；通知读取后清空。
    #[test]
    fn bridge_queues_non_blocking_visibility_and_notices() {
        let bridge = LauncherUiBridge::new();
        assert!(!bridge.is_visible());
        assert_eq!(bridge.visible_rect(), None);
        let placement = sample_placement();
        bridge.show(&placement).expect("show 应受理");
        assert!(bridge.is_visible());
        assert_eq!(bridge.visible_rect(), Some(placement.rect));
        assert!(
            matches!(bridge.take_commands().as_slice(), [UiCommand::Show(p)] if *p == placement)
        );

        bridge.on_notice(&SessionNotice::HotkeyActive {
            shortcut: "Ctrl+Alt+Space".to_owned(),
        });
        bridge.on_notice(&SessionNotice::HotkeyConflict {
            requested: "Alt+Space".to_owned(),
            reason: "被其他程序占用".to_owned(),
            suggestions: vec!["Ctrl+Alt+Space".to_owned()],
            fallback_entries: vec!["runba toggle".to_owned()],
        });
        assert!(matches!(
            bridge.take_notice(),
            Some(SessionNotice::HotkeyConflict { .. })
        ));
        assert!(bridge.take_notice().is_none());

        bridge.hide().expect("hide 应受理");
        assert!(!bridge.is_visible());
        assert_eq!(bridge.visible_rect(), None);
        assert_eq!(bridge.take_commands(), vec![UiCommand::Hide]);

        bridge.close();
        bridge.close();
        assert!(bridge.is_closed());
        assert!(bridge.show(&placement).is_err());
        assert_eq!(bridge.take_commands(), vec![UiCommand::Close]);
    }

    /// 平台放置的物理坐标经 DPI 还原为逻辑坐标，宽度与顶部锚点保持一致。
    #[test]
    fn logical_bounds_convert_from_physical_dpi() {
        let bounds = logical_bounds_from_physical(1200, 240, 1200, 452.0, 144);
        assert!((bounds.origin.x.as_f32() - 800.0).abs() < 0.01);
        assert!((bounds.origin.y.as_f32() - 160.0).abs() < 0.01);
        assert!((bounds.size.width.as_f32() - 800.0).abs() < 0.01);
        assert!((bounds.size.height.as_f32() - 452.0).abs() < 0.01);
    }

    /// 可见矩形回写只接受平台几何描述，不依赖热点状态字段。
    #[test]
    fn bridge_rect_can_be_rewritten_by_driver() {
        let bridge = LauncherUiBridge::new();
        bridge.set_visible_rect(Some(Rect::new(560, 83, 800, 440)));
        assert_eq!(bridge.visible_rect(), Some(Rect::new(560, 83, 800, 440)));
        bridge.report_open_failure();
        assert!(!bridge.is_visible());
        assert_eq!(bridge.visible_rect(), None);
    }
}
