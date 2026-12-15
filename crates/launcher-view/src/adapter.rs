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

use gpui_kit::{App, AppContext as _, AsyncApp, Entity, WindowHandle};
use runba_platform::{LauncherUi, Rect, SessionNotice, WindowPlacement};

use crate::controller::LauncherOptions;
use crate::model::LauncherData;
use crate::theme::{MAX_WINDOW_HEIGHT, MIN_WINDOW_HEIGHT};
use crate::view::LauncherView;
#[cfg(target_os = "linux")]
use crate::window::focus_launcher_window;
use crate::window::{logical_bounds_from_physical, open_view_window};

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
        Self {
            bridge,
            view,
            window: None,
            placement: None,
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
                    self.placement = Some(placement);
                    self.apply_max_height(cx, &placement);
                    if self.window.is_some() {
                        if let Some(handle) = self.window {
                            #[cfg(target_os = "linux")]
                            Self::ensure_linux_focus(handle, cx).await;
                            #[cfg(not(target_os = "linux"))]
                            {
                                let _ = cx.update(|app| {
                                    handle.update(app, |view, window, cx| {
                                        window.activate_window();
                                        window.focus(view.focus_handle(), cx);
                                    })
                                });
                            }
                        }
                    } else {
                        self.open_window(cx, placement, true).await;
                    }
                    self.sync_visible_rect(cx);
                }
                UiCommand::Hide => {
                    self.close_window(cx);
                }
                UiCommand::Relocate(placement) => {
                    self.placement = Some(placement);
                    self.apply_max_height(cx, &placement);
                    let was_visible = self.window.is_some();
                    if was_visible {
                        self.close_window(cx);
                        self.open_window(cx, placement, false).await;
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

    /// 按工作区可用高度收紧逻辑最大窗口高度，避免贴底越出任务栏或工作区。
    fn apply_max_height(&self, cx: &mut AsyncApp, placement: &WindowPlacement) {
        let scale = (placement.dpi.max(96) as f32) / 96.0;
        let work_bottom = placement
            .work_area
            .y
            .saturating_add(placement.work_area.height);
        let available_logical = ((work_bottom - placement.rect.y) as f32 / scale - 12.0)
            .clamp(MIN_WINDOW_HEIGHT, MAX_WINDOW_HEIGHT);
        cx.update(|app| {
            self.view.update(app, |view, cx| {
                view.set_max_window_height(available_logical, cx);
            });
        });
    }

    /// 创建真实窗口：窗口高度取视图当前内容布局，宽度与左上角锚定平台放置的物理矩形。
    async fn open_window(&mut self, cx: &mut AsyncApp, placement: WindowPlacement, focus: bool) {
        let logical_height = cx.update(|app| self.view.read(app).desired_window_height());
        let bounds = logical_bounds_from_physical(
            placement.rect.x,
            placement.rect.y,
            placement.rect.width,
            logical_height,
            placement.dpi,
        );
        match open_view_window(cx, self.view.clone(), bounds, true, focus, false).await {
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

    /// 视图布局高度或宽度变化后把真实窗口物理矩形回写桥，供 `SessionStatus.visibleRect` 读取。
    fn sync_visible_rect(&self, cx: &mut AsyncApp) {
        if self.window.is_none() {
            return;
        }
        let Some(placement) = self.placement else {
            return;
        };
        let layout = cx.update(|app| self.view.read(app).controller().layout());
        let logical_height = cx.update(|app| self.view.read(app).desired_window_height());
        let scale = (placement.dpi.max(96) as f32) / 96.0;
        let work_bottom = placement
            .work_area
            .y
            .saturating_add(placement.work_area.height);
        let _ = layout;
        let height = ((logical_height * scale).round() as i32)
            .min(work_bottom.saturating_sub(placement.rect.y))
            .max(1);
        let width = placement.rect.width.max(1);
        // 以平台放置的物理左上角和宽度为准；内容高度按当前布局缩放后同步真实窗口高度。
        self.bridge.set_visible_rect(Some(Rect::new(
            placement.rect.x,
            placement.rect.y,
            width,
            height,
        )));
    }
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
