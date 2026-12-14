// @author kongweiguang

//! macOS 原生集成：菜单栏状态项、muda 菜单和 Carbon 全局热键。
//!
//! 状态项与菜单必须在主线程创建，菜单动作由 AppKit 事件循环分发；会话每轮
//! 泵一次 AppKit 与 Carbon 事件，把动作接到统一的 `SessionUi` 显隐流程。
//! Carbon `RegisterEventHotKey` 不依赖辅助功能授权，退出时显式反注册并移除处理器。

use std::ffi::c_void;
use std::ptr::{null, null_mut};
use std::sync::Mutex;
use std::sync::mpsc::Sender;

use objc2_app_kit::{NSApplication, NSApplicationActivationPolicy, NSEventMask};
use objc2_foundation::{MainThreadMarker, NSDate, NSDefaultRunLoopMode};
use tray_icon::menu::{Accelerator, Menu, MenuEvent, MenuItem, PredefinedMenuItem};
use tray_icon::{Icon, MouseButton, MouseButtonState, TrayIcon, TrayIconBuilder, TrayIconEvent};

use super::desktop::DesktopSession;
use super::menu::MenuEntry;
use super::native::{HotkeyReport, NativeEvent, NativeReport, TrayReport, tray_icon_rgba};
use super::shortcut::{Modifiers, ShortcutSpec, suggestions_for};

/// macOS 原生资源集合；主线程检查失败时保持空集合并给出降级原因。
pub(crate) struct MacNative {
    tray: Option<TrayIcon>,
    hotkey: Option<CarbonHotkey>,
    pump_appkit: bool,
}

impl MacNative {
    /// 在主线程创建状态项并注册 Carbon 热键；测试/未知会话完全跳过。
    ///
    /// `embed_in_gpui=true` 表示 GPUI 已拥有 AppKit 主事件循环：状态项仍必须在
    /// 主线程创建，但本模块不再二次 `finishLaunching`，`poll` 也不从 NSApp 队列
    /// 取走事件，只泵 Carbon 热键与托盘菜单回调，避免干扰 GPUI 输入。
    pub(crate) fn start(
        session: DesktopSession,
        shortcut: &ShortcutSpec,
        profile: &str,
        events: &Sender<NativeEvent>,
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

        let (hotkey, hotkey_report) = match CarbonHotkey::register(shortcut, events) {
            Ok(hotkey) => (
                Some(hotkey),
                HotkeyReport::Active {
                    active: shortcut.display.clone(),
                    detail: Some("Carbon RegisterEventHotKey 已注册，退出时释放".to_owned()),
                },
            ),
            Err(CarbonHotkeyError::Conflict(reason)) => (
                None,
                HotkeyReport::Conflict {
                    reason,
                    suggestions: suggestions_for(shortcut, session),
                },
            ),
            Err(CarbonHotkeyError::Unavailable(reason)) => {
                (None, HotkeyReport::Unavailable { reason })
            }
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
            },
            NativeReport {
                hotkey: hotkey_report,
                tray: tray_report,
            },
        )
    }

    /// 空实例用于非 macOS 测试路径和主线程不可用时的降级。
    fn empty() -> Self {
        Self {
            tray: None,
            hotkey: None,
            pump_appkit: true,
        }
    }

    /// 每轮泵 AppKit/Carbon 事件，并把菜单与状态项动作转成统一事件。
    pub(crate) fn poll(&mut self, _events: &Sender<NativeEvent>, out: &mut Vec<NativeEvent>) {
        // 先取 Carbon 热键事件；独立会话再泵 AppKit，GPUI 嵌入时由其主循环负责。
        pump_carbon_events();
        if self.pump_appkit {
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

    /// 反注册 Carbon 热键并移除状态项；重复调用安全。
    pub(crate) fn shutdown(&mut self) {
        if let Some(mut hotkey) = self.hotkey.take() {
            hotkey.release();
        }
        self.tray = None;
    }
}

impl Drop for MacNative {
    /// 异常路径兜底释放全局热键和菜单栏项，避免退出后仍占用快捷键。
    fn drop(&mut self) {
        self.shutdown();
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
fn pump_carbon_events() {
    // SAFETY: 主线程上由 AppKit 初始化后的应用事件目标；空指针时直接跳过。
    let target = unsafe { GetApplicationEventTarget() };
    if target.is_null() {
        return;
    }
    for _ in 0..64 {
        let mut event: EventRef = null_mut();
        // SAFETY: 事件队列只由本进程读取；超时 0 表示不阻塞会话轮询。
        let status = unsafe { ReceiveNextEvent(0, null(), 0.0, 1, &mut event) };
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

/// Carbon 注册的全局热键；持有所需处理器和热键引用，Drop 负责反注册。
struct CarbonHotkey {
    hotkey_ref: Option<EventHotKeyRef>,
    handler_ref: Option<EventHandlerRef>,
}

impl CarbonHotkey {
    /// 安装键盘事件处理器并注册当前快捷键；失败时清理半初始化资源。
    fn register(
        spec: &ShortcutSpec,
        events: &Sender<NativeEvent>,
    ) -> Result<Self, CarbonHotkeyError> {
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

        if let Ok(mut sender) = HOTKEY_SENDER.lock() {
            *sender = Some(events.clone());
        }
        let mut hotkey_ref: EventHotKeyRef = null_mut();
        let id = EventHotKeyId {
            signature: HOTKEY_SIGNATURE,
            id: HOTKEY_ID,
        };
        // SAFETY: target/处理器已安装，id 与四字符签名固定；失败时立即回收 handler。
        let status = unsafe {
            RegisterEventHotKey(
                keycode as u32,
                carbon_modifiers(spec.modifiers),
                id,
                target,
                0,
                &mut hotkey_ref,
            )
        };
        if status != 0 {
            if let Ok(mut sender) = HOTKEY_SENDER.lock() {
                *sender = None;
            }
            // SAFETY: handler_ref 来自成功的 InstallEventHandler，未注册热键时直接移除。
            unsafe {
                let _ = RemoveEventHandler(handler_ref);
            }
            if status == EVENT_HOTKEY_EXISTS_ERR {
                return Err(CarbonHotkeyError::Conflict(
                    "macOS 全局快捷键已被其他程序占用（Carbon eventHotKeyExistsErr）".to_owned(),
                ));
            }
            return Err(CarbonHotkeyError::Unavailable(format!(
                "macOS Carbon 全局快捷键注册失败（状态 {status}）"
            )));
        }

        Ok(Self {
            hotkey_ref: Some(hotkey_ref),
            handler_ref: Some(handler_ref),
        })
    }

    /// 反注册热键并移除 Carbon 处理器；清空全局 sender，避免旧回调仍能投递事件。
    fn release(&mut self) {
        if let Some(hotkey_ref) = self.hotkey_ref.take() {
            // SAFETY: 引用来自成功的 RegisterEventHotKey，只反注册一次。
            unsafe {
                let _ = UnregisterEventHotKey(hotkey_ref);
            }
        }
        if let Some(handler_ref) = self.handler_ref.take() {
            // SAFETY: 引用来自成功的 InstallEventHandler，只移除一次。
            unsafe {
                let _ = RemoveEventHandler(handler_ref);
            }
        }
        if let Ok(mut sender) = HOTKEY_SENDER.lock() {
            *sender = None;
        }
    }
}

impl Drop for CarbonHotkey {
    /// 异常路径兜底清理 Carbon 资源，防止会话退出后热键继续占用。
    fn drop(&mut self) {
        self.release();
    }
}

/// Carbon 热键回调：读取 EventHotKeyID 校验签名后把 Toggle 投递到会话 channel。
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
    if status == 0 && id.signature == HOTKEY_SIGNATURE && id.id == HOTKEY_ID {
        if let Ok(sender) = HOTKEY_SENDER.lock() {
            if let Some(sender) = sender.as_ref() {
                let _ = sender.send(NativeEvent::Toggle);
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
const HOTKEY_ID: u32 = 1;
const EVENT_HOTKEY_EXISTS_ERR: OSStatus = -9878;
const CARBON_COMMAND_KEY: u32 = 0x0100;
const CARBON_SHIFT_KEY: u32 = 0x0200;
const CARBON_OPTION_KEY: u32 = 0x0800;
const CARBON_CONTROL_KEY: u32 = 0x1000;

static HOTKEY_SENDER: Mutex<Option<Sender<NativeEvent>>> = Mutex::new(None);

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
