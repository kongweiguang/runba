// @author kongweiguang

//! P08 核心搜索行为验收：拼音/首字母、别名、命令、前缀、模糊、历史学习与
//! 稳定 ID。覆盖计划要求的 `wx`、`weixin`、`jsq`、`vsc`、`co` 和 `k` 场景，
//! 并逐条检查命中原文范围与契约 v1 结果集合合法。

mod support;

use runba_contracts::{ItemId, MatchField, ResultSource};
use runba_search::{CommandItem, MatchKind, SearchConfig, SearchEngine};
use support::{
    assert_match, assert_send_sync, assert_valid_outcome, builtin_command, builtin_icon,
    gh_command, hit_by_title, plugin_command,
};

/// 构造覆盖计划验收场景的隔离测试数据集；只使用内置/命令测试条目，
/// 不访问真实应用索引、插件目录或系统配置。
fn scenario_engine() -> SearchEngine {
    let mut engine = SearchEngine::new();
    let titles = [
        ("wechat", "微信"),
        ("calculator", "计算器"),
        ("vscode-short", "VS Code"),
        ("vscode-long", "Visual Studio Code"),
        ("code", "Code"),
        ("codex", "Codex"),
        ("control", "控制面板"),
        ("startup", "开机启动"),
        ("features", "可选功能"),
        ("dev-settings", "开发者设置"),
        ("assistant", "快捷助手"),
        ("quark", "夸克浏览器"),
        ("photo-tool", "看图工具"),
        ("quick-notes", "快速笔记"),
        ("reliability", "可靠性监视器"),
        ("shortcut-settings", "快捷键设置"),
        ("console", "控制台"),
        ("kerminal", "Kerminal"),
        ("krita", "Krita"),
        ("kimi", "Kimi"),
        ("keepass", "KeePass"),
        ("kotlin", "Kotlin 学习笔记"),
        ("cockpit", "Cockpit Tools"),
        ("nndesk", "nnDesk"),
    ];
    for (slug, title) in titles {
        engine
            .upsert_command(builtin_command(slug, title, &[]))
            .expect("写入内置测试命令");
    }
    engine
        .upsert_command(plugin_command(
            "format",
            "JSON 格式化",
            &["json", "jsonfmt", "格式化", "test"],
        ))
        .expect("写入插件命令");
    engine.upsert_command(gh_command()).expect("写入自定义搜索");
    engine
}

/// `wx` 与 `weixin` 都应找到「微信」，首字母与全拼命中都要映射到两个汉字的
/// 原字符范围 0..2，且结果集合通过 v1 校验。
#[test]
fn pinyin_initials_and_full_pinyin_highlight_hanzi() {
    let engine = scenario_engine();

    let wx = engine.search("wx");
    assert_valid_outcome(&wx);
    let wechat = hit_by_title(&wx, "微信");
    assert_eq!(wechat.match_kind, MatchKind::Initials);
    assert_match(wechat, MatchField::Title, &[(0, 2)]);

    let weixin = engine.search("weixin");
    assert_valid_outcome(&weixin);
    let wechat_full = hit_by_title(&weixin, "微信");
    assert_eq!(wechat_full.match_kind, MatchKind::Pinyin);
    assert_match(wechat_full, MatchField::Title, &[(0, 2)]);
}

/// `jsq` 找到「计算器」并高亮三个汉字；`vsc` 同时找到「VS Code」和
/// 「Visual Studio Code」，前者通过压缩全拼前缀命中并高亮 V/S/C 的范围，
/// 后者通过词首字母命中并高亮三个不连续原字符。
#[test]
fn initials_find_calculator_and_vscode_variants() {
    let engine = scenario_engine();

    let jsq = engine.search("jsq");
    assert_valid_outcome(&jsq);
    let calculator = hit_by_title(&jsq, "计算器");
    assert_eq!(calculator.match_kind, MatchKind::Initials);
    assert_match(calculator, MatchField::Title, &[(0, 3)]);

    let vsc = engine.search("vsc");
    assert_valid_outcome(&vsc);
    let short = hit_by_title(&vsc, "VS Code");
    assert_eq!(short.match_kind, MatchKind::Pinyin);
    assert_match(short, MatchField::Title, &[(0, 2), (3, 4)]);

    let long = hit_by_title(&vsc, "Visual Studio Code");
    assert_eq!(long.match_kind, MatchKind::Initials);
    assert_match(long, MatchField::Title, &[(0, 1), (7, 8), (14, 15)]);
}

/// `co` 同时区分「Code」与「Codex」两个不同稳定 ID，初始按完成度让 Code
/// 靠前；记录用户在同一输入下选择 Codex 后，有界历史加分可在同前缀档内
/// 重排首选，且不会合并或覆盖两个条目。
#[test]
fn co_distinguishes_code_and_codex_then_learns_selection() {
    let mut engine = scenario_engine();
    let initial = engine.search("co");
    assert_valid_outcome(&initial);
    let positions: Vec<&str> = initial
        .hits
        .iter()
        .map(|hit| hit.item.title.as_str())
        .collect();
    let code_index = positions
        .iter()
        .position(|title| *title == "Code")
        .expect("Code 应命中");
    let codex_index = positions
        .iter()
        .position(|title| *title == "Codex")
        .expect("Codex 应命中");
    assert!(code_index < codex_index, "初始应优先更短完成度的 Code");
    let code = &initial.hits[code_index];
    let codex = &initial.hits[codex_index];
    assert_eq!(code.match_kind, MatchKind::Prefix);
    assert_match(code, MatchField::Title, &[(0, 2)]);
    assert_match(codex, MatchField::Title, &[(0, 2)]);
    assert_ne!(code.id(), codex.id());
    assert!(code.id().as_str().starts_with("builtin:"));
    assert_eq!(codex.item.subtitle, None);

    let codex_id = codex.id().clone();
    engine.record_selection(&codex_id, "co");
    let learned = engine.search("co");
    assert_valid_outcome(&learned);
    let learned_titles: Vec<&str> = learned
        .hits
        .iter()
        .map(|hit| hit.item.title.as_str())
        .collect();
    let learned_codex = learned_titles
        .iter()
        .position(|title| *title == "Codex")
        .expect("Codex 仍应命中");
    let learned_code = learned_titles
        .iter()
        .position(|title| *title == "Code")
        .expect("Code 仍应命中");
    assert!(
        learned_codex < learned_code,
        "同一输入历史选择应让 Codex 在 co 下靠前"
    );
    assert_eq!(
        &learned.hits[learned_codex].id().clone(),
        &codex_id,
        "学习不应改变稳定 ID"
    );
}

/// `k` 同时覆盖拉丁前缀、中文拼音和模糊匹配：Kerminal 高亮首字母，控制面板
/// 由拼音首字母映射到「控」，Cockpit Tools 与 nnDesk 由 nucleo 模糊命中
/// 原文中的 k 位置。所有命中范围必须满足契约排序与不重叠约束。
#[test]
fn k_highlights_latin_chinese_and_fuzzy_original_chars() {
    let engine = scenario_engine();
    let outcome = engine.search("k");
    assert_valid_outcome(&outcome);

    let kerminal = hit_by_title(&outcome, "Kerminal");
    assert_eq!(kerminal.match_kind, MatchKind::Prefix);
    assert_match(kerminal, MatchField::Title, &[(0, 1)]);

    let control = hit_by_title(&outcome, "控制面板");
    assert!(matches!(
        control.match_kind,
        MatchKind::Pinyin | MatchKind::Initials
    ));
    assert_match(control, MatchField::Title, &[(0, 1)]);

    let cockpit = hit_by_title(&outcome, "Cockpit Tools");
    assert_eq!(cockpit.match_kind, MatchKind::Fuzzy);
    assert_match(cockpit, MatchField::Title, &[(3, 4)]);

    let nndesk = hit_by_title(&outcome, "nnDesk");
    assert_eq!(nndesk.match_kind, MatchKind::Fuzzy);
    assert_match(nndesk, MatchField::Title, &[(5, 6)]);
}

/// 自定义别名优先级最高，可压过精确命令和标题前缀；别名高亮放在契约
/// `keywords` 字段（范围相对别名字符串）。清除别名后恢复纯匹配排序。
#[test]
fn alias_outranks_exact_command_and_can_be_cleared() {
    let mut engine = SearchEngine::new();
    engine
        .upsert_command(builtin_command("chrome", "Google Chrome", &[]))
        .expect("写入 Chrome");
    engine
        .upsert_command(builtin_command("code", "Code Editor", &[]))
        .expect("写入 Code Editor");
    engine
        .upsert_command(plugin_command("code-cmd", "命令入口", &["code"]))
        .expect("写入精确命令");

    let chrome_id = ItemId("builtin:chrome".to_owned());
    engine.set_alias(&chrome_id, "code").expect("设置别名");
    assert_eq!(engine.alias(&chrome_id), Some("code"));

    let aliased = engine.search("code");
    assert_valid_outcome(&aliased);
    let first = aliased.hits.first().expect("应有结果");
    assert_eq!(first.item.title, "Google Chrome");
    assert_eq!(first.match_kind, MatchKind::Alias);
    assert_match(first, MatchField::Keywords, &[(0, 4)]);
    assert_eq!(
        engine.search("cod").hits[0].match_kind,
        MatchKind::Alias,
        "别名前缀同样保持最高优先级"
    );

    assert!(engine.clear_alias(&chrome_id));
    assert_eq!(engine.alias(&chrome_id), None);
    let cleared = engine.search("code");
    assert_valid_outcome(&cleared);
    assert_eq!(
        cleared.hits[0].item.title, "命令入口",
        "清除别名后精确命令应排在标题前缀之前"
    );
    assert_eq!(cleared.hits[0].match_kind, MatchKind::ExactCommand);
    let code_hit = hit_by_title(&cleared, "Code Editor");
    assert_eq!(code_hit.match_kind, MatchKind::Prefix);
}

/// 别名输入做边界校验，空/纯空白/控制字符/超长都返回 InvalidAlias，
/// 不修改已有别名。
#[test]
fn alias_validation_rejects_invalid_values() {
    let mut engine = SearchEngine::new();
    let id = ItemId("builtin:item".to_owned());
    engine
        .upsert_command(builtin_command("item", "Item", &[]))
        .expect("写入条目");
    engine.set_alias(&id, "ok").expect("合法别名");
    for invalid in ["", "   ", "bad\nname", &"a".repeat(129)] {
        assert_eq!(
            engine.set_alias(&id, invalid).expect_err("非法别名应拒绝"),
            runba_search::SearchError::InvalidAlias
        );
    }
    assert_eq!(engine.alias(&id), Some("ok"));
    assert!(!engine.clear_alias(&ItemId("builtin:missing".to_owned())));
}

/// 精确命令覆盖标题/关键词全等和“触发词 + 空格 + 参数”形式；`gh rust`
/// 保留原始参数大小写与内容并返回 command_argument，前缀更短时落入关键词
/// 前缀档。结果均通过 v1 校验。
#[test]
fn exact_command_prefix_and_custom_search_argument() {
    let engine = scenario_engine();

    let json = engine.search("json");
    assert_valid_outcome(&json);
    let format = hit_by_title(&json, "JSON 格式化");
    assert_eq!(format.match_kind, MatchKind::ExactCommand);
    assert_match(format, MatchField::Keywords, &[(0, 4)]);
    assert_eq!(format.command_argument, None);

    let jsonfmt = engine.search("jsonfmt");
    assert_valid_outcome(&jsonfmt);
    let format_full = hit_by_title(&jsonfmt, "JSON 格式化");
    assert_eq!(format_full.match_kind, MatchKind::ExactCommand);
    assert_match(format_full, MatchField::Keywords, &[(0, 7)]);

    let json_prefix = engine.search("jsonf");
    assert_valid_outcome(&json_prefix);
    let format_prefix = hit_by_title(&json_prefix, "JSON 格式化");
    assert_eq!(format_prefix.match_kind, MatchKind::Prefix);
    assert_match(format_prefix, MatchField::Keywords, &[(0, 5)]);

    let gh = engine.search("gh");
    assert_valid_outcome(&gh);
    let gh_hit = hit_by_title(&gh, "GitHub 搜索");
    assert_eq!(gh_hit.match_kind, MatchKind::ExactCommand);
    assert_eq!(gh_hit.command_argument, None);
    assert_match(gh_hit, MatchField::Keywords, &[(0, 2)]);

    let gh_rust = engine.search("  gh   rust  ");
    assert_valid_outcome(&gh_rust);
    assert_eq!(gh_rust.query, "gh   rust");
    let arg_hit = hit_by_title(&gh_rust, "GitHub 搜索");
    assert_eq!(arg_hit.match_kind, MatchKind::ExactCommand);
    assert_eq!(arg_hit.command_argument.as_deref(), Some("rust"));
    assert_match(arg_hit, MatchField::Keywords, &[(0, 2)]);

    let gh_upper = engine.search("GH Rust");
    let arg_upper = hit_by_title(&gh_upper, "GitHub 搜索");
    assert_eq!(arg_upper.command_argument.as_deref(), Some("Rust"));
}

/// 前缀匹配区分标题前缀、单词边界与副标题/关键词前缀，单词边界高亮从
/// 单词首字符开始；命令关键词更新/删除与整体替换保持原子性。
#[test]
fn prefix_word_boundaries_and_command_lifecycle() {
    let mut engine = SearchEngine::new();
    engine
        .upsert_command(
            builtin_command("openai", "OpenAI Desktop", &["ai-tool"])
                .with_subtitle("Chat Workspace"),
        )
        .expect("写入条目");
    assert_eq!(
        engine.search("ai").hits[0].match_kind,
        MatchKind::Prefix,
        "camelCase 边界应命中 AI"
    );
    // OpenAI Desktop 中单词 Desktop 的单词前缀应映射原文 7..11。
    let desktop = engine.search("desk");
    assert_valid_outcome(&desktop);
    let desktop_hit = hit_by_title(&desktop, "OpenAI Desktop");
    assert_eq!(desktop_hit.match_kind, MatchKind::Prefix);
    assert_match(desktop_hit, MatchField::Title, &[(7, 11)]);
    let workspace = engine.search("works");
    assert_valid_outcome(&workspace);
    let subtitle_hit = hit_by_title(&workspace, "OpenAI Desktop");
    assert_eq!(subtitle_hit.match_kind, MatchKind::Prefix);
    assert_match(subtitle_hit, MatchField::Subtitle, &[(5, 10)]);

    // 整体替换遇到非法条目时不改动旧条目。
    let invalid = CommandItem::new(
        ItemId("plugin:runba.demo:bad".to_owned()),
        "坏命令",
        ResultSource::Plugin,
        support::invoke_action("runba.demo", "bad"),
    );
    assert!(engine.replace_commands(vec![invalid]).is_err());
    assert!(
        engine.get(&ItemId("builtin:openai".to_owned())).is_some(),
        "失败替换应保留旧条目"
    );

    let replacement = plugin_command("new", "新命令", &["fresh"])
        .with_icon(builtin_icon("settings"))
        .with_subtitle("说明");
    assert_eq!(
        engine
            .replace_commands(vec![replacement])
            .expect("替换命令"),
        1
    );
    assert!(engine.get(&ItemId("builtin:openai".to_owned())).is_none());
    assert!(engine.remove_command(&ItemId("plugin:runba.demo:new".to_owned())));
    assert!(!engine.remove_command(&ItemId("plugin:runba.demo:new".to_owned())));
    assert!(engine.is_empty());
}

/// 名称/单词前缀、关键词前缀与模糊匹配依次降级；nucleo 能命中非前缀的
/// 连续/离散字符并映射回原文。同时验证别名/历史在稳定 ID 改名后保留。
#[test]
fn fuzzy_fallback_and_stable_identity_across_rename() {
    let mut engine = SearchEngine::new();
    engine
        .upsert_command(builtin_command("a", "Browser Alpha", &[]))
        .expect("写入 A");
    engine
        .upsert_command(builtin_command("b", "Browser Beta", &[]))
        .expect("写入 B");
    let id_a = ItemId("builtin:a".to_owned());
    let id_b = ItemId("builtin:b".to_owned());
    engine.set_alias(&id_a, "web").expect("别名");
    engine.record_selection(&id_b, "browser");
    let before = engine.search("browser");
    assert_valid_outcome(&before);
    assert_eq!(before.hits[0].id(), &id_b, "同输入历史选择应靠前");

    // 同稳定 ID 更新标题后，别名与历史仍绑定原 ID。
    engine
        .upsert_command(builtin_command("b", "Browser Zebra", &[]))
        .expect("同 ID 更新标题");
    let alias_hit = engine.search("web");
    assert_valid_outcome(&alias_hit);
    assert_eq!(alias_hit.hits[0].id(), &id_a);
    assert_eq!(alias_hit.hits[0].match_kind, MatchKind::Alias);
    let after = engine.search("browser");
    assert_valid_outcome(&after);
    let zebra = hit_by_title(&after, "Browser Zebra");
    assert_eq!(zebra.id(), &id_b);
    assert_eq!(after.hits[0].id(), &id_b, "改名后历史仍按稳定 ID 生效");

    // 非前缀连续子串由 nucleo 模糊命中：查询 elephant 命中 Alpha 的隐式子串。
    let fuzzy = engine.search("lpha");
    assert_valid_outcome(&fuzzy);
    let alpha = hit_by_title(&fuzzy, "Browser Alpha");
    assert_eq!(alpha.match_kind, MatchKind::Fuzzy);
    assert_match(alpha, MatchField::Title, &[(9, 13)]);

    // 关键词精确/前缀与模糊命中：验证命令关键词参与匹配而非只匹配标题。
    engine
        .upsert_command(plugin_command(
            "jsonfmt",
            "格式化入口",
            &["json", "jsonfmt"],
        ))
        .expect("写入关键词命令");
    let exact = engine.search("jsonfmt");
    assert_valid_outcome(&exact);
    let hit = hit_by_title(&exact, "格式化入口");
    assert_eq!(hit.match_kind, MatchKind::ExactCommand);
    assert_match(hit, MatchField::Keywords, &[(0, 7)]);
}

/// 有界历史：全局与查询绑定容量超限会淘汰最旧记录；清空后计数归零；
/// 高频历史加分在档内封顶且不能跨档压过精确命令/别名。
#[test]
fn bounded_history_weight_and_tier_priority() {
    let config = SearchConfig {
        max_results: 50,
        history_capacity: 3,
        query_history_capacity: 2,
    };
    let mut engine = SearchEngine::with_config(config);
    for index in 0..5 {
        engine
            .upsert_command(builtin_command(
                &format!("item-{index}"),
                &format!("Item {index}"),
                &[],
            ))
            .expect("写入条目");
    }
    for index in 0..5 {
        engine.record_use(&ItemId(format!("builtin:item-{index}")));
    }
    assert_eq!(engine.history_len(), 3, "全局历史应按容量淘汰");
    for index in 0..3 {
        engine.record_selection(&ItemId(format!("builtin:item-{index}")), "item");
    }
    assert_eq!(engine.query_history_len(), 2, "查询历史应按容量淘汰");
    engine.clear_history();
    assert_eq!(engine.history_len(), 0);
    assert_eq!(engine.query_history_len(), 0);

    // 配置容量有硬上界，不能通过 SearchConfig 构造无界历史。
    let clamped = SearchEngine::with_config(SearchConfig {
        max_results: 9999,
        history_capacity: 999_999,
        query_history_capacity: 999_999,
    });
    assert_eq!(clamped.config().max_results, 200);
    assert_eq!(clamped.config().history_capacity, 4096);
    assert_eq!(clamped.config().query_history_capacity, 1024);

    // 即使给标题前缀条目叠加大量同输入历史，精确命令仍然排在前面。
    let mut ranked = SearchEngine::new();
    ranked
        .upsert_command(builtin_command("code", "Code", &[]))
        .expect("写入标题前缀");
    ranked
        .upsert_command(plugin_command("co-cmd", "命令入口", &["co"]))
        .expect("写入精确命令");
    let code_id = ItemId("builtin:code".to_owned());
    for _ in 0..100 {
        ranked.record_selection(&code_id, "co");
    }
    let outcome = ranked.search("co");
    assert_valid_outcome(&outcome);
    assert_eq!(outcome.hits[0].match_kind, MatchKind::ExactCommand);
    assert_eq!(outcome.hits[0].item.title, "命令入口");
    let score_prefix = outcome
        .hits
        .iter()
        .find(|hit| hit.item.title == "Code")
        .expect("Code 仍命中")
        .score;
    assert!(
        score_prefix <= 9_000 + 900,
        "历史加分必须有上限，实际得分 {score_prefix}"
    );
}

/// 空查询、空白查询与直接搜索结果代次为 0；再次同步应用条目（空集合）
/// 不应清除命令条目，公开类型满足后台线程使用约束。
#[test]
fn empty_query_and_index_lifecycle_keep_commands() {
    assert_send_sync::<SearchEngine>();
    assert_send_sync::<runba_search::SearchOutcome>();

    let mut engine = scenario_engine();
    let command_count = engine.len();
    let empty = engine.search("   ");
    assert_valid_outcome(&empty);
    assert!(empty.is_empty());
    assert_eq!(empty.query, "");
    assert_eq!(empty.generation, 0);

    assert_eq!(
        engine.replace_apps(std::iter::empty::<&runba_app_index::AppEntry>()),
        0
    );
    assert_eq!(engine.len(), command_count, "替换应用不应清除命令条目");
    assert!(!engine.is_empty());
    assert_eq!(engine.search("wx").hits[0].item.title, "微信");
}
