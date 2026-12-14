// @author kongweiguang

//! 集成测试共用构造器：只生成契约合法的测试命令条目与结果断言，
//! 不读取任何真实索引、配置或系统数据。

#![allow(dead_code)]

use runba_contracts::{
    Action, ActionKind, CommandId, HttpsUrl, Icon, IconKind, ItemId, MatchField, PluginId,
    PluginRef, ResultSource, validate_result_set,
};
use runba_search::{CommandItem, SearchOutcome};

/// 确认公开类型可跨线程使用，满足 P10 后台搜索接线需要。
pub fn assert_send_sync<T: Send + Sync>() {}

/// 构造一个合法的复制文本动作，作为测试命令主操作。
pub fn copy_action() -> Action {
    Action {
        kind: ActionKind::CopyText,
        app_id: None,
        arguments: None,
        command_id: None,
        path: None,
        plugin_id: None,
        sensitive: None,
        text: Some("测试".to_owned()),
        url: None,
    }
}

/// 构造插件命令的自调用动作，校验插件结果动作范围。
pub fn invoke_action(plugin_id: &str, command_id: &str) -> Action {
    Action {
        kind: ActionKind::InvokeCommand,
        app_id: None,
        arguments: None,
        command_id: Some(CommandId(command_id.to_owned())),
        path: None,
        plugin_id: Some(PluginId(plugin_id.to_owned())),
        sensitive: None,
        text: None,
        url: None,
    }
}

/// 构造合法的 HTTPS 打开动作，用于自定义网址搜索样本。
pub fn open_url_action() -> Action {
    Action {
        kind: ActionKind::OpenUrl,
        app_id: None,
        arguments: None,
        command_id: None,
        path: None,
        plugin_id: None,
        sensitive: None,
        text: None,
        url: Some(HttpsUrl("https://example.com/search".to_owned())),
    }
}

/// 构造内置工具命令样本；ID 固定为 `builtin:<slug>`。
pub fn builtin_command(slug: &str, title: &str, keywords: &[&str]) -> CommandItem {
    CommandItem::new(
        ItemId(format!("builtin:{slug}")),
        title,
        ResultSource::Builtin,
        copy_action(),
    )
    .with_keywords(keywords.iter().map(|value| (*value).to_owned()))
}

/// 构造插件命令样本；稳定键固定为 `plugin:runba.demo:<command_id>`。
pub fn plugin_command(command_id: &str, title: &str, keywords: &[&str]) -> CommandItem {
    let plugin = PluginRef {
        plugin_id: PluginId("runba.demo".to_owned()),
        command_id: CommandId(command_id.to_owned()),
    };
    CommandItem::plugin(plugin, title, invoke_action("runba.demo", command_id))
        .with_keywords(keywords.iter().map(|value| (*value).to_owned()))
}

/// 构造 `gh rust` 形式的前缀自定义搜索样本。
pub fn gh_command() -> CommandItem {
    CommandItem::new(
        ItemId("user:gh-search".to_owned()),
        "GitHub 搜索",
        ResultSource::User,
        open_url_action(),
    )
    .with_keywords(["gh"])
}

/// 断言搜索结果的契约集合合法，避免测试只检查标题而遗漏非法范围或动作。
pub fn assert_valid_outcome(outcome: &SearchOutcome) {
    let set = outcome.result_set();
    validate_result_set(&set).expect("搜索结果必须通过契约 v1 校验");
}

/// 断言命中字段和范围，便于精确验证中文/拉丁/拼音高亮。
pub fn assert_match(hit: &runba_search::SearchHit, field: MatchField, ranges: &[(u32, u32)]) {
    assert_eq!(
        hit.match_field(),
        Some(field),
        "命中字段不符：{}",
        hit.item.title
    );
    let actual: Vec<(u32, u32)> = hit.ranges().iter().map(|r| (r.start, r.end)).collect();
    assert_eq!(actual, ranges, "命中范围不符：{}", hit.item.title);
}

/// 按标题查找唯一命中；不存在或重复时返回明确失败，避免测试误取别项。
pub fn hit_by_title<'a>(outcome: &'a SearchOutcome, title: &str) -> &'a runba_search::SearchHit {
    let hits: Vec<_> = outcome
        .hits
        .iter()
        .filter(|hit| hit.item.title == title)
        .collect();
    assert_eq!(hits.len(), 1, "标题 {title} 应当唯一命中");
    hits[0]
}

/// 构造一个最小内置图标，供命令图标字段的契约测试使用。
pub fn builtin_icon(name: &str) -> Icon {
    Icon {
        kind: IconKind::Builtin,
        app_id: None,
        handle: None,
        name: Some(runba_contracts::IconName(name.to_owned())),
    }
}
