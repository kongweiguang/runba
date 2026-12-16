// @author kongweiguang

//! 启动器纯状态机测试：不创建窗口、不启动 GPUI，覆盖真实窗口验收不易穷举的边界。
//!
//! 这里直接驱动公开的 `LauncherController`、`KeyChord` 与样例数据，验证列数断点、
//! 跨组与末行导航、迟到结果、IME/文本编辑、菜单禁用项与定位、固定上限和滚动几何。

use runba_launcher_view::controller::{
    EmptyKind, GroupKind, KeyChord, LauncherController, LauncherOptions, MoveDirection,
};
use runba_launcher_view::model::{
    BrandMenuAction, ContextKind, LauncherContext, LauncherEvent, LauncherItem, SearchHit,
    SearchOutcome, TextHighlight,
};
use runba_launcher_view::sample::{
    BROKEN_ITEM_ID, BROKEN_REASON, sample_context_matches, sample_data, sample_first_run_data,
    sample_item, sample_search,
};
use runba_launcher_view::theme::{MIN_WINDOW_HEIGHT, NOTICE_GAP, ThemeKind};

/// 800 宽暗色日常首页控制器。
fn home(width: f32) -> LauncherController {
    LauncherController::new(
        sample_data(),
        LauncherOptions {
            theme: ThemeKind::Dark,
            width,
            ..Default::default()
        },
    )
}

/// 输入一段查询并模拟宿主按样例回填结果，返回产生的事件。
fn search(controller: &mut LauncherController, query: &str) -> Vec<LauncherEvent> {
    controller.set_query_text(query);
    if !query.trim().is_empty() {
        assert!(controller.set_search_outcome(sample_search(query)));
    }
    controller.take_events()
}

/// 群组键列表；方便断言可见条目与总数。
fn keys(controller: &LauncherController, index: usize) -> Vec<String> {
    controller
        .build_groups()
        .get(index)
        .map(|group| group.items.iter().map(|item| item.key.clone()).collect())
        .unwrap_or_default()
}

/// 方向键实体。
fn key(key: &str) -> KeyChord {
    KeyChord::plain(key)
}

/// ctrl+键实体。
fn ctrl(key: &str) -> KeyChord {
    KeyChord::plain(key).ctrl()
}

/// 八列缩为六列后，手动选择失去可见目标时保持空态，避免回退到另一个应用。
#[test]
fn width_change_reflows_groups_and_reconciles_selection() {
    let mut controller = home(800.0);
    let groups = controller.build_groups();
    assert_eq!(groups.len(), 2);
    assert_eq!(groups[0].kind, GroupKind::Recent);
    assert_eq!(groups[0].items.len(), 16);
    assert_eq!(groups[0].total, 26);
    assert_eq!(
        groups[0].action.as_ref().map(|a| a.label.as_str()),
        Some("展开（26）")
    );
    assert_eq!(groups[1].items.len(), 8);
    assert_eq!(
        groups[1].action.as_ref().map(|a| a.label.as_str()),
        Some("全部")
    );
    assert_eq!(controller.selected_key(), Some("recent:app:zed"));

    // 手动选中八列的第 16 项；缩到六列后目标不可见，必须清空而不是自动选中另一应用。
    for _ in 0..7 {
        assert!(controller.move_selection(MoveDirection::Right));
    }
    assert!(controller.move_selection(MoveDirection::Down));
    assert_eq!(controller.selected_key(), Some("recent:app:dev-settings"));
    assert!(controller.set_width(680.0));
    assert_eq!(controller.columns(), 6);
    let groups = controller.build_groups();
    assert_eq!(groups[0].items.len(), 12);
    assert_eq!(
        groups[0].action.as_ref().map(|a| a.label.as_str()),
        Some("展开（26）")
    );
    assert_eq!(groups[1].items.len(), 6);
    assert_eq!(controller.selected_key(), None);
    assert!(
        !controller.execute_selected(),
        "目标消失后回车不得启动其他应用"
    );

    // 展开后目标重现也不能自动恢复；用户再次导航才能重新选中。
    let collapsed = controller.layout();
    controller.toggle_group(GroupKind::Recent);
    assert_eq!(keys(&controller, 0).len(), 26);
    assert_eq!(controller.selected_key(), None);
    assert!(controller.move_selection(MoveDirection::Down));
    assert_eq!(controller.selected_key(), Some("recent:app:zed"));
    // 内容超过可用视口时窗口按最大高度封顶并只滚动内容区。
    let layout = controller.layout();
    let max_window_height = LauncherOptions::default().max_window_height;
    assert_eq!(layout.columns, 6);
    assert!(layout.content_height > collapsed.content_height);
    assert!(layout.content_height > layout.viewport_height + 1.0);
    assert!((layout.height - max_window_height).abs() < 0.5);
    assert!((layout.viewport_height - (max_window_height - layout.viewport_y)).abs() < 0.5);
    let max_scroll = layout.content_height - layout.viewport_height;
    assert!(layout.scroll_top <= max_scroll + 0.01);

    // 宽度回到 800：8 列、最近两行 16 项容量恢复。
    assert!(controller.set_width(800.0));
    assert_eq!(controller.columns(), 8);
    let groups = controller.build_groups();
    assert_eq!(groups[0].items.len(), 26, "展开状态跨宽度变化保持");
}

/// 首次启动无历史时显示“开始使用/系统工具”，空数据时显示首页空态，不冒充结果。
#[test]
fn first_run_and_home_empty_groups() {
    let controller = LauncherController::new(sample_first_run_data(), LauncherOptions::default());
    let groups = controller.build_groups();
    assert_eq!(groups.len(), 2);
    assert_eq!(groups[0].kind, GroupKind::First);
    assert_eq!(groups[0].title, "开始使用");
    assert_eq!(groups[0].subtitle, Some("推荐入口"));
    assert_eq!(groups[0].items.len(), 8);
    assert_eq!(groups[1].kind, GroupKind::Tools);
    assert_eq!(groups[1].items.len(), 6);
    assert_eq!(controller.selected_key(), Some("first:builtin:market"));
    let layout = controller.layout();
    assert!(layout.first_note);
    assert_eq!(layout.empty_kind, None);

    let mut compact = LauncherController::new(
        sample_first_run_data(),
        LauncherOptions {
            width: 680.0,
            ..Default::default()
        },
    );
    let groups = compact.build_groups();
    assert_eq!(groups[0].items.len(), 6);
    assert_eq!(
        groups[0].action.as_ref().map(|a| a.label.as_str()),
        Some("展开（8）")
    );
    assert!(compact.toggle_group(GroupKind::First));
    assert_eq!(keys(&compact, 0).len(), 8);

    let empty = LauncherController::new(
        runba_launcher_view::LauncherData::default(),
        LauncherOptions::default(),
    );
    assert!(empty.build_groups().is_empty());
    assert_eq!(empty.layout().empty_kind, Some(EmptyKind::HomeEmpty));
    assert_eq!(empty.selected_key(), None);
}

/// 方向键按几何矩形移动：跨行、跨组保持列，末行不足落最近格；鼠标点击会标记已导航。
#[test]
fn keyboard_navigation_across_groups_and_partial_last_row() {
    let mut controller = home(800.0);
    assert_eq!(controller.selected_key(), Some("recent:app:zed"));
    // 右 1 → kerminal，下 1 → row1 col1 = cockpit，再下 → 固定组 col1 = screenshot。
    assert!(controller.move_selection(MoveDirection::Right));
    assert_eq!(controller.selected_key(), Some("recent:app:kerminal"));
    assert!(controller.move_selection(MoveDirection::Down));
    assert_eq!(controller.selected_key(), Some("recent:app:cockpit"));
    assert!(controller.move_selection(MoveDirection::Down));
    assert_eq!(controller.selected_key(), Some("pinned:app:screenshot"));
    assert!(controller.move_selection(MoveDirection::Up));
    assert_eq!(controller.selected_key(), Some("recent:app:cockpit"));
    // 左移一列到首格 zed；首列左移没有同排目标，保持不动；首行上移保持不动。
    assert!(controller.move_selection(MoveDirection::Up));
    assert_eq!(controller.selected_key(), Some("recent:app:kerminal"));
    assert!(controller.move_selection(MoveDirection::Left));
    assert_eq!(controller.selected_key(), Some("recent:app:zed"));
    assert!(!controller.move_selection(MoveDirection::Left));
    assert_eq!(controller.selected_key(), Some("recent:app:zed"));
    assert!(!controller.move_selection(MoveDirection::Up));

    // 6 列展开最近使用：末行只有 2 项，从固定组 col0 上移到末行 col0，再右移到末行第 2 项，
    // 再下移跨组到固定组 col1。
    let mut compact = home(680.0);
    compact.toggle_group(GroupKind::Recent);
    compact.select_key("pinned:builtin:market");
    assert!(compact.move_selection(MoveDirection::Up));
    assert_eq!(compact.selected_key(), Some("recent:builtin:docs"));
    assert!(compact.move_selection(MoveDirection::Right));
    assert_eq!(compact.selected_key(), Some("recent:builtin:projects"));
    assert!(compact.move_selection(MoveDirection::Down));
    assert_eq!(compact.selected_key(), Some("pinned:app:screenshot"));
    // 末行只有 2 项时，从固定组 col3 向上应落到末行最接近的有效格（col1 projects）。
    compact.select_key("pinned:plugin:runba.calculator:calc");
    assert!(compact.move_selection(MoveDirection::Up));
    assert_eq!(compact.selected_key(), Some("recent:builtin:projects"));
}

/// 同一查询的默认选择跟随最新排名，手动导航后的选择才绑定目标，失效时不得误启动。
#[test]
fn search_pending_late_results_and_stale_query() {
    let mut controller = home(800.0);
    controller.set_query_text("k");
    let _ = controller.take_events();
    assert!(controller.awaiting_search());
    assert!(controller.build_groups().is_empty());
    assert_eq!(
        controller.layout().empty_kind,
        Some(EmptyKind::SearchPending)
    );
    assert_eq!(controller.selected_key(), None);
    // 旧查询回复被拒绝且不污染当前状态。
    assert!(!controller.set_search_outcome(SearchOutcome::empty("old")));
    assert!(controller.awaiting_search());

    assert!(controller.set_search_outcome(sample_search("k")));
    assert!(!controller.awaiting_search());
    assert_eq!(controller.selected_key(), Some("results:app:kerminal"));
    let groups = controller.build_groups();
    assert_eq!(groups[0].total, 19);
    assert_eq!(groups[0].items.len(), 16);
    assert_eq!(groups[1].items.len(), 4);
    let control = groups[0]
        .items
        .iter()
        .find(|item| item.item.title == "控制面板")
        .expect("控制面板应在 k 结果中");
    assert_eq!(control.highlights, vec![TextHighlight::new(0, 1)]);

    // 原首项仍可见，但用户没有导航，迟到结果应提升新的首项。
    let mut reordered = sample_search("k");
    if let Some(position) = reordered
        .results
        .iter()
        .position(|hit| hit.item.id == "app:kerminal")
    {
        let hit = reordered.results.remove(position);
        reordered.results.insert(2, hit);
    }
    assert_eq!(reordered.results[2].item.id, "app:kerminal");
    assert!(controller.set_search_outcome(reordered.clone()));
    assert!(!controller.has_user_navigated());
    assert_eq!(controller.selected_key(), Some("results:app:krita"));
    reordered
        .results
        .retain(|hit| hit.item.id != "app:kerminal");
    assert!(controller.set_search_outcome(reordered.clone()));
    assert_eq!(controller.selected_key(), Some("results:app:krita"));

    // 主动导航到 kimi 后，迟到结果移除 kimi：选择清空，回车不执行；下一次方向键重新选中首项。
    controller.select_key("results:app:kimi");
    controller.click_select("results:app:kimi");
    assert!(controller.has_user_navigated());
    let mut removed = sample_search("k");
    removed.results.retain(|hit| hit.item.id != "app:kimi");
    assert!(controller.set_search_outcome(removed));
    assert_eq!(controller.selected_key(), None);
    let _ = controller.take_events();
    assert!(!controller.execute_selected());
    assert!(
        controller.take_events().is_empty(),
        "无选择时回车不得产生执行事件"
    );
    assert!(controller.move_selection(MoveDirection::Right));
    assert_eq!(controller.selected_key(), Some("results:app:kerminal"));

    // 新查询到来时旧搜索与选中清空，等待新结果。
    controller.set_query_text("k2");
    let _ = controller.take_events();
    assert!(controller.selected_key().is_none());
    assert!(controller.awaiting_search());
}

/// 空搜索结果给出明确空态；清空查询恢复离开首页前的选中项与展开重置。
#[test]
fn no_result_and_home_selection_restore() {
    let mut controller = home(800.0);
    // 在首页移动到 vscode 并展开最近使用，确认首页选择被记住。
    controller.move_selection(MoveDirection::Right);
    controller.move_selection(MoveDirection::Right);
    assert_eq!(controller.selected_key(), Some("recent:app:vscode"));
    controller.toggle_group(GroupKind::Recent);
    assert!(controller.expanded_recent());
    let events = search(&mut controller, "zzzz");
    assert!(
        events
            .iter()
            .any(|event| matches!(event, LauncherEvent::QueryChanged { query } if query == "zzzz"))
    );
    assert!(controller.build_groups().is_empty());
    let layout = controller.layout();
    assert_eq!(layout.empty_kind, Some(EmptyKind::NoResults));
    assert_eq!(controller.selected_key(), None);
    assert!(layout.content_height <= layout.viewport_height + 0.01);
    assert!(
        (layout.height - (layout.viewport_y + layout.viewport_height).max(MIN_WINDOW_HEIGHT)).abs()
            < 0.01
    );

    // Esc 清空查询：回到首页、恢复 vscode、搜索展开重置，但首页的最近展开状态保留。
    assert!(controller.handle_key(&key("escape")));
    let _ = controller.take_events();
    assert_eq!(controller.query(), "");
    assert!(controller.is_home_mode());
    assert_eq!(controller.selected_key(), Some("recent:app:vscode"));
    assert!(controller.expanded_recent());
    assert!(!controller.expanded_search());
    assert_eq!(controller.layout().scroll_top, 0.0);
    // 空首页 Esc 发 HideRequested。
    assert!(controller.handle_key(&key("escape")));
    assert!(
        controller
            .take_events()
            .iter()
            .any(|event| matches!(event, LauncherEvent::HideRequested))
    );
}

/// 即时结果作为首项整行呈现，回车发出 ExecuteInstant；结果超出两行可展开/收起。
#[test]
fn instant_result_and_search_expansion() {
    let mut controller = home(800.0);
    let events = search(&mut controller, "123*456");
    assert!(
        events
            .iter()
            .any(|event| matches!(event, LauncherEvent::QueryChanged { .. }))
    );
    let groups = controller.build_groups();
    assert_eq!(groups[0].kind, GroupKind::Instant);
    assert_eq!(groups[0].items[0].key, "instant:instant");
    assert_eq!(groups[1].kind, GroupKind::Matches);
    assert!(groups[1].items.len() >= 4);
    assert!(
        groups[1]
            .items
            .iter()
            .any(|item| item.item.id == "plugin:runba.calculator:calc")
    );
    assert!(
        groups[1]
            .items
            .iter()
            .any(|item| item.item.id == "plugin:runba.market:search")
    );
    assert_eq!(controller.selected_key(), Some("instant:instant"));
    assert!(controller.execute_selected());
    let events = controller.take_events();
    assert!(events.iter().any(|event| matches!(
        event,
        LauncherEvent::ExecuteInstant { expression, result, open }
            if expression == "123*456" && result == "56088" && open.id == "plugin:runba.calculator:calc"
    )));

    controller.set_query_text("k");
    let _ = controller.take_events();
    controller.set_search_outcome(sample_search("k"));
    assert_eq!(keys(&controller, 0).len(), 16);
    assert!(controller.toggle_group(GroupKind::Results));
    assert_eq!(keys(&controller, 0).len(), 19);
    assert_eq!(controller.selected_key(), Some("results:app:kerminal"));
    assert!(controller.toggle_group(GroupKind::Results));
    assert_eq!(keys(&controller, 0).len(), 16);
}

/// 上下文模式：设置后清空查询与选中，宿主回填命令后选首项；输入字符自动移除上下文。
#[test]
fn context_mode_and_typing_transition() {
    let mut controller = home(800.0);
    controller.move_selection(MoveDirection::Right);
    controller.move_selection(MoveDirection::Right);
    assert_eq!(controller.selected_key(), Some("recent:app:vscode"));
    let context = LauncherContext::from_text("{\"a\":1}");
    assert_eq!(context.kind, ContextKind::Json);
    controller.set_context(context.clone());
    let events = controller.take_events();
    assert!(
        events
            .iter()
            .any(|event| matches!(event, LauncherEvent::ContextChanged { context: Some(_) }))
    );
    assert_eq!(controller.query(), "");
    assert_eq!(controller.selected_key(), None);
    assert_eq!(controller.layout().chips_height, 38.0);
    // 未回填匹配前是上下文空态，回填后选中首项。
    assert_eq!(
        controller.layout().empty_kind,
        Some(EmptyKind::NoContextMatch)
    );
    controller.set_context_matches(sample_context_matches(&context));
    let groups = controller.build_groups();
    assert_eq!(groups.len(), 1);
    assert_eq!(groups[0].kind, GroupKind::Context);
    assert_eq!(groups[0].title, "可处理此内容");
    assert_eq!(
        controller.selected_key(),
        Some("context:plugin:runba.calculator:calc")
    );
    assert!(
        groups[0]
            .items
            .iter()
            .any(|item| item.item.id == "plugin:runba.market:search")
    );

    // 直接键入字符：上下文被移除，转入查询模式并发出 ContextChanged(None)+QueryChanged。
    assert!(controller.ime_replace_text(None, "a"));
    let events = controller.take_events();
    assert!(
        events
            .iter()
            .any(|event| matches!(event, LauncherEvent::ContextChanged { context: None }))
    );
    assert!(
        events
            .iter()
            .any(|event| matches!(event, LauncherEvent::QueryChanged { query } if query == "a"))
    );
    assert_eq!(controller.query(), "a");
    assert!(controller.context().is_none());
    assert_eq!(controller.layout().chips_height, 0.0);
    // 清空查询恢复首页记住的选中项。
    controller.clear_input();
    let _ = controller.take_events();
    assert_eq!(controller.selected_key(), Some("recent:app:vscode"));

    // 再设置上下文并显式清除。
    controller.set_context(LauncherContext::json("[]"));
    let _ = controller.take_events();
    controller.clear_context();
    assert!(controller.context().is_none());
    assert!(
        controller
            .take_events()
            .iter()
            .any(|event| matches!(event, LauncherEvent::ContextChanged { context: None }))
    );
    assert_eq!(controller.selected_key(), Some("recent:app:vscode"));
}

/// 输入法组合、提交、取消、预编辑文本替换与选区/文本编辑边界。
#[test]
fn ime_composition_commit_and_text_editing() {
    let mut controller = home(800.0);
    let _ = controller.take_events();
    // 开始组合：显示预编辑文本但不发 QueryChanged。
    assert!(controller.ime_replace_and_mark(None, "kong", None));
    assert_eq!(controller.query(), "kong");
    assert!(controller.is_composing());
    assert_eq!(controller.ime_marked_range(), Some(0..4));
    assert_eq!(controller.ime_selected_range(), 4..4);
    assert!(controller.take_events().is_empty());
    // 组合期间 Esc、方向键、回车都不触发启动器动作。
    for raw in [
        "escape",
        "enter",
        "up",
        "down",
        "left",
        "right",
        "backspace",
    ] {
        assert!(!controller.handle_key(&key(raw)), "{raw} 应交给输入法");
    }
    assert_eq!(controller.query(), "kong");
    assert!(controller.take_events().is_empty());
    // 扩展组合文本：替换旧组合区而不是追加。
    controller.ime_replace_and_mark(None, "kongzhi", None);
    assert_eq!(controller.query(), "kongzhi");
    assert_eq!(controller.ime_marked_range(), Some(0..7));
    assert_eq!(controller.ime_text_length(), 7);
    let (text, adjusted) = controller.ime_text_for_range(0..4);
    assert_eq!(text, "kong");
    assert_eq!(adjusted, 0..4);
    // 提交：组合区替换为“控制”，触发查询并恢复非组合态。
    assert!(controller.ime_replace_text(None, "控制"));
    assert!(!controller.is_composing());
    assert_eq!(controller.query(), "控制");
    assert_eq!(controller.ime_text_length(), 2);
    let events = controller.take_events();
    assert!(
        events
            .iter()
            .any(|event| matches!(event, LauncherEvent::QueryChanged { query } if query == "控制"))
    );
    controller.set_search_outcome(sample_search("控制"));
    assert_eq!(controller.selected_key(), Some("results:app:control"));

    // 取消组合：移除预编辑文本，回到原查询。
    controller.clear_input();
    let _ = controller.take_events();
    controller.ime_replace_and_mark(None, "ni", None);
    let outcome = controller.ime_replace_and_mark(None, "", None);
    assert!(outcome);
    assert_eq!(controller.query(), "");
    assert!(!controller.is_composing());
    assert_eq!(controller.selected_key(), Some("recent:app:zed"));

    // 菜单打开期间输入法/文本提交被忽略，不会改写查询。
    controller.open_brand_menu();
    assert!(!controller.ime_replace_text(None, "x"));
    assert!(!controller.ime_replace_and_mark(None, "kong", None));
    assert_eq!(controller.query(), "");
    controller.close_brand_menu();
}

/// UTF-16 索引、中文/表情字符边界、退格/删除、选区与全选替换。
#[test]
fn unicode_text_field_boundaries_and_selection() {
    let mut controller = home(800.0);
    assert!(controller.ime_replace_text(None, "Zed😀测试"));
    // UTF-16：Zed=3，😀=2，测=1，试=1 共 7。
    assert_eq!(controller.ime_text_length(), 7);
    let range = controller.ime_selected_range();
    assert_eq!(range, 7..7);
    // 退格删除最后一个“试”。
    assert!(controller.handle_key(&key("backspace")));
    let _ = controller.take_events();
    assert_eq!(controller.query(), "Zed😀测");
    // 退格删除多字节“测”不切坏 UTF-8。
    assert!(controller.handle_key(&key("backspace")));
    let _ = controller.take_events();
    assert_eq!(controller.query(), "Zed😀");
    // Home 到开头，Delete 删除 'Z'；End 回末尾。
    assert!(controller.handle_key(&key("home")));
    assert!(controller.handle_key(&key("delete")));
    let _ = controller.take_events();
    assert_eq!(controller.query(), "ed😀");
    assert!(controller.handle_key(&key("end")));
    // Shift+Home 选中全部，再输入替换。
    assert!(controller.handle_key(&key("home").shift()));
    assert!(controller.ime_replace_text(None, "ok"));
    let _ = controller.take_events();
    assert_eq!(controller.query(), "ok");
    // 结果存在时未修饰四方向键始终二维导航，不移动输入光标。
    controller.clear_input();
    let _ = controller.take_events();
    controller.set_query_text("k");
    let _ = controller.take_events();
    controller.set_search_outcome(sample_search("k"));
    assert_eq!(controller.selected_key(), Some("results:app:kerminal"));
    assert_eq!(controller.text_caret(), 1);
    assert!(controller.handle_key(&key("left")));
    assert_eq!(controller.selected_key(), Some("results:app:kerminal"));
    assert_eq!(controller.text_caret(), 1);
    assert!(controller.handle_key(&key("right")));
    assert_eq!(controller.selected_key(), Some("results:app:krita"));
    assert_eq!(controller.text_caret(), 1);
    assert_eq!(controller.query(), "k");
    // 上下跨行导航同样不改光标；Home 仍只移动输入光标。
    assert!(controller.handle_key(&key("down")));
    assert_ne!(controller.selected_key(), Some("results:app:krita"));
    assert_eq!(controller.text_caret(), 1);
    assert!(controller.handle_key(&key("home")));
    assert_eq!(controller.text_caret(), 0);
    let selected_after_home = controller.selected_key().map(str::to_owned);
    // 光标在中间时未修饰 Right 仍导航网格，光标保持 0。
    assert!(controller.handle_key(&key("right")));
    assert_ne!(controller.selected_key(), selected_after_home.as_deref());
    assert_eq!(controller.text_caret(), 0);
    // Shift+Right 保留文本选区编辑，不改网格选中。
    let selected_before_shift = controller.selected_key().map(str::to_owned);
    assert!(controller.handle_key(&key("right").shift()));
    assert_eq!(controller.selected_key(), selected_before_shift.as_deref());
    assert_eq!(controller.text_selection(), 0..1);
    // End 回末尾；继续输入直接更新查询，输入框焦点与光标位置保留。
    assert!(controller.handle_key(&key("end")));
    assert!(controller.ime_replace_text(None, "x"));
    let _ = controller.take_events();
    assert_eq!(controller.query(), "kx");
    // 全选替换会重置查询并重新等待搜索。
    assert!(controller.handle_key(&ctrl("a")));
    assert!(controller.ime_replace_text(None, "控制台"));
    let _ = controller.take_events();
    assert_eq!(controller.query(), "控制台");
    assert!(controller.awaiting_search());
    // 替换单个已有字符（显式 UTF-16 范围 0..1 为“控”）。
    assert!(controller.ime_replace_text(Some(0..1), "K"));
    let _ = controller.take_events();
    assert_eq!(controller.query(), "K制台");
    // 换行与控制字符清洗为空格，保持单行。
    let all = controller.ime_text_length();
    assert!(controller.ime_replace_text(Some(0..all), "a\nb\tc"));
    let _ = controller.take_events();
    assert_eq!(controller.query(), "a b c");
}

/// 当前项操作菜单：禁用项跳过、快捷键/固定/定位/移除最近与复制文本目标正确。
#[test]
fn item_menu_actions_and_disabled_entries() {
    let mut controller = home(800.0);
    // zed：应用、有路径、在最近、未固定 → 全部可用。
    controller.click_select("recent:app:zed");
    assert!(controller.open_item_menu_for_selected());
    let entries = controller.item_menu_entries();
    let labels: Vec<&str> = entries.iter().map(|entry| entry.label.as_str()).collect();
    assert_eq!(
        labels,
        vec![
            "打开",
            "复制路径",
            "固定到首页",
            "设置别名…",
            "设置独立快捷键…",
            "在文件夹中显示",
            "从最近使用中移除"
        ]
    );
    assert!(entries.iter().all(|entry| entry.enabled));
    assert!(controller.item_menu_move(1));
    assert!(controller.item_menu_move(1));
    assert_eq!(controller.action_menu().map(|menu| menu.active), Some(2));
    assert!(controller.item_menu_move(-2));
    assert_eq!(controller.action_menu().map(|menu| menu.active), Some(0));
    let _ = controller.take_events();
    assert!(controller.item_menu_activate_active());
    let events = controller.take_events();
    assert!(
        events
            .iter()
            .any(|event| matches!(event, LauncherEvent::Execute { item } if item.id == "app:zed"))
    );
    assert!(controller.action_menu().is_none());

    // 不在最近使用的条目（固定组里的下载）：移除最近禁用；向下移动应跳过它并循环回首项。
    controller.select_key("pinned:builtin:downloads");
    assert!(controller.open_item_menu_for_selected());
    let entries = controller.item_menu_entries();
    assert_eq!(entries.len(), 7);
    assert!(!entries[6].enabled, "不在最近使用应禁用移除");
    assert!(controller.item_menu_move(-1));
    assert_eq!(
        controller.action_menu().map(|menu| menu.active),
        Some(5),
        "应跳过禁用的最后一项"
    );
    // 向下循环回首项。
    assert!(controller.item_menu_move(1));
    assert_eq!(controller.action_menu().map(|menu| menu.active), Some(0));
    assert!(!controller.item_menu_click(6));
    controller.close_item_menu();

    // 插件命令：复制插件 ID、隐藏“在文件夹中显示”禁用；执行 TogglePin 并裁剪效果。
    controller.set_query_text("k");
    let _ = controller.take_events();
    controller.set_search_outcome(sample_search("k"));
    controller.select_key("matches:plugin:runba.calculator:calc");
    assert!(controller.open_item_menu_for_selected());
    let entries = controller.item_menu_entries();
    assert_eq!(entries[1].label, "复制插件 ID");
    assert!(entries[1].enabled);
    assert_eq!(entries[3].label, "设置别名…");
    assert!(!entries[5].enabled);
    assert!(controller.item_menu_click(1));
    let events = controller.take_events();
    assert!(events.iter().any(|event| matches!(
        event,
        LauncherEvent::CopyText { text, label }
            if text == "runba.calculator" && label == "插件 ID 已复制"
    )));

    // 无 target 的条目：复制路径/定位禁用，向下应跳到“固定到首页”。
    let custom = LauncherItem::new(
        "builtin:naked",
        "无目标条目",
        "file",
        runba_launcher_view::ItemKind::Custom,
        runba_launcher_view::ItemSource::Builtin,
    );
    let mut data = sample_data();
    data.recent.insert(0, custom.clone());
    controller.set_data(data);
    controller.clear_input();
    let _ = controller.take_events();
    controller.select_key(&format!("recent:{}", custom.id));
    assert!(controller.open_item_menu_for_selected());
    let entries = controller.item_menu_entries();
    assert!(!entries[1].enabled && !entries[5].enabled);
    assert!(controller.item_menu_move(1));
    assert_eq!(controller.action_menu().map(|menu| menu.active), Some(2));
    assert!(controller.item_menu_click(2));
    let events = controller.take_events();
    assert!(events.iter().any(|event| matches!(event, LauncherEvent::PinChanged { item, pinned } if item.id == "builtin:naked" && *pinned)));
    assert!(
        controller
            .data()
            .pinned
            .iter()
            .any(|item| item.id == "builtin:naked")
    );
}

/// 操作菜单在任何可见条目上都不得遮挡选中格，且必须完全落在窗口边距内。
#[test]
fn item_menu_avoids_selected_item_rect() {
    let mut controller = home(800.0);
    assert!(controller.toggle_group(GroupKind::Recent));
    let keys: Vec<String> = controller
        .visible_items()
        .into_iter()
        .map(|item| item.key)
        .collect();
    assert!(!keys.is_empty());
    for key in &keys {
        assert!(controller.open_item_menu_at(key), "应能打开 {key}");
        let menu = controller.action_menu().expect("菜单已打开").clone();
        let anchor = controller
            .layout()
            .item_window_rect(key)
            .expect("选中格几何");
        let placement = menu.placement;
        let overlap_x =
            (placement.left + placement.width).min(anchor.right()) - placement.left.max(anchor.x);
        let overlap_y =
            (placement.top + placement.height).min(anchor.bottom()) - placement.top.max(anchor.y);
        assert!(
            overlap_x <= 0.01 || overlap_y <= 0.01,
            "菜单遮挡 {key}: menu={placement:?} anchor={anchor:?}"
        );
        assert!(placement.left >= 11.99 && placement.top >= 11.99);
        assert!(placement.left + placement.width <= 800.0 - 12.0 + 0.01);
        assert!(placement.top + placement.height <= controller.layout().height - 12.0 + 0.01);
        controller.close_item_menu();
    }
    // 680 宽六列与滚动后的首屏仍保持同样约束。
    let mut compact = home(680.0);
    compact.scroll_by(160.0);
    let keys: Vec<String> = compact
        .visible_items()
        .into_iter()
        .map(|item| item.key)
        .collect();
    for key in keys.iter().take(12) {
        if compact.open_item_menu_at(key) {
            let placement = compact.action_menu().expect("菜单已打开").placement;
            let anchor = compact.layout().item_window_rect(key).expect("选中格几何");
            let overlap_x = (placement.left + placement.width).min(anchor.right())
                - placement.left.max(anchor.x);
            let overlap_y = (placement.top + placement.height).min(anchor.bottom())
                - placement.top.max(anchor.y);
            assert!(
                overlap_x <= 0.01 || overlap_y <= 0.01,
                "六列菜单遮挡 {key}: menu={placement:?} anchor={anchor:?}"
            );
            compact.close_item_menu();
        }
    }
}

/// 按 UTF-8 字符边界放置光标并能在中间位置插入文本，非法字节夹到前一边界。
#[test]
fn text_caret_placement_handles_cjk_boundaries() {
    let mut controller = home(800.0);
    controller.set_query_text("控制面板ab");
    let _ = controller.take_events();
    assert!(controller.set_text_caret(3, false));
    assert_eq!(controller.text_caret(), 3);
    assert!(controller.ime_replace_text(None, "X"));
    assert_eq!(controller.query(), "控X制面板ab");
    let _ = controller.take_events();
    let end = controller.query().len();
    assert!(controller.set_text_caret(end, false));
    // 字节 5 位于“制”的 UTF-8 编码中间，必须夹到前一个字符边界（4）。
    assert!(controller.set_text_caret(5, false));
    assert_eq!(controller.text_caret(), 4);
    assert!(controller.text_selection().is_empty());
    assert!(controller.ime_replace_text(None, "Y"));
    assert_eq!(controller.query(), "控XY制面板ab");
}

/// 固定上限 24 项、副本清除高亮、Ctrl+D 切换与事件一致。
#[test]
fn pin_cap_highlight_strip_and_ctrl_d() {
    let mut controller = home(800.0);
    controller.move_selection(MoveDirection::Right);
    controller.move_selection(MoveDirection::Right);
    assert_eq!(controller.selected_key(), Some("recent:app:vscode"));
    let _ = controller.take_events();
    assert!(controller.handle_key(&ctrl("d")));
    let events = controller.take_events();
    assert!(events.iter().any(|event| matches!(event, LauncherEvent::PinChanged { item, pinned } if item.id == "app:vscode" && *pinned)));
    assert_eq!(controller.data().pinned.len(), 11);
    assert_eq!(controller.build_groups()[1].total, 11);
    assert!(controller.handle_key(&ctrl("d")));
    let events = controller.take_events();
    assert!(events.iter().any(|event| matches!(event, LauncherEvent::PinChanged { item, pinned } if item.id == "app:vscode" && !*pinned)));
    assert_eq!(controller.data().pinned.len(), 10);

    // 搜索结果的命中高亮不得带入固定副本。
    controller.set_query_text("k");
    let _ = controller.take_events();
    controller.set_search_outcome(sample_search("k"));
    controller.select_key("results:app:krita");
    assert!(controller.toggle_pinned_selected());
    let pinned_krita = controller
        .data()
        .pinned
        .iter()
        .find(|item| item.id == "app:krita")
        .expect("krita 已固定");
    assert!(pinned_krita.highlights.is_empty());
    let _ = controller.take_events();

    // 加满 24 项后再固定新项，挤掉最早的一项。
    let mut data = sample_data();
    data.pinned = (0..24)
        .map(|index| {
            LauncherItem::new(
                format!("user:pin-{index}"),
                format!("固定项 {index}"),
                "file",
                runba_launcher_view::ItemKind::Custom,
                runba_launcher_view::ItemSource::User,
            )
        })
        .collect();
    controller.set_data(data);
    controller.clear_input();
    let _ = controller.take_events();
    let extra = sample_item("builtin:translate").expect("翻译样例");
    assert!(controller.toggle_pinned_item(&extra));
    assert_eq!(controller.data().pinned.len(), 24);
    assert!(
        !controller
            .data()
            .pinned
            .iter()
            .any(|item| item.id == "user:pin-0")
    );
    assert!(
        controller
            .data()
            .pinned
            .iter()
            .any(|item| item.id == "builtin:translate")
    );
}

/// 品牌菜单：非阻塞动作、更新点、位置夹紧与键盘/鼠标导航。
#[test]
fn brand_menu_entries_actions_and_placement() {
    let mut controller = home(680.0);
    assert!(!controller.overlay_open());
    assert!(controller.open_brand_menu());
    assert!(controller.overlay_open());
    let entries = controller.brand_menu_entries();
    let labels: Vec<&str> = entries.iter().map(|entry| entry.label.as_str()).collect();
    assert_eq!(
        labels,
        vec![
            "插件中心",
            "设置",
            "检查更新",
            "固定窗口",
            "隐藏窗口",
            "退出 Runba"
        ]
    );
    assert_eq!(entries[2].shortcut, None);
    assert!(!entries[2].dot);
    assert_eq!(entries[2].action, BrandMenuAction::CheckUpdates);
    assert!(entries[2].enabled);
    assert_eq!(entries[3].action, BrandMenuAction::ToggleWindowPin);
    assert!(!entries[3].dot);
    assert!(!entries[3].separator_before);
    assert!(entries[4].separator_before);
    assert_eq!(entries[4].shortcut.as_deref(), Some("Alt+Space"));
    let placement = controller.brand_menu_placement();
    assert_eq!(placement.left, 680.0 - 16.0 - 238.0);
    assert_eq!(placement.top, 60.0);
    assert_eq!(placement.width, 238.0);
    assert_eq!(placement.height, 6.0 * 2.0 + 24.0 + 6.0 * 34.0 + 11.0);
    // 菜单打开时按键被菜单消费：Down→设置，Enter→OpenSettings。
    assert!(controller.handle_key(&key("down")));
    assert_eq!(controller.brand_menu().map(|menu| menu.active), Some(1));
    assert!(controller.handle_key(&key("enter")));
    let events = controller.take_events();
    assert!(
        events
            .iter()
            .any(|event| matches!(event, LauncherEvent::OpenSettings))
    );
    assert!(controller.brand_menu().is_none());
    assert_eq!(controller.selected_key(), Some("recent:app:zed"));
    // 更新提示点与状态切换：未检查不标最新，仅 Available 显示点，不可用/失败清空旧点。
    use runba_launcher_view::UpdateCheckState;
    controller.set_update_check_state(UpdateCheckState::Available);
    let entries = controller.brand_menu_entries();
    assert!(entries[2].dot);
    assert!(entries[2].shortcut.is_none());
    controller.set_update_check_state(UpdateCheckState::Checking);
    let checking = controller.brand_menu_entries();
    assert!(!checking[2].dot);
    assert!(!checking[2].enabled);
    assert_eq!(checking[2].shortcut.as_deref(), Some("检查中…"));
    controller.open_brand_menu();
    assert!(!controller.brand_menu_click(2));
    controller.close_brand_menu();
    controller.set_update_check_state(UpdateCheckState::Unavailable);
    let unavailable = controller.brand_menu_entries();
    assert!(!unavailable[2].dot);
    assert!(unavailable[2].enabled);
    assert_eq!(unavailable[2].shortcut.as_deref(), Some("不可用"));
    controller.set_update_check_state(UpdateCheckState::Failed);
    assert_eq!(
        controller.brand_menu_entries()[2].shortcut.as_deref(),
        Some("失败")
    );
    controller.set_update_available(true);
    assert!(controller.update_available());
    controller.set_update_available(false);
    assert!(!controller.update_available());
    assert_eq!(
        controller.brand_menu_entries()[2].shortcut.as_deref(),
        Some("最新")
    );
    // 鼠标点击固定/隐藏/退出分别发出对应事件；固定态本地即时切换并可由宿主回推。
    controller.open_brand_menu();
    assert!(controller.brand_menu_click(3));
    assert!(
        controller
            .take_events()
            .iter()
            .any(|event| matches!(event, LauncherEvent::WindowPinChanged { pinned: true }))
    );
    assert!(controller.window_pinned());
    assert_eq!(controller.brand_menu_entries()[3].label, "取消固定窗口");
    assert!(controller.set_window_pinned(false));
    controller.open_brand_menu();
    assert!(controller.brand_menu_click(5));
    assert!(
        controller
            .take_events()
            .iter()
            .any(|event| matches!(event, LauncherEvent::QuitRequested))
    );
    controller.open_brand_menu();
    assert!(controller.brand_menu_click(4));
    assert!(
        controller
            .take_events()
            .iter()
            .any(|event| matches!(event, LauncherEvent::HideRequested))
    );
    controller.open_brand_menu();
    assert!(controller.overlay_open());
    assert!(controller.handle_key(&key("escape")));
    assert!(controller.brand_menu().is_none());
    assert!(!controller.overlay_open());
    // 菜单打开时普通按键/文本被吞掉，不改变查询。
    controller.open_brand_menu();
    assert!(controller.handle_key(&key("x")));
    assert!(!controller.ime_replace_text(None, "x"));
    assert_eq!(controller.query(), "");
    controller.close_brand_menu();
}

/// 操作菜单位置按条目锚定并夹紧在窗口内，不越出左右边界。
#[test]
fn item_menu_placement_is_clamped_within_window() {
    let mut controller = home(800.0);
    // 左上首格：菜单不会越出左边界或上边界。
    assert!(controller.open_item_menu_at("recent:app:zed"));
    let menu = controller.action_menu().expect("菜单已打开").clone();
    assert!(menu.placement.left >= 12.0);
    assert!(menu.placement.top >= 12.0);
    assert!(menu.placement.left + menu.placement.width <= 800.0 - 12.0 + 0.01);
    assert!(menu.placement.top + menu.placement.height <= controller.layout().height - 12.0 + 0.01);
    assert_eq!(menu.placement.width, 248.0);
    assert_eq!(menu.placement.height, 6.0 * 2.0 + 24.0 + 7.0 * 33.0);
    controller.close_item_menu();
    // 最右列固定组条目：右边夹紧，纵向按需翻转/夹紧。
    controller.toggle_group(GroupKind::Pinned);
    assert!(controller.open_item_menu_at("pinned:plugin:runba.code-helper:convert"));
    let menu = controller.action_menu().expect("菜单已打开").clone();
    assert!(menu.placement.left + menu.placement.width <= 800.0 - 12.0 + 0.01);
    assert!(menu.placement.left >= 12.0);
    assert!(menu.placement.top >= 12.0);
    assert!(menu.placement.top + menu.placement.height <= controller.layout().height - 12.0 + 0.01);
    // 不存在的键不打开菜单。
    assert!(!controller.open_item_menu_at("recent:missing"));
}

/// 滚动：只滚内容区、夹紧上下界、选中项始终滚入可视区。
#[test]
fn scroll_clamps_and_keeps_selection_visible() {
    let mut controller = home(680.0);
    controller.toggle_group(GroupKind::Recent);
    let layout = controller.layout();
    let max_window_height = LauncherOptions::default().max_window_height;
    assert!(layout.content_height > layout.viewport_height + 1.0);
    assert!((layout.height - max_window_height).abs() < 0.5);
    let max_scroll = layout.content_height - layout.viewport_height;
    assert!(!controller.scroll_by(-10.0));
    assert_eq!(controller.scroll_top(), 0.0);
    assert!(controller.scroll_by(500.0));
    assert!((controller.scroll_top() - max_scroll).abs() < 0.01);
    assert!(!controller.scroll_by(50.0));
    assert!(controller.scroll_by(-500.0));
    assert_eq!(controller.scroll_top(), 0.0);
    // 选择底部固定组条目（在 6 列展开内容里位于视口下方）自动把内容滚动到可见范围以内。
    assert!(controller.select_key("pinned:plugin:runba.calculator:calc"));
    let layout = controller.layout();
    assert!(layout.scroll_top > 0.0);
    let rect = layout
        .item_rect("pinned:plugin:runba.calculator:calc")
        .expect("固定项可见");
    assert!(rect.bottom() <= layout.scroll_top + layout.viewport_height + 0.1);
    assert!(rect.y >= layout.scroll_top - 0.1);
    // 选中首行条目后最小幅度滚回，让首格重新进入视口（不强制跳回顶部）。
    assert!(controller.select_key("recent:app:zed"));
    let layout = controller.layout();
    let rect = layout.item_rect("recent:app:zed").expect("zed 可见");
    assert!(rect.y >= layout.scroll_top - 0.1);
    assert!(rect.bottom() <= layout.scroll_top + layout.viewport_height + 0.1);
    assert!(layout.scroll_top < max_scroll);
}

/// 重扫仅处理失败项，不能代替用户选择其他应用。连续回填和回车都应保留空选择。
#[test]
fn rescan_and_background_removal_require_fresh_navigation() {
    let mut background = home(800.0);
    assert!(background.select_key("recent:app:v2rayn"));
    let mut data = background.data().clone();
    data.recent.retain(|item| item.id != BROKEN_ITEM_ID);
    background.set_data(data.clone());
    assert_eq!(background.selected_key(), None);
    assert!(!background.execute_selected());

    let mut rescan = home(800.0);
    for direction in ["down", "right", "right", "right"] {
        assert!(rescan.handle_key(&key(direction)));
    }
    assert_eq!(rescan.selected_key(), Some("recent:app:v2rayn"));
    rescan.show_launch_error(BROKEN_ITEM_ID, BROKEN_REASON);
    rescan.rescan_after_failure();
    assert!(rescan.has_user_navigated());
    assert!(matches!(
        rescan.take_events().as_slice(),
        [LauncherEvent::RescanRequested { failed_item_id: Some(id) }] if id == BROKEN_ITEM_ID
    ));
    for _ in 0..2 {
        rescan.set_data(data.clone());
        assert_eq!(rescan.selected_key(), None);
        assert!(rescan.handle_key(&key("enter")));
        assert!(rescan.take_events().is_empty());
        assert_eq!(rescan.selected_key(), None);
    }
    assert!(rescan.handle_key(&key("right")));
    assert_eq!(rescan.selected_key(), Some("recent:app:zed"));
    assert!(rescan.handle_key(&key("enter")));
    assert!(matches!(
        rescan.take_events().as_slice(),
        [LauncherEvent::Execute { item }] if item.id == "app:zed"
    ));
}

/// 启动失败提示高度、重试/重新扫描/诊断事件与清除后的布局恢复。
#[test]
fn launch_error_notice_and_recovery_events() {
    let mut controller = home(800.0);
    let base_height = controller.layout().height;
    controller.show_launch_error(BROKEN_ITEM_ID, BROKEN_REASON);
    let layout = controller.layout();
    let notice = layout.notice.expect("错误提示卡存在");
    assert!(notice.height > 0.0);
    assert_eq!(layout.height, base_height + notice.height + NOTICE_GAP);
    assert_eq!(
        controller.launch_error().map(|error| error.title.as_str()),
        Some("v2rayN.exe - 快捷方式")
    );
    controller.retry_launch();
    let events = controller.take_events();
    assert!(events.iter().any(
        |event| matches!(event, LauncherEvent::RetryLaunch { item_id } if item_id == BROKEN_ITEM_ID)
    ));
    controller.diagnose();
    assert!(controller.take_events().iter().any(|event| matches!(event, LauncherEvent::Diagnose { item_id: Some(id) } if id == BROKEN_ITEM_ID)));
    controller.rescan_after_failure();
    assert!(controller.launch_error().is_none());
    assert_eq!(controller.layout().height, base_height);
    assert!(controller.take_events().iter().any(|event| matches!(event, LauncherEvent::RescanRequested { failed_item_id: Some(id) } if id == BROKEN_ITEM_ID)));
    // 再次失败后由宿主清除错误（例如成功执行前）也要恢复布局。
    controller.show_launch_error(BROKEN_ITEM_ID, BROKEN_REASON);
    controller.clear_launch_error();
    assert_eq!(controller.layout().height, base_height);
    // 输入新字符清除错误与搜索态。
    controller.show_launch_error(BROKEN_ITEM_ID, BROKEN_REASON);
    controller.set_query_text("k");
    let _ = controller.take_events();
    assert!(controller.launch_error().is_none());
}

/// 主题切换不改变状态；Alt+Space 与 Ctrl+V / Ctrl+, 快捷键发出对应事件。
#[test]
fn theme_and_global_shortcut_events() {
    let mut controller = home(800.0);
    controller.move_selection(MoveDirection::Right);
    controller.set_theme(ThemeKind::Light);
    assert_eq!(controller.theme(), ThemeKind::Light);
    assert_eq!(controller.selected_key(), Some("recent:app:kerminal"));
    let _ = controller.take_events();
    assert!(controller.handle_key(&KeyChord::plain("space").alt()));
    assert!(controller.handle_key(&ctrl("v")));
    assert!(controller.handle_key(&ctrl(",")));
    let events = controller.take_events();
    assert!(
        events
            .iter()
            .any(|event| matches!(event, LauncherEvent::HideRequested))
    );
    assert!(
        events
            .iter()
            .any(|event| matches!(event, LauncherEvent::PasteRequested { .. }))
    );
    assert!(
        events
            .iter()
            .any(|event| matches!(event, LauncherEvent::OpenSettings))
    );
    // 带 Ctrl 的方向键不属于编辑/导航键，不改变选中。
    let selected = controller.selected_key().map(str::to_owned);
    assert!(!controller.handle_key(&KeyChord::plain("up").ctrl()));
    assert_eq!(controller.selected_key(), selected.as_deref());
    // 平台修饰键（macOS Command）等价于 Ctrl 组合。
    assert!(controller.handle_key(&KeyChord::plain("k").platform()));
    assert!(controller.action_menu().is_some());
    controller.close_item_menu();
}

/// 空态按钮的宿主意图方法不依赖演示逻辑：插件中心可按关键词搜索，设置入口单独发事件。
#[test]
fn empty_state_intent_methods_emit_host_events() {
    let mut controller = home(800.0);
    let _ = controller.take_events();
    controller.emit_open_plugin_center(Some("zzzz".to_owned()));
    controller.emit_open_settings();
    controller.emit_open_plugin_center(None);
    let events = controller.take_events();
    assert!(events.iter().any(|event| matches!(
        event,
        LauncherEvent::OpenPluginCenter { query: Some(query) } if query == "zzzz"
    )));
    assert!(
        events
            .iter()
            .any(|event| matches!(event, LauncherEvent::OpenPluginCenter { query: None }))
    );
    assert!(
        events
            .iter()
            .any(|event| matches!(event, LauncherEvent::OpenSettings))
    );
}

/// 宿主原样传入契约 ResultItem 经转换后可作为条目参与搜索与菜单（不依赖演示数据）。
#[test]
fn hosting_real_items_through_public_api() {
    let mut data = runba_launcher_view::LauncherData::default();
    let item = LauncherItem {
        id: "plugin:runba.notes:open".to_owned(),
        title: "Markdown 笔记".to_owned(),
        subtitle: Some("打开笔记".to_owned()),
        icon: runba_launcher_view::IconSpec::Named("notes".to_owned()),
        kind: runba_launcher_view::ItemKind::Command,
        source: runba_launcher_view::ItemSource::Plugin,
        target: Some("runba.notes:open".to_owned()),
        accepts: vec!["text".to_owned()],
        highlights: vec![TextHighlight::new(0, 8)],
    };
    data.recent.push(item.clone());
    let mut controller = LauncherController::new(
        data,
        LauncherOptions {
            theme: ThemeKind::Light,
            width: 800.0,
            ..Default::default()
        },
    );
    assert_eq!(
        controller.selected_key(),
        Some("recent:plugin:runba.notes:open")
    );
    // 宿主搜索回填（所有字段由调用方提供，视图不依赖 sample）。
    controller.set_query_text("mark");
    let _ = controller.take_events();
    let hit_item = LauncherItem {
        highlights: vec![TextHighlight::new(0, 4)],
        ..item.clone()
    };
    let outcome = SearchOutcome {
        query: "mark".to_owned(),
        results: vec![SearchHit::new(hit_item)],
        matches: Vec::new(),
        instant: None,
    };
    assert!(controller.set_search_outcome(outcome));
    assert_eq!(
        controller.selected_key(),
        Some("results:plugin:runba.notes:open")
    );
    assert!(controller.execute_selected());
    let events = controller.take_events();
    assert!(events.iter().any(|event| matches!(
        event,
        LauncherEvent::Execute { item } if item.id == "plugin:runba.notes:open"
    )));
    // 宿主更新上下文命令列表（空列表 → 空态）。
    controller.set_context(LauncherContext::url("https://example.com"));
    let _ = controller.take_events();
    controller.set_context_matches(Vec::new());
    assert_eq!(
        controller.layout().empty_kind,
        Some(EmptyKind::NoContextMatch)
    );
    assert_eq!(
        controller.context().map(|context| context.kind),
        Some(ContextKind::Url)
    );
}

/// P21 外观/语言设置必须立即反映到控制器布局与菜单，而不是只写入配置。
#[test]
fn appearance_and_language_preferences_apply_immediately() {
    let mut controller = LauncherController::new(
        runba_launcher_view::LauncherData::default(),
        LauncherOptions {
            width: 800.0,
            ..Default::default()
        },
    );
    assert_eq!(controller.columns(), 8);
    assert!(controller.set_icon_density(Some(6)));
    assert_eq!(controller.columns(), 6);
    assert_eq!(controller.layout().columns, 6);
    assert!(controller.set_icon_density(None));
    assert_eq!(controller.columns(), 8);
    assert!(controller.set_width(680.0));
    assert_eq!(controller.columns(), 6);
    assert!(controller.set_icon_density(Some(8)));
    assert_eq!(controller.columns(), 8);
    assert_eq!(controller.layout().columns, 8);

    assert!(controller.set_font_scale(1.08));
    assert!((controller.font_scale() - 1.08).abs() < 0.001);
    assert!(controller.set_font_scale(9.0));
    assert!((controller.font_scale() - 1.3).abs() < 0.001);
    assert!(controller.set_motion_enabled(false));
    assert!(!controller.motion_enabled());

    assert!(controller.set_language(runba_launcher_view::LanguageKind::EnUs));
    assert_eq!(
        controller.language(),
        runba_launcher_view::LanguageKind::EnUs
    );
    assert_eq!(
        controller
            .brand_menu_entries()
            .first()
            .map(|entry| entry.label.as_str()),
        Some("Plugin Center")
    );
    assert_eq!(
        GroupKind::Results.title_for(runba_launcher_view::LanguageKind::EnUs),
        "Results"
    );
}
