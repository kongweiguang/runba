// @author kongweiguang

//! 本地内存搜索引擎核心。
//!
//! 引擎只持有内存条目、别名和有界历史：应用来自 `runba-app-index` 的稳定
//! `AppEntry`，命令/自定义入口由 P10 以 `CommandItem` 注入；所有结果都转换为
//! 契约 v1 的 `ResultItem`，供 UI/P10 直接使用或经 `LauncherItem::from_contract`
//! 转成视图模型。搜索过程不读磁盘、不启动进程、不访问系统剪贴板或网络，
//! 也不保留展示名历史——别名和历史都绑定稳定 `ItemId`。
//!
//! 匹配优先级固定为：自定义别名 > 精确命令 > 名称/单词/关键词前缀 >
//! 拼音与首字母 > nucleo 模糊匹配；同一档内再叠加有上限的历史频率、
//! 查询绑定选择与最近时间加分，最后按规范化标题和稳定 ID 确定性排序。

use std::collections::{BTreeMap, HashSet};

use nucleo_matcher::Matcher;
use runba_app_index::{AppEntry, AppIndex};
use runba_contracts::{
    Action, ApplicationSource, Icon, ItemId, MatchField, MatchRange, PluginRef, ResultItem,
    ResultKind, ResultMatch, ResultSet, ResultSource, validate_result_item,
};

use crate::error::SearchError;
use crate::history::SearchHistory;
use crate::matcher::{FuzzyBuffers, fuzzy_match_normalized, fuzzy_match_stream, new_matcher};
use crate::normalize::{
    CollectRanges, NormalizedText, extract_command_argument, normalize_text, normalized_query_key,
};
use crate::pinyin::{PinyinIndex, PinyinMatchKind};
use crate::session::{CancellationToken, SearchRequest};

const DEFAULT_MAX_RESULTS: usize = 50;
const MAX_RESULTS: usize = 200;
const MAX_HISTORY_CAPACITY: usize = 4096;
const MAX_QUERY_HISTORY_CAPACITY: usize = 1024;
const MAX_KEYWORDS: usize = 16;
const MAX_KEYWORD_CHARS: usize = 64;
const MAX_ALIAS_CHARS: usize = 128;

/// 搜索引擎配置；容量都有上界，调用方不能通过配置让历史无限增长或结果
/// 超过契约 `ResultSet` 的 200 条上限。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SearchConfig {
    /// 单次搜索最多返回的结果条数（钳制到 1–200，默认 50）。
    pub max_results: usize,
    /// 全局使用历史最多保留的稳定 ID 数（0 表示关闭，最大 4096）。
    pub history_capacity: usize,
    /// 查询绑定历史最多保留的“查询×条目”记录数（0 表示关闭，最大 1024）。
    pub query_history_capacity: usize,
}

impl Default for SearchConfig {
    /// 默认上限兼顾启动器单屏展示与后台内存占用：50 条结果、256 条全局
    /// 历史、128 条查询绑定历史。
    fn default() -> Self {
        Self {
            max_results: DEFAULT_MAX_RESULTS,
            history_capacity: 256,
            query_history_capacity: 128,
        }
    }
}

impl SearchConfig {
    /// 把调用方配置钳制到安全上界；避免结果为 0 条或历史容量无界。
    pub fn sanitized(mut self) -> Self {
        self.max_results = self.max_results.clamp(1, MAX_RESULTS);
        self.history_capacity = self.history_capacity.min(MAX_HISTORY_CAPACITY);
        self.query_history_capacity = self.query_history_capacity.min(MAX_QUERY_HISTORY_CAPACITY);
        self
    }
}

/// 命中规则种类；其 `tier` 顺序与计划第四节的优先级一致，公开给 UI/P10
/// 用于调试排序或展示匹配来源，避免调用方反向解析契约 `match.field`。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum MatchKind {
    /// 自定义别名命中（精确、前缀、拼音或模糊）。
    Alias,
    /// 命令标题、关键词或命令前缀精确命中（支持“命令 参数”）。
    ExactCommand,
    /// 标题、单词边界、副标题或关键词前缀命中。
    Prefix,
    /// 完整拼音前缀/精确命中。
    Pinyin,
    /// 拼音首字母前缀/精确命中。
    Initials,
    /// nucleo-matcher 模糊匹配。
    Fuzzy,
}

impl MatchKind {
    /// 档位编号越小优先级越高；拼音与首字母同属计划中的同一优先级。
    pub fn tier(self) -> u8 {
        match self {
            Self::Alias => 0,
            Self::ExactCommand => 1,
            Self::Prefix => 2,
            Self::Pinyin | Self::Initials => 3,
            Self::Fuzzy => 4,
        }
    }

    /// 稳定的字符串标签，供诊断和文档引用。
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Alias => "alias",
            Self::ExactCommand => "exact-command",
            Self::Prefix => "prefix",
            Self::Pinyin => "pinyin",
            Self::Initials => "initials",
            Self::Fuzzy => "fuzzy",
        }
    }
}

/// P10/插件层注入搜索索引的命令或自定义入口。
///
/// `source = Plugin` 时条目必须是 `plugin:<pluginId>:<commandId>` 并携带
/// `plugin` 引用；`source = Builtin/User` 时是自定义搜索结果（如 `gh rust`
/// 这类前缀命令）。条目在写入前会通过契约 v1 `validate_result_item` 校验。
#[derive(Debug, Clone, PartialEq)]
pub struct CommandItem {
    pub id: ItemId,
    pub title: String,
    pub subtitle: Option<String>,
    /// 用于命令精确匹配、前缀匹配与模糊匹配的关键词列表（最多 16 个）。
    pub keywords: Vec<String>,
    pub source: ResultSource,
    pub plugin: Option<PluginRef>,
    pub icon: Option<Icon>,
    pub primary_action: Action,
    pub actions: Vec<Action>,
}

impl CommandItem {
    /// 构造最小命令条目；`source` 决定契约 `kind`（Plugin -> Command，
    /// Builtin/User -> Custom），AppIndex 来源由应用索引同步路径维护，这里拒绝。
    pub fn new(
        id: ItemId,
        title: impl Into<String>,
        source: ResultSource,
        primary_action: Action,
    ) -> Self {
        Self {
            id,
            title: title.into(),
            subtitle: None,
            keywords: Vec::new(),
            source,
            plugin: None,
            icon: None,
            primary_action,
            actions: Vec::new(),
        }
    }

    /// 以插件引用构造稳定 ID `plugin:<pluginId>:<commandId>`，避免调用方
    /// 手拼 ID 与 `PluginRef` 不一致导致契约校验失败。
    pub fn plugin(plugin: PluginRef, title: impl Into<String>, primary_action: Action) -> Self {
        let id = ItemId(format!(
            "plugin:{}:{}",
            plugin.plugin_id.as_str(),
            plugin.command_id.as_str()
        ));
        Self {
            id,
            title: title.into(),
            subtitle: None,
            keywords: Vec::new(),
            source: ResultSource::Plugin,
            plugin: Some(plugin),
            icon: None,
            primary_action,
            actions: Vec::new(),
        }
    }

    /// 设置副标题；用于展示补充说明并参与前缀/模糊匹配。
    pub fn with_subtitle(mut self, subtitle: impl Into<String>) -> Self {
        self.subtitle = Some(subtitle.into());
        self
    }

    /// 设置命令关键词；关键词参与精确命令、前缀与模糊匹配。
    pub fn with_keywords<I, S>(mut self, keywords: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        self.keywords = keywords.into_iter().map(Into::into).collect();
        self
    }

    /// 设置条目图标；插件来源不能使用宿主应用图标，由契约校验兜底。
    pub fn with_icon(mut self, icon: Icon) -> Self {
        self.icon = Some(icon);
        self
    }

    /// 设置附加动作；主操作不能重复出现在附加动作中，由契约校验兜底。
    pub fn with_actions<I>(mut self, actions: I) -> Self
    where
        I: IntoIterator<Item = Action>,
    {
        self.actions = actions.into_iter().collect();
        self
    }
}

/// 单条搜索结果：契约 `ResultItem` 加上稳定命中种类、排序分值与命令参数。
#[derive(Debug, Clone, PartialEq)]
pub struct SearchHit {
    /// 可直接写入 `ResultSet` 或转成 P09 `LauncherItem` 的契约条目。
    pub item: ResultItem,
    /// 命中的规则类别。
    pub match_kind: MatchKind,
    /// 档内排序分（基础匹配分 + 有界历史加分）；仅用于诊断，不跨档比较。
    pub score: i64,
    /// 精确命令带参数命中时的原始参数（如 `gh rust` 中的 `rust`），
    /// 由 P10 传给自定义搜索模板；普通条目为 `None`。
    pub command_argument: Option<String>,
}

impl SearchHit {
    /// 返回稳定条目 ID。
    pub fn id(&self) -> &ItemId {
        &self.item.id
    }

    /// 返回契约命中字段与原文范围（按字符计，已排序、不重叠、最多 8 个）。
    pub fn match_field(&self) -> Option<MatchField> {
        self.item.r#match.as_ref().map(|matched| matched.field)
    }

    /// 返回命中原文范围；无命中元数据时返回空切片。
    pub fn ranges(&self) -> &[MatchRange] {
        self.item
            .r#match
            .as_ref()
            .map(|matched| matched.ranges.as_slice())
            .unwrap_or(&[])
    }
}

/// 一次搜索的完整结果；携带查询代次与修剪后的查询文本，供会话和 UI
/// 判断结果是否属于当前输入。`generation == 0` 表示直接调用无会话搜索。
#[derive(Debug, Clone, PartialEq)]
pub struct SearchOutcome {
    pub generation: u64,
    pub query: String,
    pub hits: Vec<SearchHit>,
}

impl SearchOutcome {
    /// 结果条数。
    pub fn len(&self) -> usize {
        self.hits.len()
    }

    /// 是否没有任何命中；空输入与无结果都返回空列表。
    pub fn is_empty(&self) -> bool {
        self.hits.is_empty()
    }

    /// 以引用方式遍历契约结果条目，便于 UI/P10 不克隆条目直接映射。
    pub fn result_items(&self) -> impl Iterator<Item = &ResultItem> {
        self.hits.iter().map(|hit| &hit.item)
    }

    /// 克隆为契约 `ResultSet`；调用方可用 `validate_result_set` 再校验，
    /// 也便于直接写入 P03 样例系统或传输层。
    pub fn result_set(&self) -> ResultSet {
        ResultSet {
            items: self.hits.iter().map(|hit| hit.item.clone()).collect(),
        }
    }
}

/// 别名条目：保存展示原文与预计算的规范化/拼音索引，搜索时无需重新解析。
#[derive(Debug, Clone)]
struct AliasEntry {
    raw: String,
    normalized: NormalizedText,
    pinyin: PinyinIndex,
}

/// 索引内条目：契约基础条目 + 预计算匹配文本，避免每次查询重复标准化。
/// 应用条目额外携带展示去重键：同一真实目标仅来源说明参数不同时只展示一条，
/// 但底层稳定 ID、固定与历史记录仍保留在索引中。
#[derive(Debug, Clone)]
struct IndexedEntry {
    base: ResultItem,
    title: NormalizedText,
    pinyin: PinyinIndex,
    subtitle: Option<NormalizedText>,
    keywords: Vec<NormalizedText>,
    dedup_key: Option<String>,
}

impl IndexedEntry {
    /// 构造索引条目并预计算标题、拼音、副标题与关键词的规范化结果。
    /// 契约校验由调用方在写入前完成；应用条目由 P07 保证合法。
    fn new(base: ResultItem, keywords: Vec<String>) -> Self {
        let title = normalize_text(&base.title, false);
        let pinyin = PinyinIndex::build(&title);
        let subtitle = base
            .subtitle
            .as_deref()
            .map(|subtitle| normalize_text(subtitle, false));
        let keywords = keywords
            .iter()
            .map(|keyword| normalize_text(keyword, false))
            .collect();
        Self {
            base,
            title,
            pinyin,
            subtitle,
            keywords,
            dedup_key: None,
        }
    }
}

/// 单条候选的匹配详情；由各匹配阶段返回，最后与历史加分合并排序。
#[derive(Debug, Clone)]
struct EntryMatch {
    kind: MatchKind,
    base_score: i64,
    field: MatchField,
    ranges: Vec<MatchRange>,
    command_argument: Option<String>,
}

impl EntryMatch {
    /// 构造匹配详情；空范围不会成为有效命中，调用方调用前已过滤。
    fn new(kind: MatchKind, base_score: i64, field: MatchField, ranges: Vec<MatchRange>) -> Self {
        Self {
            kind,
            base_score,
            field,
            ranges,
            command_argument: None,
        }
    }
}

/// 排序候选：持有条目引用和最终档内分数，排序时不复制契约动作对象。
struct Candidate<'a> {
    entry: &'a IndexedEntry,
    matched: EntryMatch,
    total_score: i64,
}

/// 本地内存搜索引擎。索引更新、别名与历史记录需要 `&mut self`；搜索只读
/// `&self`，可放在锁外或后台线程执行。类型是 `Send + Sync`，但不自行创建线程，
/// 由 P10 决定搜索在线程池还是当前线程运行。
#[derive(Debug)]
pub struct SearchEngine {
    config: SearchConfig,
    entries: BTreeMap<String, IndexedEntry>,
    aliases: BTreeMap<String, AliasEntry>,
    history: SearchHistory,
}

impl Default for SearchEngine {
    /// 默认配置与空的索引/别名/历史；等价于 `SearchEngine::new()`。
    fn default() -> Self {
        Self::new()
    }
}

impl SearchEngine {
    /// 用默认容量创建空引擎。
    pub fn new() -> Self {
        Self::with_config(SearchConfig::default())
    }

    /// 用给定配置创建空引擎；配置先经过 `sanitized` 钳制到安全上界。
    pub fn with_config(config: SearchConfig) -> Self {
        let config = config.sanitized();
        let history = SearchHistory::new(config.history_capacity, config.query_history_capacity);
        Self {
            config,
            entries: BTreeMap::new(),
            aliases: BTreeMap::new(),
            history,
        }
    }

    /// 只读返回实际生效的配置。
    pub fn config(&self) -> &SearchConfig {
        &self.config
    }

    /// 用 `AppIndex::entries()` 整体替换应用条目；保留命令/自定义条目、别名
    /// 与历史，因为别名/历史绑定稳定 ID，应用改名或来源变化不会丢失学习结果。
    /// 返回实际写入的应用条目数。
    pub fn sync_app_index(&mut self, index: &AppIndex) -> usize {
        self.replace_apps(index.entries())
    }

    /// 从 P07 应用索引条目构建内存索引；先整体替换旧应用条目，再插入新条目。
    /// 条目字段直接来自 `AppEntry` 的受控动作和图标，不读取路径、不加载图标。
    pub fn replace_apps<'a, I>(&mut self, entries: I) -> usize
    where
        I: IntoIterator<Item = &'a AppEntry>,
    {
        // 先按稳定 ID 去重成新集合，再一次性移除旧应用条目；命令条目与
        // 别名/历史不参与替换，避免同步应用时丢掉插件命令或学习结果。
        let mut fresh: BTreeMap<String, IndexedEntry> = BTreeMap::new();
        for entry in entries {
            // 旧快照可能尚未经过新版发现过滤；搜索层跳过卸载器和辅助程序，
            // 待后台增量刷新将其从持久化快照中清理。
            if !entry.is_searchable() {
                continue;
            }
            let indexed = entry_from_app(entry);
            fresh.insert(indexed.base.id.0.clone(), indexed);
        }
        self.entries
            .retain(|_, entry| entry.base.kind != ResultKind::Application);
        let mut inserted = 0;
        for (id, entry) in fresh {
            if self.entries.contains_key(&id) {
                continue;
            }
            self.entries.insert(id, entry);
            inserted += 1;
        }
        inserted
    }

    /// 用 `AppIndex` 构建引擎的便捷入口；先同步应用条目再返回空历史引擎。
    pub fn from_app_index(index: &AppIndex) -> Self {
        let mut engine = Self::new();
        engine.sync_app_index(index);
        engine
    }

    /// 插入或替换一条插件命令/自定义入口；同一稳定 ID 更新会保留别名与历史。
    /// 条目会先通过契约 v1 校验，非法条目返回 `InvalidCommand` 且不改动索引。
    pub fn upsert_command(&mut self, command: CommandItem) -> Result<(), SearchError> {
        let entry = build_command_entry(command)?;
        let id = entry.base.id.0.clone();
        if let Some(existing) = self.entries.get(&id)
            && existing.base.kind == ResultKind::Application
        {
            return Err(SearchError::InvalidCommand("命令条目不能覆盖应用条目"));
        }
        self.entries.insert(id, entry);
        Ok(())
    }

    /// 原子整体替换命令/自定义条目：全部校验并检查重复 ID 后才切换，失败时
    /// 保留原索引；应用条目、别名与历史不受影响。返回新的命令条目数量。
    pub fn replace_commands(&mut self, commands: Vec<CommandItem>) -> Result<usize, SearchError> {
        let mut fresh = BTreeMap::new();
        for command in commands {
            let entry = build_command_entry(command)?;
            let id = entry.base.id.0.clone();
            if fresh.insert(id, entry).is_some() {
                return Err(SearchError::InvalidCommand("命令条目 ID 重复"));
            }
        }
        for id in fresh.keys() {
            if let Some(existing) = self.entries.get(id)
                && existing.base.kind == ResultKind::Application
            {
                return Err(SearchError::InvalidCommand("命令条目 ID 与应用条目冲突"));
            }
        }
        self.entries
            .retain(|_, entry| entry.base.kind == ResultKind::Application);
        let count = fresh.len();
        for (id, entry) in fresh {
            self.entries.insert(id, entry);
        }
        Ok(count)
    }

    /// 移除一条命令/自定义条目；不会移除应用条目，返回是否真的删除。
    pub fn remove_command(&mut self, id: &ItemId) -> bool {
        let Some(existing) = self.entries.get(id.as_str()) else {
            return false;
        };
        if existing.base.kind == ResultKind::Application {
            return false;
        }
        self.entries.remove(id.as_str()).is_some()
    }

    /// 当前索引条目总数（应用 + 命令/自定义）。
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// 索引是否为空。
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// 按稳定 ID 查询条目的基础契约条目（不含本次查询的 `match` 字段）。
    pub fn get(&self, id: &ItemId) -> Option<&ResultItem> {
        self.entries.get(id.as_str()).map(|entry| &entry.base)
    }

    /// 设置某稳定 ID 的自定义别名；别名优先于精确命令和前缀匹配，并在
    /// 条目改名/重新同步后仍随稳定 ID 保留。别名会统一 trim、做 NFKC 小写化
    /// 并限制 1–128 字符，不允许控制字符。
    pub fn set_alias(&mut self, id: &ItemId, alias: &str) -> Result<(), SearchError> {
        let trimmed = alias.trim();
        if trimmed.is_empty()
            || trimmed.chars().count() > MAX_ALIAS_CHARS
            || trimmed.chars().any(char::is_control)
        {
            return Err(SearchError::InvalidAlias);
        }
        let normalized = normalize_text(trimmed, true);
        if normalized.norm_len() == 0 {
            return Err(SearchError::InvalidAlias);
        }
        let pinyin = PinyinIndex::build(&normalized);
        self.aliases.insert(
            id.0.clone(),
            AliasEntry {
                raw: trimmed.to_owned(),
                normalized,
                pinyin,
            },
        );
        Ok(())
    }

    /// 清除指定 ID 的别名，返回之前是否存在别名。
    pub fn clear_alias(&mut self, id: &ItemId) -> bool {
        self.aliases.remove(id.as_str()).is_some()
    }

    /// 读取某 ID 当前别名的展示原文。
    pub fn alias(&self, id: &ItemId) -> Option<&str> {
        self.aliases
            .get(id.as_str())
            .map(|alias| alias.raw.as_str())
    }

    /// 记录一次未绑定输入的使用（例如首页直接启动），只更新全局频率/最近时间。
    pub fn record_use(&mut self, id: &ItemId) {
        self.history.record_use(id.as_str());
    }

    /// 记录用户在某个输入下选择了某条目；同时更新全局历史与“相同输入
    /// 历史选择”亲和度，用于 `co` 在 Code/Codex 之间按用户习惯重排。
    pub fn record_selection(&mut self, id: &ItemId, query: &str) {
        self.history.record_selection(id.as_str(), query);
    }

    /// 清空全部历史学习数据（隐私设置或退出前清理）。
    pub fn clear_history(&mut self) {
        self.history.clear();
    }

    /// 当前全局历史条数。
    pub fn history_len(&self) -> usize {
        self.history.len()
    }

    /// 当前查询绑定历史的总条目数（查询×条目）。
    pub fn query_history_len(&self) -> usize {
        self.history.query_len()
    }

    /// 直接同步搜索（无会话代次，结果 `generation == 0`）；空白输入返回空结果。
    /// 需要取消/迟到结果保护时使用 `search_cancelable` 或 `QuerySession`。
    pub fn search(&self, query: &str) -> SearchOutcome {
        let cancel = CancellationToken::new();
        match self.search_internal(query, 0, &cancel) {
            Ok(outcome) => outcome,
            Err(_) => SearchOutcome {
                generation: 0,
                query: query.trim().to_owned(),
                hits: Vec::new(),
            },
        }
    }

    /// 带协作取消令牌的同步搜索；取消后返回 `SearchError::Cancelled`，
    /// 调用方不应把取消结果当作空结果展示或写入历史。
    pub fn search_cancelable(
        &self,
        query: &str,
        cancel: &CancellationToken,
    ) -> Result<SearchOutcome, SearchError> {
        self.search_internal(query, 0, cancel)
    }

    /// 执行会话票据对应的查询：先检查令牌，再以票据代次搜索并返回结果；
    /// 结果仍须通过 `QuerySession::accept` 核验，旧代次会被会话拒绝。
    pub fn search_request(&self, request: &SearchRequest) -> Result<SearchOutcome, SearchError> {
        let cancel = request.cancellation();
        if cancel.is_cancelled() {
            return Err(SearchError::Cancelled);
        }
        self.search_internal(request.query(), request.generation(), &cancel)
    }

    /// 实际执行查询：预处理查询、遍历条目匹配、合并有界历史加分、确定性排序
    /// 并截断。每 64 个条目检查一次取消，既保证长索引的响应性，又不让原子
    /// 检查成为 1 万条基准的主要成本。
    fn search_internal(
        &self,
        query: &str,
        generation: u64,
        cancel: &CancellationToken,
    ) -> Result<SearchOutcome, SearchError> {
        if cancel.is_cancelled() {
            return Err(SearchError::Cancelled);
        }
        let trimmed = query.trim();
        if trimmed.is_empty() {
            return Ok(SearchOutcome {
                generation,
                query: String::new(),
                hits: Vec::new(),
            });
        }
        let query_norm = normalize_text(trimmed, true);
        if query_norm.norm_len() == 0 {
            return Ok(SearchOutcome {
                generation,
                query: trimmed.to_owned(),
                hits: Vec::new(),
            });
        }
        let query_compact: String = query_norm
            .chars
            .iter()
            .map(|mapped| mapped.ch)
            .filter(|ch| ch.is_alphanumeric())
            .collect();
        let query_key = normalized_query_key(trimmed);
        let mut matcher: Matcher = new_matcher();
        let mut buffers = FuzzyBuffers::new();
        let mut candidates: Vec<Candidate<'_>> = Vec::new();
        for (index, entry) in self.entries.values().enumerate() {
            if index % 64 == 0 && cancel.is_cancelled() {
                return Err(SearchError::Cancelled);
            }
            let alias = self.aliases.get(entry.base.id.as_str());
            let Some(matched) = evaluate_entry(
                entry,
                alias,
                trimmed,
                &query_norm,
                &query_compact,
                &mut matcher,
                &mut buffers,
            ) else {
                continue;
            };
            let bonus = self.history.bonus(entry.base.id.as_str(), &query_key);
            let total_score = matched.base_score + bonus;
            candidates.push(Candidate {
                entry,
                matched,
                total_score,
            });
        }
        if cancel.is_cancelled() {
            return Err(SearchError::Cancelled);
        }
        candidates.sort_by(|left, right| {
            left.matched
                .kind
                .tier()
                .cmp(&right.matched.kind.tier())
                .then_with(|| right.total_score.cmp(&left.total_score))
                .then_with(|| {
                    application_source_priority(left.entry.base.application_source).cmp(
                        &application_source_priority(right.entry.base.application_source),
                    )
                })
                .then_with(|| left.entry.title.text.cmp(&right.entry.title.text))
                .then_with(|| left.entry.base.id.0.cmp(&right.entry.base.id.0))
        });
        // 同一应用在来源/启动场景参数不同时只保留当前查询下排序最优的一条：
        // 同分优先更直接的来源，历史使用过的变体因历史加分自然胜出；不同
        // 有效目标或不同 profile 参数的去重键不同，不会被合并。
        let mut seen_apps = HashSet::new();
        candidates.retain(|candidate| match &candidate.entry.dedup_key {
            Some(key) => seen_apps.insert(key.clone()),
            None => true,
        });
        candidates.truncate(self.config.max_results);
        let hits = candidates
            .into_iter()
            .map(|candidate| {
                let mut item = candidate.entry.base.clone();
                item.r#match = Some(ResultMatch {
                    field: candidate.matched.field,
                    ranges: candidate.matched.ranges,
                });
                SearchHit {
                    item,
                    match_kind: candidate.matched.kind,
                    score: candidate.total_score,
                    command_argument: candidate.matched.command_argument,
                }
            })
            .collect();
        Ok(SearchOutcome {
            generation,
            query: trimmed.to_owned(),
            hits,
        })
    }
}

/// 从 P07 应用条目构造索引条目；不读取目标路径或图标文件，只使用展示字段
/// 和 P07 已生成并受契约约束的动作/图标引用。
fn entry_from_app(entry: &AppEntry) -> IndexedEntry {
    let base = ResultItem {
        id: ItemId(format!("app:{}", entry.id().as_str())),
        kind: ResultKind::Application,
        title: entry.title().to_owned(),
        subtitle: None,
        icon: Some(entry.icon()),
        source: ResultSource::AppIndex,
        application_source: Some(entry.source()),
        plugin: None,
        r#match: None,
        primary_action: entry.launch_action(),
        actions: Some(vec![entry.reveal_action()]),
    };
    debug_assert!(
        validate_result_item(&base).is_ok(),
        "P07 AppEntry 应始终生成合法的 v1 结果条目"
    );
    let mut indexed = IndexedEntry::new(base, Vec::new());
    indexed.dedup_key = Some(entry.dedup_key());
    indexed
}

/// 应用来源的展示优先顺序与 P07 发现合并规则一致：同一逻辑应用来自多个
/// 来源时优先开始菜单等用户直觉入口，避免 App Paths 原始可执行名抢占标题。
fn application_source_priority(source: Option<ApplicationSource>) -> u8 {
    match source {
        Some(ApplicationSource::StartMenu) => 0,
        Some(ApplicationSource::Desktop) => 1,
        Some(ApplicationSource::UserDirectory) => 2,
        Some(ApplicationSource::Applications) => 3,
        Some(ApplicationSource::LaunchServices) => 4,
        Some(ApplicationSource::AppPaths) => 5,
        Some(ApplicationSource::Store) => 6,
        Some(ApplicationSource::XdgData) => 7,
        Some(ApplicationSource::Flatpak) => 8,
        None => 9,
    }
}

/// 校验并构造命令/自定义条目：关键词数量/长度与契约字段都先检查，失败时
/// 返回固定原因且不修改引擎状态，保证 `replace_commands` 的原子性。
fn build_command_entry(command: CommandItem) -> Result<IndexedEntry, SearchError> {
    if command.keywords.len() > MAX_KEYWORDS {
        return Err(SearchError::InvalidCommand("关键词数量超过 16 个上限"));
    }
    let mut keywords = Vec::with_capacity(command.keywords.len());
    for keyword in &command.keywords {
        let trimmed = keyword.trim();
        if trimmed.is_empty()
            || trimmed.chars().count() > MAX_KEYWORD_CHARS
            || trimmed.chars().any(char::is_control)
        {
            return Err(SearchError::InvalidCommand(
                "关键词必须为 1 至 64 个字符且不含控制字符",
            ));
        }
        keywords.push(trimmed.to_owned());
    }
    let kind = match command.source {
        ResultSource::Plugin => ResultKind::Command,
        ResultSource::Builtin | ResultSource::User => ResultKind::Custom,
        ResultSource::AppIndex => {
            return Err(SearchError::InvalidCommand(
                "命令条目不能使用 app-index 来源",
            ));
        }
    };
    if kind == ResultKind::Custom && command.plugin.is_some() {
        return Err(SearchError::InvalidCommand("非插件命令不能引用插件"));
    }
    let base = ResultItem {
        id: command.id,
        kind,
        title: command.title,
        subtitle: command.subtitle,
        icon: command.icon,
        source: command.source,
        application_source: None,
        plugin: if kind == ResultKind::Command {
            command.plugin
        } else {
            None
        },
        r#match: None,
        primary_action: command.primary_action,
        actions: if command.actions.is_empty() {
            None
        } else {
            Some(command.actions)
        },
    };
    validate_result_item(&base)
        .map_err(|_| SearchError::InvalidCommand("结果条目未通过 v1 契约校验"))?;
    Ok(IndexedEntry::new(base, keywords))
}

/// 按优先级评估单个条目；命中高优先级规则后直接返回，避免再做昂贵模糊匹配。
/// 别名覆盖所有其他规则，随后命令/自定义条目检查精确命令（含参数前缀）。
fn evaluate_entry(
    entry: &IndexedEntry,
    alias: Option<&AliasEntry>,
    raw_query: &str,
    query_norm: &NormalizedText,
    query_compact: &str,
    matcher: &mut Matcher,
    buffers: &mut FuzzyBuffers,
) -> Option<EntryMatch> {
    if let Some(alias) = alias
        && let Some(matched) = evaluate_alias(alias, query_norm, query_compact, matcher, buffers)
    {
        return Some(matched);
    }
    if entry.base.kind != ResultKind::Application
        && let Some(matched) = evaluate_exact_command(entry, raw_query, query_norm)
    {
        return Some(matched);
    }
    if let Some(matched) = evaluate_prefix(entry, query_norm) {
        return Some(matched);
    }
    if let Some(matched) = evaluate_pinyin(entry, query_compact) {
        return Some(matched);
    }
    evaluate_fuzzy(entry, query_norm, query_compact, matcher, buffers)
}

/// 评估自定义别名：精确、前缀、拼音与模糊都属于最高优先级档。
/// 别名高亮使用契约 `keywords` 字段，范围相对别名字符串（契约不校验该字段长度）。
fn evaluate_alias(
    alias: &AliasEntry,
    query_norm: &NormalizedText,
    query_compact: &str,
    matcher: &mut Matcher,
    buffers: &mut FuzzyBuffers,
) -> Option<EntryMatch> {
    let text = &alias.normalized;
    if text.norm_len() == 0 || query_norm.norm_len() == 0 {
        return None;
    }
    if text.text == query_norm.text {
        let ranges = text.match_ranges(0..text.norm_len());
        if !ranges.is_empty() {
            return Some(EntryMatch::new(
                MatchKind::Alias,
                10_000,
                MatchField::Keywords,
                ranges,
            ));
        }
    }
    if text.starts_with(query_norm) {
        let gap = text.norm_len().saturating_sub(query_norm.norm_len()) as i64;
        let score = 9_000 - (gap * 60).min(1_200);
        let ranges = text.match_ranges(0..query_norm.norm_len());
        if !ranges.is_empty() {
            return Some(EntryMatch::new(
                MatchKind::Alias,
                score,
                MatchField::Keywords,
                ranges,
            ));
        }
    }
    if let Some((_, ranges, score)) = pinyin_match(&alias.pinyin, query_compact) {
        return Some(EntryMatch::new(
            MatchKind::Alias,
            score,
            MatchField::Keywords,
            ranges,
        ));
    }
    if let Some((raw_score, ranges)) = fuzzy_match_normalized(text, query_norm, matcher, buffers) {
        return Some(EntryMatch::new(
            MatchKind::Alias,
            fuzzy_base_score(raw_score),
            MatchField::Keywords,
            ranges,
        ));
    }
    if !query_compact.is_empty() {
        if let Some((raw_score, ranges)) =
            fuzzy_match_stream(&alias.pinyin.full, query_compact, matcher, buffers)
        {
            return Some(EntryMatch::new(
                MatchKind::Alias,
                fuzzy_base_score(raw_score),
                MatchField::Keywords,
                ranges,
            ));
        }
        if let Some((raw_score, ranges)) =
            fuzzy_match_stream(&alias.pinyin.initials, query_compact, matcher, buffers)
        {
            return Some(EntryMatch::new(
                MatchKind::Alias,
                fuzzy_base_score(raw_score),
                MatchField::Keywords,
                ranges,
            ));
        }
    }
    None
}

/// 评估精确命令：仅命令/自定义条目参与。查询等于标题或关键词，或在触发词
/// 后跟空格和参数（如 `gh rust`）时命中；匹配词条的范围映射回触发词原文，
/// 参数从原始查询提取并保留大小写。
fn evaluate_exact_command(
    entry: &IndexedEntry,
    raw_query: &str,
    query_norm: &NormalizedText,
) -> Option<EntryMatch> {
    if entry.base.kind == ResultKind::Application {
        return None;
    }
    let mut best: Option<EntryMatch> = None;
    consider_exact_surface(
        &mut best,
        &entry.title,
        MatchField::Title,
        raw_query,
        query_norm,
    );
    for keyword in &entry.keywords {
        consider_exact_surface(
            &mut best,
            keyword,
            MatchField::Keywords,
            raw_query,
            query_norm,
        );
    }
    best
}

/// 尝试让一个精确命令表面（标题或关键词）匹配当前查询，并按分数保留最佳。
fn consider_exact_surface(
    best: &mut Option<EntryMatch>,
    surface: &NormalizedText,
    field: MatchField,
    raw_query: &str,
    query_norm: &NormalizedText,
) {
    if surface.norm_len() == 0 {
        return;
    }
    let (score, ranges, argument) = if surface.text == query_norm.text {
        let ranges = surface.match_ranges(0..surface.norm_len());
        if ranges.is_empty() {
            return;
        }
        (10_000, ranges, None)
    } else if query_norm.starts_with(surface) {
        let consumed = surface.norm_len();
        if query_norm.chars.get(consumed).map(|mapped| mapped.ch) != Some(' ') {
            return;
        }
        let Some(argument) = extract_command_argument(raw_query, query_norm, consumed + 1) else {
            return;
        };
        let ranges = surface.match_ranges(0..consumed);
        if ranges.is_empty() {
            return;
        }
        (9_800, ranges, Some(argument))
    } else {
        return;
    };
    if best
        .as_ref()
        .is_some_and(|existing| existing.base_score >= score)
    {
        return;
    }
    let mut matched = EntryMatch::new(MatchKind::ExactCommand, score, field, ranges);
    matched.command_argument = argument;
    *best = Some(matched);
}

/// 单个前缀表面的分值权重参数，集中描述各字段差异，避免函数参数过多。
struct PrefixWeights {
    exact_score: i64,
    prefix_score: i64,
    word_score: Option<i64>,
    gap_penalty: i64,
    max_penalty: i64,
}

/// 评估名称/单词/关键词前缀：标题精确/前缀高于标题单词边界，再依次是副标题
/// 与关键词前缀。前缀命中范围直接映射到原始字段字符，词边界高亮从单词首字符开始。
fn evaluate_prefix(entry: &IndexedEntry, query_norm: &NormalizedText) -> Option<EntryMatch> {
    let mut best: Option<(i64, MatchField, Vec<MatchRange>)> = None;
    consider_prefix(
        &mut best,
        prefix_surface(
            &entry.title,
            MatchField::Title,
            PrefixWeights {
                exact_score: 10_000,
                prefix_score: 9_000,
                word_score: Some(7_600),
                gap_penalty: 80,
                max_penalty: 1_400,
            },
            query_norm,
        ),
    );
    if let Some(subtitle) = &entry.subtitle {
        consider_prefix(
            &mut best,
            prefix_surface(
                subtitle,
                MatchField::Subtitle,
                PrefixWeights {
                    exact_score: 6_200,
                    prefix_score: 6_000,
                    word_score: Some(5_200),
                    gap_penalty: 60,
                    max_penalty: 900,
                },
                query_norm,
            ),
        );
    }
    for keyword in &entry.keywords {
        consider_prefix(
            &mut best,
            prefix_surface(
                keyword,
                MatchField::Keywords,
                PrefixWeights {
                    exact_score: 6_800,
                    prefix_score: 6_600,
                    word_score: None,
                    gap_penalty: 50,
                    max_penalty: 600,
                },
                query_norm,
            ),
        );
    }
    best.map(|(score, field, ranges)| EntryMatch::new(MatchKind::Prefix, score, field, ranges))
}

/// 若候选优于当前最佳则替换；同分保留先评估的标题/副标题，保证字段选择确定。
fn consider_prefix(
    best: &mut Option<(i64, MatchField, Vec<MatchRange>)>,
    candidate: Option<(i64, MatchField, Vec<MatchRange>)>,
) {
    let Some(candidate) = candidate else {
        return;
    };
    if best
        .as_ref()
        .is_none_or(|(best_score, _, _)| candidate.0 > *best_score)
    {
        *best = Some(candidate);
    }
}

/// 对单个字段评估精确、标题前缀与单词边界前缀，返回分值与原文范围；
/// `weights.word_score` 为 `None` 表示该字段不做单词边界匹配（关键词）。
fn prefix_surface(
    surface: &NormalizedText,
    field: MatchField,
    weights: PrefixWeights,
    query: &NormalizedText,
) -> Option<(i64, MatchField, Vec<MatchRange>)> {
    if surface.norm_len() == 0 || query.norm_len() == 0 {
        return None;
    }
    if surface.text == query.text {
        let ranges = surface.match_ranges(0..surface.norm_len());
        if !ranges.is_empty() {
            return Some((weights.exact_score, field, ranges));
        }
    }
    if surface.starts_with(query) {
        let gap = surface.norm_len().saturating_sub(query.norm_len()) as i64;
        let score = weights.prefix_score - (gap * weights.gap_penalty).min(weights.max_penalty);
        let ranges = surface.match_ranges(0..query.norm_len());
        if !ranges.is_empty() {
            return Some((score, field, ranges));
        }
    }
    if let Some(word_score) = weights.word_score {
        let mut best_word: Option<(i64, Vec<MatchRange>)> = None;
        for &start in &surface.word_starts {
            if start == 0 || !surface.matches_at(start, query) {
                continue;
            }
            let end = start + query.norm_len();
            let remaining = surface.norm_len().saturating_sub(end) as i64;
            let score = word_score - (remaining * 20).min(400);
            let ranges = surface.match_ranges(start..end);
            if ranges.is_empty() {
                continue;
            }
            if best_word
                .as_ref()
                .is_none_or(|(best_score, _)| score > *best_score)
            {
                best_word = Some((score, ranges));
            }
        }
        if let Some((score, ranges)) = best_word {
            return Some((score, field, ranges));
        }
    }
    None
}

/// 评估拼音与首字母命中；前缀分值保持原优先级，连续子串（如「企业微信」的
/// `wx` 或 `weixin`）使用较低但仍高于模糊档的分值，确保前缀与完整拼写优先、
/// 子串相关性稳定高于任意模糊命中。返回流种类、原文范围与分值。
fn pinyin_match(
    pinyin: &PinyinIndex,
    query_compact: &str,
) -> Option<(PinyinMatchKind, Vec<MatchRange>, i64)> {
    let matched = pinyin.best_match(query_compact)?;
    let stream_len = match matched.kind {
        PinyinMatchKind::Full => pinyin.full.len(),
        PinyinMatchKind::Initials => pinyin.initials.len(),
    };
    let score = if matched.prefix {
        let gap = stream_len.saturating_sub(matched.consumed) as i64;
        match (matched.kind, matched.exact) {
            (PinyinMatchKind::Full, true) => 8_600,
            (PinyinMatchKind::Full, false) => 7_800 - (gap * 20).min(600),
            (PinyinMatchKind::Initials, true) => 8_200,
            (PinyinMatchKind::Initials, false) => 7_400 - (gap * 20).min(600),
        }
    } else {
        let base = match matched.kind {
            PinyinMatchKind::Full => 6_700,
            PinyinMatchKind::Initials => 6_300,
        };
        base - (matched.start as i64 * 30).min(300)
    };
    let ranges = pinyin
        .ranges_for_match(&matched)
        .into_iter()
        .map(|range| (range.start, range.end))
        .collect::<Vec<_>>()
        .into_iter()
        .collect_ranges(8);
    (!ranges.is_empty()).then_some((matched.kind, ranges, score))
}

/// 评估拼音/首字母命中；`query_compact` 为空或包含汉字时跳过，避免误匹配。
/// 命中范围映射到对应汉字，首字母与完整拼音使用不同匹配种类和分值。
fn evaluate_pinyin(entry: &IndexedEntry, query_compact: &str) -> Option<EntryMatch> {
    let (kind, ranges, score) = pinyin_match(&entry.pinyin, query_compact)?;
    let match_kind = match kind {
        PinyinMatchKind::Full => MatchKind::Pinyin,
        PinyinMatchKind::Initials => MatchKind::Initials,
    };
    Some(EntryMatch::new(
        match_kind,
        score,
        MatchField::Title,
        ranges,
    ))
}

/// 评估 nucleo 模糊匹配：依次尝试标题、副标题、关键词、完整拼音流与首字母流，
/// 命中第一个可用表面即返回，避免为每个条目重复计算全部表面。字段身份决定
/// 高亮范围；拼音流命中仍高亮对应标题汉字。
fn evaluate_fuzzy(
    entry: &IndexedEntry,
    query_norm: &NormalizedText,
    query_compact: &str,
    matcher: &mut Matcher,
    buffers: &mut FuzzyBuffers,
) -> Option<EntryMatch> {
    if let Some((raw_score, ranges)) =
        fuzzy_match_normalized(&entry.title, query_norm, matcher, buffers)
    {
        return Some(EntryMatch::new(
            MatchKind::Fuzzy,
            fuzzy_base_score(raw_score),
            MatchField::Title,
            ranges,
        ));
    }
    if let Some(subtitle) = &entry.subtitle
        && let Some((raw_score, ranges)) =
            fuzzy_match_normalized(subtitle, query_norm, matcher, buffers)
    {
        return Some(EntryMatch::new(
            MatchKind::Fuzzy,
            fuzzy_base_score(raw_score),
            MatchField::Subtitle,
            ranges,
        ));
    }
    let mut best_keyword: Option<(u16, Vec<MatchRange>)> = None;
    for keyword in &entry.keywords {
        if let Some((raw_score, ranges)) =
            fuzzy_match_normalized(keyword, query_norm, matcher, buffers)
            && best_keyword
                .as_ref()
                .is_none_or(|(best_score, _)| raw_score > *best_score)
        {
            best_keyword = Some((raw_score, ranges));
        }
    }
    if let Some((raw_score, ranges)) = best_keyword {
        return Some(EntryMatch::new(
            MatchKind::Fuzzy,
            fuzzy_base_score(raw_score),
            MatchField::Keywords,
            ranges,
        ));
    }
    if !query_compact.is_empty() {
        if let Some((raw_score, ranges)) =
            fuzzy_match_stream(&entry.pinyin.full, query_compact, matcher, buffers)
        {
            return Some(EntryMatch::new(
                MatchKind::Fuzzy,
                fuzzy_base_score(raw_score),
                MatchField::Title,
                ranges,
            ));
        }
        if let Some((raw_score, ranges)) =
            fuzzy_match_stream(&entry.pinyin.initials, query_compact, matcher, buffers)
        {
            return Some(EntryMatch::new(
                MatchKind::Fuzzy,
                fuzzy_base_score(raw_score),
                MatchField::Title,
                ranges,
            ));
        }
    }
    None
}

/// 把 nucleo 原始分数压缩到模糊档的 1000–5000 区间，保证历史加分不会在
/// 档内产生不可控放大，同时保留不同模糊命中质量之间的差距。
fn fuzzy_base_score(raw_score: u16) -> i64 {
    1_000 + i64::from(raw_score.min(4_000))
}
