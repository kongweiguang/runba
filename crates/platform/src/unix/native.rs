// @author kongweiguang

//! 原生托盘、全局快捷键与 Wayland Portal 的平台无关协调层。
//!
//! 平台实现只负责注册/释放系统资源并把用户动作编码成 [`NativeEvent`]；
//! 会话主循环统一把这些事件接到已有的 `SessionUi` 显隐回调和退出流程，避免
//! 原生回调和 UI 线程各自维护一份可见状态。

use std::sync::mpsc::{self, Receiver, Sender};

use super::desktop::DesktopSession;
use super::menu::MenuEntry;
use super::shortcut::{PortalStatus, ShortcutSpec};

/// 原生入口向会话循环投递的动作；托盘点击、菜单项和系统热键都复用这一集合。
#[derive(Debug)]
pub(crate) enum NativeEvent {
    /// 显示或隐藏启动器，由会话调用 `toggle` 并更新 `SessionUi`。
    Toggle,
    /// 请求退出会话，等同收到 IPC `quit`。
    Quit,
    /// Wayland Portal 异步注册成功，携带用户可见触发描述。
    ShortcutRegistered {
        active: String,
        detail: String,
        portal: Option<PortalStatus>,
    },
    /// 原生注册异步失败或会话被桌面关闭；`conflict` 区分占用和其他错误。
    ShortcutFailed {
        reason: String,
        conflict: bool,
        suggestions: Vec<String>,
        portal: Option<PortalStatus>,
    },
}

/// 启动时立即得到的全局快捷键结果；Wayland Portal 在后台继续，使用 `Pending`。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum HotkeyReport {
    Active {
        active: String,
        detail: Option<String>,
    },
    Conflict {
        reason: String,
        suggestions: Vec<String>,
    },
    Unavailable {
        reason: String,
    },
    Pending {
        detail: String,
    },
    Skipped,
}

/// 启动时立即得到的托盘结果；不可用时保留原因并继续以热键/CLI 工作。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum TrayReport {
    Active { detail: String },
    Unavailable { reason: String },
    Skipped,
}

/// 原生能力启动报告；会话据此把真实注册结果写回状态、菜单和降级说明。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct NativeReport {
    pub(crate) hotkey: HotkeyReport,
    pub(crate) tray: TrayReport,
}

impl NativeReport {
    /// 未进入原生集成的会话（测试/未知桌面）返回跳过报告，不产生系统副作用。
    pub(crate) fn skipped() -> Self {
        Self {
            hotkey: HotkeyReport::Skipped,
            tray: TrayReport::Skipped,
        }
    }
}

/// 原生能力运行时；不暴露平台句柄，只暴露事件、菜单更新和关闭。
pub(crate) struct NativeRuntime {
    receiver: Receiver<NativeEvent>,
    sender: Sender<NativeEvent>,
    #[cfg(target_os = "linux")]
    inner: super::native_linux::LinuxNative,
    #[cfg(target_os = "macos")]
    inner: super::native_macos::MacNative,
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    inner: UnsupportedNative,
}

impl NativeRuntime {
    /// 启动当前会话的原生集成；测试或未知图形会话返回 `Skipped`，不触碰桌面。
    pub(crate) fn start(
        session: DesktopSession,
        shortcut: &ShortcutSpec,
        profile: &str,
        initial_menu: &[MenuEntry],
        embed_in_gpui: bool,
    ) -> (Self, NativeReport) {
        let (sender, receiver) = mpsc::channel();

        #[cfg(target_os = "linux")]
        let (inner, report) = {
            let _ = embed_in_gpui;
            super::native_linux::LinuxNative::start(
                session,
                shortcut,
                profile,
                &sender,
                initial_menu,
            )
        };
        #[cfg(target_os = "macos")]
        let (inner, report) = super::native_macos::MacNative::start(
            session,
            shortcut,
            profile,
            &sender,
            initial_menu,
            embed_in_gpui,
        );
        #[cfg(not(any(target_os = "linux", target_os = "macos")))]
        let (inner, report) = {
            let _ = (session, shortcut, profile, initial_menu, embed_in_gpui);
            (UnsupportedNative, NativeReport::skipped())
        };

        (
            Self {
                receiver,
                sender,
                inner,
            },
            report,
        )
    }

    /// 在会话轮询点驱动原生事件源；返回本 tick 已投递的按钮/热键/注册结果。
    pub(crate) fn poll(&mut self) -> Vec<NativeEvent> {
        let mut events = Vec::new();
        while let Ok(event) = self.receiver.try_recv() {
            events.push(event);
        }

        #[cfg(target_os = "linux")]
        self.inner.poll(&self.sender, &mut events);
        #[cfg(target_os = "macos")]
        self.inner.poll(&self.sender, &mut events);

        // 平台轮询可能同步触发 Carbon/菜单回调，再取一次保证同一 tick 内不延迟到下一轮。
        while let Ok(event) = self.receiver.try_recv() {
            events.push(event);
        }
        events
    }

    /// 把最新可见状态和快捷键状态同步给原生托盘菜单。
    pub(crate) fn update_menu(&mut self, entries: &[MenuEntry]) {
        self.inner.update_menu(entries);
    }

    /// 显式释放托盘、热键和 Portal 会话；Drop 仍会兜底调用。
    pub(crate) fn shutdown(&mut self) {
        self.inner.shutdown();
    }
}

impl Drop for NativeRuntime {
    /// 会话异常退出时释放系统资源，避免遗留全局热键、托盘项或 Portal 会话。
    fn drop(&mut self) {
        self.inner.shutdown();
    }
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
struct UnsupportedNative;

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
impl UnsupportedNative {
    /// 其他 Unix 目标暂不实现原生托盘/热键，保持 API 形状一致。
    fn poll(&mut self, _sender: &Sender<NativeEvent>, _events: &mut Vec<NativeEvent>) {}

    /// 没有托盘时不推送菜单。
    fn update_menu(&mut self, _entries: &[MenuEntry]) {}

    /// 没有系统资源需要释放。
    fn shutdown(&mut self) {}
}

/// 生成 16×16 单色模板图标；macOS 菜单栏按 alpha 自动着色，Linux 转 ARGB 后使用。
pub(crate) fn tray_icon_rgba() -> Vec<u8> {
    const SIZE: u32 = 16;
    let mut pixels = Vec::with_capacity((SIZE * SIZE * 4) as usize);
    for y in 0..SIZE {
        for x in 0..SIZE {
            let dx = f64::from(x) - 7.5;
            let dy = f64::from(y) - 7.5;
            let distance_squared = dx * dx + dy * dy;
            let ring = (20.0..=56.0).contains(&distance_squared);
            let center = distance_squared <= 6.0;
            let alpha = if ring || center { 255 } else { 0 };
            pixels.extend_from_slice(&[0, 0, 0, alpha]);
        }
    }
    pixels
}

/// 把模板 RGBA 转为 StatusNotifierItem 需要的网络字节序 ARGB32。
pub(crate) fn rgba_to_argb(rgba: &[u8]) -> Vec<u8> {
    let mut argb = Vec::with_capacity(rgba.len());
    for pixel in rgba.as_chunks::<4>().0 {
        argb.extend_from_slice(&[pixel[3], pixel[0], pixel[1], pixel[2]]);
    }
    argb
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 图标必须严格为 16×16×4 字节，模板颜色为黑色并由 alpha 表示形状。
    #[test]
    fn tray_icon_shape_is_valid() {
        let rgba = tray_icon_rgba();
        assert_eq!(rgba.len(), 16 * 16 * 4);
        assert!(rgba.as_chunks::<4>().0.iter().any(|pixel| pixel[3] == 255));
        assert!(rgba.as_chunks::<4>().0.iter().any(|pixel| pixel[3] == 0));
        let argb = rgba_to_argb(&rgba);
        assert_eq!(argb.len(), rgba.len());
        assert_eq!(argb[0], rgba[3]);
    }
}
