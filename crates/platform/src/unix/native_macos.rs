// @author kongweiguang

//! macOS 原生集成：菜单栏状态项、muda 菜单和 Carbon 全局热键。
//!
//! 状态项与菜单必须在主线程创建，菜单动作由 AppKit 事件循环分发；独立会话
//! 每轮用限定事件类型泵 Carbon 热键并泵 AppKit；嵌入 GPUI 时不再二次泵事件，
//! 由 GPUI 的 NSApplication 运行循环负责派发，避免从共享事件队列抢走输入。
//! Carbon `RegisterEventHotKey` 不依赖辅助功能授权，退出时显式反注册并移除处理器。

use std::ffi::c_void;
use std::path::PathBuf;
use std::ptr::null_mut;
use std::sync::Mutex;

use objc2::rc::Retained;
use objc2::runtime::NSObject;
use objc2::{DefinedClass, MainThreadMarker, class, define_class, msg_send, sel};
use objc2_app_kit::{NSApplication, NSApplicationActivationPolicy, NSEventMask};
use objc2_foundation::{NSDate, NSDefaultRunLoopMode, NSString};
use tray_icon::menu::accelerator::Accelerator;
use tray_icon::menu::{Menu, MenuEvent, MenuItem, PredefinedMenuItem};
use tray_icon::{Icon, MouseButton, MouseButtonState, TrayIcon, TrayIconBuilder, TrayIconEvent};

use super::desktop::DesktopSession;
use super::menu::MenuEntry;
use super::native::{
    HotkeyReport, NativeEvent, NativeReport, NativeSender, TrayReport, tray_icon_rgba,
};
use super::shortcut::{Modifiers, ShortcutSpec, suggestions_for};
use crate::open_file::{MAX_PENDING_OPEN_FILES, validate_open_file_path};

/// macOS 原生资源集合；主线程检查失败时保持空集合并给出降级原因。
pub(crate) struct MacNative {
    tray: Option<TrayIcon>,
    hotkey: Option<CarbonHotkey>,
    pump_appkit: bool,
    owns_sink: bool,
}

impl MacNative {
    /// 在主线程创建状态项并注册 Carbon 热键；测试/未知会话完全跳过。
    ///
    /// `embed_in_gpui=true` 表示 GPUI 已拥有 AppKit 主事件循环：状态项仍必须在
    /// 主线程创建，但本模块不调用 `finishLaunching`，也不再通过 `ReceiveNextEvent`
    /// 或 `nextEventMatchingMask` 二次泵事件，只读取托盘/菜单回调 channel，避免
    /// 从 GPUI/NSApplication 的共享事件队列抢走鼠标、键盘与输入法事件。
    pub(crate) fn start(
        session: DesktopSession,
        shortcut: &ShortcutSpec,
        profile: &str,
        events: &NativeSender,
        initial_menu: &[MenuEntry],
        embed_in_gpui: bool,
    ) -> (Self, NativeReport) {
        if session != DesktopSession::MacOs {
            return (Self::empty(), NativeReport::skipped());
        }
        let Some(mtm) = MainThreadMarker::new() else {
            return (
                Self::empty(),
                NativeReport {
                    hotkey: HotkeyReport::Unavailable {
                        reason: "macOS 原生托盘与热键必须在主线程初始化".to_owned(),
                    },
                    tray: TrayReport::Unavailable {
                        reason: "macOS 状态项必须在主线程创建".to_owned(),
                    },
                },
            );
        };

        let app = NSApplication::sharedApplication(mtm);
        if !embed_in_gpui {
            let _ = app.setActivationPolicy(NSApplicationActivationPolicy::Accessory);
            app.finishLaunching();
        }

        // 先登记事件 sink 并安装一次全局回调；Carbon/菜单/状态项事件到达时由
        // NativeSender 同时投递事件并唤醒 GPUI 主循环，不再等待定时兜底。
        *MAC_EVENT_SINK
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(events.clone());
        install_mac_event_handlers();

        let (hotkey, hotkey_report) = match CarbonHotkey::new() {
            Ok(mut manager) => {
                let report = match manager.register_initial(shortcut) {
                    Ok(()) => HotkeyReport::Active {
                        active: shortcut.display.clone(),
                        detail: Some("Carbon RegisterEventHotKey 已注册，退出时释放".to_owned()),
                    },
                    Err(CarbonHotkeyError::Conflict(reason)) => HotkeyReport::Conflict {
                        reason,
                        suggestions: suggestions_for(shortcut, session),
                    },
                    Err(CarbonHotkeyError::Unavailable(reason)) => {
                        HotkeyReport::Unavailable { reason }
                    }
                };
                (Some(manager), report)
            }
            Err(error) => (
                None,
                match error {
                    CarbonHotkeyError::Conflict(reason) => HotkeyReport::Conflict {
                        reason,
                        suggestions: suggestions_for(shortcut, session),
                    },
                    CarbonHotkeyError::Unavailable(reason) => HotkeyReport::Unavailable { reason },
                },
            ),
        };

        let menu = tray_menu(initial_menu);
        let mut builder = TrayIconBuilder::new()
            .with_id(format!("runba-{profile}"))
            .with_tooltip("Runba")
            .with_menu(Box::new(menu))
            .with_menu_on_left_click(false)
            .with_autosave_name("dev.runba.tray");
        if let Ok(icon) = Icon::from_rgba(tray_icon_rgba(), 16, 16) {
            builder = builder.with_icon_templated(icon);
        }
        let (tray, tray_report) = match builder.build() {
            Ok(tray) => (
                Some(tray),
                TrayReport::Active {
                    detail: "macOS 菜单栏状态项已创建".to_owned(),
                },
            ),
            Err(error) => (
                None,
                TrayReport::Unavailable {
                    reason: format!("macOS 菜单栏状态项创建失败：{error}"),
                },
            ),
        };

        (
            Self {
                tray,
                hotkey,
                pump_appkit: !embed_in_gpui,
                owns_sink: true,
            },
            NativeReport {
                hotkey: hotkey_report,
                tray: tray_report,
            },
        )
    }

    /// 空实例用于非 macOS 测试路径和主线程不可用时的降级；不泵任何系统事件。
    fn empty() -> Self {
        Self {
            tray: None,
            hotkey: None,
            pump_appkit: false,
            owns_sink: false,
        }
    }

    /// 每轮处理托盘/菜单回调；仅在非 GPUI 独立会话才显式泵 Carbon 与 AppKit 事件。
    ///
    /// GPUI 嵌入时 NSApplication 主循环已经消费并派发共享事件队列；此处再调用
    /// `ReceiveNextEvent` 或 `nextEventMatchingMask` 会把鼠标、键盘、IME 事件提前
    /// 取走，导致 GPUI 丢失输入，因此嵌入模式只读取托盘/菜单的 channel 事件。
    pub(crate) fn poll(&mut self, _events: &NativeSender, out: &mut Vec<NativeEvent>) {
        if self.pump_appkit {
            pump_carbon_events();
            pump_appkit();
        }

        while let Ok(event) = MenuEvent::receiver().try_recv() {
            match event.id.as_ref() {
                "toggle" => out.push(NativeEvent::Toggle),
                "quit" => out.push(NativeEvent::Quit),
                _ => {}
            }
        }
        while let Ok(event) = TrayIconEvent::receiver().try_recv() {
            if let TrayIconEvent::Click {
                button: MouseButton::Left,
                button_state: MouseButtonState::Up,
                ..
            } = event
            {
                out.push(NativeEvent::Toggle);
            }
        }
    }

    /// 用会话最新菜单模型替换状态项菜单；失败时保留旧菜单而不阻断会话。
    pub(crate) fn update_menu(&mut self, entries: &[MenuEntry]) {
        if let Some(tray) = &self.tray {
            tray.set_menu(Some(Box::new(tray_menu(entries))));
        }
    }

    /// macOS 的 Carbon 热键与菜单/状态项直接回调唤醒，没有独立 fd 监视线程需要重布防。
    pub(crate) fn rearm_wake_watchers(&mut self) {}

    /// 事务式改绑全局快捷键；新键冲突或不可用时保持旧 Carbon 注册与状态不变。
    pub(crate) fn rebind_shortcut(&mut self, spec: &ShortcutSpec) -> Result<(), String> {
        let Some(manager) = &mut self.hotkey else {
            return Err("macOS Carbon 快捷键处理器不可用；已保留原快捷键，可继续使用托盘菜单或 runba toggle，或重启时通过 --shortcut 指定".to_owned());
        };
        manager.rebind_global(spec)
    }

    /// 事务式替换独立条目快捷键；新集合全部注册成功后才释放旧集合。
    pub(crate) fn set_item_shortcuts(
        &mut self,
        bindings: &[(String, ShortcutSpec)],
    ) -> Result<(), String> {
        match &mut self.hotkey {
            Some(manager) => manager.set_item_shortcuts(bindings),
            None if bindings.is_empty() => Ok(()),
            None => Err("macOS Carbon 快捷键处理器不可用；已保留原绑定，可改用托盘菜单或 runba toggle 作为替代".to_owned()),
        }
    }

    /// 返回当前已注册独立快捷键的共享规范标签，供设置回读与测试核对。
    pub(crate) fn item_shortcuts(&self) -> Vec<(String, String)> {
        self.hotkey
            .as_ref()
            .map(CarbonHotkey::item_shortcuts)
            .unwrap_or_default()
    }

    /// 反注册全部 Carbon 热键、移除状态项并清空全局事件 sink；重复调用安全。
    pub(crate) fn shutdown(&mut self) {
        if let Some(mut hotkey) = self.hotkey.take() {
            hotkey.release();
        }
        self.tray = None;
        if self.owns_sink {
            *MAC_EVENT_SINK
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner()) = None;
            self.owns_sink = false;
        }
    }
}

impl Drop for MacNative {
    /// 异常路径兜底释放全局热键和菜单栏项，避免退出后仍占用快捷键。
    fn drop(&mut self) {
        self.shutdown();
    }
}

/// 安装一次全局菜单/状态项回调；OnceLock 语义下后续会话复用同一回调并读取当前 sink。
fn install_mac_event_handlers() {
    MenuEvent::set_event_handler(Some(|event: MenuEvent| {
        let native = match event.id.as_ref() {
            "toggle" => Some(NativeEvent::Toggle),
            "quit" => Some(NativeEvent::Quit),
            _ => None,
        };
        if let Some(native) = native {
            forward_mac_event(native);
        }
    }));
    TrayIconEvent::set_event_handler(Some(|event: TrayIconEvent| {
        if let TrayIconEvent::Click {
            button: MouseButton::Left,
            button_state: MouseButtonState::Up,
            ..
        } = event
        {
            forward_mac_event(NativeEvent::Toggle);
        }
    }));
}

/// 把 AppKit/Carbon 回调事件投递到当前会话 sink 并立即唤醒主循环。
///
/// 先在锁内复制 NativeSender 再释放全局锁，避免发送/唤醒回调重入时死锁。
fn forward_mac_event(event: NativeEvent) {
    let sink = MAC_EVENT_SINK.lock().ok().and_then(|guard| guard.clone());
    if let Some(sink) = sink {
        sink.send(event);
    }
}

/// 构造状态项菜单；动作项使用稳定 id，禁用项用于显示快捷键状态。
fn tray_menu(entries: &[MenuEntry]) -> Menu {
    let menu = Menu::new();
    for entry in entries {
        if entry.id == "quit" {
            let separator = PredefinedMenuItem::separator();
            let _ = menu.append(&separator);
        }
        let item = MenuItem::with_id(
            entry.id.clone(),
            entry.label.clone(),
            entry.enabled,
            None::<Accelerator>,
        );
        let _ = menu.append(&item);
    }
    menu
}

/// 泵一轮 AppKit 事件；每轮最多处理 64 个，避免原生回调长时间占用会话轮询。
fn pump_appkit() {
    let Some(mtm) = MainThreadMarker::new() else {
        return;
    };
    let app = NSApplication::sharedApplication(mtm);
    let expiration = NSDate::distantPast();
    // SAFETY: NSDefaultRunLoopMode 由 AppKit 提供，只读访问且生命周期为进程级。
    let mode = unsafe { NSDefaultRunLoopMode };
    for _ in 0..64 {
        let Some(event) = app.nextEventMatchingMask_untilDate_inMode_dequeue(
            NSEventMask::Any,
            Some(&expiration),
            mode,
            true,
        ) else {
            break;
        };
        app.sendEvent(&event);
    }
}

/// Carbon 事件泵；热键回调只在 SendEventToEventTarget 时执行。
///
/// 只请求键盘/热键按下类型的事件，避免独立会话模式也从共享事件队列取走
/// AppKit 的鼠标、键盘或输入法事件；GPUI 嵌入模式不会调用本函数。
fn pump_carbon_events() {
    // SAFETY: 主线程上由 AppKit 初始化后的应用事件目标；空指针时直接跳过。
    let target = unsafe { GetApplicationEventTarget() };
    if target.is_null() {
        return;
    }
    let event_type = EventTypeSpec {
        event_class: EVENT_CLASS_KEYBOARD,
        event_kind: EVENT_HOTKEY_PRESSED,
    };
    for _ in 0..64 {
        let mut event: EventRef = null_mut();
        // SAFETY: 类型列表指向本栈上的单个事件类型；超时 0 表示不阻塞会话轮询。
        let status = unsafe { ReceiveNextEvent(1, &event_type, 0.0, 1, &mut event) };
        if status != 0 || event.is_null() {
            break;
        }
        // SAFETY: event 是 ReceiveNextEvent 返回的拥有引用，处理后立即 ReleaseEvent。
        unsafe {
            let _ = SendEventToEventTarget(event, target);
            let _ = ReleaseEvent(event);
        }
    }
}

/// macOS 全局热键错误：占用时建议改键，其余按环境不可用处理。
enum CarbonHotkeyError {
    Conflict(String),
    Unavailable(String),
}

impl CarbonHotkeyError {
    /// 转为面向用户的错误文本，供改绑失败时保留旧键并说明替代入口。
    fn message(self) -> String {
        match self {
            Self::Conflict(reason) | Self::Unavailable(reason) => reason,
        }
    }
}

/// Carbon 热键路由动作：全局键切换或独立条目触发。
#[derive(Clone)]
enum MacHotkeyAction {
    Toggle,
    Item(String),
}

/// 单个 Carbon 注册项；保存原始规格用于事务回滚与共享设置回读。
struct MacHotkeyBinding {
    id: u32,
    spec: ShortcutSpec,
    hotkey_ref: EventHotKeyRef,
    action: MacHotkeyAction,
}

/// Carbon 热键管理器；一个事件处理器承载全局键与独立条目键，支持事务换绑。
struct CarbonHotkey {
    handler_ref: Option<EventHandlerRef>,
    global: Option<MacHotkeyBinding>,
    items: Vec<MacHotkeyBinding>,
    next_id: u32,
}

/// Carbon 回调与主线程共享的 ID→动作路由表；只保存纯数据，不持有会话对象。
static MAC_HOTKEY_ROUTES: Mutex<Vec<(u32, MacHotkeyAction)>> = Mutex::new(Vec::new());

impl CarbonHotkey {
    /// 安装一次性应用级热键处理器；后续所有 Carbon 热键复用同一处理器。
    fn new() -> Result<Self, CarbonHotkeyError> {
        // SAFETY: 主线程上 AppKit 初始化后应用事件目标有效；只读调用。
        let target = unsafe { GetApplicationEventTarget() };
        if target.is_null() {
            return Err(CarbonHotkeyError::Unavailable(
                "macOS 应用事件目标不可用".to_owned(),
            ));
        }
        let event_type = EventTypeSpec {
            event_class: EVENT_CLASS_KEYBOARD,
            event_kind: EVENT_HOTKEY_PRESSED,
        };
        let mut handler_ref: EventHandlerRef = null_mut();
        // SAFETY: 回调、单个事件类型和 user_data 均在调用期间有效；处理器由本结构持有。
        let status = unsafe {
            InstallEventHandler(
                target,
                Some(hotkey_callback),
                1,
                &event_type,
                null_mut(),
                &mut handler_ref,
            )
        };
        if status != 0 {
            return Err(CarbonHotkeyError::Unavailable(format!(
                "macOS 安装快捷键处理器失败（Carbon 状态 {status}）"
            )));
        }
        Ok(Self {
            handler_ref: Some(handler_ref),
            global: None,
            items: Vec::new(),
            next_id: 1,
        })
    }

    /// 注册单个组合并登记路由；冲突或系统错误时不留下半初始化热键。
    fn register_binding(
        &mut self,
        spec: &ShortcutSpec,
        action: MacHotkeyAction,
    ) -> Result<MacHotkeyBinding, CarbonHotkeyError> {
        let keycode = spec.key.mac_keycode().ok_or_else(|| {
            CarbonHotkeyError::Unavailable(format!(
                "macOS Carbon 不支持按键 {}",
                spec.key.display_name()
            ))
        })?;
        // SAFETY: 应用事件目标在 AppKit 初始化后有效；只读调用。
        let target = unsafe { GetApplicationEventTarget() };
        if target.is_null() {
            return Err(CarbonHotkeyError::Unavailable(
                "macOS 应用事件目标不可用".to_owned(),
            ));
        }
        let id = self.next_id;
        self.next_id = self.next_id.checked_add(1).ok_or_else(|| {
            CarbonHotkeyError::Unavailable("macOS Carbon 热键 ID 已耗尽".to_owned())
        })?;
        let mut hotkey_ref: EventHotKeyRef = null_mut();
        let hotkey_id = EventHotKeyId {
            signature: HOTKEY_SIGNATURE,
            id,
        };
        // SAFETY: target/处理器有效，id 在本次会话内唯一；失败时调用方不需要清理引用。
        let status = unsafe {
            RegisterEventHotKey(
                keycode as u32,
                carbon_modifiers(spec.modifiers),
                hotkey_id,
                target,
                0,
                &mut hotkey_ref,
            )
        };
        if status != 0 {
            if status == EVENT_HOTKEY_EXISTS_ERR {
                return Err(CarbonHotkeyError::Conflict(format!(
                    "macOS 快捷键 {} 已被其他程序占用（Carbon eventHotKeyExistsErr）",
                    spec.display
                )));
            }
            return Err(CarbonHotkeyError::Unavailable(format!(
                "macOS Carbon 全局快捷键注册失败（状态 {status}）"
            )));
        }
        if let Ok(mut routes) = MAC_HOTKEY_ROUTES.lock() {
            routes.push((id, action.clone()));
        }
        Ok(MacHotkeyBinding {
            id,
            spec: spec.clone(),
            hotkey_ref,
            action,
        })
    }

    /// 反注册单个组合并移除路由；返回错误供事务回滚判断旧键是否释放成功。
    fn unregister_binding(binding: &MacHotkeyBinding) -> Result<(), String> {
        // SAFETY: 引用来自成功的 RegisterEventHotKey，由 binding 独占且只反注册一次。
        let status = unsafe { UnregisterEventHotKey(binding.hotkey_ref) };
        if status != 0 {
            return Err(format!("macOS Carbon 反注册热键失败（状态 {status}）"));
        }
        if let Ok(mut routes) = MAC_HOTKEY_ROUTES.lock() {
            routes.retain(|(route_id, _)| *route_id != binding.id);
        }
        Ok(())
    }

    /// 注册初始全局键；失败时管理器仍可保留处理器供后续改绑。
    fn register_initial(&mut self, spec: &ShortcutSpec) -> Result<(), CarbonHotkeyError> {
        let binding = self.register_binding(spec, MacHotkeyAction::Toggle)?;
        self.global = Some(binding);
        Ok(())
    }

    /// 事务式改绑全局键：先注册新键，成功后再反注册旧键；失败保留旧绑定。
    fn rebind_global(&mut self, spec: &ShortcutSpec) -> Result<(), String> {
        if self
            .items
            .iter()
            .any(|binding| binding.spec.canonical == spec.canonical)
        {
            return Err(format!(
                "快捷键 {} 已被独立条目快捷键占用；已保留原快捷键",
                spec.display
            ));
        }
        if let Some(global) = &self.global
            && global.spec.canonical == spec.canonical
        {
            return Ok(());
        }
        let new_binding = self
            .register_binding(spec, MacHotkeyAction::Toggle)
            .map_err(|error| format!("{}；已保留原快捷键", error.message()))?;
        if let Some(old) = self.global.take() {
            if let Err(error) = Self::unregister_binding(&old) {
                let _ = Self::unregister_binding(&new_binding);
                self.global = Some(old);
                return Err(format!("无法释放旧快捷键，已保留原快捷键：{error}"));
            }
        }
        self.global = Some(new_binding);
        Ok(())
    }

    /// 事务式替换全部独立快捷键：新集合全部注册成功后才反注册旧集合。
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
            match self.register_binding(spec, MacHotkeyAction::Item(item_id.clone())) {
                Ok(binding) => new_bindings.push(binding),
                Err(error) => {
                    for binding in &new_bindings {
                        let _ = Self::unregister_binding(binding);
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
            if let Err(error) = Self::unregister_binding(binding) {
                release_error = Some(error);
                break;
            }
        }
        if let Some(error) = release_error {
            for binding in &new_bindings {
                let _ = Self::unregister_binding(binding);
            }
            for binding in &old_bindings {
                let _ = Self::unregister_binding(binding);
            }
            let mut restored = Vec::new();
            for binding in old_bindings {
                if let Ok(restored_binding) =
                    self.register_binding(&binding.spec, binding.action.clone())
                {
                    restored.push(restored_binding);
                }
            }
            self.items = restored;
            return Err(format!("无法释放旧独立快捷键，已尝试保留原绑定：{error}"));
        }
        self.items = new_bindings;
        Ok(())
    }

    /// 返回当前已注册独立快捷键的共享规范标签。
    fn item_shortcuts(&self) -> Vec<(String, String)> {
        self.items
            .iter()
            .filter_map(|binding| match &binding.action {
                MacHotkeyAction::Item(item_id) => {
                    Some((item_id.clone(), binding.spec.shared_label()))
                }
                MacHotkeyAction::Toggle => None,
            })
            .collect()
    }

    /// 反注册全部热键并移除 Carbon 处理器；重复调用安全。
    fn release(&mut self) {
        if let Some(global) = self.global.take() {
            let _ = Self::unregister_binding(&global);
        }
        for binding in self.items.drain(..) {
            let _ = Self::unregister_binding(&binding);
        }
        if let Some(handler_ref) = self.handler_ref.take() {
            // SAFETY: 引用来自成功的 InstallEventHandler，只移除一次。
            unsafe {
                let _ = RemoveEventHandler(handler_ref);
            }
        }
    }
}

impl Drop for CarbonHotkey {
    /// 异常路径兜底清理 Carbon 资源，防止会话退出后热键继续占用。
    fn drop(&mut self) {
        self.release();
    }
}

/// Carbon 热键回调：读取 EventHotKeyID、按路由表投递 Toggle 或条目触发事件。
unsafe extern "C" fn hotkey_callback(
    _call_ref: EventHandlerCallRef,
    event: EventRef,
    _user_data: *mut c_void,
) -> OSStatus {
    let mut id = EventHotKeyId {
        signature: 0,
        id: 0,
    };
    // SAFETY: event 是 Carbon 传入的有效事件；数据缓冲区指向本栈上的 EventHotKeyId。
    let status = unsafe {
        GetEventParameter(
            event,
            EVENT_PARAM_DIRECT_OBJECT,
            TYPE_EVENT_HOTKEY_ID,
            null_mut(),
            std::mem::size_of::<EventHotKeyId>(),
            null_mut(),
            (&mut id as *mut EventHotKeyId).cast(),
        )
    };
    if status == 0 && id.signature == HOTKEY_SIGNATURE {
        let action = MAC_HOTKEY_ROUTES.lock().ok().and_then(|routes| {
            routes
                .iter()
                .find(|(route_id, _)| *route_id == id.id)
                .map(|(_, action)| action.clone())
        });
        if let Some(action) = action {
            match action {
                MacHotkeyAction::Toggle => forward_mac_event(NativeEvent::Toggle),
                MacHotkeyAction::Item(item_id) => {
                    forward_mac_event(NativeEvent::ItemTrigger(item_id));
                }
            }
        }
    }
    0
}

/// 把平台无关修饰键转换为 Carbon 修饰掩码。
fn carbon_modifiers(modifiers: Modifiers) -> u32 {
    let mut mask = 0;
    if modifiers.ctrl {
        mask |= CARBON_CONTROL_KEY;
    }
    if modifiers.alt {
        mask |= CARBON_OPTION_KEY;
    }
    if modifiers.shift {
        mask |= CARBON_SHIFT_KEY;
    }
    if modifiers.super_key {
        mask |= CARBON_COMMAND_KEY;
    }
    mask
}

// Carbon Event Manager / HIToolbox ABI；这些符号属于系统框架，不引入第三方运行环境。
#[repr(C)]
#[derive(Clone, Copy)]
struct EventHotKeyId {
    signature: u32,
    id: u32,
}

#[repr(C)]
#[derive(Clone, Copy)]
#[allow(dead_code)]
struct EventTypeSpec {
    event_class: u32,
    event_kind: u32,
}

type OSStatus = i32;
type EventRef = *mut c_void;
type EventTargetRef = *mut c_void;
type EventHandlerRef = *mut c_void;
type EventHandlerCallRef = *mut c_void;
type EventHotKeyRef = *mut c_void;
type EventHandlerProc =
    unsafe extern "C" fn(EventHandlerCallRef, EventRef, *mut c_void) -> OSStatus;

const EVENT_CLASS_KEYBOARD: u32 = 0x6b65_7962; // 'keyb'
const EVENT_HOTKEY_PRESSED: u32 = 5;
const EVENT_PARAM_DIRECT_OBJECT: u32 = 0x2d2d_2d2d; // '----'
const TYPE_EVENT_HOTKEY_ID: u32 = 0x686b_6964; // 'hkid'
const HOTKEY_SIGNATURE: u32 = 0x5242_4e41; // 'RBNA'
const EVENT_HOTKEY_EXISTS_ERR: OSStatus = -9878;
const CARBON_COMMAND_KEY: u32 = 0x0100;
const CARBON_SHIFT_KEY: u32 = 0x0200;
const CARBON_OPTION_KEY: u32 = 0x0800;
const CARBON_CONTROL_KEY: u32 = 0x1000;

static MAC_EVENT_SINK: Mutex<Option<NativeSender>> = Mutex::new(None);

/// 暂存在会话建立前收到的 Finder 文件打开路径，等待 NativeRuntime 或 UnixSession 消费。
static MAC_PENDING_OPEN_FILES: Mutex<Vec<PathBuf>> = Mutex::new(Vec::new());
/// 进程级 Apple Event 处理器对象指针；只泄漏一次并在进程生命周期内保持有效。
static MAC_OPEN_FILE_HANDLER: Mutex<Option<usize>> = Mutex::new(None);

// Finder 双击 .runba 时通过 kAEOpenDocuments ('odoc') 事件把文件列表送达已运行或
// 新启动的 AppKit 应用，不能依赖 argv。这里动态定义 ObjC 处理器并注册到
// NSAppleEventManager，避免修改 GPUI 的 NSApplication delegate。
define_class!(
    #[unsafe(super(NSObject))]
    #[name = "RunbaOpenFileHandler"]
    struct MacOpenFileHandler;

    impl MacOpenFileHandler {
        #[unsafe(method(handleEvent:withReplyEvent:))]
        fn handle_event(&self, event: &NSObject, _reply: &NSObject) {
            let paths = unsafe { parse_open_documents_event(event) };
            for path in paths {
                deliver_open_file(path);
            }
        }
    }
);

/// 安装一次 Finder 文档打开事件处理器；重复调用直接成功。
///
/// NSAppleEventManager 不保证持有 handler 对象，因此把处理器泄漏到进程结束并在
/// 全局保存指针，保证后续所有打开事件都回调到同一入口且重复启动会话不重复注册。
pub(crate) fn install_open_file_handler() -> Result<(), String> {
    let mut guard = MAC_OPEN_FILE_HANDLER
        .lock()
        .map_err(|_| "macOS 打开文件处理器锁已损坏".to_owned())?;
    if guard.is_some() {
        return Ok(());
    }
    let handler: Retained<MacOpenFileHandler> =
        unsafe { msg_send![MacOpenFileHandler::class(), new] };
    let manager: Option<Retained<NSObject>> =
        unsafe { msg_send![class!(NSAppleEventManager), sharedAppleEventManager] };
    let manager = manager.ok_or_else(|| "macOS NSAppleEventManager 不可用".to_owned())?;
    unsafe {
        let _: () = msg_send![
            &*manager,
            setEventHandler: &*handler,
            andSelector: sel!(handleEvent:withReplyEvent:),
            forEventClass: 0x6165_7674u32,
            andEventID: 0x6f64_6f63u32
        ];
    }
    let pointer = &*handler as *const MacOpenFileHandler as usize;
    std::mem::forget(handler);
    *guard = Some(pointer);
    Ok(())
}

/// 取出会话建立前暂存的 Finder 打开路径；不触碰已运行会话 sink 的路径。
pub(crate) fn take_pending_open_files() -> Vec<PathBuf> {
    std::mem::take(
        &mut *MAC_PENDING_OPEN_FILES
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()),
    )
}

/// 把 Apple Event 解析出的路径送入当前会话 sink，或暂存到进程级队列等待会话接管。
fn deliver_open_file(path: PathBuf) {
    let path = match validate_open_file_path(&path) {
        Ok(path) => path,
        Err(error) => {
            eprintln!("Runba：忽略无效的 Finder 文件打开请求：{error}");
            return;
        }
    };
    let sink = MAC_EVENT_SINK.lock().ok().and_then(|guard| guard.clone());
    if let Some(sink) = sink {
        sink.send(NativeEvent::OpenFile(path));
        return;
    }
    let mut pending = MAC_PENDING_OPEN_FILES
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if pending.len() < MAX_PENDING_OPEN_FILES && !pending.contains(&path) {
        pending.push(path);
    }
}

/// 解析 kAEOpenDocuments Apple Event 的 direct object 列表，兼容 file URL 与 alias。
///
/// # Safety
/// `event` 必须来自 AppKit/NSAppleEventManager 传入的有效 AppleEvent，且消息只在
/// 主线程回调中发送；返回路径仍会在 `deliver_open_file` 统一校验存在性与后缀。
unsafe fn parse_open_documents_event(event: &NSObject) -> Vec<PathBuf> {
    let direct: Option<Retained<NSObject>> =
        unsafe { msg_send![event, paramDescriptorForKeyword: 0x2d2d_2d2du32] };
    let Some(direct) = direct else {
        return Vec::new();
    };
    let descriptor_type: u32 = unsafe { msg_send![&*direct, descriptorType] };
    let mut paths = Vec::new();
    if descriptor_type == 0x6c69_7374u32 {
        // 'list': kAEOpenDocuments 的 direct object 是 1 基索引的 alias/file URL 列表。
        let count: isize = unsafe { msg_send![&*direct, numberOfItems] };
        for index in 1..=count.max(0) {
            let item: Option<Retained<NSObject>> =
                unsafe { msg_send![&*direct, descriptorAtIndex: index] };
            if let Some(item) = item
                && let Some(path) = unsafe { descriptor_file_path(&item) }
            {
                paths.push(path);
            }
        }
    } else if let Some(path) = unsafe { descriptor_file_path(&direct) } {
        paths.push(path);
    }
    paths
}

/// 把单个 Finder descriptor 转为文件路径：优先 fileURLValue，alias 先强制为 'furl'。
unsafe fn descriptor_file_path(descriptor: &NSObject) -> Option<PathBuf> {
    let url: Option<Retained<NSObject>> = unsafe { msg_send![descriptor, fileURLValue] };
    let url = url.or_else(|| unsafe {
        let coerced: Option<Retained<NSObject>> =
            msg_send![descriptor, coerceToDescriptorType: 0x6675_726cu32];
        match coerced {
            Some(coerced) => msg_send![&*coerced, fileURLValue],
            None => None,
        }
    });
    if let Some(url) = url {
        let is_file_url: bool = unsafe { msg_send![&*url, isFileURL] };
        if is_file_url {
            let path: Option<Retained<NSString>> = unsafe { msg_send![&*url, path] };
            if let Some(path) = path {
                return Some(PathBuf::from(path.to_string()));
            }
        }
    }
    let text: Option<Retained<NSString>> = unsafe { msg_send![descriptor, stringValue] };
    text.map(|text| PathBuf::from(text.to_string()))
}

#[link(name = "Carbon", kind = "framework")]
unsafe extern "C" {
    fn GetApplicationEventTarget() -> EventTargetRef;
    fn InstallEventHandler(
        target: EventTargetRef,
        handler: Option<EventHandlerProc>,
        num_types: usize,
        type_list: *const EventTypeSpec,
        user_data: *mut c_void,
        out_ref: *mut EventHandlerRef,
    ) -> OSStatus;
    fn RemoveEventHandler(handler_ref: EventHandlerRef) -> OSStatus;
    fn RegisterEventHotKey(
        hot_key_code: u32,
        modifiers: u32,
        hot_key_id: EventHotKeyId,
        target: EventTargetRef,
        options: u32,
        out_ref: *mut EventHotKeyRef,
    ) -> OSStatus;
    fn UnregisterEventHotKey(hot_key_ref: EventHotKeyRef) -> OSStatus;
    fn GetEventParameter(
        event: EventRef,
        name: u32,
        desired_type: u32,
        actual_type: *mut u32,
        buffer_size: usize,
        actual_size: *mut usize,
        data: *mut c_void,
    ) -> OSStatus;
    fn ReceiveNextEvent(
        num_types: usize,
        type_list: *const EventTypeSpec,
        timeout: f64,
        pull: u8,
        out_event: *mut EventRef,
    ) -> OSStatus;
    fn SendEventToEventTarget(event: EventRef, target: EventTargetRef) -> OSStatus;
    fn ReleaseEvent(event: EventRef) -> OSStatus;
}
