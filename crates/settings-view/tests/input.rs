// @author kongweiguang

//! P25i 设置视图输入回归：快捷键目标选择器的 IME 组合守卫、显式 Ctrl/⌘+V
//! 粘贴选区、单行清洗、空/非文本回退与异步过期结果丢弃。
//!
//! 仅使用 TestApp 的内存剪贴板与隔离 SQLite 设置服务，不操作真实系统剪贴板、
//! 不创建前台窗口，也不读取正式用户数据。

mod support;

use std::cell::RefCell;
use std::rc::Rc;

use gpui_kit::test::TestWindowExt;
use gpui_kit::{
    App, AppContext as _, ClipboardItem, Context, Entity, EntityInputHandler as _, Keystroke,
    Render, TestAppContext, Window, WindowHandle, px, size,
};
use runba_settings_view::{
    CommandTab, CommandTarget, FieldId, SettingsPage, SettingsView, SettingsViewEvent,
    SettingsViewOptions, TargetPickerKind,
};
use support::TestEnv;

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

/// 为隔离环境打开 TestApp 设置视图；不调用 attach_window，避免启动菜单意图定时任务。
fn open_settings(cx: &mut TestAppContext, env: &TestEnv) -> TestView<SettingsView> {
    let initial = env.service().initial_snapshot();
    let service = env.service().clone();
    let handle = cx.open_window(size(px(1120.0), px(800.0)), move |_window, cx| {
        SettingsView::new(service, initial, SettingsViewOptions::default(), cx)
    });
    TestView {
        cx: cx.clone(),
        handle,
    }
}

/// Ctrl/⌘+V 替换当前选区并保持单行，覆盖索引目录、导入导出路径和别名输入框。
#[gpui_kit::test]
fn settings_ctrl_and_cmd_v_paste_single_line_into_selection(cx: &mut TestAppContext) {
    let env = TestEnv::new("p25i-settings-paste-fields").expect("创建隔离设置环境");
    let mut window = open_settings(cx, &env);
    for (field, page, shortcut) in [
        (FieldId::IndexDir, SettingsPage::Search, "ctrl-v"),
        (FieldId::ExportPath, SettingsPage::Config, "cmd-v"),
        (FieldId::ImportPath, SettingsPage::Config, "ctrl-v"),
        (FieldId::CustomKeyword, SettingsPage::Commands, "cmd-v"),
    ] {
        cx.write_to_clipboard(ClipboardItem::new_string("X\nY\tZ".to_owned()));
        window.update(|view, window, cx| {
            view.select_page(page, cx);
            if page == SettingsPage::Commands {
                view.select_command_tab(CommandTab::Alias, cx);
            }
            view.set_field_text(field, "abc", cx);
            view.focus_field(field, window, cx);
        });
        window.press_keys(&["shift-left", "shift-left", shortcut]);
        let (text, notice) =
            window.read(|view, _| (view.field_text(field).to_owned(), view.notice().cloned()));
        assert_eq!(text, "aX Y Z", "{field:?} 应替换选区并转成单行");
        assert!(notice.is_none(), "{field:?} 成功粘贴不应产生错误提示");

        window.press_keys(&["backspace"]);
        let after_backspace = window.read(|view, _| view.field_text(field).to_owned());
        assert_eq!(
            after_backspace, "aX Y ",
            "{field:?} 粘贴后光标应位于文本末尾"
        );
    }
}

/// 目标选择器搜索框支持粘贴并重置高亮；别名选择器共用同一文本入口。
#[gpui_kit::test]
fn settings_target_picker_paste_updates_search_and_resets_highlight(cx: &mut TestAppContext) {
    let env = TestEnv::new("p25i-settings-picker-paste").expect("创建隔离设置环境");
    let mut window = open_settings(cx, &env);
    window.update(|view, window, cx| {
        view.set_command_targets(
            vec![
                CommandTarget::new("t1", "Beta"),
                CommandTarget::new("t2", "Bela"),
                CommandTarget::new("t3", "Bess"),
            ],
            cx,
        );
        view.select_page(SettingsPage::Shortcuts, cx);
        view.open_shortcut_target_picker(cx);
        view.focus_field(TargetPickerKind::Shortcut.search_field(), window, cx);
    });
    window.press_keys(&["down"]);
    cx.write_to_clipboard(ClipboardItem::new_string("be".to_owned()));
    window.press_keys(&["ctrl-v"]);
    assert_eq!(
        window.read(|view, _| {
            view.field_text(TargetPickerKind::Shortcut.search_field())
                .to_owned()
        }),
        "be"
    );
    window.press_keys(&["enter"]);
    let (picker, item_id) = window.read(|view, _| {
        (
            view.active_target_picker(),
            view.field_text(FieldId::ItemId).to_owned(),
        )
    });
    assert_eq!(picker, None);
    assert_eq!(item_id, "t1", "粘贴后高亮应回到首个匹配项");

    window.update(|view, window, cx| {
        view.open_alias_target_picker(cx);
        view.focus_field(TargetPickerKind::Alias.search_field(), window, cx);
    });
    cx.write_to_clipboard(ClipboardItem::new_string("al".to_owned()));
    window.press_keys(&["cmd-v"]);
    let (alias, picker) = window.read(|view, _| {
        (
            view.field_text(FieldId::AliasTargetSearch).to_owned(),
            view.active_target_picker(),
        )
    });
    assert_eq!(alias, "al");
    assert_eq!(picker, Some(TargetPickerKind::Alias));
}

/// 快捷键目标选择器在 IME 组合期间必须把方向、回车和 Esc 交给候选处理。
#[gpui_kit::test]
fn settings_picker_preserves_candidate_keys_during_ime_composition(cx: &mut TestAppContext) {
    let env = TestEnv::new("p25i-settings-picker-ime").expect("创建隔离设置环境");
    let mut window = open_settings(cx, &env);
    let targets = vec![
        CommandTarget::new("t1", "Alpha"),
        CommandTarget::new("t2", "Beta"),
        CommandTarget::new("t3", "Gamma"),
    ];
    window.update(|view, window, cx| {
        view.set_command_targets(targets.clone(), cx);
        view.select_page(SettingsPage::Shortcuts, cx);
        view.open_shortcut_target_picker(cx);
        view.focus_field(TargetPickerKind::Shortcut.search_field(), window, cx);
    });
    let events: Rc<RefCell<Vec<SettingsViewEvent>>> = Rc::new(RefCell::new(Vec::new()));
    let events_sink = events.clone();
    let entity = window.root();
    let _subscription = cx.update(|app| {
        app.subscribe(&entity, move |_view, event: &SettingsViewEvent, _cx| {
            events_sink.borrow_mut().push(event.clone());
        })
    });

    window.update(|view, window, cx| {
        view.replace_and_mark_text_in_range(None, "a", None, window, cx);
    });
    window.render();
    assert_eq!(
        window.update(|view, window, cx| view.marked_text_range(window, cx)),
        Some(0..1)
    );
    window.press_keys(&["down", "down", "enter", "escape"]);
    let (picker, item_id, marked) = window.update(|view, window, cx| {
        (
            view.active_target_picker(),
            view.field_text(FieldId::ItemId).to_owned(),
            view.marked_text_range(window, cx),
        )
    });
    assert_eq!(picker, Some(TargetPickerKind::Shortcut));
    assert_eq!(item_id, "");
    assert_eq!(marked, Some(0..1));
    assert!(
        events.borrow().is_empty(),
        "组合期间 Esc 不得返回或关闭设置"
    );

    window.update(|view, window, cx| {
        view.unmark_text(window, cx);
    });
    window.press_keys(&["enter"]);
    let (picker, item_id) = window.read(|view, _| {
        (
            view.active_target_picker(),
            view.field_text(FieldId::ItemId).to_owned(),
        )
    });
    assert_eq!(picker, None);
    assert_eq!(item_id, "t1", "组合期间的 down 不得移动候选高亮");

    // 先非组合移动高亮到第二项，再在组合期间按 up/Esc；组合结束后仍应选中第二项。
    window.update(|view, window, cx| {
        view.open_shortcut_target_picker(cx);
        view.focus_field(TargetPickerKind::Shortcut.search_field(), window, cx);
    });
    window.press_keys(&["down"]);
    window.update(|view, window, cx| {
        view.replace_and_mark_text_in_range(None, "a", None, window, cx);
    });
    window.render();
    window.press_keys(&["up", "escape"]);
    let (picker, marked) = window.update(|view, window, cx| {
        (
            view.active_target_picker(),
            view.marked_text_range(window, cx),
        )
    });
    assert_eq!(picker, Some(TargetPickerKind::Shortcut));
    assert_eq!(marked, Some(0..1));
    window.update(|view, window, cx| {
        view.unmark_text(window, cx);
    });
    window.press_keys(&["enter"]);
    assert_eq!(
        window.read(|view, _| view.field_text(FieldId::ItemId).to_owned()),
        "t2",
        "组合期间的 up 不得移动候选高亮"
    );
}

/// 空剪贴板/非文本回退保留选区并给出无正文提示，平台 paste 回退也保持单行。
#[gpui_kit::test]
fn settings_paste_fallback_keeps_selection_and_sanitizes_text(cx: &mut TestAppContext) {
    let env = TestEnv::new("p25i-settings-paste-fallback").expect("创建隔离设置环境");
    let mut window = open_settings(cx, &env);
    window.update(|view, window, cx| {
        view.select_page(SettingsPage::Search, cx);
        view.set_field_text(FieldId::IndexDir, "abc", cx);
        view.focus_field(FieldId::IndexDir, window, cx);
    });
    window.press_keys(&["shift-left", "shift-left", "ctrl-v"]);
    let (text, notice) = window.read(|view, _| {
        (
            view.field_text(FieldId::IndexDir).to_owned(),
            view.notice().cloned().expect("空剪贴板应给出提示"),
        )
    });
    assert_eq!(text, "abc");
    assert!(
        notice.title.contains("剪贴板没有可粘贴的文本"),
        "{}",
        notice.title
    );
    assert!(!notice.message.contains("abc"));
    // 选区仍覆盖 "bc"：输入单个字符应替换选区而不是追加到末尾。
    window.press_keys(&["z"]);
    assert_eq!(
        window.read(|view, _| view.field_text(FieldId::IndexDir).to_owned()),
        "az"
    );

    cx.write_to_clipboard(ClipboardItem::new_image(&gpui_kit::Image::empty()));
    window.press_keys(&["ctrl-v"]);
    let notice = window
        .read(|view, _| view.notice().cloned())
        .expect("非文本剪贴板应给出提示");
    assert!(
        notice.title.contains("剪贴板内容不是文本"),
        "{}",
        notice.title
    );
    assert_eq!(
        window.read(|view, _| view.field_text(FieldId::IndexDir).to_owned()),
        "az"
    );

    window.update(|view, window, cx| {
        view.dismiss_notice(cx);
        view.set_field_text(FieldId::IndexDir, "abc", cx);
        view.focus_field(FieldId::IndexDir, window, cx);
    });
    window.press_keys(&["shift-left", "shift-left"]);
    window.update(|view, window, cx| {
        view.paste(
            ClipboardItem::new_string("via\nitem".to_owned()),
            window,
            cx,
        );
    });
    let (text, notice) = window.read(|view, _| {
        (
            view.field_text(FieldId::IndexDir).to_owned(),
            view.notice().cloned(),
        )
    });
    assert_eq!(text, "avia item");
    assert!(notice.is_none());
}

/// 异步剪贴板回退期间继续按键必须使旧结果作废，不能覆盖新输入或弹出迟到提示。
#[gpui_kit::test]
fn settings_stale_async_clipboard_fallback_is_discarded(cx: &mut TestAppContext) {
    let env = TestEnv::new("p25i-settings-paste-stale").expect("创建隔离设置环境");
    let mut window = open_settings(cx, &env);
    window.update(|view, window, cx| {
        view.select_page(SettingsPage::Search, cx);
        view.set_field_text(FieldId::IndexDir, "keep", cx);
        view.focus_field(FieldId::IndexDir, window, cx);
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
    let (text, notice) = window.read(|view, _| {
        (
            view.field_text(FieldId::IndexDir).to_owned(),
            view.notice().cloned(),
        )
    });
    assert_eq!(text, "keepx");
    assert!(notice.is_none(), "过期剪贴板回退不得显示迟到提示");
}
