// @author kongweiguang

//! Linux 原生集成：X11 全局热键抓取/释放、StatusNotifierItem 托盘和 Wayland Portal。
//!
//! X11 使用 x11rb 在根窗口抓取按键，冲突时检查 BadAccess 并释放已抓组合；
//! 托盘使用纯 Rust 的 ksni（StatusNotifierItem），不依赖 GTK/libappindicator；
//! Wayland 在独立线程尝试 GlobalShortcuts Portal，失败时保留 `runba toggle` 手动绑定降级。

use std::future::Future;
use std::os::fd::AsRawFd;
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
    HotkeyReport, NativeEvent, NativeReport, NativeSender, TrayReport, rgba_to_argb, tray_icon_rgba,
};
use super::shortcut::{Key, Modifiers, PortalStatus, ShortcutSpec, suggestions_for};
use super::wake::{FdWatcher, WakeHandle};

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
        events: &NativeSender,
        initial_menu: &[MenuEntry],
    ) -> (Self, NativeReport) {
        if !matches!(session, DesktopSession::X11 | DesktopSession::Wayland) {
            return (Self::empty(), NativeReport::skipped());
        }

        let mut x11 = None;
        let mut portal = None;
        let hotkey = match session {
            DesktopSession::X11 => match X11Hotkey::connect(events.wake_handle()) {
                Ok(mut manager) => {
                    let report = match manager.register_initial(shortcut) {
                        Ok(()) => HotkeyReport::Active {
                            active: shortcut.display.clone(),
                            detail: Some("X11 XGrabKey 已注册，退出时释放".to_owned()),
                        },
                        Err(X11RegisterError::Conflict(reason)) => HotkeyReport::Conflict {
                            reason,
                            suggestions: suggestions_for(shortcut, session),
                        },
                        Err(X11RegisterError::Unavailable(reason)) => {
                            HotkeyReport::Unavailable { reason }
                        }
                    };
                    x11 = Some(manager);
                    report
                }
                Err(X11RegisterError::Conflict(reason)) => HotkeyReport::Conflict {
                    reason,
                    suggestions: suggestions_for(shortcut, session),
                },
                Err(X11RegisterError::Unavailable(reason)) => HotkeyReport::Unavailable { reason },
            },
            DesktopSession::Wayland => {
                portal = Some(PortalThread::spawn(shortcut, events.clone()));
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
    pub(crate) fn poll(&mut self, _events: &NativeSender, out: &mut Vec<NativeEvent>) {
        if let Some(x11) = &mut self.x11 {
            x11.poll(out);
        }
    }

    /// 主线程排空 X11 事件后重新布防 fd 唤醒监视线程，避免可读连接忙等。
    pub(crate) fn rearm_wake_watchers(&mut self) {
        if let Some(x11) = &mut self.x11 {
            x11.rearm_wake();
        }
    }

    /// 更新托盘菜单文案；失败仅表示托盘已关闭，不影响会话状态。
    pub(crate) fn update_menu(&mut self, entries: &[MenuEntry]) {
        if let Some(tray) = &self.tray {
            let entries = entries.to_vec();
            let _ = tray.update(|tray| tray.entries = entries);
        }
    }

    /// 事务式改绑全局快捷键；失败时 X11 管理器保持旧绑定，Wayland Portal 明确返回替代路径。
    pub(crate) fn rebind_shortcut(&mut self, spec: &ShortcutSpec) -> Result<(), String> {
        if let Some(x11) = &mut self.x11 {
            return x11.rebind_global(spec).map_err(|error| {
                format!(
                    "{}；已保留原快捷键；可继续使用托盘菜单或 runba toggle，或改用其他组合",
                    error.message()
                )
            });
        }
        if self.portal.is_some() {
            return Err("Wayland Portal 会话不支持运行时静默改绑全局快捷键；已保留原快捷键，可继续使用托盘菜单或 runba toggle，或在系统快捷键设置手动绑定，或重启时通过 --shortcut 指定新键".to_owned());
        }
        Err("当前会话没有可改绑的 X11 原生快捷键连接；已保留原快捷键，可继续使用托盘菜单、runba toggle，或重启时通过 --shortcut 指定".to_owned())
    }

    /// 事务式替换全部独立条目快捷键；失败保持旧 X11 绑定，Wayland 等受限会话给出替代入口。
    pub(crate) fn set_item_shortcuts(
        &mut self,
        bindings: &[(String, ShortcutSpec)],
    ) -> Result<(), String> {
        if let Some(x11) = &mut self.x11 {
            return x11.set_item_shortcuts(bindings);
        }
        if bindings.is_empty() {
            return Ok(());
        }
        if self.portal.is_some() {
            return Err("Wayland Portal 会话不支持运行时独立条目快捷键；已保留原绑定，可改用系统快捷键调用 runba toggle 或使用托盘菜单".to_owned());
        }
        Err("当前 Linux 会话没有可注册独立快捷键的 X11 连接；已保留原绑定，可改用托盘菜单或系统快捷键".to_owned())
    }

    /// 返回已注册独立快捷键的共享规范标签，供设置回读与事务测试核对。
    pub(crate) fn item_shortcuts(&self) -> Vec<(String, String)> {
        self.x11
            .as_ref()
            .map(|x11| x11.item_shortcuts())
            .unwrap_or_default()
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
#[derive(Debug)]
enum X11RegisterError {
    Conflict(String),
    Unavailable(String),
}

impl X11RegisterError {
    /// 转为面向用户的原因文本；调用方决定是否附加保留旧键与备用入口说明。
    fn message(&self) -> String {
        match self {
            Self::Conflict(reason) | Self::Unavailable(reason) => reason.clone(),
        }
    }
}

/// X11 热键动作：None 为全局唤起键，Item 为独立条目快捷键。
#[derive(Clone)]
enum X11HotkeyAction {
    Toggle,
    Item(String),
}

/// 单个已抓取的 X11 组合；锁键变体分别保留，以便释放时全部撤销。
struct X11Binding {
    action: X11HotkeyAction,
    spec: ShortcutSpec,
    keycode: u8,
    base_modifiers: ModMask,
    grabbed: Vec<ModMask>,
    key_down: bool,
    last_trigger: Option<Instant>,
}

/// X11 原生热键管理器；持有连接、全局键与独立条目键，支持事务式替换。
struct X11Hotkey {
    connection: RustConnection,
    root: Window,
    global: Option<X11Binding>,
    items: Vec<X11Binding>,
    watcher: Option<FdWatcher>,
}

impl X11Hotkey {
    /// 连接 `$DISPLAY` 并启动 fd 唤醒线程；初始连接成功但按键注册失败时仍保留连接供后续改绑。
    fn connect(wake: WakeHandle) -> Result<Self, X11RegisterError> {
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
        let watcher =
            match FdWatcher::spawn("runba-x11-wake", connection.stream().as_raw_fd(), wake) {
                Ok(watcher) => watcher,
                Err(error) => {
                    return Err(X11RegisterError::Unavailable(format!(
                        "无法启动 X11 热键唤醒线程：{error}"
                    )));
                }
            };
        Ok(Self {
            connection,
            root,
            global: None,
            items: Vec::new(),
            watcher: Some(watcher),
        })
    }

    /// 在已连接的管理器上注册首个全局键；失败不留下半抓取或错误状态。
    fn register_initial(&mut self, spec: &ShortcutSpec) -> Result<(), X11RegisterError> {
        if self.global.is_some() {
            return Ok(());
        }
        let binding = Self::grab_binding(
            &self.connection,
            self.root,
            spec.clone(),
            X11HotkeyAction::Toggle,
        )?;
        self.global = Some(binding);
        let _ = self.connection.flush();
        Ok(())
    }

    /// 按当前键盘映射抓取一个快捷键及 Lock/M2 变体；部分失败时清理本次已抓组合。
    fn grab_binding(
        connection: &RustConnection,
        root: Window,
        spec: ShortcutSpec,
        action: X11HotkeyAction,
    ) -> Result<X11Binding, X11RegisterError> {
        let keycode = find_x11_keycode(connection, spec.key)?;
        let base_modifiers = x11_modifiers(spec.modifiers);
        let lock_masks = [
            ModMask::from(0u16),
            ModMask::LOCK,
            ModMask::M2,
            ModMask::LOCK | ModMask::M2,
        ];
        let mut grabbed = Vec::new();
        for lock_mask in lock_masks {
            let modifiers = base_modifiers | lock_mask;
            let result = match xproto::grab_key(
                connection,
                false,
                root,
                modifiers,
                keycode,
                GrabMode::ASYNC,
                GrabMode::ASYNC,
            ) {
                Ok(cookie) => cookie.check(),
                Err(error) => {
                    release_grabbed(connection, root, keycode, &grabbed);
                    return Err(X11RegisterError::Unavailable(format!(
                        "X11 抓键请求失败：{error}"
                    )));
                }
            };
            match result {
                Ok(()) => grabbed.push(modifiers),
                Err(ReplyError::X11Error(error)) if error.error_kind == ErrorKind::Access => {
                    release_grabbed(connection, root, keycode, &grabbed);
                    return Err(X11RegisterError::Conflict(format!(
                        "X11 快捷键 {} 已被其他程序占用（XGrabKey BadAccess）",
                        spec.display
                    )));
                }
                Err(error) => {
                    release_grabbed(connection, root, keycode, &grabbed);
                    return Err(X11RegisterError::Unavailable(format!(
                        "X11 全局热键注册失败：{error}"
                    )));
                }
            }
        }
        Ok(X11Binding {
            action,
            spec,
            keycode,
            base_modifiers,
            grabbed,
            key_down: false,
            last_trigger: None,
        })
    }

    /// 释放单个绑定并检查 X11 错误，供事务替换前验证旧键可撤销。
    fn ungrab_binding(
        connection: &RustConnection,
        root: Window,
        binding: &X11Binding,
    ) -> Result<(), String> {
        let mut first_error = None;
        for modifiers in &binding.grabbed {
            let result = match xproto::ungrab_key(connection, binding.keycode, root, *modifiers) {
                Ok(cookie) => cookie
                    .check()
                    .map_err(|error| format!("X11 UngrabKey 失败：{error}")),
                Err(error) => Err(format!("X11 UngrabKey 请求失败：{error}")),
            };
            if let Err(error) = result
                && first_error.is_none()
            {
                first_error = Some(error);
            }
        }
        let _ = connection.flush();
        match first_error {
            Some(error) => Err(error),
            None => Ok(()),
        }
    }

    /// 事务式改绑全局键：先抓新键，成功后再释放旧键；旧键或独立键冲突时保持原状。
    fn rebind_global(&mut self, spec: &ShortcutSpec) -> Result<(), X11RegisterError> {
        if self
            .items
            .iter()
            .any(|binding| binding.spec.canonical == spec.canonical)
        {
            return Err(X11RegisterError::Conflict(format!(
                "快捷键 {} 已被独立条目快捷键占用",
                spec.display
            )));
        }
        if let Some(global) = &self.global
            && global.spec.canonical == spec.canonical
        {
            return Ok(());
        }
        let new_binding = Self::grab_binding(
            &self.connection,
            self.root,
            spec.clone(),
            X11HotkeyAction::Toggle,
        )?;
        if let Some(old) = self.global.take() {
            if let Err(error) = Self::ungrab_binding(&self.connection, self.root, &old) {
                let _ = Self::ungrab_binding(&self.connection, self.root, &new_binding);
                self.global = Some(old);
                return Err(X11RegisterError::Unavailable(format!(
                    "无法释放旧快捷键，已保留原快捷键：{error}"
                )));
            }
        }
        self.global = Some(new_binding);
        let _ = self.connection.flush();
        Ok(())
    }

    /// 事务式替换全部独立快捷键：先注册新集合，任意冲突回滚新集合且旧集合保持。
    fn set_item_shortcuts(&mut self, bindings: &[(String, ShortcutSpec)]) -> Result<(), String> {
        let mut seen = std::collections::BTreeSet::new();
        if let Some(global) = &self.global {
            seen.insert(global.spec.canonical.to_ascii_lowercase());
        }
        for (item_id, spec) in bindings {
            if item_id.trim().is_empty() || item_id.len() > 256 {
                return Err("独立快捷键条目 ID 无效；已保留原绑定".to_owned());
            }
            if !seen.insert(spec.canonical.to_ascii_lowercase()) {
                return Err(format!(
                    "独立快捷键 {} 与全局键或其他条目冲突；已保留原绑定；可改用托盘菜单或系统快捷键作为替代",
                    spec.display
                ));
            }
        }
        let mut new_bindings = Vec::with_capacity(bindings.len());
        for (item_id, spec) in bindings {
            match Self::grab_binding(
                &self.connection,
                self.root,
                spec.clone(),
                X11HotkeyAction::Item(item_id.clone()),
            ) {
                Ok(binding) => new_bindings.push(binding),
                Err(error) => {
                    for binding in &new_bindings {
                        let _ = Self::ungrab_binding(&self.connection, self.root, binding);
                    }
                    return Err(format!(
                        "无法注册独立快捷键 `{}`：{}；已保留原绑定；可改用系统快捷键调用 runba toggle 或托盘菜单",
                        spec.display,
                        error.message()
                    ));
                }
            }
        }
        let old_bindings = std::mem::take(&mut self.items);
        let mut release_error = None;
        for binding in &old_bindings {
            if let Err(error) = Self::ungrab_binding(&self.connection, self.root, binding) {
                release_error = Some(error);
                break;
            }
        }
        if let Some(error) = release_error {
            for binding in &new_bindings {
                let _ = Self::ungrab_binding(&self.connection, self.root, binding);
            }
            for binding in &old_bindings {
                let _ = Self::ungrab_binding(&self.connection, self.root, binding);
            }
            let mut restored = Vec::new();
            for binding in old_bindings {
                if let Ok(restored_binding) = Self::grab_binding(
                    &self.connection,
                    self.root,
                    binding.spec.clone(),
                    binding.action.clone(),
                ) {
                    restored.push(restored_binding);
                }
            }
            self.items = restored;
            return Err(format!("无法释放旧独立快捷键，已尝试保留原绑定：{error}"));
        }
        self.items = new_bindings;
        let _ = self.connection.flush();
        Ok(())
    }

    /// 返回当前已注册独立快捷键的共享规范标签。
    fn item_shortcuts(&self) -> Vec<(String, String)> {
        self.items
            .iter()
            .filter_map(|binding| match &binding.action {
                X11HotkeyAction::Item(item_id) => {
                    Some((item_id.clone(), binding.spec.shared_label()))
                }
                X11HotkeyAction::Toggle => None,
            })
            .collect()
    }

    /// 非阻塞读取 X11 事件；按 keycode 与修饰位匹配具体绑定，忽略自动重复的快速连续切换。
    fn poll(&mut self, out: &mut Vec<NativeEvent>) {
        loop {
            match self.connection.poll_for_event() {
                Ok(Some(Event::KeyPress(event))) => {
                    let mut action = None;
                    if let Some(global) = &mut self.global
                        && matches_x11_binding(
                            global,
                            event.detail,
                            ModMask::from(u16::from(event.state)),
                        )
                        && mark_x11_press(global)
                    {
                        action = Some(global.action.clone());
                    }
                    if action.is_none() {
                        for binding in &mut self.items {
                            if matches_x11_binding(
                                binding,
                                event.detail,
                                ModMask::from(u16::from(event.state)),
                            ) && mark_x11_press(binding)
                            {
                                action = Some(binding.action.clone());
                                break;
                            }
                        }
                    }
                    if let Some(action) = action {
                        match action {
                            X11HotkeyAction::Toggle => out.push(NativeEvent::Toggle),
                            X11HotkeyAction::Item(item_id) => {
                                out.push(NativeEvent::ItemTrigger(item_id));
                            }
                        }
                    }
                }
                Ok(Some(Event::KeyRelease(event))) => {
                    if let Some(global) = &mut self.global
                        && global.keycode == event.detail
                    {
                        global.key_down = false;
                    }
                    for binding in &mut self.items {
                        if binding.keycode == event.detail {
                            binding.key_down = false;
                        }
                    }
                }
                Ok(Some(_)) => {}
                Ok(None) | Err(_) => break,
            }
        }
    }

    /// 释放所有抓取的组合并刷新连接；先停止 fd 监视线程以避免关闭 fd 时仍被 poll。
    fn release(&mut self) {
        if let Some(mut watcher) = self.watcher.take() {
            watcher.stop();
        }
        if let Some(global) = self.global.take() {
            release_grabbed(&self.connection, self.root, global.keycode, &global.grabbed);
        }
        for binding in self.items.drain(..) {
            release_grabbed(
                &self.connection,
                self.root,
                binding.keycode,
                &binding.grabbed,
            );
        }
    }

    /// 主线程排空事件后允许 fd 监视线程重新进入阻塞 poll。
    fn rearm_wake(&mut self) {
        if let Some(watcher) = &mut self.watcher {
            watcher.rearm();
        }
    }
}

impl Drop for X11Hotkey {
    /// 进程退出或启动失败时释放 X11 抓键，避免系统快捷键被残留占用。
    fn drop(&mut self) {
        self.release();
    }
}

/// 判断 X11 KeyPress 是否匹配绑定的主键与修饰键（忽略 Lock/NumLock 锁定位）。
fn matches_x11_binding(binding: &X11Binding, keycode: u8, state: ModMask) -> bool {
    if binding.keycode != keycode {
        return false;
    }
    let relevant = state & (ModMask::CONTROL | ModMask::SHIFT | ModMask::M1 | ModMask::M4);
    relevant == binding.base_modifiers
}

/// 更新按下状态并执行自动重复去抖；返回 true 表示本次按键应触发动作。
fn mark_x11_press(binding: &mut X11Binding) -> bool {
    let repeat = binding
        .last_trigger
        .is_some_and(|last| last.elapsed() < Duration::from_millis(250));
    let stale_press = binding
        .last_trigger
        .is_none_or(|last| last.elapsed() >= Duration::from_millis(500));
    let fire = (!binding.key_down || stale_press) && !repeat;
    if fire {
        binding.last_trigger = Some(Instant::now());
    }
    binding.key_down = true;
    fire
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
    events: NativeSender,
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
        self.events.send(NativeEvent::Toggle);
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
                            tray.events.send(event);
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

/// D-Bus Close 的单次等待上限；错误路径不因 Portal 无响应而永久占用线程。
const PORTAL_CLOSE_TIMEOUT: Duration = Duration::from_millis(300);
/// 主动关闭时等待 Portal 线程退出的上限；超时后 detach，避免阻塞主线程释放会话锁。
const PORTAL_SHUTDOWN_TIMEOUT: Duration = Duration::from_millis(1000);

/// Wayland Portal 后台线程句柄；关闭时发送取消信号并短暂等待会话关闭。
struct PortalThread {
    shutdown: Option<oneshot::Sender<()>>,
    join: Option<JoinHandle<()>>,
    shutdown_timeout: Duration,
}

impl PortalThread {
    /// 启动后台 Portal 注册；线程创建失败时异步投递可读降级原因。
    fn spawn(spec: &ShortcutSpec, events: NativeSender) -> Self {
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
                shutdown_timeout: PORTAL_SHUTDOWN_TIMEOUT,
            },
            Err(error) => {
                events.send(NativeEvent::ShortcutFailed {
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
                    shutdown_timeout: PORTAL_SHUTDOWN_TIMEOUT,
                }
            }
        }
    }

    /// 发送取消并有界 join 回收 Portal 线程；异常阻塞时 detach 以免卡住会话退出与锁释放。
    fn shutdown(&mut self) {
        if let Some(shutdown) = self.shutdown.take() {
            let _ = shutdown.send(());
        }
        if let Some(join) = self.join.take()
            && let Some(detached) = reap_portal_thread(join, self.shutdown_timeout)
        {
            drop(detached);
        }
    }
}

impl Drop for PortalThread {
    /// 失误路径兜底取消 Portal 会话，避免对话框或会话在进程退出前继续占用快捷键。
    fn drop(&mut self) {
        self.shutdown();
    }
}

/// 有界等待 Portal 线程结束并在已结束时回收 JoinHandle；超时返回原句柄交由调用方 detach。
///
/// std 的 JoinHandle 没有带超时 join；轮询 is_finished 足以在常量级等待内判断，
/// 不新增依赖或额外管理线程，避免失联 Portal 的 D-Bus Close 拖住主线程退出。
fn reap_portal_thread(join: JoinHandle<()>, timeout: Duration) -> Option<JoinHandle<()>> {
    let deadline = Instant::now() + timeout;
    while !join.is_finished() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(2));
    }
    if join.is_finished() {
        let _ = join.join();
        None
    } else {
        Some(join)
    }
}

/// 关闭 Portal 会话时同时竞争 shutdown 取消与短超时。
///
/// `Session::close` 是等待 D-Bus 回执的异步调用；错误分支若直接 await，失联的
/// Portal 会让线程永久卡住并阻塞主线程 shutdown join。这里任一条件先满足即
/// 丢弃 Close future 返回，且不改变正常成功时的关闭语义。
async fn close_portal_session<F, C>(close: F, shutdown: C, timeout: Duration)
where
    F: Future<Output = ()>,
    C: Future<Output = ()>,
{
    let bounded_close = async move {
        let close = Box::pin(close);
        let timer = Box::pin(async_io::Timer::after(timeout));
        match select(close, timer).await {
            Either::Left(_) => {}
            Either::Right(_) => {}
        }
    };
    match select(Box::pin(bounded_close), Box::pin(shutdown)).await {
        Either::Left(_) => {}
        Either::Right(_) => {}
    }
}

/// 在 async-io 运行时中完成 Portal 注册并持续转发 Activated 事件。
async fn portal_loop(
    trigger: String,
    requested: String,
    suggestions: Vec<String>,
    shutdown_rx: oneshot::Receiver<()>,
    events: NativeSender,
) {
    let shutdown = async move {
        let _ = shutdown_rx.await;
    }
    .shared();

    let shortcuts = match select(Box::pin(GlobalShortcuts::new()), shutdown.clone()).await {
        Either::Left((Ok(shortcuts), _)) => shortcuts,
        Either::Left((Err(error), _)) => {
            send_portal_failure(
                &events,
                format!("Wayland Portal GlobalShortcuts 不可用：{error}"),
                false,
                Vec::new(),
                false,
            );
            return;
        }
        Either::Right(_) => return,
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
            close_portal_session(
                async {
                    let _ = session.close().await;
                },
                shutdown.clone(),
                PORTAL_CLOSE_TIMEOUT,
            )
            .await;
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
            return;
        }
    };
    let response = match request.response() {
        Ok(response) => response,
        Err(error) => {
            close_portal_session(
                async {
                    let _ = session.close().await;
                },
                shutdown.clone(),
                PORTAL_CLOSE_TIMEOUT,
            )
            .await;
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
    events.send(NativeEvent::ShortcutRegistered {
        active: active.clone(),
        detail: "Wayland Portal GlobalShortcuts 已注册".to_owned(),
        portal: Some(PortalStatus {
            available: true,
            detail: format!("Portal 已注册：{active}"),
        }),
    });

    let mut activated =
        match select(Box::pin(shortcuts.receive_activated()), shutdown.clone()).await {
            Either::Left((Ok(activated), _)) => activated,
            Either::Left((Err(error), _)) => {
                close_portal_session(
                    async {
                        let _ = session.close().await;
                    },
                    shutdown.clone(),
                    PORTAL_CLOSE_TIMEOUT,
                )
                .await;
                send_portal_failure(
                    &events,
                    format!("Wayland Portal 订阅激活事件失败：{error}"),
                    false,
                    Vec::new(),
                    true,
                );
                return;
            }
            Either::Right(_) => {
                drop(session);
                return;
            }
        };
    loop {
        match select(Box::pin(activated.next()), shutdown.clone()).await {
            Either::Left((Some(event), _)) if event.shortcut_id() == "toggle" => {
                events.send(NativeEvent::Toggle);
            }
            Either::Left((Some(_), _)) => {}
            Either::Left((None, _)) => {
                close_portal_session(
                    async {
                        let _ = session.close().await;
                    },
                    shutdown.clone(),
                    PORTAL_CLOSE_TIMEOUT,
                )
                .await;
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
                drop(session);
                return;
            }
        }
    }
}

/// 统一构造 Portal 失败事件；`portal_available` 表示 Portal 本身是否已经连上。
fn send_portal_failure(
    events: &NativeSender,
    reason: String,
    conflict: bool,
    suggestions: Vec<String>,
    portal_available: bool,
) {
    events.send(NativeEvent::ShortcutFailed {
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

    /// 错误分支关闭 Portal 会话时，失联 Close 必须由超时或 shutdown 取消，
    /// 正常 Close 仍需被等待完成，防止修复退化成永远跳过关闭。
    #[test]
    fn portal_close_is_bounded_by_timeout_and_shutdown() {
        async_io::block_on(async {
            let started = Instant::now();
            close_portal_session(
                std::future::pending::<()>(),
                std::future::pending::<()>(),
                Duration::from_millis(40),
            )
            .await;
            let elapsed = started.elapsed();
            assert!(
                elapsed >= Duration::from_millis(20),
                "未等待超时：{elapsed:?}"
            );
            assert!(
                elapsed < Duration::from_millis(500),
                "Close 超时未及时返回：{elapsed:?}"
            );

            let (cancel_tx, cancel_rx) = oneshot::channel::<()>();
            let shutdown = async move {
                let _ = cancel_rx.await;
            }
            .shared();
            cancel_tx.send(()).expect("发送取消信号");
            let started = Instant::now();
            close_portal_session(
                std::future::pending::<()>(),
                shutdown,
                Duration::from_secs(5),
            )
            .await;
            assert!(
                started.elapsed() < Duration::from_millis(500),
                "shutdown 未及时取消 Close：{:?}",
                started.elapsed()
            );

            let completed = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
            let close_flag = std::sync::Arc::clone(&completed);
            close_portal_session(
                async move {
                    async_io::Timer::after(Duration::from_millis(5)).await;
                    close_flag.store(true, std::sync::atomic::Ordering::SeqCst);
                },
                std::future::pending::<()>(),
                Duration::from_secs(2),
            )
            .await;
            assert!(
                completed.load(std::sync::atomic::Ordering::SeqCst),
                "正常 Close 必须在超时前完成"
            );
        });
    }

    /// 即使 Portal 线程忽略取消信号，shutdown 也必须在有界时间返回并 detach，
    /// 不阻塞会话退出和重启锁释放。
    #[test]
    fn portal_shutdown_join_is_bounded_when_worker_ignores_cancel() {
        let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
        let finished = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let finished_flag = std::sync::Arc::clone(&finished);
        let join = std::thread::spawn(move || {
            let _ = release_rx.recv();
            finished_flag.store(true, std::sync::atomic::Ordering::SeqCst);
        });
        let mut portal = PortalThread {
            shutdown: None,
            join: Some(join),
            shutdown_timeout: Duration::from_millis(40),
        };
        let started = Instant::now();
        portal.shutdown();
        assert!(
            started.elapsed() < Duration::from_millis(500),
            "PortalThread::shutdown 超时后仍阻塞：{:?}",
            started.elapsed()
        );
        assert!(portal.join.is_none(), "超时后应 detach 并清空 join 句柄");
        release_tx.send(()).expect("释放测试线程");
        let deadline = Instant::now() + Duration::from_secs(2);
        while !finished.load(std::sync::atomic::Ordering::SeqCst) && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(2));
        }
        assert!(
            finished.load(std::sync::atomic::Ordering::SeqCst),
            "测试线程应在释放后正常退出"
        );
    }

    /// 仅在显式 RUNBA_X11_TEST + 隔离 Xvfb 环境运行：验证 X11 改绑/独立键事务与冲突失败保留旧值。
    #[test]
    fn x11_hotkeys_rebind_and_item_shortcuts_are_transactional() {
        if std::env::var_os("RUNBA_X11_TEST").is_none() || std::env::var_os("DISPLAY").is_none() {
            return;
        }
        let mut manager = X11Hotkey::connect(WakeHandle::new()).expect("连接隔离 X11");
        let initial = parse_spec("Alt+Space", DesktopSession::X11).expect("初始键");
        manager.register_initial(&initial).expect("注册初始全局键");
        assert_eq!(
            manager
                .global
                .as_ref()
                .map(|binding| binding.spec.canonical.as_str()),
            Some("alt+space")
        );

        let rebound = parse_spec("Ctrl+Alt+Space", DesktopSession::X11).expect("改绑键");
        manager.rebind_global(&rebound).expect("事务改绑成功");
        assert_eq!(
            manager
                .global
                .as_ref()
                .map(|binding| binding.spec.canonical.as_str()),
            Some("ctrl+alt+space")
        );

        let item_a = parse_spec("Ctrl+Alt+Shift+F9", DesktopSession::X11).expect("独立键");
        manager
            .set_item_shortcuts(&[("item:a".to_owned(), item_a.clone())])
            .expect("注册独立键");
        assert_eq!(
            manager.item_shortcuts(),
            vec![("item:a".to_owned(), "Ctrl+Alt+Shift+F9".to_owned())]
        );

        // 外部连接占用待改绑键时，事务失败必须保留原全局键与独立键。
        let conflict_spec = parse_spec("Ctrl+Alt+Shift+F10", DesktopSession::X11).expect("冲突键");
        let (external, screen) = x11rb::connect(None).expect("外部 X11 连接");
        let root = external.setup().roots.get(screen).expect("外部根窗口").root;
        let external_keycode =
            find_x11_keycode(&external, conflict_spec.key).expect("外部 keycode");
        let external_modifiers = x11_modifiers(conflict_spec.modifiers);
        for lock_mask in [
            ModMask::from(0u16),
            ModMask::LOCK,
            ModMask::M2,
            ModMask::LOCK | ModMask::M2,
        ] {
            xproto::grab_key(
                &external,
                false,
                root,
                external_modifiers | lock_mask,
                external_keycode,
                GrabMode::ASYNC,
                GrabMode::ASYNC,
            )
            .expect("外部抓键请求")
            .check()
            .expect("外部连接应占用冲突键");
        }
        let _ = external.flush();
        assert!(manager.rebind_global(&conflict_spec).is_err());
        assert_eq!(
            manager
                .global
                .as_ref()
                .map(|binding| binding.spec.canonical.as_str()),
            Some("ctrl+alt+space")
        );
        assert_eq!(
            manager.item_shortcuts(),
            vec![("item:a".to_owned(), "Ctrl+Alt+Shift+F9".to_owned())]
        );
        drop(external);

        // 替换独立键后旧键必须真正释放、新键被占用；重复/全局冲突必须保留原集合。
        let item_b = parse_spec("Ctrl+Alt+Shift+F11", DesktopSession::X11).expect("新独立键");
        manager
            .set_item_shortcuts(&[("item:b".to_owned(), item_b.clone())])
            .expect("替换独立键");
        assert_eq!(
            manager.item_shortcuts(),
            vec![("item:b".to_owned(), "Ctrl+Alt+Shift+F11".to_owned())]
        );
        assert!(
            manager
                .set_item_shortcuts(&[("item:c".to_owned(), rebound.clone())])
                .is_err()
        );
        assert_eq!(
            manager.item_shortcuts(),
            vec![("item:b".to_owned(), "Ctrl+Alt+Shift+F11".to_owned())]
        );
        let (external2, screen2) = x11rb::connect(None).expect("第二外部连接");
        let root2 = external2
            .setup()
            .roots
            .get(screen2)
            .expect("第二根窗口")
            .root;
        let old_keycode = find_x11_keycode(&external2, item_a.key).expect("旧键 keycode");
        let old_modifiers = x11_modifiers(item_a.modifiers);
        for lock_mask in [
            ModMask::from(0u16),
            ModMask::LOCK,
            ModMask::M2,
            ModMask::LOCK | ModMask::M2,
        ] {
            xproto::grab_key(
                &external2,
                false,
                root2,
                old_modifiers | lock_mask,
                old_keycode,
                GrabMode::ASYNC,
                GrabMode::ASYNC,
            )
            .expect("旧键抓取请求")
            .check()
            .expect("旧独立键应已释放");
        }
        let new_keycode = find_x11_keycode(&external2, item_b.key).expect("新键 keycode");
        let new_modifiers = x11_modifiers(item_b.modifiers);
        let blocked = xproto::grab_key(
            &external2,
            false,
            root2,
            new_modifiers,
            new_keycode,
            GrabMode::ASYNC,
            GrabMode::ASYNC,
        )
        .expect("新键抓取请求")
        .check();
        assert!(blocked.is_err(), "新独立键应由管理器占用");
        drop(external2);
        manager.release();
    }
}
