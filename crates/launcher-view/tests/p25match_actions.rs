// @author kongweiguang

//! P25match 查询匹配组交互回归：不创建窗口，直接驱动 `LauncherController` 验证
//! 名称命中与内容动作分组、下组独立展示、跨组方向键/回车、Esc、输入为空与无结果，
//! 以及迟到响应期间选中保持/失效不误启动。宿主广播与插件执行由桌面后端隔离测试覆盖。

use runba_launcher_view::controller::{
    EmptyKind, GroupKind, KeyChord, LauncherController, LauncherOptions,
};
use runba_launcher_view::model::{
    InstantResult, ItemKind, ItemMenuAction, ItemSource, LauncherData, LauncherEvent, LauncherItem,
    PLUGIN_CENTER_SEARCH_ACTION_ID, SearchHit, SearchOutcome, plugin_center_search_action,
};
use runba_launcher_view::theme::ThemeKind;

/// 构造只包含查询结果的 800 宽暗色控制器，避免首页样例影响搜索断言。
fn controller() -> LauncherController {
    LauncherController::new(
        LauncherData::default(),
        LauncherOptions {
            theme: ThemeKind::Dark,
            width: 800.0,
            ..Default::default()
        },
    )
}

/// 构造测试用条目；图标统一使用已注册名称，控制器不加载任何外部资源。
fn item(id: &str, title: &str, kind: ItemKind, source: ItemSource) -> LauncherItem {
    LauncherItem::new(id, title, "file", kind, source)
}

/// 构造只给控制器消费的搜索结果；真实查询动作由宿主后端或独立桌面测试提供。
fn outcome(query: &str, results: Vec<LauncherItem>, matches: Vec<LauncherItem>) -> SearchOutcome {
    SearchOutcome {
        query: query.to_owned(),
        results: results.into_iter().map(SearchHit::new).collect(),
        matches,
        instant: None,
    }
}

/// 构造测试用的真实安装命令动作名称，模拟二维码插件暴露给下组的命令。
fn qr_action() -> LauncherItem {
    item(
        "plugin:runba.qrcode:generate",
        "生成二维码",
        ItemKind::Command,
        ItemSource::Plugin,
    )
}

/// 空输入保持首页，未回填空结果为等待态，空回包为无结果，Esc 逐层清空后隐藏窗口。
#[test]
fn empty_input_no_result_and_escape_restore_home() {
    let mut c = controller();
    assert_eq!(c.query(), "");
    assert!(c.build_groups().is_empty());
    assert_eq!(c.layout().empty_kind, Some(EmptyKind::HomeEmpty));
    assert_eq!(c.selected_key(), None);

    c.set_query_text("zzzz");
    let events = c.take_events();
    assert!(
        events
            .iter()
            .any(|event| matches!(event, LauncherEvent::QueryChanged { query } if query == "zzzz"))
    );
    assert!(c.awaiting_search());
    assert_eq!(c.layout().empty_kind, Some(EmptyKind::SearchPending));

    // 宿主真实回包没有任何名称结果和动作时保持原有“无结果”空态，不伪造入口。
    assert!(c.set_search_outcome(outcome("zzzz", Vec::new(), Vec::new())));
    assert!(c.build_groups().is_empty());
    assert_eq!(c.layout().empty_kind, Some(EmptyKind::NoResults));
    assert_eq!(c.selected_key(), None);
    assert!(!c.execute_selected());

    // 第一次 Esc 清空查询回首页，第二次 Esc 才请求隐藏窗口。
    c.take_events();
    assert!(c.handle_key(&KeyChord::plain("escape")));
    assert_eq!(c.query(), "");
    assert!(c.is_home_mode());
    assert!(c.data().search.is_none());
    assert!(
        c.take_events().iter().any(
            |event| matches!(event, LauncherEvent::QueryChanged { query } if query.is_empty())
        )
    );
    assert!(c.handle_key(&KeyChord::plain("escape")));
    assert!(
        c.take_events()
            .iter()
            .any(|event| matches!(event, LauncherEvent::HideRequested))
    );
}

/// 有名称结果时下组仍独立展示动作；无名称结果时只剩真实动作与插件中心入口。
#[test]
fn matches_group_is_independent_from_named_results() {
    let mut c = controller();
    let named_app = item(
        "app:wechat",
        "微信",
        ItemKind::Application,
        ItemSource::AppIndex,
    );
    let named_command = item(
        "plugin:demo:wxhelper",
        "微信助手",
        ItemKind::Command,
        ItemSource::Plugin,
    );

    c.set_query_text("wx");
    let _ = c.take_events();
    assert!(c.set_search_outcome(outcome(
        "wx",
        vec![named_app.clone(), named_app.clone(), named_command.clone(),],
        vec![qr_action(), qr_action(), plugin_center_search_action()],
    )));
    let groups = c.build_groups();
    assert_eq!(groups.len(), 2);
    assert_eq!(groups[0].kind, GroupKind::Results);
    assert_eq!(
        groups[0]
            .items
            .iter()
            .map(|entry| entry.item.id.as_str())
            .collect::<Vec<_>>(),
        vec!["app:wechat", "plugin:demo:wxhelper"],
        "上组包含应用和命令并按稳定 ID 去重"
    );
    assert_eq!(groups[1].kind, GroupKind::Matches);
    assert_eq!(
        groups[1]
            .items
            .iter()
            .map(|entry| entry.item.id.as_str())
            .collect::<Vec<_>>(),
        vec![
            "plugin:runba.qrcode:generate",
            PLUGIN_CENTER_SEARCH_ACTION_ID
        ],
        "下组独立包含真实动作与内置插件中心入口"
    );
    assert_eq!(c.selected_key(), Some("results:app:wechat"));

    // 无名称命中时仍然显示下组动作，且不落入“没有找到”空态。
    c.set_query_text("wxyz");
    let _ = c.take_events();
    assert!(c.set_search_outcome(outcome(
        "wxyz",
        Vec::new(),
        vec![qr_action(), plugin_center_search_action()],
    )));
    let groups = c.build_groups();
    assert_eq!(groups.len(), 1);
    assert_eq!(groups[0].kind, GroupKind::Matches);
    assert_eq!(groups[0].items.len(), 2);
    assert_eq!(c.layout().empty_kind, None);
    assert_eq!(
        c.selected_key(),
        Some("matches:plugin:runba.qrcode:generate")
    );

    // 空插件时只有内置接口：仍可回车，由宿主打开中心携带关键词，不是预装插件。
    c.set_query_text("普通文本");
    let _ = c.take_events();
    assert!(c.set_search_outcome(outcome(
        "普通文本",
        Vec::new(),
        vec![plugin_center_search_action()],
    )));
    let groups = c.build_groups();
    assert_eq!(groups.len(), 1);
    assert_eq!(groups[0].items[0].item.id, PLUGIN_CENTER_SEARCH_ACTION_ID);
    assert_eq!(
        c.selected_key(),
        Some("matches:builtin:plugin-center-search")
    );
    assert!(c.execute_selected());
    let events = c.take_events();
    assert!(events.iter().any(|event| matches!(
        event,
        LauncherEvent::Execute { item } if item.id == PLUGIN_CENTER_SEARCH_ACTION_ID
    )));
}

/// 方向键按几何位置跨组移动，回车只执行当前选中的下组动作，不误执行上组应用。
#[test]
fn arrow_keys_cross_groups_and_enter_executes_selected_action() {
    let mut c = controller();
    c.set_query_text("wx");
    let _ = c.take_events();
    assert!(c.set_search_outcome(outcome(
        "wx",
        vec![
            item(
                "app:wechat",
                "微信",
                ItemKind::Application,
                ItemSource::AppIndex,
            ),
            item(
                "plugin:demo:wxhelper",
                "微信助手",
                ItemKind::Command,
                ItemSource::Plugin,
            ),
        ],
        vec![qr_action(), plugin_center_search_action()],
    )));
    assert_eq!(c.selected_key(), Some("results:app:wechat"));

    assert!(c.handle_key(&KeyChord::plain("down")));
    assert_eq!(
        c.selected_key(),
        Some("matches:plugin:runba.qrcode:generate")
    );
    assert!(c.handle_key(&KeyChord::plain("right")));
    assert_eq!(
        c.selected_key(),
        Some("matches:builtin:plugin-center-search")
    );
    assert!(c.handle_key(&KeyChord::plain("enter")));
    let events = c.take_events();
    assert!(events.iter().any(|event| matches!(
        event,
        LauncherEvent::Execute { item } if item.id == PLUGIN_CENTER_SEARCH_ACTION_ID
    )));
    assert!(
        !events.iter().any(
            |event| matches!(event, LauncherEvent::Execute { item } if item.id == "app:wechat")
        ),
        "回车不得误执行上组应用"
    );

    // 向上跨组回到上组同一列的第二个条目，再向下回到下组同一列。
    assert!(c.handle_key(&KeyChord::plain("up")));
    assert_eq!(c.selected_key(), Some("results:plugin:demo:wxhelper"));
    assert!(c.handle_key(&KeyChord::plain("down")));
    assert_eq!(
        c.selected_key(),
        Some("matches:builtin:plugin-center-search")
    );
    // 选回真实二维码动作并执行，事件携带真实插件命令条目。
    c.select_key("matches:plugin:runba.qrcode:generate");
    assert!(c.execute_selected());
    let events = c.take_events();
    assert!(events.iter().any(|event| matches!(
        event,
        LauncherEvent::Execute { item } if item.id == "plugin:runba.qrcode:generate"
    )));
}

/// 有结果时未修饰四方向键始终二维导航且不改输入光标；Shift/Home/End、IME、菜单和别名编辑保留。
#[test]
fn plain_arrows_navigate_without_moving_caret_and_preserve_editing_exceptions() {
    let mut c = controller();
    c.set_query_text("wx");
    let _ = c.take_events();
    let results = vec![
        item(
            "app:wechat",
            "微信",
            ItemKind::Application,
            ItemSource::AppIndex,
        ),
        item(
            "app:wechat-work",
            "企业微信",
            ItemKind::Application,
            ItemSource::AppIndex,
        ),
        item(
            "app:wireless",
            "无线网络",
            ItemKind::Application,
            ItemSource::AppIndex,
        ),
        item(
            "app:wired",
            "网线网络",
            ItemKind::Application,
            ItemSource::AppIndex,
        ),
    ];
    assert!(c.set_search_outcome(outcome(
        "wx",
        results.clone(),
        vec![qr_action(), plugin_center_search_action()],
    )));
    assert_eq!(c.selected_key(), Some("results:app:wechat"));
    assert_eq!(c.text_caret(), 2);

    // 光标在末尾时，左右键同样导航结果而不是移动光标/文本。
    assert!(c.handle_key(&KeyChord::plain("right")));
    assert_eq!(c.selected_key(), Some("results:app:wechat-work"));
    assert_eq!(c.text_caret(), 2);
    assert!(c.handle_key(&KeyChord::plain("left")));
    assert_eq!(c.selected_key(), Some("results:app:wechat"));
    assert_eq!(c.text_caret(), 2);
    assert!(c.handle_key(&KeyChord::plain("down")));
    assert_eq!(
        c.selected_key(),
        Some("matches:plugin:runba.qrcode:generate")
    );
    assert_eq!(c.text_caret(), 2);
    assert!(c.handle_key(&KeyChord::plain("up")));
    assert_eq!(c.selected_key(), Some("results:app:wechat"));

    // Home 保留光标编辑，光标到开头后未修饰 Right 仍进入网格导航并保持光标位置。
    assert!(c.handle_key(&KeyChord::plain("home")));
    assert_eq!(c.text_caret(), 0);
    assert_eq!(c.selected_key(), Some("results:app:wechat"));
    assert!(c.handle_key(&KeyChord::plain("right")));
    assert_eq!(c.selected_key(), Some("results:app:wechat-work"));
    assert_eq!(c.text_caret(), 0);
    // Shift+Right 保持文本扩展选区，不移动网格选中。
    assert!(c.handle_key(&KeyChord::plain("right").shift()));
    assert_eq!(c.selected_key(), Some("results:app:wechat-work"));
    assert_eq!(c.text_selection(), 0..1);
    assert_eq!(c.text_caret(), 1);
    // End 回末尾；继续输入直接从当前光标更新查询（焦点未丢）。
    assert!(c.handle_key(&KeyChord::plain("end")));
    assert_eq!(c.text_caret(), 2);
    assert!(c.ime_replace_text(None, "x"));
    let _ = c.take_events();
    assert_eq!(c.query(), "wxx");
    assert_eq!(c.text_caret(), 3);

    // Ctrl+A 与带修饰方向键保持原有编辑/平台语义：Ctrl+Up 不移动网格选中。
    let mut c = controller();
    c.set_query_text("wx");
    let _ = c.take_events();
    assert!(c.set_search_outcome(outcome(
        "wx",
        results.clone(),
        vec![qr_action(), plugin_center_search_action()],
    )));
    let selected = c.selected_key().map(str::to_owned);
    assert!(!c.handle_key(&KeyChord::plain("up").ctrl()));
    assert_eq!(c.selected_key(), selected.as_deref());
    assert!(c.handle_key(&KeyChord::plain("a").ctrl()));
    assert_eq!(c.text_selection(), 0..2);
    assert_eq!(c.selected_key(), selected.as_deref());

    // 输入法组合期间方向键交还 IME，不移动网格或改写组合态。
    let mut c = controller();
    c.set_query_text("wx");
    let _ = c.take_events();
    assert!(c.set_search_outcome(outcome(
        "wx",
        results.clone(),
        vec![qr_action(), plugin_center_search_action()],
    )));
    let selected = c.selected_key().map(str::to_owned);
    assert!(c.ime_replace_and_mark(None, "ni", None));
    for key in ["up", "down", "left", "right"] {
        assert!(!c.handle_key(&KeyChord::plain(key)));
    }
    assert_eq!(c.selected_key(), selected.as_deref());
    assert!(c.is_composing());

    // 菜单打开时方向键只服务菜单，不改网格选中和输入光标。
    let mut c = controller();
    c.set_query_text("wx");
    let _ = c.take_events();
    assert!(c.set_search_outcome(outcome(
        "wx",
        results.clone(),
        vec![qr_action(), plugin_center_search_action()],
    )));
    assert!(c.open_brand_menu());
    let selected = c.selected_key().map(str::to_owned);
    let caret = c.text_caret();
    assert!(c.handle_key(&KeyChord::plain("down")));
    assert_eq!(c.brand_menu().map(|menu| menu.active), Some(1));
    assert_eq!(c.selected_key(), selected.as_deref());
    assert_eq!(c.text_caret(), caret);
    c.close_brand_menu();

    // 内联别名编辑器打开时方向键只移动别名输入光标，不动网格选中或主查询。
    assert!(c.open_alias_editor_for_selected());
    assert!(c.ime_replace_text(None, "abc"));
    assert_eq!(c.alias_input_caret(), Some(3));
    assert!(c.handle_key(&KeyChord::plain("left")));
    assert_eq!(c.alias_input_caret(), Some(2));
    assert_eq!(c.selected_key(), selected.as_deref());
    assert_eq!(c.query(), "wx");
    c.cancel_alias_editor();
}

/// 下组先到而名称搜索后到时，未手动导航必须随排名选首项；手动选择仍按稳定 ID 保留。
#[test]
fn unmodified_selection_follows_late_search_rank() {
    let mut c = controller();
    c.set_query_text("p17panel");
    c.take_events();
    assert!(c.set_search_outcome(outcome(
        "p17panel",
        vec![],
        vec![plugin_center_search_action()]
    )));
    assert_eq!(
        c.selected_key(),
        Some("matches:builtin:plugin-center-search")
    );
    let panel = item(
        "plugin:test:panel",
        "面板",
        ItemKind::Command,
        ItemSource::Plugin,
    );
    let result = outcome("p17panel", vec![panel], vec![plugin_center_search_action()]);
    assert!(c.set_search_outcome(result.clone()));
    assert_eq!(c.selected_key(), Some("results:plugin:test:panel"));
    assert!(!c.has_user_navigated());
    assert!(c.select_key("matches:builtin:plugin-center-search"));
    assert!(c.set_search_outcome(result));
    assert_eq!(
        c.selected_key(),
        Some("matches:builtin:plugin-center-search")
    );
}

/// 即时结果晚于下组动作到达时在用户未导航前提下提升为首选，回车发出 ExecuteInstant；
/// 用户已主动选择其他动作时迟到即时结果不得抢走选择。
#[test]
fn late_instant_result_is_promoted_only_without_user_navigation() {
    let open = item(
        "plugin:runba.code-helper:batch",
        "批量转换",
        ItemKind::Command,
        ItemSource::Plugin,
    );
    let instant = InstantResult {
        expression: "SGVsbG8=".to_owned(),
        result: "Hello".to_owned(),
        open: open.clone(),
    };
    let mut c = controller();
    c.set_query_text("SGVsbG8=");
    let _ = c.take_events();
    let mut with_instant = outcome(
        "SGVsbG8=",
        Vec::new(),
        vec![qr_action(), open.clone(), plugin_center_search_action()],
    );
    // 模拟后端 SearchFinished 先到：下组首项被自动选中（用户未导航）。
    assert!(c.set_search_outcome(with_instant.clone()));
    assert_eq!(
        c.selected_key(),
        Some("matches:plugin:runba.qrcode:generate")
    );
    // InstantFinished 稍后到达：提升即时结果行为首选，回车执行即时命令。
    with_instant.instant = Some(instant.clone());
    assert!(c.set_search_outcome(with_instant.clone()));
    assert_eq!(c.selected_key(), Some("instant:instant"));
    let _ = c.take_events();
    assert!(c.handle_key(&KeyChord::plain("enter")));
    let events = c.take_events();
    assert!(events.iter().any(|event| matches!(
        event,
        LauncherEvent::ExecuteInstant { expression, result, open }
            if expression == "SGVsbG8=" && result == "Hello" && open.id == "plugin:runba.code-helper:batch"
    )));
    // 用户已主动选择其他动作时，迟到即时结果不得抢走选择。
    let mut c = controller();
    c.set_query_text("SGVsbG8=");
    let _ = c.take_events();
    assert!(c.set_search_outcome(outcome(
        "SGVsbG8=",
        Vec::new(),
        vec![qr_action(), plugin_center_search_action()],
    )));
    c.click_select("matches:plugin:runba.qrcode:generate");
    with_instant.instant = Some(instant);
    assert!(c.set_search_outcome(with_instant));
    assert_eq!(
        c.selected_key(),
        Some("matches:plugin:runba.qrcode:generate")
    );
    let _ = c.take_events();
    assert!(c.handle_key(&KeyChord::plain("enter")));
    let events = c.take_events();
    assert!(events.iter().any(|event| matches!(
        event,
        LauncherEvent::Execute { item } if item.id == "plugin:runba.qrcode:generate"
    )));
    assert!(
        !events
            .iter()
            .any(|event| matches!(event, LauncherEvent::ExecuteInstant { .. }))
    );
}

/// 临时内置“插件中心搜一搜”不可固定、设别名或绑定独立快捷键；脏视图数据也不会复活。
#[test]
fn temporary_center_action_rejects_persistence_actions_and_cleans_dirty_data() {
    let mut c = controller();
    c.set_query_text("wx");
    let _ = c.take_events();
    assert!(c.set_search_outcome(outcome(
        "wx",
        Vec::new(),
        vec![qr_action(), plugin_center_search_action()],
    )));
    c.click_select("matches:builtin:plugin-center-search");
    assert!(c.open_item_menu_for_selected());
    let entries = c.item_menu_entries();
    let entry = |action: ItemMenuAction| {
        entries
            .iter()
            .find(|entry| entry.action == action)
            .expect("菜单项存在")
    };
    assert!(entry(ItemMenuAction::Open).enabled);
    assert!(!entry(ItemMenuAction::TogglePin).enabled);
    assert!(!entry(ItemMenuAction::SetAlias).enabled);
    assert!(!entry(ItemMenuAction::SetShortcut).enabled);
    let pin_index = entries
        .iter()
        .position(|entry| entry.action == ItemMenuAction::TogglePin)
        .expect("固定项位置");
    assert!(!c.item_menu_click(pin_index));
    c.close_item_menu();
    let _ = c.take_events();
    assert!(c.handle_key(&KeyChord::plain("d").ctrl()));
    assert!(c.take_events().is_empty(), "Ctrl+D 不得发出固定事件");
    assert!(c.data().pinned.is_empty());
    assert!(!c.open_alias_editor_for_selected());
    assert!(c.handle_key(&KeyChord::plain("k").ctrl()));
    assert!(c.action_menu().is_some());
    c.close_item_menu();

    // 旧版本脏数据带有内置入口的固定/最近/别名时，载入即清理且保留正常条目。
    let normal = item(
        "app:wechat",
        "微信",
        ItemKind::Application,
        ItemSource::AppIndex,
    );
    let data = LauncherData {
        pinned: vec![plugin_center_search_action(), normal.clone()],
        recent: vec![plugin_center_search_action(), normal.clone()],
        aliases: [
            (PLUGIN_CENTER_SEARCH_ACTION_ID.to_owned(), "bad".to_owned()),
            ("app:wechat".to_owned(), "wx".to_owned()),
        ]
        .into_iter()
        .collect(),
        ..Default::default()
    };
    let c = LauncherController::new(data, LauncherOptions::default());
    assert!(
        c.data()
            .pinned
            .iter()
            .all(|entry| entry.id != PLUGIN_CENTER_SEARCH_ACTION_ID)
    );
    assert!(
        c.data()
            .recent
            .iter()
            .all(|entry| entry.id != PLUGIN_CENTER_SEARCH_ACTION_ID)
    );
    assert!(
        !c.data()
            .aliases
            .contains_key(PLUGIN_CENTER_SEARCH_ACTION_ID)
    );
    assert!(c.data().aliases.contains_key("app:wechat"));
    assert_eq!(c.data().pinned.len(), 1);
    assert_eq!(c.data().recent.len(), 1);
}

/// 即时行固定 UI 键可能承载不同插件，目标变化后不得凭相同键把回车交给另一个插件。
#[test]
fn changed_instant_target_stays_unselected_through_followup_updates() {
    let mut c = controller();
    c.set_query_text("SGVsbG8=");
    c.take_events();
    let mut a = outcome("SGVsbG8=", vec![], vec![plugin_center_search_action()]);
    let first = item("plugin:a:view", "A", ItemKind::Command, ItemSource::Plugin);
    a.instant = Some(InstantResult {
        expression: "SGVsbG8=".into(),
        result: "Hello".into(),
        open: first,
    });
    assert!(c.set_search_outcome(a.clone()));
    assert_eq!(c.selected_key(), Some("instant:instant"));
    let mut b = a.clone();
    b.instant.as_mut().unwrap().open.id = "plugin:b:view".into();
    assert!(c.set_search_outcome(b.clone()));
    assert_eq!(c.selected_key(), None);
    c.set_data(c.data().clone());
    assert!(c.set_search_outcome(a));
    assert_eq!(c.selected_key(), None);
    assert!(!c.execute_selected());
    assert!(c.take_events().is_empty());
    assert!(c.handle_key(&KeyChord::plain("down")));
    assert_eq!(c.selected_key(), Some("instant:instant"));
    assert!(c.execute_selected());
    assert!(c.take_events().iter().any(
        |e| matches!(e, LauncherEvent::ExecuteInstant { open, .. } if open.id == "plugin:a:view")
    ));
}

/// 同一查询的迟到结果按稳定 ID 保持选中；主动导航后目标消失清空选择且回车不误执行。
#[test]
fn late_same_query_results_keep_selection_and_never_execute_disappeared_target() {
    let mut c = controller();
    c.set_query_text("wx");
    let _ = c.take_events();
    let base_results = vec![
        item(
            "app:wechat",
            "微信",
            ItemKind::Application,
            ItemSource::AppIndex,
        ),
        item(
            "plugin:demo:wxhelper",
            "微信助手",
            ItemKind::Command,
            ItemSource::Plugin,
        ),
    ];
    assert!(c.set_search_outcome(outcome(
        "wx",
        base_results.clone(),
        vec![qr_action(), plugin_center_search_action()],
    )));
    // 右键菜单通过 select_key 选择目标，也必须标记为用户操作。
    assert!(c.select_key("matches:builtin:plugin-center-search"));
    c.take_events();
    assert!(c.has_user_navigated());

    // 迟到结果重排上组但下组同一动作仍在：保持该动作选中，不抢回上组首项。
    let mut reordered = base_results.clone();
    reordered.reverse();
    assert!(c.set_search_outcome(outcome(
        "wx",
        reordered,
        vec![plugin_center_search_action(), qr_action()],
    )));
    assert_eq!(
        c.selected_key(),
        Some("matches:builtin:plugin-center-search")
    );

    // 迟到结果移除当前动作（例如宿主重载后已失效）：用户已主动导航，选择清空且回车无动作。
    assert!(c.set_search_outcome(outcome("wx", base_results, vec![qr_action()])));
    assert_eq!(c.selected_key(), None);
    assert!(!c.execute_selected());
    assert!(c.take_events().is_empty());

    // 连续 Data/搜索回填与列数变化不能把失效选择重置为首项，重新出现也不自动复活。
    c.set_data(c.data().clone());
    assert!(c.set_search_outcome(outcome(
        "wx",
        Vec::new(),
        vec![qr_action(), plugin_center_search_action()]
    )));
    c.set_width(680.0);
    assert_eq!(c.selected_key(), None);
    assert!(!c.execute_selected());
    assert!(c.handle_key(&KeyChord::plain("down")));
    assert!(c.selected_key().is_some());

    // 旧查询回复被查询文本校验拒绝；新查询未回填前不保留旧选择。
    c.set_query_text("new");
    let _ = c.take_events();
    assert!(!c.set_search_outcome(outcome(
        "wx",
        Vec::new(),
        vec![plugin_center_search_action()],
    )));
    assert!(c.awaiting_search());
    assert_eq!(c.selected_key(), None);
    assert!(c.set_search_outcome(outcome(
        "new",
        Vec::new(),
        vec![plugin_center_search_action()],
    )));
    assert_eq!(
        c.selected_key(),
        Some("matches:builtin:plugin-center-search")
    );
}
