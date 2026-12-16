// @author kongweiguang

//! P25match 真实私有桌面按键分发回归：在唯一 `RunbaP25Match-*` Windows 私有桌面打开
//! 真实 GPUI 启动器窗口，通过 `dispatch_keystroke` 走真实 KeyDown/IME 输入路径验证：
//! 有结果时未修饰四方向键始终二维导航且保持光标与焦点，继续键入更新查询；
//! 即时结果晚到时回车执行 `ExecuteInstant`；Shift/Home/End 保留文本编辑语义。
//! 不切换用户桌面、不读取系统剪贴板/用户数据/设置，也不启动真实应用或网络访问。

#![cfg(windows)]

use std::ffi::c_void;
use std::mem::size_of;
use std::ptr;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use gpui_kit::{
    AppContext as _, AsyncApp, Bounds, Entity, Keystroke, Modifiers, WindowHandle, point, px, size,
};
use runba_launcher_view::LauncherOptions;
use runba_launcher_view::model::{
    InstantResult, ItemKind, ItemSource, LauncherEvent, LauncherItem, SearchHit, SearchOutcome,
    plugin_center_search_action,
};
use runba_launcher_view::sample::sample_data;
use runba_launcher_view::theme::ThemeKind;
use runba_launcher_view::view::LauncherView;
use runba_launcher_view::window::open_view_window;

type Hdesk = isize;

const DESKTOP_ACCESS: u32 = 0x1000_0000;
const CREATE_NO_WINDOW: u32 = 0x0800_0000;
const INFINITE: u32 = 0xFFFF_FFFF;
const UOI_NAME: i32 = 2;

#[repr(C)]
struct StartupInfoW {
    cb: u32,
    reserved: *mut u16,
    desktop: *mut u16,
    title: *mut u16,
    x: i32,
    y: i32,
    x_size: i32,
    y_size: i32,
    x_chars: i32,
    y_chars: i32,
    fill_attribute: i32,
    flags: u32,
    show_window: u16,
    reserved2: u16,
    reserved2_ptr: *mut u8,
    std_input: isize,
    std_output: isize,
    std_error: isize,
}

#[repr(C)]
struct ProcessInformation {
    process: isize,
    thread: isize,
    process_id: u32,
    thread_id: u32,
}

#[link(name = "user32")]
unsafe extern "system" {
    fn CreateDesktopW(
        name: *const u16,
        device: *mut c_void,
        devmode: *mut c_void,
        flags: u32,
        access: u32,
        sa: *mut c_void,
    ) -> Hdesk;
    fn CloseDesktop(desktop: Hdesk) -> i32;
    fn GetThreadDesktop(thread_id: u32) -> Hdesk;
    fn GetUserObjectInformationW(
        object: isize,
        index: i32,
        info: *mut c_void,
        length: u32,
        needed: *mut u32,
    ) -> i32;
}

#[link(name = "kernel32")]
unsafe extern "system" {
    fn GetCurrentThreadId() -> u32;
    fn CreateProcessW(
        app: *const u16,
        command_line: *mut u16,
        process_attributes: *mut c_void,
        thread_attributes: *mut c_void,
        inherit_handles: i32,
        flags: u32,
        environment: *mut c_void,
        cwd: *const u16,
        startup: *const StartupInfoW,
        process: *mut ProcessInformation,
    ) -> i32;
    fn WaitForSingleObject(handle: isize, milliseconds: u32) -> u32;
    fn GetExitCodeProcess(handle: isize, code: *mut u32) -> i32;
    fn CloseHandle(handle: isize) -> i32;
}

/// 把 UTF-8 转成 NUL 结尾 UTF-16 供 Win32 W 接口使用。
fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(std::iter::once(0)).collect()
}

/// 读取当前线程桌面名，确保子验收只在唯一私有桌面运行。
fn current_desktop_name() -> String {
    // SAFETY: 只读取当前线程桌面名称到自有缓冲区。
    unsafe {
        let desktop = GetThreadDesktop(GetCurrentThreadId());
        if desktop == 0 {
            return String::new();
        }
        let mut buffer = [0u16; 256];
        let mut needed = 0u32;
        let ok = GetUserObjectInformationW(
            desktop,
            UOI_NAME,
            buffer.as_mut_ptr() as *mut c_void,
            (buffer.len() * size_of::<u16>()) as u32,
            &mut needed,
        );
        if ok == 0 {
            return String::new();
        }
        let len = buffer
            .iter()
            .position(|&unit| unit == 0)
            .unwrap_or(buffer.len());
        String::from_utf16_lossy(&buffer[..len])
    }
}

/// 等待若干异步 tick，让 GPUI 处理窗口消息、重绘与输入事件。
async fn pump(cx: &mut AsyncApp, ticks: usize) {
    for _ in 0..ticks {
        cx.background_executor()
            .timer(Duration::from_millis(20))
            .await;
    }
}

/// 通过真实 GPUI KeyDown 路径派发按键。
fn dispatch_key(
    cx: &mut AsyncApp,
    window: &WindowHandle<LauncherView>,
    key: &str,
    key_char: Option<&str>,
    ctrl: bool,
    alt: bool,
    shift: bool,
) -> Result<(), String> {
    let keystroke = Keystroke {
        modifiers: Modifiers {
            control: ctrl,
            alt,
            shift,
            platform: false,
            function: false,
        },
        key: key.to_owned(),
        key_char: key_char.map(str::to_owned),
    };
    cx.update(|app| {
        app.update_window((*window).into(), |_, window, cx| {
            window.dispatch_keystroke(keystroke, cx)
        })
        .map_err(|error| format!("分发按键 {key} 失败：{error}"))
    })?;
    Ok(())
}

/// 逐字符派发普通文本按键，覆盖真实字符提交与查询更新路径。
async fn type_text(
    cx: &mut AsyncApp,
    window: &WindowHandle<LauncherView>,
    text: &str,
) -> Result<(), String> {
    for ch in text.chars() {
        let key = ch.to_string();
        dispatch_key(cx, window, &key, Some(&key), false, false, false)?;
        pump(cx, 1).await;
    }
    Ok(())
}

/// 读取当前控制器查询、选中键、光标与选区快照。
fn snapshot(
    cx: &mut AsyncApp,
    window: &WindowHandle<LauncherView>,
) -> Result<(String, Option<String>, usize, std::ops::Range<usize>), String> {
    cx.update(|app| {
        window
            .update(app, |view, _, _| {
                let controller = view.controller();
                (
                    controller.query().to_owned(),
                    controller.selected_key().map(str::to_owned),
                    controller.text_caret(),
                    controller.text_selection(),
                )
            })
            .map_err(|error| format!("读取启动器状态失败：{error}"))
    })
}

/// 构造真实键分发用的两行结果与下组动作，复现 uTools 的四方向导航场景。
fn two_row_outcome(query: &str) -> SearchOutcome {
    let item = |id: &str, title: &str| {
        LauncherItem::new(
            id,
            title,
            "file",
            ItemKind::Application,
            ItemSource::AppIndex,
        )
    };
    let qr = LauncherItem::new(
        "plugin:runba.qrcode:generate",
        "生成二维码",
        "qrcode",
        ItemKind::Command,
        ItemSource::Plugin,
    );
    SearchOutcome {
        query: query.to_owned(),
        results: vec![
            item("app:wechat", "微信"),
            item("app:wechat-work", "企业微信"),
            item("app:wireless", "无线网络"),
            item("app:wired", "网线网络"),
        ]
        .into_iter()
        .map(SearchHit::new)
        .collect(),
        matches: vec![qr, plugin_center_search_action()],
        instant: None,
    }
}

/// 私有桌面中的真实子进程验收：窗口、真实按键分发、方向键、焦点续输与即时结果回车。
async fn run_child(cx: &mut AsyncApp) -> Result<(), String> {
    let options = LauncherOptions {
        theme: ThemeKind::Dark,
        width: 800.0,
        ..Default::default()
    };
    let view: Entity<LauncherView> =
        cx.update(|app| app.new(|cx| LauncherView::new(sample_data(), options, cx)));
    let events: Arc<Mutex<Vec<LauncherEvent>>> = Arc::new(Mutex::new(Vec::new()));
    let events_for_sub = Arc::clone(&events);
    let _subscription = cx.update(|app| {
        app.subscribe(&view, move |_view, event: &LauncherEvent, _cx| {
            events_for_sub
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .push(event.clone());
        })
    });
    let bounds = Bounds::new(point(px(48.0), px(32.0)), size(px(800.0), px(600.0)));
    let window = open_view_window(cx, view.clone(), bounds, true, false, false)
        .await
        .map_err(|error| format!("打开真实启动器窗口失败：{error}"))?;
    pump(cx, 8).await;

    // 1. 真实键入 k：宿主以契约样本回填结果，首项 kerminal 被选中且光标位于末尾。
    type_text(cx, &window, "k").await?;
    pump(cx, 2).await;
    cx.update(|app| {
        window
            .update(app, |view, _, cx| {
                view.set_search_outcome(runba_launcher_view::sample::sample_search("k"), cx);
            })
            .map_err(|error| format!("回填 k 结果失败：{error}"))
    })?;
    pump(cx, 2).await;
    let (query, selected, caret, _) = snapshot(cx, &window)?;
    if query != "k" || selected.as_deref() != Some("results:app:kerminal") || caret != 1 {
        return Err(format!(
            "初始输入状态不符：query={query:?} selected={selected:?} caret={caret}"
        ));
    }

    // 2. 未修饰 Left/Right：光标在末尾仍导航网格且光标保持 1。
    dispatch_key(cx, &window, "left", None, false, false, false)?;
    pump(cx, 1).await;
    let (_, left_selected, left_caret, _) = snapshot(cx, &window)?;
    if left_selected.as_deref() != Some("results:app:kerminal") || left_caret != 1 {
        return Err(format!(
            "末尾 Left 应保持首列导航且不改光标：selected={left_selected:?} caret={left_caret}"
        ));
    }
    dispatch_key(cx, &window, "right", None, false, false, false)?;
    pump(cx, 1).await;
    let (_, right_selected, right_caret, _) = snapshot(cx, &window)?;
    if right_selected.as_deref() != Some("results:app:krita") || right_caret != 1 {
        return Err(format!(
            "末尾 Right 应导航到 krita 且不改光标：selected={right_selected:?} caret={right_caret}"
        ));
    }
    dispatch_key(cx, &window, "down", None, false, false, false)?;
    pump(cx, 1).await;
    let (_, down_selected, down_caret, _) = snapshot(cx, &window)?;
    if down_selected.as_deref() == Some("results:app:krita") || down_caret != 1 {
        return Err(format!(
            "Down 应跨行导航且不改光标：selected={down_selected:?} caret={down_caret}"
        ));
    }
    dispatch_key(cx, &window, "up", None, false, false, false)?;
    pump(cx, 1).await;
    let (_, up_selected, up_caret, _) = snapshot(cx, &window)?;
    if up_selected.as_deref() != Some("results:app:krita") || up_caret != 1 {
        return Err(format!(
            "Up 应回到 krita 且不改光标：selected={up_selected:?} caret={up_caret}"
        ));
    }

    // 3. Home/Shift+Right/End 保留文本编辑；光标在中间时未修饰 Right 仍导航且光标不变。
    dispatch_key(cx, &window, "home", None, false, false, false)?;
    pump(cx, 1).await;
    let (_, home_selected, home_caret, _) = snapshot(cx, &window)?;
    if home_selected.as_deref() != Some("results:app:krita") || home_caret != 0 {
        return Err(format!(
            "Home 应只移动光标：selected={home_selected:?} caret={home_caret}"
        ));
    }
    dispatch_key(cx, &window, "right", None, false, false, false)?;
    pump(cx, 1).await;
    let (_, mid_selected, mid_caret, _) = snapshot(cx, &window)?;
    if mid_selected.as_deref() != Some("results:app:kimi") || mid_caret != 0 {
        return Err(format!(
            "光标在开头时 Right 应导航到 kimi 且光标保持 0：selected={mid_selected:?} caret={mid_caret}"
        ));
    }
    dispatch_key(cx, &window, "right", None, false, false, true)?;
    pump(cx, 1).await;
    let (_, shifted_selected, shifted_caret, shifted_selection) = snapshot(cx, &window)?;
    if shifted_selected.as_deref() != Some("results:app:kimi")
        || shifted_caret != 1
        || shifted_selection != (0..1)
    {
        return Err(format!(
            "Shift+Right 应扩展文本选区而不移动网格：selected={shifted_selected:?} caret={shifted_caret} selection={shifted_selection:?}"
        ));
    }
    dispatch_key(cx, &window, "end", None, false, false, false)?;
    dispatch_key(cx, &window, "home", None, false, false, false)?;
    pump(cx, 1).await;
    let before_typing = events
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .len();
    type_text(cx, &window, "x").await?;
    pump(cx, 2).await;
    let (typed_query, _, typed_caret, _) = snapshot(cx, &window)?;
    let query_event = events
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .iter()
        .skip(before_typing)
        .any(|event| matches!(event, LauncherEvent::QueryChanged { query } if query == "xk"));
    if typed_query != "xk" || typed_caret != 1 || !query_event {
        return Err(format!(
            "方向键后继续键入应保持焦点并按光标插入：query={typed_query:?} caret={typed_caret} event={query_event}"
        ));
    }

    // 4. 即时结果与下组并存且晚到：未导航时提升即时行首选，真实 Enter 发 ExecuteInstant。
    dispatch_key(cx, &window, "escape", None, false, false, false)?;
    pump(cx, 1).await;
    cx.update(|app| {
        window
            .update(app, |view, _, cx| {
                view.set_query_text("SGVsbG8=", cx);
            })
            .map_err(|error| format!("设置即时查询失败：{error}"))
    })?;
    let mut outcome = SearchOutcome {
        query: "SGVsbG8=".to_owned(),
        results: Vec::new(),
        matches: vec![
            LauncherItem::new(
                "plugin:runba.qrcode:generate",
                "生成二维码",
                "qrcode",
                ItemKind::Command,
                ItemSource::Plugin,
            ),
            LauncherItem::new(
                "plugin:runba.code-helper:batch",
                "批量转换",
                "codehelper",
                ItemKind::Command,
                ItemSource::Plugin,
            ),
            plugin_center_search_action(),
        ],
        instant: None,
    };
    cx.update(|app| {
        window
            .update(app, |view, _, cx| {
                view.set_search_outcome(outcome.clone(), cx);
            })
            .map_err(|error| format!("回填下组动作失败：{error}"))
    })?;
    pump(cx, 2).await;
    let before_instant = snapshot(cx, &window)?.1;
    if before_instant.as_deref() != Some("matches:plugin:runba.qrcode:generate") {
        return Err(format!(
            "无即时结果时应先选中下组动作：selected={before_instant:?}"
        ));
    }
    outcome.instant = Some(InstantResult {
        expression: "SGVsbG8=".to_owned(),
        result: "Hello".to_owned(),
        open: LauncherItem::new(
            "plugin:runba.code-helper:batch",
            "批量转换",
            "codehelper",
            ItemKind::Command,
            ItemSource::Plugin,
        ),
    });
    cx.update(|app| {
        window
            .update(app, |view, _, cx| {
                view.set_search_outcome(outcome, cx);
            })
            .map_err(|error| format!("回填即时结果失败：{error}"))
    })?;
    pump(cx, 2).await;
    let after_instant = snapshot(cx, &window)?.1;
    if after_instant.as_deref() != Some("instant:instant") {
        return Err(format!(
            "即时结果晚到应提升首选：selected={after_instant:?}"
        ));
    }
    let before_enter = events
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .len();
    dispatch_key(cx, &window, "enter", None, false, false, false)?;
    pump(cx, 2).await;
    let executed = events
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .iter()
        .skip(before_enter)
        .any(|event| {
            matches!(
                event,
                LauncherEvent::ExecuteInstant { expression, result, open }
                    if expression == "SGVsbG8="
                        && result == "Hello"
                        && open.id == "plugin:runba.code-helper:batch"
            )
        });
    if !executed {
        return Err("即时结果行真实 Enter 未发出 ExecuteInstant".to_owned());
    }

    // 5. 同一路径继续覆盖 wx 四方向序列（→无线网络 ↓生成二维码 ←翻译 ↑微信 对应的网格导航）。
    cx.update(|app| {
        window
            .update(app, |view, _, cx| {
                view.set_query_text("", cx);
                view.set_query_text("wx", cx);
                view.set_search_outcome(two_row_outcome("wx"), cx);
            })
            .map_err(|error| format!("设置 wx 网格失败：{error}"))
    })?;
    pump(cx, 2).await;
    let initial = snapshot(cx, &window)?.1;
    if initial.as_deref() != Some("results:app:wechat") {
        return Err(format!("wx 初始选中不符：{initial:?}"));
    }
    dispatch_key(cx, &window, "right", None, false, false, false)?;
    pump(cx, 1).await;
    let right = snapshot(cx, &window)?.1;
    if right.as_deref() != Some("results:app:wechat-work") {
        return Err(format!("wx 右移应到企业微信：{right:?}"));
    }
    dispatch_key(cx, &window, "down", None, false, false, false)?;
    pump(cx, 1).await;
    let down = snapshot(cx, &window)?.1;
    if down.as_deref() != Some("matches:builtin:plugin-center-search") {
        return Err(format!("wx 下移应保持列到插件中心入口：{down:?}"));
    }
    dispatch_key(cx, &window, "left", None, false, false, false)?;
    pump(cx, 1).await;
    let left = snapshot(cx, &window)?.1;
    if left.as_deref() != Some("matches:plugin:runba.qrcode:generate") {
        return Err(format!("wx 左移应到生成二维码：{left:?}"));
    }
    dispatch_key(cx, &window, "up", None, false, false, false)?;
    pump(cx, 1).await;
    let (query, up, caret, _) = snapshot(cx, &window)?;
    if query != "wx" || up.as_deref() != Some("results:app:wechat") || caret != 2 {
        return Err(format!(
            "wx 左后上应回微信且光标保持末尾：query={query:?} selected={up:?} caret={caret}"
        ));
    }
    Ok(())
}

/// 父测试：创建唯一私有桌面并在其中重启当前测试二进制运行真实键分发验收。
#[test]
fn p25match_private_desktop_real_key_dispatch() {
    let desktop_name = format!("RunbaP25Match-{}", std::process::id());
    let desktop_wide = wide(&desktop_name);
    // SAFETY: 只创建新的私有桌面，不切换用户桌面。
    let desktop = unsafe {
        CreateDesktopW(
            desktop_wide.as_ptr(),
            ptr::null_mut(),
            ptr::null_mut(),
            0,
            DESKTOP_ACCESS,
            ptr::null_mut(),
        )
    };
    assert!(desktop != 0, "CreateDesktopW 失败");
    let exe = std::env::current_exe().expect("获取测试二进制路径");
    let command = format!(
        "\"{}\" --exact private_desktop_child --ignored --nocapture",
        exe.display()
    );
    let mut command_wide = wide(&command);
    unsafe {
        std::env::set_var("RUNBA_P25MATCH_ON_PRIVATE_DESKTOP", "1");
    }
    let mut startup: StartupInfoW = unsafe { std::mem::zeroed() };
    startup.cb = size_of::<StartupInfoW>() as u32;
    startup.desktop = desktop_wide.as_ptr() as *mut u16;
    let mut process: ProcessInformation = unsafe { std::mem::zeroed() };
    // SAFETY: 命令行缓冲区可写且 NUL 结尾，子进程只放到私有桌面。
    let created = unsafe {
        CreateProcessW(
            ptr::null(),
            command_wide.as_mut_ptr(),
            ptr::null_mut(),
            ptr::null_mut(),
            0,
            CREATE_NO_WINDOW,
            ptr::null_mut(),
            ptr::null(),
            &startup,
            &mut process,
        )
    };
    assert!(created != 0, "启动私有桌面子进程失败");
    let mut code = 1u32;
    // SAFETY: 等待子进程退出并关闭句柄，随后关闭私有桌面。
    unsafe {
        WaitForSingleObject(process.process, INFINITE);
        GetExitCodeProcess(process.process, &mut code);
        CloseHandle(process.thread);
        CloseHandle(process.process);
        CloseDesktop(desktop);
    }
    let error_path = std::env::temp_dir().join(format!(
        "runba-p25match-keys-error-{}.txt",
        process.process_id
    ));
    let child_error = std::fs::read_to_string(&error_path).ok();
    let _ = std::fs::remove_file(&error_path);
    assert_eq!(
        code, 0,
        "私有桌面 P25match 键分发验收失败（退出码 {code}）：{child_error:?}"
    );
}

/// 子进程入口：仅在 RunbaP25Match-* 私有桌面执行真实 GPUI 键分发验收。
#[test]
#[ignore]
fn private_desktop_child() {
    if std::env::var("RUNBA_P25MATCH_ON_PRIVATE_DESKTOP")
        .ok()
        .as_deref()
        != Some("1")
    {
        return;
    }
    let desktop = current_desktop_name();
    assert!(
        desktop.starts_with("RunbaP25Match-"),
        "P25match 键分发拒绝在非隔离桌面 `{desktop}` 运行"
    );
    let error_path = std::env::temp_dir().join(format!(
        "runba-p25match-keys-error-{}.txt",
        std::process::id()
    ));
    let _ = std::fs::remove_file(&error_path);
    let outcome: Arc<Mutex<Option<Result<(), String>>>> = Arc::new(Mutex::new(None));
    let outcome_run = Arc::clone(&outcome);
    gpui_kit::application()
        .with_quit_mode(gpui_kit::QuitMode::Explicit)
        .run(move |cx: &mut gpui_kit::App| {
            let outcome = Arc::clone(&outcome_run);
            cx.spawn(async move |cx: &mut AsyncApp| {
                let result = run_child(cx).await;
                *outcome
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(result);
                cx.update(|app| app.quit());
            })
            .detach();
        });
    let result = outcome
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .take()
        .unwrap_or_else(|| Err("GPUI 提前退出，未产生键分发验收结果".to_owned()));
    if let Err(error) = result {
        let _ = std::fs::write(&error_path, &error);
        eprintln!("P25match 私有桌面键分发验收失败：{error}");
        std::process::exit(1);
    }
}
