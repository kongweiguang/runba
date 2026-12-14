// @author kongweiguang

//! Linux 原生集成：X11 全局热键抓取/释放、StatusNotifierItem 托盘和 Wayland Portal。
//!
//! X11 使用 x11rb 在根窗口抓取按键，冲突时检查 BadAccess 并释放已抓组合；
//! 托盘使用纯 Rust 的 ksni（StatusNotifierItem），不依赖 GTK/libappindicator；
//! Wayland 在独立线程尝试 GlobalShortcuts Portal，失败时保留 `runba toggle` 手动绑定降级。

use std::sync::mpsc::Sender;
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use ashpd::desktop::CreateSessionOptions;
use ashpd::desktop::global_shortcuts::{BindShortcutsOptions, GlobalShortcuts, NewShortcut};
use futures::channel::oneshot;
use futures::future::{Either, select};
use futures::{FutureExt, StreamExt};
use ksni::blocking::{Handle, TrayMethods};
use ksni::menu::{MenuItem as KsniMenuItem, StandardItem};
use x11rb::connection::Connection;
use x11rb::errors::ReplyError;
use x11rb::protocol::ErrorKind;
use x11rb::protocol::Event;
use x11rb::protocol::xproto::{self, GrabMode, ModMask, Window};
use x11rb::rust_connection::RustConnection;

use super::desktop::DesktopSession;
use super::menu::{MenuAction, MenuEntry};
use super::native::{
    HotkeyReport, NativeEvent, NativeReport, TrayReport, rgba_to_argb, tray_icon_rgba,
};
use super::shortcut::{Key, Modifiers, PortalStatus, ShortcutSpec, suggestions_for};

/// Linux 原生资源集合；字段均为 `Option`，便于失败路径和重复关闭保持幂等。
pub(crate) struct LinuxNative {
    x11: Option<X11Hotkey>,
    tray: Option<Handle<RunbaTray>>,
    portal: Option<PortalThread>,
}

impl LinuxNative {
    /// 启动 X11/Wayland 原生能力；未知会话完全跳过，避免测试触碰真实桌面。
    pub(crate) fn start(
        session: DesktopSession,
        shortcut: &ShortcutSpec,
        profile: &str,
        events: &Sender<NativeEvent>,
        initial_menu: &[MenuEntry],
    ) -> (Self, NativeReport) {
        if !matches!(session, DesktopSession::X11 | DesktopSession::Wayland) {
            return (Self::empty(), NativeReport::skipped());
        }

        let mut x11 = None;
        let mut portal = None;
        let hotkey = match session {
            DesktopSession::X11 => match X11Hotkey::register(shortcut) {
                Ok(registered) => {
                    x11 = Some(registered);
                    HotkeyReport::Active {
                        active: shortcut.display.clone(),
                        detail: Some("X11 XGrabKey 已注册，退出时释放".to_owned()),
                    }
                }
                Err(X11RegisterError::Conflict(reason)) => HotkeyReport::Conflict {
                    reason,
                    suggestions: suggestions_for(shortcut, session),
                },
                Err(X11RegisterError::Unavailable(reason)) => HotkeyReport::Unavailable { reason },
            },
            DesktopSession::Wayland => {
                portal = Some(PortalThread::spawn(shortcut, events));
                HotkeyReport::Pending {
                    detail: "Wayland Portal 注册中；失败时保留手动绑定 runba toggle".to_owned(),
                }
            }
            _ => HotkeyReport::Skipped,
        };

        let (tray, tray_report) = match (RunbaTray {
            profile: profile.to_owned(),
            entries: initial_menu.to_vec(),
            events: events.clone(),
        })
        .disable_dbus_name(ashpd::is_sandboxed())
        .spawn()
        {
            Ok(handle) => (
                Some(handle),
                TrayReport::Active {
                    detail: "StatusNotifierItem 托盘已创建".to_owned(),
                },
            ),
            Err(error) => (
                None,
                TrayReport::Unavailable {
                    reason: format!(
                        "StatusNotifierItem 托盘不可用（需要桌面提供 org.kde.StatusNotifierWatcher）：{error}"
                    ),
                },
            ),
        };

        (
            Self { x11, tray, portal },
            NativeReport {
                hotkey,
                tray: tray_report,
            },
        )
    }

    /// 无原生资源时的空实例，供未知会话和失败路径使用。
    fn empty() -> Self {
        Self {
            x11: None,
            tray: None,
            portal: None,
        }
    }

    /// 轮询 X11 热键事件；托盘和 Portal 通过 channel 异步投递。
    pub(crate) fn poll(&mut self, _events: &Sender<NativeEvent>, out: &mut Vec<NativeEvent>) {
        if let Some(x11) = &mut self.x11 {
            x11.poll(out);
        }
    }

    /// 更新托盘菜单文案；失败仅表示托盘已关闭，不影响会话状态。
    pub(crate) fn update_menu(&mut self, entries: &[MenuEntry]) {
        if let Some(tray) = &self.tray {
            let entries = entries.to_vec();
            let _ = tray.update(|tray| tray.entries = entries);
        }
    }

    /// 释放 X11 抓键、托盘服务和 Portal 线程；重复调用安全。
    pub(crate) fn shutdown(&mut self) {
        if let Some(mut x11) = self.x11.take() {
            x11.release();
        }
        if let Some(tray) = self.tray.take() {
            tray.shutdown().wait();
        }
        if let Some(mut portal) = self.portal.take() {
            portal.shutdown();
        }
    }
}

impl Drop for LinuxNative {
    /// 异常路径兜底释放原生资源，进程退出前不留下全局热键或托盘项。
    fn drop(&mut self) {
        self.shutdown();
    }
}

/// X11 失败分类：占用用于提示改键，其余归为环境不可用。
enum X11RegisterError {
    Conflict(String),
    Unavailable(String),
}

/// 一个已成功抓取的 X11 全局组合；Drop/显式 release 都释放全部 lock 变体。
struct X11Hotkey {
    connection: RustConnection,
    root: Window,
    keycode: u8,
    grabbed: Vec<ModMask>,
    key_down: bool,
    last_trigger: Option<Instant>,
}

impl X11Hotkey {
    /// 连接 `$DISPLAY`，按当前键盘映射找 keycode，并抓取 Ctrl/Alt 等组合及锁键变体。
    fn register(spec: &ShortcutSpec) -> Result<Self, X11RegisterError> {
        let (connection, screen_num) = x11rb::connect(None).map_err(|error| {
            X11RegisterError::Unavailable(format!("无法连接 X11 DISPLAY：{error}"))
        })?;
        let root = connection
            .setup()
            .roots
            .get(screen_num)
            .map(|screen| screen.root)
            .ok_or_else(|| {
                X11RegisterError::Unavailable("X11 setup 中没有对应的根窗口".to_owned())
            })?;
        let keycode = find_x11_keycode(&connection, spec.key)?;
        let base = x11_modifiers(spec.modifiers);
        let lock_masks = [
            ModMask::from(0u16),
            ModMask::LOCK,
            ModMask::M2,
            ModMask::LOCK | ModMask::M2,
        ];
        let mut grabbed = Vec::new();
        for lock_mask in lock_masks {
            let modifiers = base | lock_mask;
            let result = xproto::grab_key(
                &connection,
                false,
                root,
                modifiers,
                keycode,
                GrabMode::ASYNC,
                GrabMode::ASYNC,
            )
            .map_err(|error| X11RegisterError::Unavailable(format!("X11 抓键请求失败：{error}")))?
            .check();
            match result {
                Ok(()) => grabbed.push(modifiers),
                Err(ReplyError::X11Error(error)) if error.error_kind == ErrorKind::Access => {
                    release_grabbed(&connection, root, keycode, &grabbed);
                    return Err(X11RegisterError::Conflict(
                        "X11 快捷键已被其他程序占用（XGrabKey BadAccess）".to_owned(),
                    ));
                }
                Err(error) => {
                    release_grabbed(&connection, root, keycode, &grabbed);
                    return Err(X11RegisterError::Unavailable(format!(
                        "X11 全局热键注册失败：{error}"
                    )));
                }
            }
        }
        let _ = connection.flush();
        Ok(Self {
            connection,
            root,
            keycode,
            grabbed,
            key_down: false,
            last_trigger: None,
        })
    }

    /// 非阻塞读取 X11 事件；按下只投递一次，忽略自动重复造成的快速连续切换。
    fn poll(&mut self, out: &mut Vec<NativeEvent>) {
        loop {
            match self.connection.poll_for_event() {
                Ok(Some(Event::KeyPress(event))) if event.detail == self.keycode => {
                    let repeat = self
                        .last_trigger
                        .is_some_and(|last| last.elapsed() < Duration::from_millis(250));
                    let stale_press = self
                        .last_trigger
                        .is_none_or(|last| last.elapsed() >= Duration::from_millis(500));
                    if (!self.key_down || stale_press) && !repeat {
                        self.last_trigger = Some(Instant::now());
                        out.push(NativeEvent::Toggle);
                    }
                    self.key_down = true;
                }
                Ok(Some(Event::KeyRelease(event))) if event.detail == self.keycode => {
                    self.key_down = false;
                }
                Ok(Some(_)) => {}
                Ok(None) | Err(_) => break,
            }
        }
    }

    /// 释放所有抓取的组合并刷新连接；在 Drop 中仍会兜底调用。
    fn release(&mut self) {
        release_grabbed(&self.connection, self.root, self.keycode, &self.grabbed);
        self.grabbed.clear();
    }
}

impl Drop for X11Hotkey {
    /// 进程退出或启动失败时释放 X11 抓键，避免系统快捷键被残留占用。
    fn drop(&mut self) {
        self.release();
    }
}

/// 对已抓组合逐项 UngrabKey 并 flush；失败时忽略，连接关闭会由 X 服务器回收。
fn release_grabbed(connection: &RustConnection, root: Window, keycode: u8, grabbed: &[ModMask]) {
    for modifiers in grabbed {
        let _ = xproto::ungrab_key(connection, keycode, root, *modifiers);
    }
    let _ = connection.flush();
}

/// 在当前 X11 键盘映射中查找与快捷键主键对应的 keycode。
fn find_x11_keycode(connection: &RustConnection, key: Key) -> Result<u8, X11RegisterError> {
    let target = x11_keysym(key).ok_or_else(|| {
        X11RegisterError::Unavailable(format!("当前 X11 适配不支持按键 {}", key.display_name()))
    })?;
    let setup = connection.setup();
    let count = setup
        .max_keycode
        .saturating_sub(setup.min_keycode)
        .saturating_add(1);
    let reply = xproto::get_keyboard_mapping(connection, setup.min_keycode, count)
        .map_err(|error| X11RegisterError::Unavailable(format!("读取 X11 键盘映射失败：{error}")))?
        .reply()
        .map_err(|error| {
            X11RegisterError::Unavailable(format!("解析 X11 键盘映射失败：{error}"))
        })?;
    let per_keycode = usize::from(reply.keysyms_per_keycode);
    if per_keycode == 0 {
        return Err(X11RegisterError::Unavailable(
            "X11 键盘映射没有 keysyms".to_owned(),
        ));
    }
    for (index, keysyms) in reply.keysyms.chunks(per_keycode).enumerate() {
        if keysyms.contains(&target) {
            let keycode = usize::from(setup.min_keycode) + index;
            if keycode <= usize::from(u8::MAX) {
                return Ok(keycode as u8);
            }
        }
    }
    Err(X11RegisterError::Unavailable(
        "当前 X11 键盘布局找不到快捷键按键".to_owned(),
    ))
}

/// X11 修饰键位；标准 PC 布局下 Alt=Mod1、Super=Mod4，特殊映射在文档中列为限制。
fn x11_modifiers(modifiers: Modifiers) -> ModMask {
    let mut mask = ModMask::from(0u16);
    if modifiers.ctrl {
        mask |= ModMask::CONTROL;
    }
    if modifiers.alt {
        mask |= ModMask::M1;
    }
    if modifiers.shift {
        mask |= ModMask::SHIFT;
    }
    if modifiers.super_key {
        mask |= ModMask::M4;
    }
    mask
}

/// X11 keysym：字母使用小写 keysym 查找物理键，功能键使用 0xFFBE 起始的固定区间。
fn x11_keysym(key: Key) -> Option<u32> {
    match key {
        Key::Space => Some(0x0020),
        Key::Tab => Some(0xff09),
        Key::Enter => Some(0xff0d),
        Key::Letter(letter) => Some(u32::from(letter.to_ascii_lowercase() as u8)),
        Key::Digit(digit) => Some(u32::from(digit as u8)),
        Key::Function(number) => (1..=24)
            .contains(&number)
            .then_some(0xffbe + u32::from(number - 1)),
    }
}

/// StatusNotifierItem 托盘实现；菜单回调只通过 channel 投递动作，不阻塞 D-Bus 线程。
struct RunbaTray {
    profile: String,
    entries: Vec<MenuEntry>,
    events: Sender<NativeEvent>,
}

impl ksni::Tray for RunbaTray {
    /// 每个 profile 使用稳定 id，避免托盘主机把不同实例合并。
    fn id(&self) -> String {
        format!("runba-{}", self.profile)
    }

    /// 托盘标题使用产品名，不暴露运行路径或账号信息。
    fn title(&self) -> String {
        "Runba".to_owned()
    }

    /// 使用主题中的搜索图标作为名称，同时提供内嵌 pixmap 作为缺失主题的回退。
    fn icon_name(&self) -> String {
        "system-search".to_owned()
    }

    /// 内嵌 16×16 ARGB 图标，避免依赖用户额外安装图标资源。
    fn icon_pixmap(&self) -> Vec<ksni::Icon> {
        vec![ksni::Icon {
            width: 16,
            height: 16,
            data: rgba_to_argb(&tray_icon_rgba()),
        }]
    }

    /// 左键激活直接切换显隐；右键由桌面打开菜单。
    fn activate(&mut self, _x: i32, _y: i32) {
        let _ = self.events.send(NativeEvent::Toggle);
    }

    /// 菜单项来自会话推送的最新菜单模型，包含显隐标签、快捷键状态和退出。
    fn menu(&self) -> Vec<KsniMenuItem<Self>> {
        self.entries
            .iter()
            .map(|entry| {
                let action = entry.action;
                let item: KsniMenuItem<Self> = StandardItem {
                    label: entry.label.clone(),
                    enabled: entry.enabled,
                    activate: Box::new(move |tray: &mut Self| {
                        if let Some(action) = action {
                            let event = match action {
                                MenuAction::Toggle => NativeEvent::Toggle,
                                MenuAction::Quit => NativeEvent::Quit,
                            };
                            let _ = tray.events.send(event);
                        }
                    }),
                    ..Default::default()
                }
                .into();
                item
            })
            .collect()
    }

    /// 托盘不可见时保留会话继续运行；下次 watcher 上线会重新注册。
    fn watcher_offline(&self, _reason: ksni::OfflineReason) -> bool {
        true
    }
}

/// Wayland Portal 后台线程句柄；关闭时发送取消信号并短暂等待会话关闭。
struct PortalThread {
    shutdown: Option<oneshot::Sender<()>>,
    join: Option<JoinHandle<()>>,
}

impl PortalThread {
    /// 启动后台 Portal 注册；线程创建失败时异步投递可读降级原因。
    fn spawn(spec: &ShortcutSpec, events: &Sender<NativeEvent>) -> Self {
        let trigger = portal_trigger(spec);
        let requested = spec.display.clone();
        let suggestions = suggestions_for(spec, DesktopSession::Wayland);
        let (shutdown, shutdown_rx) = oneshot::channel();
        let sender = events.clone();
        let join = std::thread::Builder::new()
            .name("runba-wayland-portal".to_owned())
            .spawn(move || {
                async_io::block_on(portal_loop(
                    trigger,
                    requested,
                    suggestions,
                    shutdown_rx,
                    sender,
                ));
            });
        match join {
            Ok(join) => Self {
                shutdown: Some(shutdown),
                join: Some(join),
            },
            Err(error) => {
                let _ = events.send(NativeEvent::ShortcutFailed {
                    reason: format!("无法启动 Wayland Portal 线程：{error}"),
                    conflict: false,
                    suggestions: Vec::new(),
                    portal: Some(PortalStatus {
                        available: false,
                        detail: format!("Portal 线程启动失败：{error}"),
                    }),
                });
                Self {
                    shutdown: None,
                    join: None,
                }
            }
        }
    }

    /// 发送取消并等待最多 800 ms；超时则分离线程，进程退出会关闭其 D-Bus 连接。
    fn shutdown(&mut self) {
        if let Some(shutdown) = self.shutdown.take() {
            let _ = shutdown.send(());
        }
        if let Some(join) = self.join.take() {
            let deadline = Instant::now() + Duration::from_millis(800);
            while !join.is_finished() && Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(10));
            }
            if join.is_finished() {
                let _ = join.join();
            }
        }
    }
}

impl Drop for PortalThread {
    /// 失误路径兜底取消 Portal 会话，避免对话框或会话在进程退出前继续占用快捷键。
    fn drop(&mut self) {
        self.shutdown();
    }
}

/// 在 async-io 运行时中完成 Portal 注册并持续转发 Activated 事件。
async fn portal_loop(
    trigger: String,
    requested: String,
    suggestions: Vec<String>,
    shutdown_rx: oneshot::Receiver<()>,
    events: Sender<NativeEvent>,
) {
    let shutdown = async move {
        let _ = shutdown_rx.await;
    }
    .shared();

    let shortcuts = match GlobalShortcuts::new().await {
        Ok(shortcuts) => shortcuts,
        Err(error) => {
            send_portal_failure(
                &events,
                format!("Wayland Portal GlobalShortcuts 不可用：{error}"),
                false,
                Vec::new(),
                false,
            );
            return;
        }
    };
    let create = shortcuts.create_session(CreateSessionOptions::default());
    let session = match select(Box::pin(create), shutdown.clone()).await {
        Either::Left((Ok(session), _)) => session,
        Either::Left((Err(error), _)) => {
            send_portal_failure(
                &events,
                format!("Wayland Portal 创建会话失败：{error}"),
                false,
                Vec::new(),
                false,
            );
            return;
        }
        Either::Right(_) => return,
    };
    let bindings = [
        NewShortcut::new("toggle", "显示或隐藏 Runba").preferred_trigger(Some(trigger.as_str()))
    ];
    let bind = shortcuts.bind_shortcuts(&session, &bindings, None, BindShortcutsOptions::default());
    let request = match select(Box::pin(bind), shutdown.clone()).await {
        Either::Left((Ok(request), _)) => request,
        Either::Left((Err(error), _)) => {
            let _ = session.close().await;
            send_portal_failure(
                &events,
                format!("Wayland Portal 绑定快捷键失败：{error}"),
                false,
                suggestions,
                true,
            );
            return;
        }
        Either::Right(_) => {
            let _ = session.close().await;
            return;
        }
    };
    let response = match request.response() {
        Ok(response) => response,
        Err(error) => {
            let _ = session.close().await;
            send_portal_failure(
                &events,
                format!("Wayland Portal 未确认快捷键绑定：{error}"),
                false,
                suggestions,
                true,
            );
            return;
        }
    };
    let active = response
        .shortcuts()
        .iter()
        .find(|shortcut| shortcut.id() == "toggle")
        .map(|shortcut| shortcut.trigger_description().trim().to_owned())
        .filter(|description| !description.is_empty())
        .unwrap_or(requested);
    let _ = events.send(NativeEvent::ShortcutRegistered {
        active: active.clone(),
        detail: "Wayland Portal GlobalShortcuts 已注册".to_owned(),
        portal: Some(PortalStatus {
            available: true,
            detail: format!("Portal 已注册：{active}"),
        }),
    });

    let mut activated = match shortcuts.receive_activated().await {
        Ok(activated) => activated,
        Err(error) => {
            let _ = session.close().await;
            send_portal_failure(
                &events,
                format!("Wayland Portal 订阅激活事件失败：{error}"),
                false,
                Vec::new(),
                true,
            );
            return;
        }
    };
    loop {
        match select(Box::pin(activated.next()), shutdown.clone()).await {
            Either::Left((Some(event), _)) if event.shortcut_id() == "toggle" => {
                let _ = events.send(NativeEvent::Toggle);
            }
            Either::Left((Some(_), _)) => {}
            Either::Left((None, _)) => {
                let _ = session.close().await;
                send_portal_failure(
                    &events,
                    "Wayland Portal 会话已关闭；请重新启动或手动绑定 runba toggle".to_owned(),
                    false,
                    Vec::new(),
                    true,
                );
                return;
            }
            Either::Right(_) => {
                let _ = session.close().await;
                return;
            }
        }
    }
}

/// 统一构造 Portal 失败事件；`portal_available` 表示 Portal 本身是否已经连上。
fn send_portal_failure(
    events: &Sender<NativeEvent>,
    reason: String,
    conflict: bool,
    suggestions: Vec<String>,
    portal_available: bool,
) {
    let _ = events.send(NativeEvent::ShortcutFailed {
        reason: reason.clone(),
        conflict,
        suggestions,
        portal: Some(PortalStatus {
            available: portal_available,
            detail: reason,
        }),
    });
}

/// 把快捷键转换为 Portal preferred_trigger 的 XDG shortcuts 形式。
fn portal_trigger(spec: &ShortcutSpec) -> String {
    let mut parts = Vec::new();
    if spec.modifiers.ctrl {
        parts.push("CTRL".to_owned());
    }
    if spec.modifiers.alt {
        parts.push("ALT".to_owned());
    }
    if spec.modifiers.shift {
        parts.push("SHIFT".to_owned());
    }
    if spec.modifiers.super_key {
        parts.push("LOGO".to_owned());
    }
    parts.push(portal_key(spec.key));
    parts.join("+")
}

/// `preferred_trigger` 使用 XKB keysym 名称；修饰键大写，字母保持小写。
fn portal_key(key: Key) -> String {
    match key {
        Key::Space => "space".to_owned(),
        Key::Tab => "Tab".to_owned(),
        Key::Enter => "Return".to_owned(),
        Key::Letter(letter) => letter.to_ascii_lowercase().to_string(),
        Key::Digit(digit) => digit.to_string(),
        Key::Function(number) => format!("F{number}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::unix::shortcut::parse_spec;

    /// X11 keysym 与修饰位映射必须覆盖共享快捷键支持的字母、数字、空格和功能键。
    #[test]
    fn x11_keysyms_and_modifiers_are_stable() {
        assert_eq!(x11_keysym(Key::Space), Some(0x20));
        assert_eq!(x11_keysym(Key::Letter('A')), Some(0x61));
        assert_eq!(x11_keysym(Key::Digit('7')), Some(0x37));
        assert_eq!(x11_keysym(Key::Function(1)), Some(0xffbe));
        assert_eq!(x11_keysym(Key::Function(12)), Some(0xffc9));
        let spec =
            parse_spec("Ctrl+Alt+Shift+Super+Space", DesktopSession::X11).expect("组合快捷键");
        let mask = x11_modifiers(spec.modifiers);
        assert!(mask.contains(ModMask::CONTROL));
        assert!(mask.contains(ModMask::M1));
        assert!(mask.contains(ModMask::SHIFT));
        assert!(mask.contains(ModMask::M4));
    }

    /// Portal preferred_trigger 使用 XDG shortcuts 的修饰键与 keysym 写法。
    #[test]
    fn portal_trigger_uses_xdg_tokens() {
        let spec =
            parse_spec("Ctrl+Alt+Shift+Super+Space", DesktopSession::Wayland).expect("组合快捷键");
        assert_eq!(portal_trigger(&spec), "CTRL+ALT+SHIFT+LOGO+space");
        assert_eq!(portal_key(Key::Tab), "Tab");
        assert_eq!(portal_key(Key::Enter), "Return");
        assert_eq!(portal_key(Key::Function(12)), "F12");
    }
}
