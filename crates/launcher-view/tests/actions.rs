// @author kongweiguang

//! 主界面菜单动作与粘贴/撤销状态机回归：不创建窗口、不访问系统剪贴板。
//!
//! 覆盖复制/粘贴/快捷键菜单的真实状态迁移、反馈重试、剪贴板正文不进入标签与
//! 撤销历史、输入法组合期间不拦截 Ctrl+V/Ctrl+Z，以及 Esc 逐层关闭反馈与上下文。

use runba_launcher_view::controller::{KeyChord, LauncherController, LauncherOptions};
use runba_launcher_view::model::{
    ActionFeedback, FeedbackAction, FeedbackKind, ItemMenuAction, LauncherContext, LauncherEvent,
};
use runba_launcher_view::sample::sample_data;
use runba_launcher_view::theme::ThemeKind;

/// 构造 800 宽暗色首页控制器，供动作状态机断言使用。
fn home() -> LauncherController {
    LauncherController::new(
        sample_data(),
        LauncherOptions {
            theme: ThemeKind::Dark,
            width: 800.0,
            ..Default::default()
        },
    )
}

/// 复制菜单必须发出宿主事件并记住目标，反馈重试再次发出完全相同的请求。
#[test]
fn copy_menu_event_and_feedback_retry_reemit_same_target() {
    let mut controller = home();
    assert!(controller.open_item_menu_for_selected());
    let entries = controller.item_menu_entries();
    let copy_index = entries
        .iter()
        .position(|entry| entry.action == ItemMenuAction::CopyTarget)
        .expect("首页条目应有复制路径菜单");
    assert_eq!(entries[copy_index].label, "复制路径");
    controller.take_events();
    assert!(controller.item_menu_click(copy_index));
    let first = controller.take_events();
    let (text, label) = first
        .iter()
        .find_map(|event| match event {
            LauncherEvent::CopyText { text, label } => Some((text.clone(), label.clone())),
            _ => None,
        })
        .expect("复制路径应发出 CopyText");
    assert!(text.ends_with("zed.exe"));
    assert_eq!(label, "路径已复制");

    controller.show_feedback(ActionFeedback {
        kind: FeedbackKind::Error,
        title: "无法复制路径".to_owned(),
        detail: Some("系统剪贴板被占用".to_owned()),
        action: Some(FeedbackAction::RetryCopy),
    });
    assert!(controller.activate_feedback_action());
    let retried = controller.take_events();
    assert!(retried.iter().any(|event| matches!(
        event,
        LauncherEvent::CopyText { text: retry_text, label: retry_label }
            if retry_text == &text && retry_label == &label
    )));
    assert!(controller.feedback().is_none());
}

/// 插件命令菜单复制的是插件 ID，而不是 `pluginId:commandId` 动作定位键。
#[test]
fn plugin_command_copy_uses_plugin_id_not_command_key() {
    use runba_launcher_view::model::{ItemKind, ItemSource, LauncherItem};

    let mut data = sample_data();
    let plugin_item = LauncherItem::new(
        "plugin:runba.calculator:calc",
        "计算稿纸",
        "calculator",
        ItemKind::Command,
        ItemSource::Plugin,
    )
    .with_target("runba.calculator:calc");
    data.pinned.push(plugin_item);
    let mut controller = LauncherController::new(
        data,
        LauncherOptions {
            theme: ThemeKind::Dark,
            width: 800.0,
            ..Default::default()
        },
    );
    assert!(controller.open_item_menu_at("pinned:plugin:runba.calculator:calc"));
    let entries = controller.item_menu_entries();
    let copy_index = entries
        .iter()
        .position(|entry| entry.action == ItemMenuAction::CopyTarget)
        .expect("插件命令应有复制插件 ID");
    assert_eq!(entries[copy_index].label, "复制插件 ID");
    controller.take_events();
    assert!(controller.item_menu_click(copy_index));
    let (text, label) = controller
        .take_events()
        .into_iter()
        .find_map(|event| match event {
            LauncherEvent::CopyText { text, label } => Some((text, label)),
            _ => None,
        })
        .expect("应发出 CopyText");
    assert_eq!(text, "runba.calculator");
    assert_eq!(label, "插件 ID 已复制");
}

/// 独立快捷键菜单发出条目 ID；失败反馈重试再次发出同一 ID。
#[test]
fn shortcut_menu_and_feedback_retry_reemit_item_id() {
    let mut controller = home();
    assert!(controller.open_item_menu_for_selected());
    let entries = controller.item_menu_entries();
    let shortcut_index = entries
        .iter()
        .position(|entry| entry.action == ItemMenuAction::SetShortcut)
        .expect("首页条目应有独立快捷键菜单");
    controller.take_events();
    assert!(controller.item_menu_click(shortcut_index));
    let item_id = controller
        .take_events()
        .into_iter()
        .find_map(|event| match event {
            LauncherEvent::ShortcutRequested { item_id } => Some(item_id),
            _ => None,
        })
        .expect("应发出 ShortcutRequested");
    controller.show_feedback(ActionFeedback {
        kind: FeedbackKind::Error,
        title: "无法设置独立快捷键".to_owned(),
        detail: Some("设置服务尚未就绪".to_owned()),
        action: Some(FeedbackAction::RetryShortcut),
    });
    assert!(controller.activate_feedback_action());
    assert!(controller.take_events().iter().any(|event| matches!(
        event,
        LauncherEvent::ShortcutRequested { item_id: retry_id } if retry_id == &item_id
    )));
}

/// 粘贴成功后的撤销应恢复原查询并清空上下文；敏感正文不进入反馈标签和撤销历史。
#[test]
fn paste_context_undo_restores_query_without_retaining_secret() {
    let mut controller = home();
    controller.set_query_text("p21 keep");
    controller.take_events();
    controller.set_context(LauncherContext::from_clipboard_text(
        "p21-secret-令牌-very-sensitive",
    ));
    let pasted = controller.context().cloned().expect("上下文应存在");
    assert_eq!(pasted.input, "p21-secret-令牌-very-sensitive");
    assert!(!pasted.label.contains("p21-secret"));
    assert!(!pasted.label.contains("令牌"));
    assert_eq!(controller.query(), "");
    assert!(controller.take_events().iter().any(|event| matches!(
        event,
        LauncherEvent::ContextChanged { context: Some(context) } if context == &pasted
    )));

    assert!(controller.undo());
    assert!(controller.context().is_none());
    assert_eq!(controller.query(), "p21 keep");
    // 含剪贴板正文的状态不进入重做栈，避免“重做粘贴”把敏感内容留在内存历史里。
    assert!(!controller.redo());
    assert!(controller.context().is_none());
    let events = controller.take_events();
    assert!(
        events
            .iter()
            .any(|event| matches!(event, LauncherEvent::ContextChanged { context: None }))
    );
    assert!(events.iter().any(|event| matches!(
        event,
        LauncherEvent::QueryChanged { query } if query == "p21 keep"
    )));
}

/// 移除或清空上下文后撤销历史立即释放，Esc 不得再恢复敏感正文。
#[test]
fn clearing_context_drops_sensitive_undo_history() {
    let mut controller = home();
    controller.set_query_text("before paste");
    controller.set_context(LauncherContext::from_clipboard_text("secret-value"));
    assert!(controller.can_undo());
    controller.clear_context();
    assert!(!controller.can_undo());
    assert!(!controller.undo());
    assert!(controller.context().is_none());
    assert_eq!(controller.query(), "");
}

/// 普通键入逐次可撤销并支持重做，Ctrl+Z/Ctrl+Y 都消费按键且不干扰正常查询事件。
#[test]
fn ordinary_typing_undo_redo_uses_text_edits() {
    let mut controller = home();
    assert!(controller.ime_replace_text(None, "a"));
    assert!(controller.ime_replace_text(None, "b"));
    assert!(controller.ime_replace_text(None, "c"));
    assert_eq!(controller.query(), "abc");
    controller.take_events();

    assert!(controller.handle_key(&KeyChord::plain("z").ctrl()));
    assert_eq!(controller.query(), "ab");
    assert!(controller.take_events().iter().any(|event| matches!(
        event,
        LauncherEvent::QueryChanged { query } if query == "ab"
    )));
    assert!(controller.handle_key(&KeyChord::plain("z").ctrl()));
    assert_eq!(controller.query(), "a");
    assert!(controller.handle_key(&KeyChord::plain("y").ctrl()));
    assert_eq!(controller.query(), "ab");
    assert!(controller.handle_key(&KeyChord::plain("z").ctrl().shift()));
    assert_eq!(controller.query(), "abc");

    // 退格也可撤销，并恢复被删除字符。
    controller.set_query_text("ab");
    controller.take_events();
    assert!(controller.handle_key(&KeyChord::plain("backspace")));
    assert_eq!(controller.query(), "a");
    assert!(controller.handle_key(&KeyChord::plain("z").ctrl()));
    assert_eq!(controller.query(), "ab");
}

/// 输入法组合期间 Ctrl+V/Ctrl+Z 不被启动器拦截；提交后一次撤销回到组合前而不是预编辑串。
#[test]
fn ime_composition_protects_shortcuts_and_undoes_as_single_step() {
    let mut controller = home();
    controller.set_query_text("前");
    controller.take_events();
    assert!(controller.ime_replace_and_mark(None, "ni", None));
    assert!(controller.ime_replace_and_mark(None, "nihao", None));
    assert!(controller.is_composing());
    assert_eq!(controller.query(), "前nihao");
    controller.take_events();

    assert!(!controller.handle_key(&KeyChord::plain("v").ctrl()));
    assert!(!controller.handle_key(&KeyChord::plain("z").ctrl()));
    assert!(controller.take_events().is_empty());
    assert!(controller.is_composing());
    assert_eq!(controller.query(), "前nihao");

    // 平台提交最终中文文本后组合结束，一次撤销回到组合开始前的“前”。
    assert!(controller.ime_replace_text(None, "你好"));
    assert!(!controller.is_composing());
    assert_eq!(controller.query(), "前你好");
    assert!(controller.undo());
    assert_eq!(controller.query(), "前");
    assert_eq!(controller.text_selection(), 3..3);
}

/// 反馈条上的粘贴重试只发语义事件；撤销动作直接恢复本地输入状态。
#[test]
fn paste_feedback_retry_and_undo_actions_are_distinct() {
    let mut controller = home();
    controller.set_query_text("base");
    controller.take_events();
    controller.show_feedback(ActionFeedback {
        kind: FeedbackKind::Error,
        title: "无法读取剪贴板".to_owned(),
        detail: Some("占用".to_owned()),
        action: Some(FeedbackAction::RetryPaste),
    });
    assert!(controller.activate_feedback_action());
    assert!(
        controller
            .take_events()
            .iter()
            .any(|event| matches!(event, LauncherEvent::PasteRequested { .. }))
    );

    controller.set_context(LauncherContext::from_clipboard_text("pasted"));
    controller.show_feedback(ActionFeedback {
        kind: FeedbackKind::Success,
        title: "已粘贴剪贴板内容".to_owned(),
        detail: None,
        action: Some(FeedbackAction::UndoPaste),
    });
    assert!(controller.activate_feedback_action());
    assert!(controller.context().is_none());
    assert_eq!(controller.query(), "base");
    assert!(controller.feedback().is_none());
}

/// 粘贴成功结果与撤销反馈原子生效；没有待粘贴请求的晚到成功/失败结果全部丢弃。
#[test]
fn stale_paste_results_are_rejected_until_new_user_paste_request() {
    let mut controller = home();
    controller.set_query_text("base");
    controller.take_events();
    let stale_feedback = ActionFeedback {
        kind: FeedbackKind::Success,
        title: "已粘贴剪贴板内容".to_owned(),
        detail: None,
        action: Some(FeedbackAction::UndoPaste),
    };
    assert!(!controller.accept_paste_success(
        1,
        LauncherContext::from_clipboard_text("stale"),
        stale_feedback.clone()
    ));
    assert!(controller.context().is_none());
    assert!(controller.feedback().is_none());

    assert!(controller.handle_key(&KeyChord::plain("v").ctrl()));
    assert!(controller.paste_pending());
    let first_token = controller.pending_paste_token().expect("待粘贴令牌");
    assert!(
        controller
            .take_events()
            .iter()
            .any(|event| matches!(event, LauncherEvent::PasteRequested { .. }))
    );
    let feedback = stale_feedback.clone();
    assert!(controller.accept_paste_success(
        first_token,
        LauncherContext::from_clipboard_text("pasted"),
        feedback.clone()
    ));
    assert!(!controller.paste_pending());
    assert_eq!(
        controller.context().map(|context| context.input.as_str()),
        Some("pasted")
    );
    assert!(controller.feedback().is_some());
    // 同一请求随后到达的另一个老响应不能覆盖已接受的新上下文或反馈。
    assert!(!controller.accept_paste_success(
        first_token,
        LauncherContext::from_clipboard_text("older"),
        feedback.clone()
    ));
    assert_eq!(
        controller.context().map(|context| context.input.as_str()),
        Some("pasted")
    );

    // 新 Ctrl+V 产生新令牌：旧令牌结果即使随后到达也不能被接受。
    controller.clear_context();
    assert!(controller.handle_key(&KeyChord::plain("v").ctrl()));
    let second_token = controller.pending_paste_token().expect("新待粘贴令牌");
    assert_ne!(first_token, second_token);
    assert!(!controller.accept_paste_success(
        first_token,
        LauncherContext::from_clipboard_text("late-old"),
        feedback.clone()
    ));
    assert!(controller.context().is_none());
    assert!(controller.accept_paste_success(
        second_token,
        LauncherContext::from_clipboard_text("fresh"),
        feedback
    ));
    assert_eq!(
        controller.context().map(|context| context.input.as_str()),
        Some("fresh")
    );
}

/// 只有令牌匹配并被接受的粘贴结果才发出 ContextChanged；宿主图片暂存提升
/// 依赖该事件，被拒绝的旧结果或重复结果不得触发上下文清理/替换。
#[test]
fn rejected_paste_results_do_not_emit_context_changed_for_staging() {
    let mut controller = home();
    let feedback = ActionFeedback {
        kind: FeedbackKind::Success,
        title: "已粘贴剪贴板内容".to_owned(),
        detail: None,
        action: Some(FeedbackAction::UndoPaste),
    };
    controller.take_events();
    assert!(!controller.accept_paste_success(
        1,
        LauncherContext::from_clipboard_text("stale"),
        feedback.clone()
    ));
    assert!(
        !controller
            .take_events()
            .iter()
            .any(|event| matches!(event, LauncherEvent::ContextChanged { .. }))
    );

    assert!(controller.handle_key(&KeyChord::plain("v").ctrl()));
    let token = controller.pending_paste_token().expect("待粘贴令牌");
    controller.take_events();
    assert!(controller.accept_paste_success(
        token,
        LauncherContext::from_clipboard_text("fresh"),
        feedback.clone()
    ));
    let accepted_events = controller.take_events();
    assert!(accepted_events.iter().any(|event| matches!(
        event,
        LauncherEvent::ContextChanged { context: Some(context) }
            if context.input == "fresh"
    )));

    assert!(!controller.accept_paste_success(
        token,
        LauncherContext::from_clipboard_text("duplicate-expired"),
        feedback
    ));
    assert!(
        !controller
            .take_events()
            .iter()
            .any(|event| matches!(event, LauncherEvent::ContextChanged { .. }))
    );
}

/// 重新键入、IME 组合、其他快捷键与隐藏都会立即取消待粘贴请求并丢弃迟到正文/错误。
#[test]
fn typing_ime_shortcuts_and_hide_invalidate_pending_paste() {
    let mut controller = home();
    controller.set_query_text("type");
    controller.take_events();

    // 重新键入（WM_CHAR/IME 提交路径）取消待粘贴。
    assert!(controller.handle_key(&KeyChord::plain("v").ctrl()));
    assert!(controller.paste_pending());
    let retype_token = controller.pending_paste_token().expect("待粘贴令牌");
    assert!(controller.ime_replace_text(None, "x"));
    assert!(!controller.paste_pending());
    assert_eq!(controller.query(), "typex");
    assert!(!controller.accept_paste_success(
        retype_token,
        LauncherContext::from_clipboard_text("secret"),
        ActionFeedback {
            kind: FeedbackKind::Success,
            title: "已粘贴剪贴板内容".to_owned(),
            detail: None,
            action: Some(FeedbackAction::UndoPaste),
        }
    ));
    assert!(controller.context().is_none());
    assert!(controller.feedback().is_none());

    // IME 组合开始即取消待粘贴，迟到的成功/失败反馈都不得遮住新输入。
    assert!(controller.handle_key(&KeyChord::plain("v").ctrl()));
    let ime_token = controller.pending_paste_token().expect("待粘贴令牌");
    assert!(controller.ime_replace_and_mark(None, "ni", None));
    assert!(!controller.paste_pending());
    assert!(!controller.accept_paste_failure(
        ime_token,
        ActionFeedback {
            kind: FeedbackKind::Error,
            title: "无法读取剪贴板".to_owned(),
            detail: None,
            action: Some(FeedbackAction::RetryPaste),
        }
    ));
    assert!(controller.feedback().is_none());
    controller.ime_replace_text(None, "你");

    // 其他快捷键（例如 Ctrl+K）与 Alt+Space 隐藏也取消待粘贴。
    assert!(controller.handle_key(&KeyChord::plain("v").ctrl()));
    assert!(controller.handle_key(&KeyChord::plain("k").ctrl()));
    assert!(!controller.paste_pending());
    controller.close_item_menu();
    assert!(controller.handle_key(&KeyChord::plain("v").ctrl()));
    controller.take_events();
    assert!(controller.handle_key(&KeyChord::plain("space").alt()));
    assert!(!controller.paste_pending());
    assert!(
        controller
            .take_events()
            .iter()
            .any(|event| matches!(event, LauncherEvent::HideRequested))
    );
}

/// Esc 先关闭反馈再移除上下文，避免用户关闭提示时意外丢失待处理内容。
#[test]
fn escape_dismisses_feedback_before_context_and_query() {
    let mut controller = home();
    controller.set_context(LauncherContext::from_clipboard_text("pasted"));
    controller.show_feedback(ActionFeedback {
        kind: FeedbackKind::Success,
        title: "已粘贴剪贴板内容".to_owned(),
        detail: None,
        action: Some(FeedbackAction::UndoPaste),
    });
    assert!(controller.handle_key(&KeyChord::plain("escape")));
    assert!(controller.feedback().is_none());
    assert!(controller.context().is_some());
    assert!(controller.handle_key(&KeyChord::plain("escape")));
    assert!(controller.context().is_none());
}
