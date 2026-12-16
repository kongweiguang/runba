// @author kongweiguang

//! P10 启动器持久化状态与真实数据映射。
//!
//! 这里只处理可序列化的固定状态（别名、固定项顺序、最近使用与有界使用历史）
//! 以及 P07 索引 / P08 搜索到 P09 视图模型的纯转换，不读写文件、不启动进程；
//! 持久化与后台任务由 `persistence` / `backend` 在共享 Tokio 执行器上完成。
//! 所有学习键都绑定稳定 `ItemId`，因此应用改名、来源变化或索引刷新不会丢失
//! 固定与历史；非法/超限的持久条目在载入时收敛，避免损坏设置放大内存占用。

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use runba_app_index::{AppEntry, AppIndex};
use runba_contracts::{ItemId, ResultItem};
use runba_launcher_view::model::is_ephemeral_match_action_id;
use runba_launcher_view::{
    IconSpec, ItemKind, ItemSource, LauncherData, LauncherItem, SearchHit as ViewSearchHit,
    SearchOutcome as ViewSearchOutcome, normalize_alias_input,
};
use runba_search::SearchEngine;
use serde::{Deserialize, Serialize};

/// P06 设置命名空间与键名；P21 设置界面可读取同一份权威状态。
pub const LAUNCHER_SETTINGS_NAMESPACE: &str = "app";
pub const LAUNCHER_STATE_KEY: &str = "launcher.state.v1";
pub const PERSISTED_STATE_VERSION: u32 = 1;

/// 与 P09 视图固定的 24 个上限一致，避免持久化状态绕过界面约束。
pub const MAX_PINNED_ITEMS: usize = 24;
/// 最近使用只保留能够展示的一屏/两屏常用条目，避免设置值无限增长。
pub const MAX_RECENT_ITEMS: usize = 64;
/// 搜索历史最多重放 512 次选择；P08 内部还会按自己的容量二次裁剪。
pub const MAX_HISTORY_EVENTS: usize = 512;
/// 首次启动推荐只取真实索引中的少量应用，避免一次请求全部图标破坏懒加载。
pub const MAX_SUGGESTED_APPS: usize = 16;
/// 与 P21 设置页一致的别名条数上限，防止导入或损坏数据把别名映射无限放大。
pub const MAX_ALIAS_ENTRIES: usize = 256;

/// 插件和自定义动作的查询可能包含正文、命令参数或私密网址。
/// 仅保留其全局使用记录，实时学习、快照读写与重启重放均遵循同一条规则。
pub(super) fn should_persist_history_query(item_id: &str) -> bool {
    let id = item_id.trim();
    !id.starts_with("plugin:") && !id.starts_with("user:")
}

/// 单次应用使用记录，用来在重启后按时间顺序重放 P08 的全局/查询历史加分。
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LauncherHistoryEvent {
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub query: Option<String>,
}

/// 启动器需要跨重启保留的全部状态；单个 JSON 值写入 P06 的 app 命名空间，
/// 一次设置写入原子替换整份快照，避免别名/固定/历史分键写入时出现半更新。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LauncherPersistedState {
    #[serde(default = "default_version")]
    pub version: u32,
    #[serde(default)]
    pub aliases: BTreeMap<String, String>,
    #[serde(default)]
    pub pinned_ids: Vec<String>,
    #[serde(default)]
    pub recent_ids: Vec<String>,
    #[serde(default)]
    pub history: Vec<LauncherHistoryEvent>,
    /// 主窗口固定态；旧状态缺失该字段时默认不固定，保持失焦自动隐藏的默认行为。
    #[serde(default)]
    pub window_pinned: bool,
}

/// 新建空状态时写入当前版本；旧版本/缺失版本在载入时也会被收敛到此版本。
fn default_version() -> u32 {
    PERSISTED_STATE_VERSION
}

impl Default for LauncherPersistedState {
    /// 默认空状态即首次启动状态，所有字段为空且版本为当前版本。
    fn default() -> Self {
        Self {
            version: PERSISTED_STATE_VERSION,
            aliases: BTreeMap::new(),
            pinned_ids: Vec::new(),
            recent_ids: Vec::new(),
            history: Vec::new(),
            window_pinned: false,
        }
    }
}

impl LauncherPersistedState {
    /// 把反序列化得到的不可信状态收敛到稳定上限与合法键值。
    ///
    /// 去重时保留原顺序，拒绝非法 ID/别名，并剥离旧插件及自定义动作的输入正文；
    /// 调用前必须验证状态版本，避免未来版本的未知字段被降级丢弃。
    pub fn sanitized(mut self) -> Self {
        self.version = PERSISTED_STATE_VERSION;
        // 别名先归一化再按 ASCII 小写去重，重复冲突只保留排序靠前的稳定 ID，
        // 既避免设置页保存时报错，也保证损坏状态加载后仍可继续启动。
        let mut aliases = BTreeMap::new();
        let mut seen_aliases = BTreeSet::new();
        for (id, alias) in std::mem::take(&mut self.aliases) {
            if !valid_item_id(&id) || is_ephemeral_match_action_id(&id) {
                continue;
            }
            let Ok(Some(alias)) = normalize_alias_input(&alias) else {
                continue;
            };
            if !seen_aliases.insert(alias.to_ascii_lowercase()) {
                continue;
            }
            if aliases.len() >= MAX_ALIAS_ENTRIES {
                break;
            }
            aliases.insert(id, alias);
        }
        self.aliases = aliases;
        self.pinned_ids = sanitize_ids(std::mem::take(&mut self.pinned_ids), MAX_PINNED_ITEMS);
        self.recent_ids = sanitize_ids(std::mem::take(&mut self.recent_ids), MAX_RECENT_ITEMS);
        let mut history = Vec::with_capacity(self.history.len().min(MAX_HISTORY_EVENTS));
        for event in std::mem::take(&mut self.history) {
            if !valid_item_id(&event.id) || is_ephemeral_match_action_id(&event.id) {
                continue;
            }
            let query = event
                .query
                .filter(|_| should_persist_history_query(&event.id))
                .map(|query| query.trim().to_owned())
                .filter(|query| !query.is_empty() && query.chars().count() <= 128);
            history.push(LauncherHistoryEvent {
                id: event.id,
                query,
            });
        }
        if history.len() > MAX_HISTORY_EVENTS {
            let drop_count = history.len() - MAX_HISTORY_EVENTS;
            history.drain(0..drop_count);
        }
        self.history = history;
        self
    }

    /// 是否仍按首次启动展示真实应用推荐（没有任何历史、最近与固定项）。
    pub fn is_first_run(&self) -> bool {
        self.recent_ids.is_empty() && self.pinned_ids.is_empty() && self.history.is_empty()
    }

    /// 旧快照可能未经清理，重放时再次隔离插件正文与自定义参数，只为这些条目恢复使用频次。
    ///
    /// 非法别名在 `sanitized` 已过滤；这里仍忽略设置错误，因为单个坏别名不应
    /// 阻断启动器加载其余索引与历史。历史按最旧到最新顺序重放，P08 的单调序号
    /// 因此能还原最近使用顺序。
    pub fn apply_to_engine(&self, engine: &mut SearchEngine) {
        for (id, alias) in &self.aliases {
            if is_ephemeral_match_action_id(id) {
                continue;
            }
            let _ = engine.set_alias(&ItemId(id.clone()), alias);
        }
        for event in &self.history {
            if is_ephemeral_match_action_id(&event.id) {
                continue;
            }
            let id = ItemId(event.id.clone());
            match event
                .query
                .as_deref()
                .filter(|_| should_persist_history_query(&event.id))
            {
                Some(query) if !query.trim().is_empty() => engine.record_selection(&id, query),
                _ => engine.record_use(&id),
            }
        }
    }

    /// 记录一次成功启动：移动最近使用到首位、追加历史并裁剪到固定上限。
    ///
    /// 仅记录成功启动。对插件和自定义动作保留最近使用与历史次数，避免把输入正文写入快照。
    pub fn record_launch(&mut self, item_id: &str, query: Option<&str>) {
        let item_id = item_id.trim();
        if !valid_item_id(item_id) || is_ephemeral_match_action_id(item_id) {
            return;
        }
        self.recent_ids.retain(|existing| existing != item_id);
        self.recent_ids.insert(0, item_id.to_owned());
        if self.recent_ids.len() > MAX_RECENT_ITEMS {
            self.recent_ids.truncate(MAX_RECENT_ITEMS);
        }
        let query = query
            .filter(|_| should_persist_history_query(item_id))
            .map(str::trim)
            .filter(|query| !query.is_empty())
            .map(str::to_owned);
        self.history.push(LauncherHistoryEvent {
            id: item_id.to_owned(),
            query,
        });
        if self.history.len() > MAX_HISTORY_EVENTS {
            let drop_count = self.history.len() - MAX_HISTORY_EVENTS;
            self.history.drain(0..drop_count);
        }
    }

    /// 校验并设置/清除稳定 ID 的别名；冲突、超长和空白字符返回可读原因且不改状态。
    ///
    /// 启动器内联编辑与设置页必须共享同一组规则：别名去空白后最多 64 字节、
    /// 不能包含空白或控制字符、按 ASCII 小写折叠后不能与其他条目（含隐藏项）重复。
    pub fn set_alias_checked(
        &mut self,
        item_id: &str,
        alias: Option<&str>,
    ) -> Result<bool, String> {
        if !valid_item_id(item_id) {
            return Err("条目 ID 无效".to_owned());
        }
        if is_ephemeral_match_action_id(item_id) {
            return Err("临时入口不支持设置别名".to_owned());
        }
        let normalized = normalize_alias_input(alias.unwrap_or(""))?;
        let Some(alias) = normalized else {
            return Ok(self.aliases.remove(item_id).is_some());
        };
        if self.aliases.iter().any(|(existing_id, existing)| {
            existing_id.as_str() != item_id && existing.eq_ignore_ascii_case(&alias)
        }) {
            return Err(format!("别名 `{alias}` 已被占用"));
        }
        if !self.aliases.contains_key(item_id) && self.aliases.len() >= MAX_ALIAS_ENTRIES {
            return Err(format!("别名不能超过 {MAX_ALIAS_ENTRIES} 条"));
        }
        let changed = self
            .aliases
            .get(item_id)
            .is_none_or(|existing| existing != &alias);
        self.aliases.insert(item_id.to_owned(), alias);
        Ok(changed)
    }

    /// 兼容既有调用方的布尔入口；校验失败时保持旧别名不变。
    pub fn set_alias(&mut self, item_id: &str, alias: Option<&str>) -> bool {
        self.set_alias_checked(item_id, alias).unwrap_or(false)
    }

    /// 原子替换全部别名映射：设置页保存的整组别名支持互换而不产生临时冲突。
    ///
    /// 先严格校验并去重，全部通过后才替换；任何非法项或冲突都会保持旧映射不变，
    /// 供宿主报告并重试，避免半写入状态与设置页不一致。
    pub fn replace_aliases_checked(
        &mut self,
        aliases: BTreeMap<String, String>,
    ) -> Result<bool, String> {
        if aliases.len() > MAX_ALIAS_ENTRIES {
            return Err(format!("别名不能超过 {MAX_ALIAS_ENTRIES} 条"));
        }
        let mut normalized = BTreeMap::new();
        let mut seen = BTreeSet::new();
        for (item_id, alias) in aliases {
            if !valid_item_id(&item_id) {
                return Err("条目 ID 无效".to_owned());
            }
            if is_ephemeral_match_action_id(&item_id) {
                return Err("临时入口不支持设置别名".to_owned());
            }
            let Some(alias) = normalize_alias_input(&alias)? else {
                return Err("别名不能为空".to_owned());
            };
            if !seen.insert(alias.to_ascii_lowercase()) {
                return Err(format!("别名 `{alias}` 已被占用"));
            }
            normalized.insert(item_id, alias);
        }
        if normalized == self.aliases {
            return Ok(false);
        }
        self.aliases = normalized;
        Ok(true)
    }

    /// 更新固定项顺序；新固定项追加在末尾并裁掉最早项，与 P09 控制器行为一致。
    pub fn set_pinned(&mut self, item_id: &str, pinned: bool) -> bool {
        if !valid_item_id(item_id) || is_ephemeral_match_action_id(item_id) {
            return false;
        }
        let existed = self.pinned_ids.iter().any(|id| id == item_id);
        if pinned {
            if existed {
                return false;
            }
            self.pinned_ids.push(item_id.to_owned());
            if self.pinned_ids.len() > MAX_PINNED_ITEMS {
                let overflow = self.pinned_ids.len() - MAX_PINNED_ITEMS;
                self.pinned_ids.drain(0..overflow);
            }
            true
        } else {
            self.pinned_ids.retain(|id| id != item_id);
            existed
        }
    }

    /// 按当前可见固定项的新顺序重排持久化列表，保留目录中暂时隐藏的固定项。
    ///
    /// 只调整 `ordered_ids` 中稳定 ID 原本占据的槽位：缺失/未知/重复 ID 整批拒绝，
    /// 隐藏项留在原位且相对顺序不变；调用方据此确认是否持久化，避免半更新。
    pub fn reorder_pinned_visible(&mut self, ordered_ids: &[String]) -> bool {
        if ordered_ids.is_empty() {
            return false;
        }
        let mut seen = HashSet::new();
        for id in ordered_ids {
            if !valid_item_id(id)
                || is_ephemeral_match_action_id(id)
                || !self.pinned_ids.iter().any(|existing| existing == id)
                || !seen.insert(id.as_str())
            {
                return false;
            }
        }
        let slots: Vec<usize> = self
            .pinned_ids
            .iter()
            .enumerate()
            .filter(|(_, id)| seen.contains(id.as_str()))
            .map(|(index, _)| index)
            .collect();
        if slots.len() != ordered_ids.len() {
            return false;
        }
        let mut next = self.pinned_ids.clone();
        for (slot, id) in slots.into_iter().zip(ordered_ids.iter()) {
            next[slot] = id.clone();
        }
        if next == self.pinned_ids {
            return false;
        }
        self.pinned_ids = next;
        true
    }

    /// 只从最近使用移除指定条目；固定项与别名不受影响。
    pub fn remove_recent(&mut self, item_id: &str) -> bool {
        let before = self.recent_ids.len();
        self.recent_ids.retain(|id| id != item_id);
        self.recent_ids.len() != before
    }

    /// 失效重扫或索引刷新移除条目时同步清理最近与固定，历史保留稳定 ID 记录。
    pub fn remove_items<'a, I>(&mut self, item_ids: I) -> bool
    where
        I: IntoIterator<Item = &'a str>,
    {
        let removed: Vec<&str> = item_ids.into_iter().collect();
        let mut changed = false;
        for item_id in removed {
            if !valid_item_id(item_id) {
                continue;
            }
            let before_recent = self.recent_ids.len();
            self.recent_ids.retain(|id| id != item_id);
            let before_pinned = self.pinned_ids.len();
            self.pinned_ids.retain(|id| id != item_id);
            changed |=
                self.recent_ids.len() != before_recent || self.pinned_ids.len() != before_pinned;
        }
        changed
    }
}

/// 固定/最近 ID 的合法字符规则：非空、长度受限、无控制字符；不额外限制前缀，
/// 以便 P12/P13/P16 后续注入的插件命令使用同一持久化状态。
fn valid_item_id(id: &str) -> bool {
    !id.is_empty() && id.len() <= 256 && !id.chars().any(char::is_control) && !id.trim().is_empty()
}

/// 去重并裁到上限，保留首次出现顺序；空/非法 ID 直接丢弃。
fn sanitize_ids(ids: Vec<String>, cap: usize) -> Vec<String> {
    let mut result = Vec::new();
    for id in ids {
        if !valid_item_id(&id)
            || is_ephemeral_match_action_id(&id)
            || result.iter().any(|existing| existing == &id)
        {
            continue;
        }
        result.push(id);
        if result.len() >= cap {
            break;
        }
    }
    result
}

/// 由 P07 真实条目构造 P09 条目；图标来自懒加载缓存，尚未加载时用中性文件占位。
///
/// `target` 保存受控本地路径供“复制路径/定位”菜单使用，不进入插件协议；
/// Store 应用没有本地路径时保持 `None`，菜单对应项禁用。
pub fn launcher_item_from_app_entry(entry: &AppEntry, icon: Option<IconSpec>) -> LauncherItem {
    LauncherItem {
        id: format!("app:{}", entry.id().as_str()),
        title: entry.title().to_owned(),
        subtitle: None,
        icon: icon.unwrap_or_else(|| IconSpec::Named("file".to_owned())),
        kind: ItemKind::Application,
        source: ItemSource::AppIndex,
        target: entry
            .target_path()
            .map(|path| path.to_string_lossy().into_owned()),
        accepts: Vec::new(),
        highlights: Vec::new(),
    }
}

/// 由当前 P07 索引构建全部应用条目目录；保留已懒加载的真实图标字节。
pub fn build_catalog(
    index: &AppIndex,
    loaded_icons: &HashMap<String, IconSpec>,
) -> HashMap<String, LauncherItem> {
    let mut catalog = HashMap::new();
    for entry in index.entries() {
        let id = format!("app:{}", entry.id().as_str());
        let item = launcher_item_from_app_entry(entry, loaded_icons.get(&id).cloned());
        catalog.insert(id, item);
    }
    catalog
}

/// 计算当前首页数据：最近/固定按持久化顺序过滤仍存在的条目，首次启动只展示
/// 真实索引中的应用推荐，不注入样例或未安装插件。
pub fn build_launcher_data(
    state: &LauncherPersistedState,
    catalog: &HashMap<String, LauncherItem>,
    context_matches: &[LauncherItem],
) -> LauncherData {
    let recent = state
        .recent_ids
        .iter()
        .filter_map(|id| catalog.get(id).cloned())
        .collect();
    let pinned = state
        .pinned_ids
        .iter()
        .filter_map(|id| catalog.get(id).cloned())
        .collect();
    let first_run = state.is_first_run();
    let mut suggested: Vec<LauncherItem> = if first_run {
        catalog
            .values()
            .filter(|item| item.kind == ItemKind::Application)
            .cloned()
            .collect()
    } else {
        Vec::new()
    };
    suggested.sort_by(|left, right| {
        left.title
            .to_lowercase()
            .cmp(&right.title.to_lowercase())
            .then_with(|| left.id.cmp(&right.id))
    });
    suggested.truncate(MAX_SUGGESTED_APPS);
    LauncherData {
        recent,
        pinned,
        suggested,
        discovered_tools: Vec::new(),
        first_run,
        search: None,
        context_matches: context_matches.to_vec(),
        aliases: state.aliases.clone(),
    }
}

/// 把 P08 契约结果与宿主计算的动作转换为 P09 视图结果。
///
/// 所有直接命中（应用、插件命令、自定义入口）都进入上组“搜索结果”，由网格按
/// 稳定 ID 去重；下组“匹配结果”只接收调用方按当前查询独立计算的可执行动作，
/// 因此存在名称搜索结果时仍能展示可用动作，也不会把名称命中误当成内容处理能力。
pub fn convert_search_outcome(
    outcome: &runba_search::SearchOutcome,
    catalog: &HashMap<String, LauncherItem>,
    matches: Vec<LauncherItem>,
) -> ViewSearchOutcome {
    let results = outcome
        .hits
        .iter()
        .map(|hit| ViewSearchHit::new(launcher_item_from_result(&hit.item, catalog)))
        .collect();
    ViewSearchOutcome {
        query: outcome.query.clone(),
        results,
        matches,
        instant: None,
    }
}

/// 契约条目转视图条目并覆盖宿主私有字段（真实图标、本地目标路径）。
fn launcher_item_from_result(
    item: &ResultItem,
    catalog: &HashMap<String, LauncherItem>,
) -> LauncherItem {
    let mut converted = LauncherItem::from_contract(item);
    if let Some(host_item) = catalog.get(&converted.id) {
        converted.icon = host_item.icon.clone();
        converted.accepts = host_item.accepts.clone();
        if converted.kind == ItemKind::Application {
            converted.target = host_item.target.clone();
        }
    }
    converted
}

/// 图标异步回调后同步更新已展示搜索结果的图标，避免下次查询前仍显示占位图标。
///
/// 上组现在同时包含应用与命令：只有应用需要用宿主目录覆盖启动目标，命令保留契约
/// 生成的动作目标，但仍同步真实图标与 accepts 元数据；下组内置插件中心动作不在
/// 目录中，补丁不会改写它。
pub fn patch_search_icons(
    outcome: &mut ViewSearchOutcome,
    catalog: &HashMap<String, LauncherItem>,
) {
    for hit in &mut outcome.results {
        if let Some(host_item) = catalog.get(&hit.item.id) {
            hit.item.icon = host_item.icon.clone();
            hit.item.accepts = host_item.accepts.clone();
            if hit.item.kind == ItemKind::Application {
                hit.item.target = host_item.target.clone();
            }
        }
        hit.highlights = hit.item.highlights.clone();
    }
    for item in &mut outcome.matches {
        if let Some(host_item) = catalog.get(&item.id) {
            item.icon = host_item.icon.clone();
            item.accepts = host_item.accepts.clone();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 临时内置匹配动作不得进入固定/最近/别名/历史，旧状态载入时直接清理。
    #[test]
    fn ephemeral_match_action_is_purged_and_rejected() {
        let builtin = runba_launcher_view::model::PLUGIN_CENTER_SEARCH_ACTION_ID;
        let state = LauncherPersistedState {
            aliases: [
                (builtin.to_owned(), "bad".to_owned()),
                ("app:a".to_owned(), "chat".to_owned()),
            ]
            .into_iter()
            .collect(),
            pinned_ids: vec![builtin.to_owned(), "app:a".to_owned()],
            recent_ids: vec![builtin.to_owned(), "app:a".to_owned()],
            history: vec![
                LauncherHistoryEvent {
                    id: builtin.to_owned(),
                    query: Some("wx".to_owned()),
                },
                LauncherHistoryEvent {
                    id: "app:a".to_owned(),
                    query: Some("chat".to_owned()),
                },
            ],
            window_pinned: true,
            ..Default::default()
        }
        .sanitized();
        assert!(!state.aliases.contains_key(builtin));
        assert!(state.aliases.contains_key("app:a"));
        assert_eq!(state.pinned_ids, vec!["app:a"]);
        assert_eq!(state.recent_ids, vec!["app:a"]);
        assert_eq!(state.history.len(), 1);
        assert_eq!(state.history[0].id, "app:a");
        assert!(state.window_pinned);

        let mut state = LauncherPersistedState::default();
        assert!(!state.set_pinned(builtin, true));
        assert!(state.aliases.is_empty());
        assert!(state.set_alias_checked(builtin, Some("bad")).is_err());
        state.record_launch(builtin, Some("wx"));
        assert!(state.recent_ids.is_empty());
        assert!(state.history.is_empty());
        let mut dirty = BTreeMap::new();
        dirty.insert(builtin.to_owned(), "bad".to_owned());
        assert!(state.replace_aliases_checked(dirty).is_err());
    }

    /// 插件执行及旧快照的正文均不进入持久化历史；普通应用查询学习仍可用。
    #[test]
    fn plugin_history_omits_sensitive_input_and_sanitizes_legacy() {
        let mut state = LauncherPersistedState::default();
        state.record_launch(
            "plugin:qr:generate",
            Some("https://example.test/?token=secret"),
        );
        state.record_launch("app:editor", Some("edit"));
        assert_eq!(state.history[0].query, None);
        assert_eq!(state.history[1].query.as_deref(), Some("edit"));
        state.history[0].query = Some("{\"password\":\"secret\"}".into());
        assert_eq!(state.sanitized().history[0].query, None);
    }

    /// 旧版的自定义动作参数既不能随原快照重放，也不能在清理后再次落盘。
    /// 单独保留应用的查询学习作对照，避免误关全部历史。
    #[test]
    fn custom_history_is_usage_only_before_and_after_sanitizing() {
        let legacy: LauncherPersistedState = serde_json::from_value(serde_json::json!({
            "version": 1,
            "recentIds": ["user:custom:2", "user:custom:1"],
            "history": [
                {"id":"user:custom:1", "query":"cmd private-argument"},
                {"id":"user:custom:2", "query":"web private-search"},
                {"id":"user:custom:1", "query":"cmd private-again"},
                {"id":"plugin:demo:run", "query":"private-plugin"}
            ]
        }))
        .unwrap();
        let clean = legacy.clone().sanitized();
        for state in [&legacy, &clean] {
            let mut engine = SearchEngine::new();
            state.apply_to_engine(&mut engine);
            assert_eq!(engine.history_len(), 3);
            assert_eq!(engine.query_history_len(), 0, "仅重放全局使用频率");
        }
        assert_eq!(clean.recent_ids, legacy.recent_ids);
        assert_eq!(clean.history.len(), legacy.history.len());
        assert!(clean.history.iter().all(|event| event.query.is_none()));
        assert!(!serde_json::to_string(&clean).unwrap().contains("private-"));
        let mut fresh = LauncherPersistedState::default();
        fresh.record_launch("user:custom:3", Some("note private-template"));
        fresh.record_launch("app:editor", Some("edit"));
        assert_eq!(fresh.history[0].query, None);
        assert_eq!(fresh.history[1].query.as_deref(), Some("edit"));
        let mut engine = SearchEngine::new();
        fresh.apply_to_engine(&mut engine);
        assert_eq!(engine.history_len(), 2);
        assert_eq!(engine.query_history_len(), 1);
    }

    /// 持久化状态需要裁剪超限列表、过滤非法项并保留最近/固定顺序。
    #[test]
    fn persisted_state_sanitizes_limits_and_invalid_entries() {
        let mut aliases = BTreeMap::new();
        aliases.insert("app:a".to_owned(), "  chat  ".to_owned());
        aliases.insert("bad\nid".to_owned(), "x".to_owned());
        aliases.insert("app:b".to_owned(), "bad\u{0007}alias".to_owned());
        let pinned_ids: Vec<String> = (0..30).map(|index| format!("app:p{index}")).collect();
        let recent_ids = vec!["app:r1".to_owned(), "app:r1".to_owned(), "".to_owned()];
        let history = vec![
            LauncherHistoryEvent {
                id: "app:a".to_owned(),
                query: Some("  co  ".to_owned()),
            },
            LauncherHistoryEvent {
                id: "bad\n".to_owned(),
                query: None,
            },
        ];
        let state = LauncherPersistedState {
            version: 99,
            aliases,
            pinned_ids,
            recent_ids,
            history,
            window_pinned: true,
        }
        .sanitized();
        assert!(state.window_pinned);
        assert_eq!(state.version, PERSISTED_STATE_VERSION);
        assert_eq!(state.aliases.len(), 1);
        assert_eq!(state.aliases.get("app:a").map(String::as_str), Some("chat"));
        assert_eq!(state.pinned_ids.len(), MAX_PINNED_ITEMS);
        assert_eq!(state.pinned_ids[0], "app:p0");
        assert_eq!(state.recent_ids, vec!["app:r1"]);
        assert_eq!(state.history.len(), 1);
        assert_eq!(state.history[0].query.as_deref(), Some("co"));
    }

    /// 启动成功后最近与历史按时间更新、去重并裁剪；失败不记录由调用方保证。
    #[test]
    fn launch_recording_updates_recent_and_bounded_history() {
        let mut state = LauncherPersistedState::default();
        assert!(state.is_first_run());
        for index in 0..600 {
            state.record_launch(&format!("app:{index}"), Some(&format!("q{index}")));
        }
        assert_eq!(state.recent_ids.len(), MAX_RECENT_ITEMS);
        assert_eq!(state.recent_ids[0], "app:599");
        assert_eq!(state.history.len(), MAX_HISTORY_EVENTS);
        state.record_launch("app:10", None);
        assert_eq!(state.recent_ids[0], "app:10");
        assert_eq!(
            state.recent_ids.iter().filter(|id| *id == "app:10").count(),
            1
        );
        assert_eq!(state.history.last().map(|e| e.query.clone()), Some(None));
        assert!(!state.is_first_run());
    }

    /// 固定追加与上限、别名设置/清除和失效移除保持视图规则一致。
    #[test]
    fn pinned_and_alias_state_follow_view_rules() {
        let mut state = LauncherPersistedState::default();
        assert!(state.set_pinned("app:a", true));
        assert!(!state.set_pinned("app:a", true));
        assert!(!state.set_pinned("app:b", false));
        for index in 0..30 {
            state.set_pinned(&format!("app:p{index}"), true);
        }
        assert_eq!(state.pinned_ids.len(), MAX_PINNED_ITEMS);
        assert_eq!(state.pinned_ids.last().map(String::as_str), Some("app:p29"));
        assert!(state.set_alias("app:a", Some("  chat ")));
        assert_eq!(state.aliases.get("app:a").map(String::as_str), Some("chat"));
        assert!(state.set_alias("app:a", None));
        assert!(!state.aliases.contains_key("app:a"));
        assert!(state.remove_items(["app:p29"]));
        assert!(!state.pinned_ids.iter().any(|id| id == "app:p29"));
    }

    /// 固定项重排按稳定 ID 合并可见顺序，保留目录中隐藏的固定项且拒绝不完整批次。
    #[test]
    fn pinned_reorder_preserves_hidden_ids_and_rejects_duplicates() {
        let mut state = LauncherPersistedState {
            pinned_ids: vec![
                "app:a".to_owned(),
                "plugin:hidden:cmd".to_owned(),
                "app:b".to_owned(),
                "app:z-hidden".to_owned(),
                "app:c".to_owned(),
            ],
            ..Default::default()
        };
        assert!(state.reorder_pinned_visible(&[
            "app:c".to_owned(),
            "app:a".to_owned(),
            "app:b".to_owned(),
        ]));
        assert_eq!(
            state.pinned_ids,
            vec![
                "app:c".to_owned(),
                "plugin:hidden:cmd".to_owned(),
                "app:a".to_owned(),
                "app:z-hidden".to_owned(),
                "app:b".to_owned(),
            ]
        );
        let before = state.pinned_ids.clone();
        assert!(!state.reorder_pinned_visible(&["app:a".to_owned(), "app:a".to_owned(),]));
        assert!(!state.reorder_pinned_visible(&["app:missing".to_owned()]));
        assert!(!state.reorder_pinned_visible(&["app:a".to_owned(), "app:missing".to_owned(),]));
        assert_eq!(state.pinned_ids, before);
    }

    /// 旧持久化状态缺少 windowPinned 时按未固定恢复；新状态可完整往返保留固定值。
    #[test]
    fn window_pinned_defaults_for_legacy_state_and_roundtrips() {
        let legacy = serde_json::json!({
            "version": 1,
            "aliases": {},
            "pinnedIds": ["app:a"],
            "recentIds": ["app:b"],
            "history": [],
        });
        let decoded: LauncherPersistedState =
            serde_json::from_value(legacy).expect("旧状态可反序列化");
        assert!(!decoded.window_pinned);
        assert_eq!(decoded.pinned_ids, vec!["app:a"]);

        let pinned = LauncherPersistedState {
            window_pinned: true,
            ..Default::default()
        }
        .sanitized();
        let value = serde_json::to_value(&pinned).expect("状态可序列化");
        assert_eq!(value["windowPinned"], serde_json::Value::Bool(true));
        let roundtrip: LauncherPersistedState = serde_json::from_value(value).expect("状态可回读");
        assert!(roundtrip.window_pinned);
    }

    /// 别名冲突不覆盖旧值，设置页整组别名互换可原子生效，损坏重复项只保留首个。
    #[test]
    fn alias_conflicts_and_swaps_match_settings_validation() {
        let mut state = LauncherPersistedState::default();
        assert!(state.set_alias("app:a", Some("demo")));
        assert!(state.set_alias("app:b", Some("other")));
        assert_eq!(
            state.set_alias_checked("app:b", Some("DEMO")).unwrap_err(),
            "别名 `DEMO` 已被占用"
        );
        assert_eq!(
            state.aliases.get("app:b").map(String::as_str),
            Some("other")
        );
        assert!(state.set_alias_checked("app:b", Some("两个 词")).is_err());
        assert!(
            state
                .set_alias_checked("app:b", Some(&"a".repeat(65)))
                .is_err()
        );
        let swapped: BTreeMap<String, String> = [
            ("app:a".to_owned(), "other".to_owned()),
            ("app:b".to_owned(), "demo".to_owned()),
        ]
        .into_iter()
        .collect();
        assert!(state.replace_aliases_checked(swapped).unwrap());
        assert_eq!(
            state.aliases.get("app:a").map(String::as_str),
            Some("other")
        );
        assert_eq!(state.aliases.get("app:b").map(String::as_str), Some("demo"));

        let sanitized = LauncherPersistedState {
            window_pinned: false,
            aliases: [
                ("app:a".to_owned(), "Demo".to_owned()),
                ("app:b".to_owned(), "demo".to_owned()),
                ("app:c".to_owned(), "demo".to_owned()),
                ("app:d".to_owned(), "bad alias".to_owned()),
            ]
            .into_iter()
            .collect(),
            ..Default::default()
        }
        .sanitized();
        assert_eq!(sanitized.aliases.len(), 1);
        assert_eq!(
            sanitized.aliases.get("app:a").map(String::as_str),
            Some("Demo")
        );
    }
}
