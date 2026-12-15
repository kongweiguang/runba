// @author kongweiguang

//! P25i 插件中心输入回归：IME 组合期间保留候选键、显式 Ctrl/⌘+V 粘贴选区、
//! 单行清洗、空/非文本回退与异步过期结果丢弃。
//!
//! 仅使用 TestApp 的内存剪贴板与隔离临时插件目录，不操作真实系统剪贴板、
//! 不创建前台窗口，也不读取正式市场或用户数据。

mod support;

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;

use gpui_kit::test::TestWindowExt;
use gpui_kit::{
    App, AppContext as _, ClipboardItem, Context, Entity, EntityInputHandler as _, Keystroke,
    Render, TestAppContext, Window, WindowHandle, px, size,
};
use runba_application::CancelToken;
use runba_plugin_center::{
    CenterTab, CenterTheme, PluginCenterBackend, PluginCenterEvent, PluginCenterView,
    PluginCenterViewOptions,
};
use runba_plugin_manager::InstallApproval;
use support::{FakeLifecycle, TestEnv, nsh_package};

/// 在隔离后台安装一个本地测试插件，供方向键/回车组合守卫定位可见条目。
fn install_local(env: &TestEnv, backend: &PluginCenterBackend, id: &str, name: &str) {
    let package = nsh_package(
        id,
        name,
        "0.1.0",
        "P25i 输入回归本地包",
        "Runba Test",
        &["storage"],
        None,
    );
    let path = env.write_fixture(&format!("{id}-0.1.0.runba"), &package);
    let cancel = CancelToken::new();
    let prepared = backend
        .prepare_local_import(&path, &cancel, &mut |_, _| {})
        .expect("本地插件预检");
    let approval = InstallApproval {
        approved_permissions: prepared.report.required_approval.clone(),
    };
    backend
        .confirm_preflight(
            &prepared.report.preflight_id,
            &approval,
            &cancel,
            &mut |_, _| {},
        )
        .expect("本地插件安装");
}

/// TestApp 视图包装：视图更新与窗口按键分步执行，避免窗口绘制重入实体更新借用。
struct TestView<V> {
    cx: TestAppContext,
    handle: WindowHandle<V>,
}

impl<V: 'static + Render> TestView<V> {
    /// 更新视图并排空异步任务，供显式粘贴的异步回退完成后再断言。
    fn update<R>(&mut self, f: impl FnOnce(&mut V, &mut Window, &mut Context<V>) -> R) -> R {
        let result = self.handle.update(&mut self.cx, f).expect("更新测试视图");
        self.cx.run_until_parked();
        result
    }

    /// 只读访问根视图，不触发额外渲染或任务执行。
    fn read<R>(&self, f: impl FnOnce(&V, &App) -> R) -> R {
        self.cx
            .update(|app| f(self.handle.read(app).expect("读取测试视图"), app))
    }

    /// 在不持有视图借用的窗口更新闭包中绘制或派发按键，随后排空异步任务。
    fn window<R>(&mut self, f: impl FnOnce(&mut Window, &mut App) -> R) -> R {
        let result = self
            .cx
            .update_window(self.handle.into(), |_, window, app| f(window, app))
            .expect("更新测试窗口");
        self.cx.run_until_parked();
        result
    }

    /// 完成一帧绘制，确保焦点分发路径与输入处理器已安装。
    fn render(&mut self) {
        self.window(|window, app| window.render_frame(app));
    }

    /// 渲染并依次派发按键，用于真实焦点路径的编辑与快捷键回归。
    fn press_keys(&mut self, keys: &[&str]) {
        self.window(|window, app| {
            for key in keys {
                window.press(key, app);
            }
        });
    }

    /// 返回窗口句柄，供测试在不自动排空任务的低层路径中派发按键。
    fn handle(&self) -> WindowHandle<V> {
        self.handle
    }

    /// 返回根实体，供事件订阅使用。
    fn root(&self) -> Entity<V> {
        self.handle.entity(&self.cx).expect("读取根实体")
    }
}

/// 为隔离环境打开 TestApp 插件中心视图，安装三项可见插件并聚焦搜索框。
fn open_center(cx: &mut TestAppContext, env: &TestEnv) -> TestView<PluginCenterView> {
    let backend = env.unconfigured_backend(Arc::new(FakeLifecycle::default()));
    install_local(env, &backend, "com.example.p25i.alpha", "Alpha");
    install_local(env, &backend, "com.example.p25i.beta", "Beta");
    install_local(env, &backend, "com.example.p25i.gamma", "Gamma");
    let initial = backend.initial_data();
    let handle = cx.open_window(size(px(1120.0), px(760.0)), move |window, cx| {
        let view = PluginCenterView::new(
            backend,
            initial,
            PluginCenterViewOptions {
                theme: CenterTheme::default(),
                auto_refresh: false,
            },
            cx,
        );
        let focus = view.focus_handle().clone();
        window.focus(&focus, cx);
        view
    });
    let mut window = TestView {
        cx: cx.clone(),
        handle,
    };
    window.update(|view, _window, cx| view.select_tab(CenterTab::Installed, cx));
    window.render();
    window
}

/// Ctrl/⌘+V 替换搜索框选区并保持单行，粘贴后光标落在文本末尾。
#[gpui_kit::test]
fn plugin_center_ctrl_and_cmd_v_paste_single_line_into_selection(cx: &mut TestAppContext) {
    let env = TestEnv::new("p25i-center-paste-fields");
    let mut window = open_center(cx, &env);
    for (shortcut, clipboard, expected, after_backspace) in [
        ("ctrl-v", "X\nY\tZ", "aX Y Z", "aX Y "),
        ("cmd-v", "M\nN", "aM N", "aM "),
    ] {
        cx.write_to_clipboard(ClipboardItem::new_string(clipboard.to_owned()));
        window.update(|view, _window, cx| {
            view.set_query_text("abc", cx);
        });
        window.press_keys(&["shift-left", "shift-left", shortcut]);
        let (query, notice) =
            window.read(|view, _| (view.state().query.clone(), view.state().notice.clone()));
        assert_eq!(query, expected, "{shortcut} 应替换选区并转成单行");
        assert!(notice.is_none(), "{shortcut} 成功粘贴不应产生提示");

        window.press_keys(&["backspace"]);
        assert_eq!(
            window.read(|view, _| view.state().query.clone()),
            after_backspace,
            "{shortcut} 粘贴后光标应位于文本末尾"
        );
    }
}

/// IME 组合期间回车、方向键和 Esc 必须交给候选处理，不切换选中或发出事件。
#[gpui_kit::test]
fn plugin_center_ime_composition_preserves_candidate_keys(cx: &mut TestAppContext) {
    let env = TestEnv::new("p25i-center-ime");
    let mut window = open_center(cx, &env);
    let entity = window.root();
    let events: Rc<RefCell<Vec<PluginCenterEvent>>> = Rc::new(RefCell::new(Vec::new()));
    let events_sink = events.clone();
    let _subscription = cx.update(|app| {
        app.subscribe(&entity, move |_view, event: &PluginCenterEvent, _cx| {
            events_sink.borrow_mut().push(event.clone());
        })
    });
    let before = window.read(|view, _| view.state().selected_id.clone());
    assert!(before.is_some(), "安装三个插件后应有默认选中项");

    window.update(|view, window, cx| {
        view.replace_and_mark_text_in_range(None, "a", None, window, cx);
    });
    window.render();
    assert_eq!(
        window.update(|view, window, cx| view.marked_text_range(window, cx)),
        Some(0..1)
    );
    window.press_keys(&["down", "down", "up", "enter", "escape"]);
    let (selected, query, notice, marked) = window.update(|view, window, cx| {
        (
            view.state().selected_id.clone(),
            view.state().query.clone(),
            view.state().notice.clone(),
            view.marked_text_range(window, cx),
        )
    });
    assert_eq!(selected, before, "组合期间方向键不得切换选中项");
    assert_eq!(query, "", "组合预编辑不应提前同步为筛选查询");
    assert!(notice.is_none());
    assert_eq!(marked, Some(0..1), "组合期间 Esc/回车不得结束组合");
    assert!(events.borrow().is_empty(), "组合期间 Enter 不得触发主操作");

    window.update(|view, window, cx| {
        view.unmark_text(window, cx);
    });
    window.render();
    assert_eq!(
        window.read(|view, _| view.state().query.clone()),
        "a",
        "组合结束应提交文本并同步查询"
    );
    let after_unmark = window.read(|view, _| view.state().selected_id.clone());
    window.press_keys(&["down"]);
    let after_down = window.read(|view, _| view.state().selected_id.clone());
    assert_ne!(after_down, after_unmark, "组合结束后方向键应恢复切换选中项");
    window.press_keys(&["enter"]);
    assert!(
        events
            .borrow()
            .iter()
            .any(|event| matches!(event, PluginCenterEvent::UsePlugin { .. })),
        "组合结束后 Enter 应触发当前选中项主操作"
    );
}

/// 平台 paste 回退保持单行；空/非文本剪贴板保留选区并显示不含正文的提示。
#[gpui_kit::test]
fn plugin_center_paste_fallback_keeps_selection_and_sanitizes_text(cx: &mut TestAppContext) {
    let env = TestEnv::new("p25i-center-paste-fallback");
    let mut window = open_center(cx, &env);
    window.update(|view, _window, cx| {
        view.set_query_text("abc", cx);
    });
    window.press_keys(&["shift-left", "shift-left"]);
    window.update(|view, window, cx| {
        view.paste(
            ClipboardItem::new_string("via\nitem".to_owned()),
            window,
            cx,
        );
    });
    let (query, notice) =
        window.read(|view, _| (view.state().query.clone(), view.state().notice.clone()));
    assert_eq!(query, "avia item");
    assert!(notice.is_none());

    window.update(|view, _window, cx| {
        view.set_query_text("abc", cx);
    });
    window.press_keys(&["shift-left", "shift-left", "ctrl-v"]);
    let (query, notice) = window.read(|view, _| {
        (
            view.state().query.clone(),
            view.state().notice.clone().expect("空剪贴板应给出提示"),
        )
    });
    assert_eq!(query, "abc");
    assert!(
        notice.title.contains("剪贴板没有可粘贴的文本"),
        "{}",
        notice.title
    );
    assert!(!notice.message.contains("abc"));
    // 选区仍覆盖 "bc"：输入单个字符应替换选区而不是追加到末尾。
    window.press_keys(&["z"]);
    assert_eq!(window.read(|view, _| view.state().query.clone()), "az");

    cx.write_to_clipboard(ClipboardItem::new_image(&gpui_kit::Image::empty()));
    window.press_keys(&["ctrl-v"]);
    let (query, notice) = window.read(|view, _| {
        (
            view.state().query.clone(),
            view.state().notice.clone().expect("非文本剪贴板应给出提示"),
        )
    });
    assert_eq!(query, "az");
    assert!(
        notice.title.contains("剪贴板内容不是文本"),
        "{}",
        notice.title
    );
}

/// 异步剪贴板回退期间继续按键必须使旧结果作废，不能覆盖新查询或弹出迟到提示。
#[gpui_kit::test]
fn plugin_center_stale_async_clipboard_fallback_is_discarded(cx: &mut TestAppContext) {
    let env = TestEnv::new("p25i-center-paste-stale");
    let mut window = open_center(cx, &env);
    window.update(|view, _window, cx| {
        view.set_query_text("keep", cx);
    });
    window.render();
    let handle = window.handle();
    // 不经过 TestView 的任务排空，确保异步回退尚未返回时先键入新字符。
    cx.update_window(handle.into(), |_, window, cx| {
        window.dispatch_keystroke(Keystroke::parse("ctrl-v").expect("解析 Ctrl+V"), cx);
    })
    .expect("派发 Ctrl+V");
    cx.update_window(handle.into(), |_, window, cx| {
        window.dispatch_keystroke(Keystroke::parse("x").expect("解析 x"), cx);
    })
    .expect("派发 x");
    cx.run_until_parked();
    let (query, notice) =
        window.read(|view, _| (view.state().query.clone(), view.state().notice.clone()));
    assert_eq!(query, "keepx");
    assert!(notice.is_none(), "过期剪贴板回退不得显示迟到提示");
}
