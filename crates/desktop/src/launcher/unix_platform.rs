// @author kongweiguang

//! Unix（Linux X11/Wayland 与 macOS）上 P05 `SessionUi` 到 GPUI 主窗口的接线。
//!
//! P05 Unix 会话在调用线程阻塞轮询；为同时满足 GPUI 主线程和 macOS AppKit/
//! Carbon 主线程约束，桌面组合根在 GPUI 主线程创建 `UnixSession`，每个前台
//! tick 调用非阻塞的 `poll()`，`SessionUi` 回调只把显示/隐藏/关闭请求送入
//! `LauncherUiBridge`，不直接触碰窗口或阻塞事件循环。

use std::sync::{Arc, Mutex};

use runba_launcher_view::adapter::LauncherUiBridge;
use runba_platform::unix::{
    MenuEntry, SessionOptions, SessionUi, UnixSession, UnixSessionPoll, UnixSessionStart,
    WindowPlacement as UnixPlacement,
};
use runba_platform::{
    CleanupReport, HotkeyState, HotkeyStatus, LauncherUi as _, Rect, SessionConfig, SessionStatus,
    TrayStatus, WindowPlacement as SharedPlacement,
};

use super::backend::HostShell;
use super::runtime::RuntimeHost;

/// 主线程侧共享的 Unix 会话 UI 快照；代理只写短临界区，宿主状态读取同一来源。
#[derive(Default)]
struct UnixUiShared {
    latest_placement: Mutex<Option<SharedPlacement>>,
    menu_labels: Mutex<Vec<String>>,
}

/// P05 `SessionUi` 代理：把平台线程回调翻译成与 Windows 相同的桥命令队列。
struct UnixUiProxy {
    bridge: LauncherUiBridge,
    shared: Arc<UnixUiShared>,
}

impl SessionUi for UnixUiProxy {
    /// 把 Unix 物理/逻辑屏幕放置转换为共享 `WindowPlacement` 并交给 GPUI 驱动。
    fn show(&mut self, placement: &UnixPlacement) -> Result<(), String> {
        let converted = shared_placement(placement);
        *self
            .shared
            .latest_placement
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(converted);
        self.bridge.show(&converted)
    }

    /// 非阻塞登记隐藏意图；真实窗口由 GPUI 主线程下一 tick 移除。
    fn hide(&mut self) -> Result<(), String> {
        self.bridge.hide()
    }

    /// 保存最新原生菜单文案快照；原生托盘已自行渲染同一模型，UI 仅作为状态读取。
    fn update_menu(&mut self, items: &[MenuEntry]) {
        *self
            .shared
            .menu_labels
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) =
            items.iter().map(|item| item.label.clone()).collect();
    }

    /// 会话退出或收到退出请求时标记桥关闭并让 GPUI 主循环感知关闭意图。
    fn quit(&mut self) {
        self.bridge.close();
    }

    /// 焦点捕获与恢复由 P05 Unix 会话统一管理；代理不另行调用系统焦点工具。
    fn manages_focus(&self) -> bool {
        true
    }
}

/// 把 P05 Unix 放置结果转换为共享窗口几何。
///
/// monitor 存在时使用真实工作区与缩放；无法探测显示器（monitor=None）时不伪造
/// 屏幕，只用给定窗口矩形作为最小可用工作区并保留 1.0 缩放，避免把窗口放到
/// 不存在的坐标或把内容高度夹成不可用状态。
fn shared_placement(placement: &UnixPlacement) -> SharedPlacement {
    let width = placement.width.max(1) as i32;
    let height = placement.height.max(1) as i32;
    let rect = Rect::new(placement.x, placement.y, width, height);
    let (monitor, work_area, dpi) = match &placement.monitor {
        Some(monitor) => {
            let monitor_rect = Rect::new(
                monitor.x,
                monitor.y,
                monitor.width.max(1) as i32,
                monitor.height.max(1) as i32,
            );
            let work_area = Rect::new(
                monitor.work_x,
                monitor.work_y,
                monitor.work_width.max(1) as i32,
                monitor.work_height.max(1) as i32,
            );
            let scale = if monitor.scale.is_finite() && monitor.scale > 0.0 {
                monitor.scale
            } else {
                1.0
            };
            let dpi = (scale * 96.0).round().clamp(96.0, 768.0) as u32;
            (monitor_rect, work_area, dpi)
        }
        None => {
            let fallback = Rect::new(placement.x, placement.y, width, height);
            (fallback, fallback, 96)
        }
    };
    SharedPlacement {
        rect,
        work_area,
        monitor,
        dpi,
    }
}

/// 实现桌面后端 `HostShell` 的 Unix 平台会话包装。
struct UnixHostShell {
    session: UnixSession,
    bridge: LauncherUiBridge,
    shared: Arc<UnixUiShared>,
    profile: String,
    version: String,
}

impl UnixHostShell {
    /// 构造 Unix 平台外壳适配器；会话与代理已绑定同一桥与共享放置快照。
    fn new(
        session: UnixSession,
        bridge: LauncherUiBridge,
        shared: Arc<UnixUiShared>,
        config: SessionConfig,
    ) -> Self {
        Self {
            session,
            bridge,
            shared,
            profile: config.profile,
            version: config.product_version,
        }
    }
}

impl HostShell for UnixHostShell {
    /// 通过 P05 平台状态机显示窗口，代理再把放置请求送入 GPUI 驱动。
    fn show(&mut self) -> Result<(), String> {
        self.session.show_window().map(|_| ())
    }

    /// 普通隐藏并允许 P05 平台恢复先前捕获的前台窗口。
    fn hide(&mut self) -> Result<(), String> {
        self.session.hide_window().map(|_| ())
    }

    /// 启动应用成功后隐藏但不恢复旧前台窗口，把焦点留给目标应用。
    fn hide_for_launch(&mut self) -> Result<(), String> {
        self.session.hide_for_launch().map(|_| ())
    }

    /// 请求 Unix 会话退出；下一次 `poll` 触发清理流程。
    fn request_quit(&mut self) {
        self.session.request_quit();
    }

    /// 从 P05 Unix 真实状态构造与 Windows 相同形状的状态快照，供后端提示/诊断。
    ///
    /// 未注册但无冲突的快捷键映射为 Inactive，避免把 Wayland 等明确降级路径误报成
    /// 启动错误；真正冲突仍显示可恢复错误卡；托盘不可用按 P05 状态如实报告。
    fn status(&self) -> SessionStatus {
        let shortcut = self.session.shortcut_status();
        let hotkey = if shortcut.native_registration {
            let active = shortcut
                .native_shortcut
                .clone()
                .unwrap_or_else(|| shortcut.requested.clone());
            HotkeyStatus {
                requested: shortcut.requested.clone(),
                active: Some(active),
                state: HotkeyState::Active,
                reason: None,
                suggestions: Vec::new(),
            }
        } else if let Some(conflict) = &shortcut.conflict {
            HotkeyStatus {
                requested: shortcut.requested.clone(),
                active: None,
                state: HotkeyState::Conflict,
                reason: Some(conflict.clone()),
                suggestions: Vec::new(),
            }
        } else {
            HotkeyStatus::inactive(shortcut.requested.clone())
        };
        let visible = self.session.visible();
        let latest_placement = *self
            .shared
            .latest_placement
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        SessionStatus {
            running: true,
            pid: std::process::id(),
            profile: self.profile.clone(),
            version: self.version.clone(),
            visible,
            shortcut: hotkey,
            tray: TrayStatus {
                available: shortcut.tray_available,
                reason: shortcut.tray_reason.clone(),
            },
            fallback_entries: vec![
                "托盘菜单".to_owned(),
                "runba toggle".to_owned(),
                "runba quit".to_owned(),
            ],
            last_placement: latest_placement,
            visible_rect: if visible {
                self.bridge.visible_rect()
            } else {
                None
            },
            last_focus_restore: None,
        }
    }

    /// Unix 快捷键由原生桌面/托盘管理，运行时改绑不在 P10 范围；保留明确恢复提示。
    fn rebind(&mut self, _shortcut: &str) -> Result<SessionStatus, String> {
        Err(
            "当前 Unix 桌面会话不支持运行时改绑快捷键，请使用托盘菜单或重新执行 runba start --shortcut"
                .to_owned(),
        )
    }
}

impl RuntimeHost for UnixHostShell {
    /// 调用 P05 Unix 非阻塞 poll；收到退出请求时返回 true 交给主循环清理。
    fn poll_events(&mut self) -> Result<bool, String> {
        Ok(self.session.poll()? == UnixSessionPoll::QuitRequested)
    }

    /// 关闭 Unix 会话、隐藏并恢复焦点、清理套接字与锁，并映射为清理摘要。
    fn shutdown_platform(&mut self) -> (CleanupReport, Option<String>) {
        let result = self.session.shutdown();
        let ok = result.is_ok();
        let report = CleanupReport {
            hotkey_unregistered: ok,
            tray_removed: ok,
            ui_closed: ok,
            // Unix 没有 Windows 隐藏宿主窗口；逻辑上无需销毁即视为 true。
            host_window_destroyed: true,
            ipc_stopped: ok,
            mutex_released: ok,
            focus_restored: None,
        };
        (report, result.err())
    }

    /// 把同一个适配器作为后端的 `HostShell` 使用，避免复制状态。
    fn as_shell(&mut self) -> &mut dyn HostShell {
        self
    }
}

/// 在 GPUI 主线程创建 Unix 平台会话；Forwarded 时返回与 Windows 一致的提示错误。
pub(super) fn start_platform(
    bridge: LauncherUiBridge,
    config: &SessionConfig,
) -> Result<Box<dyn RuntimeHost>, String> {
    let shared = Arc::new(UnixUiShared::default());
    let proxy = UnixUiProxy {
        bridge: bridge.clone(),
        shared: Arc::clone(&shared),
    };
    let options = SessionOptions {
        show_on_start: false,
        embed_in_gpui: true,
    };
    match UnixSession::start(&config.profile, &config.shortcut, options, Box::new(proxy))? {
        UnixSessionStart::Forwarded => Err(format!(
            "已有运行中的 Runba 实例（profile={}），已转发显示请求",
            config.profile
        )),
        UnixSessionStart::Started(session) => Ok(Box::new(UnixHostShell::new(
            *session,
            bridge,
            shared,
            config.clone(),
        ))),
    }
}
