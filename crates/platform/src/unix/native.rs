// @author kongweiguang

//! 原生托盘、全局快捷键与 Wayland Portal 的平台无关协调层。
//!
//! 平台实现只负责注册/释放系统资源并把用户动作编码成 [`NativeEvent`]；
//! 会话主循环统一把这些事件接到已有的 `SessionUi` 显隐回调和退出流程，避免
//! 原生回调和 UI 线程各自维护一份可见状态。

use std::path::PathBuf;
use std::sync::mpsc::{self, Receiver, Sender};

use super::desktop::DesktopSession;
use super::menu::MenuEntry;
use super::shortcut::{PortalStatus, ShortcutSpec};
use super::wake::WakeHandle;

/// 原生入口向会话循环投递的动作；托盘点击、菜单项和系统热键都复用这一集合。
#[derive(Debug)]
pub(crate) enum NativeEvent {
    /// 显示或隐藏启动器，由会话调用 `toggle` 并更新 `SessionUi`。
    Toggle,
    /// 请求退出会话，等同收到 IPC `quit`。
    Quit,
    /// 独立条目快捷键触发，携带设置中的稳定条目 ID，由桌面主线程执行对应条目。
    ItemTrigger(String),
    /// 系统文件关联（含 macOS Finder Apple Event）转交的本地 `.runba` 路径。
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    OpenFile(PathBuf),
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

/// 原生事件发送器：投递事件到会话 channel 并立即唤醒主循环。
///
/// 原生热键/托盘/Portal 回调可能来自 AppKit 主循环或后台 D-Bus 线程；统一封装
/// send+wake 可避免每个平台实现遗漏唤醒，同时保持 channel 事件顺序不变。
#[derive(Clone)]
pub(crate) struct NativeSender {
    sender: Sender<NativeEvent>,
    wake: WakeHandle,
}

impl NativeSender {
    /// 绑定原生事件 channel 与会话唤醒句柄；构造阶段不触发唤醒。
    pub(crate) fn new(sender: Sender<NativeEvent>, wake: WakeHandle) -> Self {
        Self { sender, wake }
    }

    /// 返回唤醒句柄副本，供 X11 fd 监视线程等独立资源在就绪时通知主循环。
    pub(crate) fn wake_handle(&self) -> WakeHandle {
        self.wake.clone()
    }

    /// 先投递事件再唤醒主循环；即使接收端已关闭也保持无 panic 的幂等行为。
    pub(crate) fn send(&self, event: NativeEvent) {
        let _ = self.sender.send(event);
        self.wake.notify();
    }
}

/// 原生能力运行时；不暴露平台句柄，只暴露事件、菜单更新和关闭。
pub(crate) struct NativeRuntime {
    receiver: Receiver<NativeEvent>,
    sender: NativeSender,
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
        wake: WakeHandle,
    ) -> (Self, NativeReport) {
        let (sender, receiver) = mpsc::channel();
        let sender = NativeSender::new(sender, wake);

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
        // 冷启动时 Finder 可能在 MacNative 安装 sink 前就送达 Apple Event；
        // 启动完成后立即把暂存路径补投到同一事件通道，避免丢失首个打开请求。
        #[cfg(target_os = "macos")]
        for path in super::native_macos::take_pending_open_files() {
            sender.send(NativeEvent::OpenFile(path));
        }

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

    /// 主线程排空原生事件后重新布防 X11 等 fd 监视线程，避免可读 fd 导致忙等。
    pub(crate) fn rearm_wake_watchers(&mut self) {
        #[cfg(target_os = "linux")]
        self.inner.rearm_wake_watchers();
        #[cfg(target_os = "macos")]
        self.inner.rearm_wake_watchers();
        #[cfg(not(any(target_os = "linux", target_os = "macos")))]
        self.inner.rearm_wake_watchers();
    }

    /// 把最新可见状态和快捷键状态同步给原生托盘菜单。
    pub(crate) fn update_menu(&mut self, entries: &[MenuEntry]) {
        self.inner.update_menu(entries);
    }

    /// 事务式替换全局快捷键；平台失败时必须保留旧绑定与旧状态。
    pub(crate) fn rebind(&mut self, spec: &ShortcutSpec) -> Result<(), String> {
        #[cfg(target_os = "linux")]
        {
            self.inner.rebind_shortcut(spec)
        }
        #[cfg(target_os = "macos")]
        {
            self.inner.rebind_shortcut(spec)
        }
        #[cfg(not(any(target_os = "linux", target_os = "macos")))]
        {
            let _ = spec;
            Err("当前 Unix 桌面会话不支持动态改绑全局快捷键；可继续使用托盘菜单或 runba toggle，或重启时通过 --shortcut 指定".to_owned())
        }
    }

    /// 事务式替换全部独立条目快捷键；空集合表示清空，任何失败保持旧集合。
    pub(crate) fn set_item_shortcuts(
        &mut self,
        bindings: &[(String, ShortcutSpec)],
    ) -> Result<(), String> {
        #[cfg(target_os = "linux")]
        {
            self.inner.set_item_shortcuts(bindings)
        }
        #[cfg(target_os = "macos")]
        {
            self.inner.set_item_shortcuts(bindings)
        }
        #[cfg(not(any(target_os = "linux", target_os = "macos")))]
        {
            if bindings.is_empty() {
                Ok(())
            } else {
                Err("当前 Unix 桌面会话尚未接入独立条目快捷键；可继续使用系统快捷键调用 runba toggle 或托盘菜单".to_owned())
            }
        }
    }

    /// 返回当前已注册独立快捷键的共享规范标签快照，供状态核对与测试回读。
    pub(crate) fn item_shortcuts(&self) -> Vec<(String, String)> {
        #[cfg(target_os = "linux")]
        {
            self.inner.item_shortcuts()
        }
        #[cfg(target_os = "macos")]
        {
            self.inner.item_shortcuts()
        }
        #[cfg(not(any(target_os = "linux", target_os = "macos")))]
        {
            Vec::new()
        }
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

/// 安装系统级文件打开事件入口（macOS Finder 的 `odoc` Apple Event），可重复调用。
///
/// 必须在 GUI 主循环启动前尽早调用，避免冷启动时 LaunchServices 事件早于会话
/// 就绪而被 AppKit 默认处理丢弃；Linux 等无事件入口的平台返回成功空操作。
pub(crate) fn prepare_open_file_events() -> Result<(), String> {
    #[cfg(target_os = "macos")]
    {
        super::native_macos::install_open_file_handler()
    }
    #[cfg(not(target_os = "macos"))]
    {
        Ok(())
    }
}

/// 取出系统在会话建立前暂存的打开文件路径；仅 macOS Finder 事件会写入暂存队列。
pub(crate) fn take_platform_open_files() -> Vec<PathBuf> {
    #[cfg(target_os = "macos")]
    {
        super::native_macos::take_pending_open_files()
    }
    #[cfg(not(target_os = "macos"))]
    {
        Vec::new()
    }
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
struct UnsupportedNative;

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
impl UnsupportedNative {
    /// 其他 Unix 目标暂不实现原生托盘/热键，保持 API 形状一致。
    fn poll(&mut self, _sender: &NativeSender, _events: &mut Vec<NativeEvent>) {}

    /// 没有 fd 监视线程需要重新布防。
    fn rearm_wake_watchers(&mut self) {}

    /// 没有托盘时不推送菜单。
    fn update_menu(&mut self, _entries: &[MenuEntry]) {}

    /// 不支持的 Unix 目标没有可动态改绑的原生快捷键实现。
    fn rebind_shortcut(&mut self, _spec: &ShortcutSpec) -> Result<(), String> {
        Err("当前 Unix 目标不支持动态改绑全局快捷键；可继续使用托盘菜单或 runba toggle".to_owned())
    }

    /// 不支持的 Unix 目标没有独立快捷键注册表。
    fn set_item_shortcuts(&mut self, bindings: &[(String, ShortcutSpec)]) -> Result<(), String> {
        if bindings.is_empty() {
            Ok(())
        } else {
            Err(
                "当前 Unix 目标尚未接入独立条目快捷键；可继续使用托盘菜单或 runba toggle"
                    .to_owned(),
            )
        }
    }

    /// 不支持的 Unix 目标没有已注册的独立快捷键。
    fn item_shortcuts(&self) -> Vec<(String, String)> {
        Vec::new()
    }

    /// 没有系统资源需要释放。
    fn shutdown(&mut self) {}
}

/// 生成 16×16 单色模板图标；macOS 菜单栏按 alpha 自动着色，Linux 转 ARGB 后使用。
///
/// alpha 数组由新 24px 品牌标记经本机 Chrome 栅格化后按 Lanczos 缩到 16×16 并去除
/// 采样底噪得到；RGB 保持黑色，让系统托盘直接按模板/轮廓着色。为避免 16px 下箭头与
/// 胶囊在中央负空间半粘连，已清零第 6 列（行 6–9）间隙并做上下对称平滑，保留整体
/// 轮廓与抗锯齿过渡。
pub(crate) fn tray_icon_rgba() -> Vec<u8> {
    const SIZE: usize = 16;
    const ALPHA: [[u8; SIZE]; SIZE] = [
        [0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0],
        [0, 0, 104, 106, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0],
        [0, 140, 255, 255, 180, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0],
        [0, 196, 252, 245, 255, 180, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0],
        [0, 74, 254, 253, 249, 255, 180, 0, 0, 0, 0, 0, 0, 0, 0, 0],
        [0, 0, 87, 254, 254, 250, 255, 107, 0, 0, 0, 0, 0, 0, 0, 0],
        [
            0, 0, 0, 87, 252, 255, 0, 144, 198, 197, 198, 197, 197, 163, 0, 0,
        ],
        [
            0, 0, 0, 0, 122, 221, 0, 255, 255, 255, 255, 255, 255, 255, 147, 0,
        ],
        [
            0, 0, 0, 0, 122, 221, 0, 255, 255, 255, 255, 255, 255, 255, 147, 0,
        ],
        [
            0, 0, 0, 87, 252, 255, 0, 144, 198, 197, 198, 197, 197, 163, 0, 0,
        ],
        [0, 0, 87, 254, 254, 250, 255, 107, 0, 0, 0, 0, 0, 0, 0, 0],
        [0, 74, 254, 253, 249, 255, 180, 0, 0, 0, 0, 0, 0, 0, 0, 0],
        [0, 196, 252, 245, 255, 180, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0],
        [0, 140, 255, 255, 180, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0],
        [0, 0, 104, 106, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0],
        [0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0],
    ];
    let mut pixels = Vec::with_capacity(SIZE * SIZE * 4);
    for row in ALPHA {
        for alpha in row {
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

    /// 原生事件必须同时进入 channel 并触发一次唤醒回调，防止平台回调只入队不唤醒。
    #[test]
    fn native_sender_delivers_event_and_wakes() {
        let (sender, receiver) = mpsc::channel();
        let wake = WakeHandle::new();
        let fired = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let counter = std::sync::Arc::clone(&fired);
        wake.install(std::sync::Arc::new(move || {
            counter.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        }));
        let native_sender = NativeSender::new(sender, wake);
        // install 自身会立即唤醒一次，先清零只统计事件发送导致的唤醒。
        fired.store(0, std::sync::atomic::Ordering::SeqCst);
        native_sender.send(NativeEvent::Toggle);
        assert_eq!(fired.load(std::sync::atomic::Ordering::SeqCst), 1);
        assert!(matches!(receiver.try_recv(), Ok(NativeEvent::Toggle)));
    }
}
