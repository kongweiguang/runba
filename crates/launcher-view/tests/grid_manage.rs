// @author kongweiguang

//! P25g 网格交互回归：固定项拖动/键盘重排、“全部”管理栏与 Ctrl+K 内联别名。
//!
//! 只驱动纯状态机，不创建窗口或访问系统剪贴板；覆盖稳定 ID、去重、别名冲突恢复、
//! 搜索与粘贴令牌保持，以及管理栏几何与动作。真实私有桌面链路由 p10_acceptance 验证。

use std::collections::BTreeMap;

use runba_launcher_view::controller::{
    GroupKind, KeyChord, LauncherController, LauncherOptions, PinnedManageAction,
};
use runba_launcher_view::model::{
    ActionFeedback, FeedbackAction, FeedbackKind, LauncherContext, LauncherEvent, SearchHit,
    SearchOutcome,
};
use runba_launcher_view::sample::{sample_data, sample_item, sample_search};
use runba_launcher_view::theme::ThemeKind;

/// 构造 800 宽暗色首页控制器，固定项与最近项来自同一组稳定样例。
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

/// 固定项拖动重排使用稳定 ID，去重且保持选中与事件顺序一致。
#[test]
fn pinned_drag_reorder_uses_stable_ids_and_dedupes() {
    let mut data = sample_data();
    let first = data.pinned[0].clone();
    let second = data.pinned[1].clone();
    // 宿主脏数据重复同一稳定 ID 时只保留首次出现，不能在网格中产生重复格。
    data.pinned.insert(2, second.clone());
    let mut controller = LauncherController::new(
        data,
        LauncherOptions {
            theme: ThemeKind::Dark,
            width: 800.0,
            ..Default::default()
        },
    );
    assert_eq!(controller.data().pinned.len(), 10);
    assert!(controller.select_key(&format!("pinned:{}", first.id)));
    controller.take_events();
    assert!(controller.reorder_pinned_drag(&first.id, &second.id));
    assert_eq!(controller.data().pinned[0].id, second.id);
    assert_eq!(controller.data().pinned[1].id, first.id);
    assert_eq!(controller.data().pinned.len(), 10);
    assert_eq!(
        controller.selected_key(),
        Some(format!("pinned:{}", first.id).as_str())
    );
    let events = controller.take_events();
    let ordered = events
        .iter()
        .find_map(|event| match event {
            LauncherEvent::ReorderPinned { ordered_ids } => Some(ordered_ids.clone()),
            _ => None,
        })
        .expect("拖动应发出 ReorderPinned");
    assert_eq!(ordered.len(), 10);
    let mut unique = ordered.clone();
    unique.sort();
    unique.dedup();
    assert_eq!(unique.len(), ordered.len(), "固定顺序不得有重复 ID");
    assert_eq!(ordered[0], second.id);
    assert_eq!(ordered[1], first.id);
    // 拖回自身或不存在 ID 不改变状态也不发事件。
    assert!(!controller.reorder_pinned_drag(&first.id, &first.id));
    assert!(!controller.reorder_pinned_drag("missing", &second.id));
    assert!(controller.take_events().is_empty());
}

/// 固定项支持 Alt+方向键与 Ctrl/⌘+Shift+方向键调整，收起态限制在当前可见行。
#[test]
fn pinned_keyboard_reorder_respects_collapsed_limit_and_expansion() {
    let mut controller = home();
    assert!(controller.select_key("pinned:builtin:market"));
    controller.take_events();
    assert!(controller.handle_key(&KeyChord::plain("right").alt()));
    assert_eq!(controller.data().pinned[0].id, "app:screenshot");
    assert_eq!(controller.data().pinned[1].id, "builtin:market");
    assert!(controller.take_events().iter().any(|event| matches!(
        event,
        LauncherEvent::ReorderPinned { ordered_ids }
            if ordered_ids.len() == 10
                && ordered_ids[0] == "app:screenshot"
                && ordered_ids[1] == "builtin:market"
    )));
    controller.toggle_group(GroupKind::Pinned);
    assert!(controller.expanded_pinned());
    // 选中项 market 现位于索引 1，Ctrl+Shift+左移回到首位；已在首位时不再产生重排。
    assert!(controller.handle_key(&KeyChord::plain("left").ctrl().shift()));
    assert_eq!(controller.data().pinned[0].id, "builtin:market");
    assert_eq!(controller.data().pinned[1].id, "app:screenshot");
    assert!(controller.handle_key(&KeyChord::plain("left").ctrl().shift()));
    assert_eq!(controller.data().pinned[0].id, "builtin:market");
    // 展开“全部”后允许向下跨行移动到下一行再回到原位。
    assert!(controller.handle_key(&KeyChord::plain("down").alt()));
    assert_eq!(controller.data().pinned[8].id, "builtin:market");
    assert!(controller.handle_key(&KeyChord::plain("up").alt()));
    assert_eq!(controller.data().pinned[0].id, "builtin:market");
    // 收起态只显示一行 8 项：第 8 项继续右移应被限制在可见行内且不发事件。
    controller.toggle_group(GroupKind::Pinned);
    let last_visible = controller.data().pinned[7].id.clone();
    assert!(controller.select_key(&format!("pinned:{last_visible}")));
    let order_before = controller
        .data()
        .pinned
        .iter()
        .map(|item| item.id.clone())
        .collect::<Vec<_>>();
    controller.take_events();
    assert!(controller.handle_key(&KeyChord::plain("right").alt()));
    assert_eq!(
        controller
            .data()
            .pinned
            .iter()
            .map(|item| item.id.clone())
            .collect::<Vec<_>>(),
        order_before
    );
    assert!(controller.take_events().is_empty());
    // 非固定项上的 Alt+方向键仍按原方向键行为导航，不误发重排事件。
    assert!(controller.select_key("recent:app:zed"));
    controller.take_events();
    assert!(controller.handle_key(&KeyChord::plain("right").alt()));
    assert!(controller.take_events().is_empty());
}

/// “全部”管理栏列出完整固定项管理动作，坐标位于头部且动作可重排、打开别名、请求快捷键与取消固定。
#[test]
fn pinned_manage_bar_covers_sort_alias_shortcut_and_unpin() {
    let mut controller = home();
    assert!(controller.toggle_group(GroupKind::Pinned));
    assert!(controller.expanded_pinned());
    assert_eq!(controller.selected_key(), Some("pinned:builtin:market"));
    let buttons = controller.pinned_manage_buttons();
    assert_eq!(buttons.len(), 7);
    assert_eq!(
        buttons.iter().map(|b| b.action).collect::<Vec<_>>(),
        vec![
            PinnedManageAction::MoveUp,
            PinnedManageAction::MoveDown,
            PinnedManageAction::MoveLeft,
            PinnedManageAction::MoveRight,
            PinnedManageAction::SetAlias,
            PinnedManageAction::SetShortcut,
            PinnedManageAction::Unpin,
        ]
    );
    assert!(!buttons[0].enabled, "首项不能上移");
    assert!(buttons[1].enabled, "首项可下移一行");
    assert!(!buttons[2].enabled, "首项不能左移");
    assert!(buttons[3].enabled, "首项可右移");
    for pair in buttons.windows(2) {
        assert!(pair[0].rect.right() <= pair[1].rect.x + 0.01);
        assert!((pair[0].rect.y - pair[1].rect.y).abs() < 0.01);
    }
    assert!(buttons[0].rect.x >= 22.0);
    assert!(buttons[6].rect.right() <= 778.0);

    controller.take_events();
    assert!(controller.activate_pinned_manage(PinnedManageAction::MoveRight));
    assert_eq!(controller.data().pinned[0].id, "app:screenshot");
    assert_eq!(controller.data().pinned[1].id, "builtin:market");
    assert!(controller.take_events().iter().any(|event| matches!(
        event,
        LauncherEvent::ReorderPinned { ordered_ids } if ordered_ids[0] == "app:screenshot"
    )));
    assert!(controller.activate_pinned_manage(PinnedManageAction::MoveLeft));
    assert_eq!(controller.data().pinned[0].id, "builtin:market");

    assert!(controller.activate_pinned_manage(PinnedManageAction::SetAlias));
    let editor = controller
        .alias_editor()
        .expect("管理栏应打开内联别名编辑器");
    assert_eq!(editor.item_id, "builtin:market");
    assert!(editor.rect_within_window(800.0));
    controller.cancel_alias_editor();

    controller.take_events();
    assert!(controller.activate_pinned_manage(PinnedManageAction::SetShortcut));
    assert!(controller.take_events().iter().any(|event| matches!(
        event,
        LauncherEvent::ShortcutRequested { item_id } if item_id == "builtin:market"
    )));
    assert!(controller.activate_pinned_manage(PinnedManageAction::Unpin));
    assert!(controller.take_events().iter().any(|event| matches!(
        event,
        LauncherEvent::PinChanged { item, pinned: false } if item.id == "builtin:market"
    )));
    assert!(
        !controller
            .data()
            .pinned
            .iter()
            .any(|item| item.id == "builtin:market")
    );
    assert_eq!(controller.data().pinned.len(), 9);
}

/// Ctrl+K 菜单进入别名编辑：冲突保留草稿与旧别名，恢复后提交才持久化并更新显示高亮。
#[test]
fn ctrl_k_alias_inline_conflict_recovery_and_highlight() {
    let mut data = sample_data();
    let mut aliases = BTreeMap::new();
    aliases.insert("app:zed".to_owned(), "demo".to_owned());
    aliases.insert("app:vscode".to_owned(), "code".to_owned());
    data.aliases = aliases;
    let mut controller = LauncherController::new(
        data,
        LauncherOptions {
            theme: ThemeKind::Dark,
            width: 800.0,
            ..Default::default()
        },
    );
    assert!(controller.select_key("recent:app:zed"));
    assert!(controller.open_item_menu_for_selected());
    let entries = controller.item_menu_entries();
    let alias_index = entries
        .iter()
        .position(|entry| entry.action == runba_launcher_view::ItemMenuAction::SetAlias)
        .expect("Ctrl+K 菜单应包含设置别名");
    controller.take_events();
    assert!(controller.item_menu_click(alias_index));
    assert_eq!(
        controller
            .alias_editor()
            .and_then(|e| e.original_alias.clone()),
        Some("demo".to_owned())
    );
    assert_eq!(controller.selected_key(), Some("recent:app:zed"));
    // 初始选区全选，输入冲突别名替换草稿；确认冲突时旧别名与事件均不变化。
    assert!(controller.ime_replace_text(None, "CODE"));
    assert_eq!(controller.alias_input_text(), Some("CODE"));
    assert!(!controller.submit_alias_editor());
    let editor = controller.alias_editor().expect("冲突后应留在编辑器恢复");
    assert!(
        editor
            .error
            .as_deref()
            .is_some_and(|error| error.contains("已被"))
    );
    assert_eq!(controller.alias_input_text(), Some("CODE"));
    assert_eq!(controller.alias_for("app:zed"), Some("demo"));
    assert!(controller.take_events().is_empty());
    // Ctrl+A 重新全选并改成合法别名，冲突提示清除后提交成功。
    assert!(controller.handle_key(&KeyChord::plain("a").ctrl()));
    assert!(controller.ime_replace_text(None, "demo2"));
    assert!(
        controller
            .alias_editor()
            .is_some_and(|editor| editor.error.is_none())
    );
    assert!(controller.submit_alias_editor());
    assert!(controller.alias_editor().is_none());
    assert_eq!(controller.alias_for("app:zed"), Some("demo2"));
    assert_eq!(controller.selected_key(), Some("recent:app:zed"));
    assert!(controller.take_events().iter().any(|event| matches!(
        event,
        LauncherEvent::SetAlias { item_id, alias }
            if item_id == "app:zed" && alias.as_deref() == Some("demo2")
    )));

    // 当前查询立即按最新别名显示与高亮，且不改变查询与选中。
    controller.set_query_text("de");
    let item = sample_item("app:zed").expect("样例 zed");
    controller.set_search_outcome(SearchOutcome {
        query: "de".to_owned(),
        results: vec![SearchHit::new(item)],
        matches: Vec::new(),
        instant: None,
    });
    let groups = controller.build_groups();
    let rendered = &groups[0].items[0];
    assert_eq!(rendered.alias.as_deref(), Some("demo2"));
    assert_eq!(rendered.alias_highlights.len(), 1);
    assert_eq!(rendered.alias_highlights[0].start, 0);
    assert_eq!(rendered.alias_highlights[0].length, 2);
    assert_eq!(controller.query(), "de");

    // 清空编辑器内容提交表示清除别名，仍保留查询与选中。
    assert!(controller.open_alias_editor("app:zed"));
    assert!(controller.ime_replace_text(None, ""));
    assert!(controller.submit_alias_editor());
    assert_eq!(controller.alias_for("app:zed"), None);
    assert_eq!(controller.query(), "de");
    assert!(controller.take_events().iter().any(|event| matches!(
        event,
        LauncherEvent::SetAlias { item_id, alias } if item_id == "app:zed" && alias.is_none()
    )));
}

/// Ctrl+K 在已有搜索查询中进入别名编辑：查询、搜索结果与选中保持，提交只改别名。
#[test]
fn ctrl_k_alias_inline_keeps_active_search_and_selection() {
    let mut controller = home();
    controller.set_query_text("k");
    assert!(controller.set_search_outcome(sample_search("k")));
    let selected_before = controller.selected_key().map(str::to_owned);
    assert!(selected_before.is_some());
    controller.take_events();
    assert!(controller.handle_key(&KeyChord::plain("k").ctrl()));
    let entries = controller.item_menu_entries();
    let alias_index = entries
        .iter()
        .position(|entry| entry.action == runba_launcher_view::ItemMenuAction::SetAlias)
        .expect("搜索选中项也能设置别名");
    assert!(controller.item_menu_click(alias_index));
    assert!(controller.alias_editor().is_some());
    assert_eq!(controller.query(), "k");
    assert!(controller.data().search.is_some());
    assert_eq!(controller.selected_key(), selected_before.as_deref());
    let item_id = controller
        .alias_editor()
        .map(|editor| editor.item_id.clone())
        .expect("编辑器目标");
    assert!(controller.ime_replace_text(None, "searchalias"));
    assert!(controller.submit_alias_editor());
    assert_eq!(controller.alias_for(&item_id), Some("searchalias"));
    assert_eq!(controller.query(), "k");
    assert_eq!(controller.selected_key(), selected_before.as_deref());
    assert!(controller.take_events().iter().any(|event| matches!(
        event,
        LauncherEvent::SetAlias { item_id: id, alias } if id == &item_id && alias.as_deref() == Some("searchalias")
    )));
}

/// 内联别名输入走独立缓冲：不改写搜索、不取消待粘贴令牌，取消与提交后令牌仍可接受回填。
#[test]
fn alias_editor_preserves_query_focus_and_paste_token() {
    let mut controller = home();
    controller.set_query_text("k");
    assert!(controller.set_search_outcome(sample_search("k")));
    controller.take_events();
    assert!(controller.handle_key(&KeyChord::plain("v").ctrl()));
    let token = controller.pending_paste_token().expect("待粘贴令牌");
    // 工具栏/直接入口打开不经过 handle_key，应保留待粘贴令牌。
    assert!(controller.open_alias_editor_for_selected());
    assert_eq!(controller.pending_paste_token(), Some(token));
    assert!(controller.ime_replace_text(None, "alias-only"));
    assert_eq!(controller.query(), "k");
    assert_eq!(controller.alias_input_text(), Some("alias-only"));
    assert_eq!(controller.pending_paste_token(), Some(token));
    assert!(controller.handle_key(&KeyChord::plain("escape")));
    assert!(controller.alias_editor().is_none());
    assert_eq!(controller.query(), "k");
    assert_eq!(controller.pending_paste_token(), Some(token));
    assert!(controller.accept_paste_success(
        token,
        LauncherContext::from_text("完整保留"),
        ActionFeedback {
            kind: FeedbackKind::Success,
            title: "已处理输入".to_owned(),
            detail: None,
            action: Some(FeedbackAction::UndoPaste),
        }
    ));
    assert_eq!(controller.query(), "");
    assert!(controller.context().is_some());
}

/// 别名编辑器的小助手：仅测试中检查浮层矩形不越出窗口，便于真实窗口点击验证。
trait AliasEditorTestExt {
    fn rect_within_window(&self, width: f32) -> bool;
}

impl AliasEditorTestExt for runba_launcher_view::controller::AliasEditorState {
    /// 检查浮层左右与上下边距均落在声明的窗口宽度内。
    fn rect_within_window(&self, width: f32) -> bool {
        let rect = self.placement;
        rect.left >= 0.0 && rect.left + rect.width <= width && rect.top >= 0.0
    }
}
