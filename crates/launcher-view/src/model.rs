// @author kongweiguang

//! 启动器视图的数据模型与宿主事件。
//!
//! 视图只消费这里的纯数据，不读应用索引、不启动进程、不访问系统剪贴板；
//! 真实数据与动作执行都由 P10 通过 `LauncherData`、`set_search_outcome` 和
//! `LauncherEvent` 接入。P03 v1 契约的 `ResultItem` 可直接转换为 `LauncherItem`，
//! 样例只用于演示和测试。

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Arc;

use gpui_kit::{AnyView, App, Window};
use serde::{Deserialize, Serialize};

/// 条目种类，与 P03 契约 `ResultKind` 对齐。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ItemKind {
    Application,
    Command,
    Custom,
}

impl ItemKind {
    /// 从契约枚举映射；保持一一对应，未知语义不会悄悄落到应用类型。
    pub fn from_contract(kind: runba_contracts::ResultKind) -> Self {
        match kind {
            runba_contracts::ResultKind::Application => Self::Application,
            runba_contracts::ResultKind::Command => Self::Command,
            runba_contracts::ResultKind::Custom => Self::Custom,
        }
    }
}

/// 条目来源，与 P03 契约 `ResultSource` 对齐。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ItemSource {
    AppIndex,
    Plugin,
    Builtin,
    User,
}

impl ItemSource {
    /// 从契约枚举映射；菜单的“复制路径/复制插件 ID”等文案按来源区分。
    pub fn from_contract(source: runba_contracts::ResultSource) -> Self {
        match source {
            runba_contracts::ResultSource::AppIndex => Self::AppIndex,
            runba_contracts::ResultSource::Plugin => Self::Plugin,
            runba_contracts::ResultSource::Builtin => Self::Builtin,
            runba_contracts::ResultSource::User => Self::User,
        }
    }
}

/// 图标来源：优先使用内置原创图标注册名，也接受宿主提供的 PNG 字节（例如 P07 图标缓存）。
#[derive(Clone, Debug, PartialEq)]
pub enum IconSpec {
    /// `assets/icons` 中注册的图标名；未知名称回退到中性文件图标，避免空白格。
    Named(String),
    /// 宿主提供的 PNG 字节；解码交给 GPUI 图片管线，视图不解析系统图标格式。
    Png(Arc<[u8]>),
}

impl IconSpec {
    /// 以注册名构造图标，便于调用方写 `IconSpec::named("calculator")`。
    pub fn named(name: impl Into<String>) -> Self {
        Self::Named(name.into())
    }

    /// 以 PNG 字节构造图标；P10 从图标缓存读取真实应用图标时使用。
    pub fn png(bytes: impl Into<Arc<[u8]>>) -> Self {
        Self::Png(bytes.into())
    }
}

/// 标题命中高亮；`start` 与 `length` 以字符计，而不是字节，中文与表情不会被切坏。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TextHighlight {
    pub start: usize,
    pub length: usize,
}

impl TextHighlight {
    /// 构造字符级命中范围；长度为 0 的高亮在绘制时被忽略。
    pub fn new(start: usize, length: usize) -> Self {
        Self { start, length }
    }

    /// 把字符范围换算成当前标题的 UTF-8 字节范围，供 GPUI 文本高亮使用。
    ///
    /// 越界或空范围返回 `None`，这样校验过的契约样本和未知的宿主数据都不会触发 panic。
    pub fn byte_range(&self, text: &str) -> Option<std::ops::Range<usize>> {
        if self.length == 0 {
            return None;
        }
        let mut start_byte = None;
        let mut end_byte = None;
        for (char_index, (byte_index, _)) in text.char_indices().enumerate() {
            if char_index == self.start {
                start_byte = Some(byte_index);
            }
            if char_index == self.start + self.length {
                end_byte = Some(byte_index);
                break;
            }
        }
        let end = end_byte.unwrap_or(text.len());
        let start = start_byte?;
        (start < end).then_some(start..end)
    }
}

/// 视图渲染所需的条目数据；所有可执行语义保留为不透明字段由宿主解释。
#[derive(Clone, Debug, PartialEq)]
pub struct LauncherItem {
    /// 稳定标识，例如 `app:demo.zed`、`plugin:runba.calculator:calc`；跨组去重和选中保持都按它判断。
    pub id: String,
    pub title: String,
    pub subtitle: Option<String>,
    pub icon: IconSpec,
    pub kind: ItemKind,
    pub source: ItemSource,
    /// 宿主拥有的不透明目标文本（路径、网址、插件命令键）；视图只用于菜单复制与事件回传。
    pub target: Option<String>,
    /// 该命令可处理的上下文种类，例如 `text`、`json`、`url`、`image`、`file`、`files`。
    pub accepts: Vec<String>,
    /// 搜索命中高亮；首页条目为空。
    pub highlights: Vec<TextHighlight>,
}

impl LauncherItem {
    /// 构造一个最小条目，其余可选字段默认空；方便演示和测试声明样例。
    pub fn new(
        id: impl Into<String>,
        title: impl Into<String>,
        icon: impl Into<String>,
        kind: ItemKind,
        source: ItemSource,
    ) -> Self {
        Self {
            id: id.into(),
            title: title.into(),
            subtitle: None,
            icon: IconSpec::Named(icon.into()),
            kind,
            source,
            target: None,
            accepts: Vec::new(),
            highlights: Vec::new(),
        }
    }

    /// 设置宿主目标文本，返回自身以便链式构造样例。
    pub fn with_target(mut self, target: impl Into<String>) -> Self {
        self.target = Some(target.into());
        self
    }

    /// 声明可处理的上下文种类，供样例搜索与真实宿主匹配共用同一份字段。
    pub fn with_accepts(mut self, accepts: &[&str]) -> Self {
        self.accepts = accepts.iter().map(|value| (*value).to_owned()).collect();
        self
    }

    /// 清空搜索高亮；首页分组复用同一批量条目时避免把上一次命中颜色带进网格。
    pub fn without_highlights(mut self) -> Self {
        self.highlights.clear();
        self
    }

    /// 从 P03 v1 契约的搜索结果条目转换。
    ///
    /// 契约不含宿主私有路径；`target` 只从受控动作里取可展示的目标标识，
    /// 应用图标若为 `app` 类型则先落到中性文件图标，由 P10 用真实图标缓存覆盖 `icon`。
    /// 命中范围按标题字符下标映射，副标题/关键词命中不参与标题染色。
    pub fn from_contract(item: &runba_contracts::ResultItem) -> Self {
        let icon = match &item.icon {
            Some(icon) => match icon.kind {
                runba_contracts::IconKind::Builtin => IconSpec::Named(
                    icon.name
                        .as_ref()
                        .map(|name| name.as_str().to_owned())
                        .unwrap_or_else(|| "file".to_owned()),
                ),
                runba_contracts::IconKind::Resource => IconSpec::Named("file".to_owned()),
                runba_contracts::IconKind::App => IconSpec::Named("file".to_owned()),
            },
            None => IconSpec::Named("file".to_owned()),
        };
        let mut highlights = Vec::new();
        if let Some(result_match) = &item.r#match
            && result_match.field == runba_contracts::MatchField::Title
        {
            highlights.extend(result_match.ranges.iter().filter_map(|range| {
                let length = range.end.checked_sub(range.start)? as usize;
                (length > 0).then_some(TextHighlight::new(range.start as usize, length))
            }));
        }
        let source = ItemSource::from_contract(item.source);
        let kind = ItemKind::from_contract(item.kind);
        // 插件命令约定 accepts 含 text 时进入“匹配结果”；真实匹配由 P08/P10 决定，
        // 这里只保留可由宿主覆盖的默认可处理类型。
        let accepts = match kind {
            ItemKind::Command => vec!["text".to_owned(), "json".to_owned(), "url".to_owned()],
            _ => Vec::new(),
        };
        Self {
            id: item.id.as_str().to_owned(),
            title: item.title.clone(),
            subtitle: item.subtitle.clone(),
            icon,
            kind,
            source,
            target: action_target(&item.primary_action),
            accepts,
            highlights,
        }
    }
}

/// 从主操作提取稳定的目标标识文本；仅用于菜单展示与宿主回传，不执行任何动作。
fn action_target(action: &runba_contracts::Action) -> Option<String> {
    match action.kind {
        runba_contracts::ActionKind::LaunchApp | runba_contracts::ActionKind::RevealApp => {
            action.app_id.as_ref().map(|id| id.as_str().to_owned())
        }
        runba_contracts::ActionKind::OpenUrl => action.url.as_ref().map(|url| url.0.clone()),
        runba_contracts::ActionKind::OpenPath | runba_contracts::ActionKind::RevealPath => {
            action.path.as_ref().map(|path| path.0.clone())
        }
        runba_contracts::ActionKind::InvokeCommand => {
            match (&action.plugin_id, &action.command_id) {
                (Some(plugin_id), Some(command_id)) => {
                    Some(format!("{}:{}", plugin_id.as_str(), command_id.as_str()))
                }
                _ => None,
            }
        }
        runba_contracts::ActionKind::CopyText => None,
    }
}

/// 内置“插件中心搜一搜”动作的稳定 ID；它不是已安装插件，也不会进入首页或搜索索引。
pub const PLUGIN_CENTER_SEARCH_ACTION_ID: &str = "builtin:plugin-center-search";
/// 内置插件中心搜索动作的固定标题，供真实宿主与测试断言保持一致。
pub const PLUGIN_CENTER_SEARCH_ACTION_TITLE: &str = "插件中心搜一搜";

/// 是否为只在查询匹配组临时出现的宿主内置动作。
///
/// 这类动作不属于应用目录、插件清单或持久化条目：控制器菜单、状态写入与恢复清理
/// 共用同一判断，避免旧版本脏数据或直接事件把它固定、设别名或绑定独立快捷键。
pub fn is_ephemeral_match_action_id(item_id: &str) -> bool {
    item_id == PLUGIN_CENTER_SEARCH_ACTION_ID
}

/// 构造内置插件中心搜索动作，供真实宿主在查询匹配组尾部展示。
///
/// 该动作只表达“主动携带当前查询进入插件中心”的宿主能力：来源标记为 Builtin，
/// 不伪装成插件命令、不携带预装包，也不会在构造或展示时联网或读取剪贴板；
/// 只有用户选中并回车/点击后，宿主才会把查询词交给插件中心。
/// 使用已注册的 `market` 图标，避免未安装插件时依赖插件资源。
pub fn plugin_center_search_action() -> LauncherItem {
    LauncherItem {
        id: PLUGIN_CENTER_SEARCH_ACTION_ID.to_owned(),
        title: PLUGIN_CENTER_SEARCH_ACTION_TITLE.to_owned(),
        subtitle: None,
        icon: IconSpec::named("market"),
        kind: ItemKind::Command,
        source: ItemSource::Builtin,
        target: None,
        accepts: Vec::new(),
        highlights: Vec::new(),
    }
}

/// 带命中范围的搜索结果条目。
#[derive(Clone, Debug, PartialEq)]
pub struct SearchHit {
    pub item: LauncherItem,
    pub highlights: Vec<TextHighlight>,
}

impl SearchHit {
    /// 以条目自带的高亮构造命中项；P08 的命中位置已写入 `LauncherItem::highlights`。
    pub fn new(item: LauncherItem) -> Self {
        let highlights = item.highlights.clone();
        Self { item, highlights }
    }
}

/// 即时计算结果行：原型只显示一行表达式与答案，明确触发后才打开计算稿纸。
#[derive(Clone, Debug, PartialEq)]
pub struct InstantResult {
    pub expression: String,
    pub result: String,
    /// 回车后要打开的目标条目（一般是计算稿纸命令）。
    pub open: LauncherItem,
}

/// 一次搜索的完整结果；`query` 与当前输入不一致时视图会丢弃，防止过期回复覆盖新查询。
#[derive(Clone, Debug, PartialEq)]
pub struct SearchOutcome {
    pub query: String,
    pub results: Vec<SearchHit>,
    pub matches: Vec<LauncherItem>,
    pub instant: Option<InstantResult>,
}

impl SearchOutcome {
    /// 构造空结果；宿主搜索中或没有命中时可用，视图据此展示对应空态。
    pub fn empty(query: impl Into<String>) -> Self {
        Self {
            query: query.into(),
            results: Vec::new(),
            matches: Vec::new(),
            instant: None,
        }
    }
}

/// 与 P21 设置页一致的别名字节上限；两处共用同一归一化函数，避免启动器内联编辑
/// 与设置页校验出现可写入却回读失败的规则漂移。
pub const MAX_ALIAS_BYTES: usize = 64;

/// 归一化并校验用户输入的别名，空输入返回 `None` 表示清除别名。
///
/// 规则与设置页保持一致：去首尾空白后最多 64 字节、不得包含空白或控制字符。
/// 返回错误文案直接供内联编辑器显示并保留草稿，让用户修改或取消恢复。
pub fn normalize_alias_input(input: &str) -> Result<Option<String>, String> {
    let trimmed = input.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    if trimmed.len() > MAX_ALIAS_BYTES {
        return Err(format!("别名不能超过 {MAX_ALIAS_BYTES} 字节"));
    }
    if trimmed.chars().any(char::is_whitespace) {
        return Err("别名不能包含空白字符".to_owned());
    }
    if trimmed.chars().any(char::is_control) {
        return Err("别名不能包含控制字符".to_owned());
    }
    Ok(Some(trimmed.to_owned()))
}

/// 拖入或粘贴内容的种类；与契约上下文 kind 的常用子集对应。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ContextKind {
    Text,
    Json,
    Url,
    Image,
    File,
    Files,
}

impl ContextKind {
    /// 界面标签中文名，显示在上下文标签尾部。
    pub fn label(self) -> &'static str {
        match self {
            Self::Text => "文本",
            Self::Json => "JSON",
            Self::Url => "链接",
            Self::Image => "图片",
            Self::File => "文件",
            Self::Files => "文件",
        }
    }

    /// 对应的契约 accepts 名称；样例按它筛选可处理插件。
    pub fn accepts_key(self) -> &'static str {
        match self {
            Self::Text => "text",
            Self::Json => "json",
            Self::Url => "url",
            Self::Image => "image",
            Self::File => "file",
            Self::Files => "files",
        }
    }
}

/// 路径上下文来源：拖入/选择默认走 `Drop`，剪贴板显式粘贴标记为 `Clipboard`。
///
/// 仅用于桌面资源层把上下文映射为 P03 v1 `ResourceOrigin`；不改变插件可见 v1
/// Context 的字段布局。为了不新增 `LauncherContext` 字段（避免破坏既有结构体字面量
/// 与跨模块编译），剪贴板路径来源编码在宿主拥有的不透明 `handle` 令牌中，UI 不渲染
/// 该令牌，签发句柄时由桌面资源层解析并生成真实 `ResourceHandle`。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LauncherContextOrigin {
    Drop,
    Clipboard,
}

/// 剪贴板文件上下文内部来源令牌；不是资源句柄或暂存令牌，仅由模型层构造与读取。
const CLIPBOARD_PATH_ORIGIN_TOKEN: &str = "runba:context-origin:clipboard-paths";

/// 当前输入上下文（可移除标签）；视图只保存展示与转发所需字段。
#[derive(Clone, Debug, PartialEq)]
pub struct LauncherContext {
    pub kind: ContextKind,
    /// 标签显示文本：文本摘录、网址或纯文件名；不显示完整磁盘路径。
    pub label: String,
    /// 交由宿主/插件处理的内容；文件与图片时为空或文件名，实际内容走句柄。
    pub input: String,
    /// 宿主拥有的不透明令牌：剪贴板图片暂存、路径来源标记或已签发资源句柄；
    /// 界面不显示、不写日志、不直接透传给插件。
    pub handle: Option<String>,
    /// 拖入来源路径，只回传给宿主解析资源句柄；界面不显示、不写日志。
    pub origin_paths: Vec<String>,
    /// 标签前的小图标名（界面内部使用）。
    pub icon: &'static str,
}

impl LauncherContext {
    /// 识别文本中的 JSON 或网址并给出对应上下文；其余按普通文本处理。
    ///
    /// 识别失败不会报错，也不会把剪贴板内容自动发给插件或市场；这里只构造可移除标签。
    pub fn from_text(text: impl Into<String>) -> Self {
        let text = text.into();
        let trimmed = text.trim();
        let (kind, icon) = if looks_like_json(trimmed) {
            (ContextKind::Json, "braces")
        } else if trimmed.starts_with("http://") || trimmed.starts_with("https://") {
            (ContextKind::Url, "globe")
        } else {
            (ContextKind::Text, "notes")
        };
        Self {
            kind,
            label: single_line_preview(&text, 96),
            input: text,
            handle: None,
            origin_paths: Vec::new(),
            icon,
        }
    }

    /// 构造显式 JSON 上下文，供宿主已确认类型时避免重复判断。
    pub fn json(text: impl Into<String>) -> Self {
        let text = text.into();
        Self {
            kind: ContextKind::Json,
            label: single_line_preview(&text, 96),
            input: text,
            handle: None,
            origin_paths: Vec::new(),
            icon: "braces",
        }
    }

    /// 构造网址上下文；标签显示完整网址的截断形式。
    pub fn url(url: impl Into<String>) -> Self {
        let url = url.into();
        Self {
            kind: ContextKind::Url,
            label: single_line_preview(&url, 96),
            input: url,
            handle: None,
            origin_paths: Vec::new(),
            icon: "globe",
        }
    }

    /// 从拖入或选择的路径构造文件上下文。
    ///
    /// 标签只保留纯文件名；完整路径放在 `origin_paths` 回传宿主，避免界面或诊断泄露目录结构。
    /// 单张常见图片扩展名归为图片上下文，多个路径为文件集合。
    pub fn from_paths<P: AsRef<Path>>(paths: &[P]) -> Option<Self> {
        let mut names = Vec::new();
        let mut origins = Vec::new();
        let mut all_images = true;
        for path in paths {
            let path = path.as_ref();
            let name = path
                .file_name()
                .map(|name| name.to_string_lossy().into_owned())
                .filter(|name| !name.is_empty())
                .unwrap_or_else(|| "未命名文件".to_owned());
            all_images &= is_image_name(&name);
            names.push(name);
            origins.push(path.to_string_lossy().into_owned());
        }
        if names.is_empty() {
            return None;
        }
        let (kind, icon) = if names.len() == 1 {
            if all_images {
                (ContextKind::Image, "photos")
            } else {
                (ContextKind::File, "file")
            }
        } else {
            (ContextKind::Files, "folder")
        };
        let label = if names.len() == 1 {
            names[0].clone()
        } else {
            format!("{} 等 {} 个文件", names[0], names.len())
        };
        Some(Self {
            kind,
            label,
            input: names.join("\n"),
            handle: None,
            origin_paths: origins,
            icon,
        })
    }

    /// 从用户显式粘贴的剪贴板文件列表构造上下文，来源标记为 `Clipboard`。
    ///
    /// 标签、路径边界与 `from_paths` 完全一致，仅写入宿主内部来源令牌；不读取文件
    /// 内容或校验磁盘状态，具体路径校验与 v1 `ResourceHandle` 签发仍由桌面资源层统一
    /// 执行，确保拖入与粘贴在 UI 侧保持同等隐私边界。
    pub fn from_clipboard_paths<P: AsRef<Path>>(paths: &[P]) -> Option<Self> {
        let mut context = Self::from_paths(paths)?;
        context.handle = Some(CLIPBOARD_PATH_ORIGIN_TOKEN.to_owned());
        Some(context)
    }

    /// 返回路径上下文来源；仅剪贴板文件上下文返回 `Clipboard`，拖入/选择与其它
    /// 上下文返回 `Drop`（剪贴板内存图片的 Clipboard 来源由桌面暂存表单独决定）。
    pub fn path_origin(&self) -> LauncherContextOrigin {
        if !self.origin_paths.is_empty()
            && self.handle.as_deref() == Some(CLIPBOARD_PATH_ORIGIN_TOKEN)
        {
            LauncherContextOrigin::Clipboard
        } else {
            LauncherContextOrigin::Drop
        }
    }

    /// 从用户主动粘贴的剪贴板文本构造可移除上下文。
    ///
    /// 剪贴板可能包含密码、令牌等敏感内容：`input` 仍保留完整原文供用户显式选中的命令使用，
    /// 但标签只给出类型与字符数，不回显正文，也避免较长内容撑破 96 字预览；内容识别仍复用
    /// `from_text` 的 JSON/网址判断，不把普通文本误报为结构化类型。
    pub fn from_clipboard_text(text: impl Into<String>) -> Self {
        let text = text.into();
        let mut context = Self::from_text(text);
        let chars = context.input.chars().count();
        context.label = format!("剪贴板{} · {chars} 字符", context.kind.label());
        context
    }

    /// 为宿主已上传句柄的图片构造上下文；标签使用纯文件名或默认“图片”。
    pub fn image_handle(handle: impl Into<String>, name: Option<&str>) -> Self {
        let label = name
            .map(single_line_preview_str)
            .filter(|name| !name.is_empty())
            .unwrap_or_else(|| "图片".to_owned());
        Self {
            kind: ContextKind::Image,
            label,
            input: String::new(),
            handle: Some(handle.into()),
            origin_paths: Vec::new(),
            icon: "photos",
        }
    }
}

/// 把任意用户文本压成单行并截断到上限字符数；显示前不保留控制字符。
fn single_line_preview(text: &str, limit: usize) -> String {
    let cleaned: String = text
        .chars()
        .map(|ch| if ch.is_control() { ' ' } else { ch })
        .collect();
    let collapsed = cleaned.split_whitespace().collect::<Vec<_>>().join(" ");
    truncate_chars(&collapsed, limit)
}

/// 仅对纯文件名做单行清洗与截断；不压缩文件名中的空格语义变化以外不保留路径。
fn single_line_preview_str(text: &str) -> String {
    single_line_preview(text, 64)
}

/// 按字符数截断并追加省略号，避免多字节字符被截断在中间。
fn truncate_chars(text: &str, limit: usize) -> String {
    if text.chars().count() <= limit {
        return text.to_owned();
    }
    let mut result: String = text.chars().take(limit.saturating_sub(1)).collect();
    result.push('…');
    result
}

/// 仅把能解析的 JSON 对象/数组识别为 JSON 上下文；普通文本不冒充结构化数据。
fn looks_like_json(trimmed: &str) -> bool {
    if !(trimmed.starts_with('{') || trimmed.starts_with('[')) {
        return false;
    }
    serde_json::from_str::<serde_json::Value>(trimmed).is_ok()
}

/// 按扩展名判断常见图片，避免在绘制线程读取文件或嗅探内容。
fn is_image_name(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    [".png", ".jpg", ".jpeg", ".webp", ".gif", ".bmp", ".ico"]
        .iter()
        .any(|extension| lower.ends_with(extension))
}

/// 嵌入面板输入法组合状态探针。
///
/// 面板打开后键盘焦点在内嵌视图内部，启动器保留的查询框不接收组合输入；
/// 宿主据此把真实 AppView 的 IME 标记区暴露给捕获阶段，避免用启动器
/// controller 的状态误判面板 Esc。参数为当前窗口与 App，返回真实组合态。
pub type PanelCompositionProbe = Arc<dyn Fn(&mut Window, &mut App) -> bool + 'static>;

/// 可嵌入启动器窗口的插件面板状态。
///
/// 只保存标题、类型擦除的 GPUI 视图句柄与宿主组合态探针，不在这里判断插件类型；
/// NSH/脚本宿主负责创建真实面板实体。面板打开期间启动器控制器状态保持不变，
/// 返回时无需重建查询、选中、展开或滚动位置。
#[derive(Clone)]
pub struct PanelState {
    pub title: String,
    pub subtitle: Option<String>,
    pub view: AnyView,
    pub composition_probe: Option<PanelCompositionProbe>,
    /// 当前嵌入面板是否固定；固定后启动器失焦不自动隐藏，且由宿主持久化到会话状态。
    pub pinned: bool,
    /// 无法安全把面板状态转移到独立窗口时的提示文案；宿主设置后视图显示选择弹层。
    pub detach_prompt: Option<String>,
}

/// 宿主传给视图的完整数据快照。
///
/// `search` 由宿主在收到 `QueryChanged` 后调用 `set_search_outcome` 填入；
/// 视图不自行搜索真实索引。`first_run` 为真且首页为空时显示“全新安装”说明。
#[derive(Clone, Debug, Default)]
pub struct LauncherData {
    pub recent: Vec<LauncherItem>,
    pub pinned: Vec<LauncherItem>,
    pub suggested: Vec<LauncherItem>,
    pub discovered_tools: Vec<LauncherItem>,
    pub first_run: bool,
    pub search: Option<SearchOutcome>,
    pub context_matches: Vec<LauncherItem>,
    /// 稳定条目 ID 到别名的完整映射；包含当前目录中不可见的条目，供内联编辑检查冲突
    /// 与显示，避免隐藏项别名被新编辑覆盖。
    pub aliases: BTreeMap<String, String>,
}

/// 启动失败提示：原因、实际失败项与恢复入口放在同一张卡上，不弹二级错误页。
#[derive(Clone, Debug, PartialEq)]
pub struct LaunchError {
    pub item_id: String,
    pub title: String,
    pub reason: String,
}

/// 主界面动作反馈级别；成功/信息用轻量提示，错误保留到用户重试、关闭或下一次输入。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FeedbackKind {
    Info,
    Success,
    Warning,
    Error,
}

/// 反馈条可触发的恢复动作；只表达视图状态机语义，不直接访问系统剪贴板或设置文件。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FeedbackAction {
    /// 重新发出上次复制请求（路径/插件 ID 等宿主受控复制对象不变）。
    RetryCopy,
    /// 重新发出粘贴请求；只有这次显式触发才会再次读取剪贴板。
    RetryPaste,
    /// 撤销刚才的粘贴上下文并恢复粘贴前的查询与焦点状态。
    UndoPaste,
    /// 重新打开独立快捷键设置入口。
    RetryShortcut,
}

/// 宿主受控动作完成后回填给启动器的可读反馈。
///
/// 文案不包含剪贴板正文或敏感数据；`detail` 只用于解释原因与下一步可操作项，
/// 由视图统一绘制为不改变布局高度的浮层提示。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ActionFeedback {
    pub kind: FeedbackKind,
    pub title: String,
    pub detail: Option<String>,
    pub action: Option<FeedbackAction>,
}

/// 主菜单“检查更新”的真实状态机；初始未检查不得显示“最新”或更新提示点。
///
/// `Available` 只应由可信更新检查（验签清单确认新版本）设置；失败/不可用会清空
/// 过期提示点，避免旧的就绪状态继续误导用户。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum UpdateCheckState {
    /// 尚未执行过检查；不显示“最新”与提示点。
    #[default]
    Initial,
    /// 正在后台检查；清空旧提示点并禁用重复入口。
    Checking,
    /// 可信检查确认当前已是最新版本。
    UpToDate,
    /// 可信检查确认存在更高版本；仅在此时显示提示点。
    Available,
    /// 当前构建或环境已知不可用（未配置、平台不支持、测试/开发隔离等）。
    Unavailable,
    /// 最近一次可信检查失败；清空旧提示点并允许重试。
    Failed,
}

impl UpdateCheckState {
    /// 仅已验签确认存在更新时允许显示菜单提示点。
    pub fn has_update(self) -> bool {
        matches!(self, Self::Available)
    }
}

/// 品牌菜单（右上角 Runba 入口）的动作集合。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BrandMenuAction {
    PluginCenter,
    Settings,
    CheckUpdates,
    /// 切换主窗口固定态；固定后失焦不再自动隐藏，状态由宿主持久化。
    ToggleWindowPin,
    Hide,
    Quit,
}

/// 当前项操作菜单的动作集合；在原型六项基础上增加就地设置别名。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ItemMenuAction {
    Open,
    CopyTarget,
    TogglePin,
    SetAlias,
    SetShortcut,
    Reveal,
    RemoveRecent,
}

/// 视图向宿主发出的事件与意图；视图本身不启动应用、不读剪贴板、不写文件。
#[derive(Clone, Debug, PartialEq)]
pub enum LauncherEvent {
    /// 输入文本变化（含输入法提交与清空）；宿主据此调用搜索并回填 `SearchOutcome`。
    QueryChanged {
        query: String,
    },
    /// 上下文标签被设置、移除或替换；`origin_paths` 可交给 P10 解析资源句柄。
    ContextChanged {
        context: Option<LauncherContext>,
    },
    /// 回车或点击执行某条目主操作；由宿主决定启动、打开插件面板或报错。
    Execute {
        item: LauncherItem,
    },
    /// 执行即时结果；`open` 是宿主应当打开的计算稿纸入口，表达式/结果随事件回传。
    ExecuteInstant {
        expression: String,
        result: String,
        open: LauncherItem,
    },
    /// 复制文本请求；视图不写系统剪贴板，由宿主执行受控复制并回填成功/失败反馈。
    /// `label` 仍是成功后的用户可读回执文案（如“路径已复制”），兼容既有宿主与验收。
    CopyText {
        text: String,
        label: String,
    },
    /// 固定状态变化；视图已本地更新列表以便即时反馈，宿主应以权威数据覆盖或确认。
    PinChanged {
        item: LauncherItem,
        pinned: bool,
    },
    /// 用户在内联编辑器中提交别名；`None` 表示清除。宿主校验冲突后同步持久化与设置页。
    SetAlias {
        item_id: String,
        alias: Option<String>,
    },
    /// 固定项顺序调整；`ordered_ids` 为当前可见固定项的稳定 ID 新顺序，
    /// 宿主按稳定 ID 合并，保留目录中暂时隐藏的固定项。
    ReorderPinned {
        ordered_ids: Vec<String>,
    },
    /// 从最近使用移除；视图已本地移除，宿主同步更新历史。
    RemoveRecent {
        item_id: String,
    },
    /// 在文件管理器中定位条目目标。
    Reveal {
        item_id: String,
    },
    /// 打开独立快捷键设置入口（设置面板在后续任务提供）。
    ShortcutRequested {
        item_id: String,
    },
    /// 启动失败后用户点击“重试”。
    RetryLaunch {
        item_id: String,
    },
    /// 启动失败后用户点击“重新扫描”；宿主持久化索引并移除失效入口。
    RescanRequested {
        failed_item_id: Option<String>,
    },
    /// 查看诊断信息请求。
    Diagnose {
        item_id: Option<String>,
    },
    /// 在插件中心按关键词搜索或打开插件中心。
    OpenPluginCenter {
        query: Option<String>,
    },
    OpenSettings,
    CheckUpdates,
    /// 用户按下 Ctrl+V：携带视图单调递增请求令牌，宿主读取剪贴板后原样回填，
    /// 只接受匹配当前待粘贴令牌的结果；输入法组合期间不会发出该事件。
    PasteRequested {
        token: u64,
    },
    /// 空首页按 Esc 或菜单选择隐藏窗口；由 P05 适配器执行真实隐藏并恢复焦点。
    HideRequested,
    /// 菜单选择退出 Runba。
    QuitRequested,
    /// 面板顶栏返回按钮或 Esc 请求回到启动器，由宿主收口面板实例与焦点。
    PanelBackRequested,
    /// 主窗口从激活变为失焦；视图已在菜单/弹层打开时自行抑制，宿主仍需核对固定态、
    /// 子窗口与原生对话框抑制后再决定是否隐藏。
    WindowFocusLost,
    /// 品牌菜单切换主窗口固定态；宿主持久化并回推权威状态。
    WindowPinChanged {
        pinned: bool,
    },
    /// 面板顶栏“独立打开”按钮请求；宿主先判断能否安全转移，必要时显示提示与选择。
    PanelDetachRequested,
    /// 面板顶栏固定按钮切换；宿主同步焦点隐藏策略与视图状态。
    PanelPinChanged {
        pinned: bool,
    },
    /// 分离提示弹层选择结果；`proceed=false` 取消，`true` 表示允许重新打开到独立窗口。
    PanelDetachChoice {
        proceed: bool,
    },
}

/// 宿主查询结果项在视图内的可见信息；用于测试与场景断言，不暴露内部状态机。
#[derive(Clone, Debug, PartialEq)]
pub struct VisibleItem {
    pub key: String,
    pub group: String,
    pub item_id: String,
    pub title: String,
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 别名归一化与设置页同样拒绝空白、超长和控制字符，空值表示清除。
    #[test]
    fn alias_input_normalization_matches_settings_rules() {
        assert_eq!(
            normalize_alias_input("  demo ").unwrap().as_deref(),
            Some("demo")
        );
        assert_eq!(normalize_alias_input("   "), Ok(None));
        assert!(normalize_alias_input("两个 词").is_err());
        assert!(normalize_alias_input("ba\nd").is_err());
        assert!(normalize_alias_input(&"a".repeat(65)).is_err());
        assert!(normalize_alias_input(&"字".repeat(22)).is_err());
    }

    /// 字符级高亮到字节范围的映射要能处理中文标题，越界输入返回 None 而不 panic。
    #[test]
    fn highlight_byte_ranges_handle_cjk_and_bounds() {
        let text = "控制面板";
        let highlight = TextHighlight::new(0, 1);
        assert_eq!(highlight.byte_range(text), Some(0..3));
        let second = TextHighlight::new(1, 1);
        assert_eq!(second.byte_range(text), Some(3..6));
        assert_eq!(TextHighlight::new(9, 1).byte_range(text), None);
        assert_eq!(TextHighlight::new(0, 0).byte_range(text), None);
        let latin = "Kerminal";
        assert_eq!(TextHighlight::new(0, 1).byte_range(latin), Some(0..1));
    }

    /// 文本上下文识别 JSON/网址/普通文本，文件上下文只暴露纯文件名并把原路径留给宿主。
    #[test]
    fn contexts_detect_kind_and_keep_file_names_only() {
        assert_eq!(
            LauncherContext::from_text("{\"a\":1}").kind,
            ContextKind::Json
        );
        assert_eq!(
            LauncherContext::from_text("https://example.com/x").kind,
            ContextKind::Url
        );
        let plain = LauncherContext::from_text("  hello \n world  ");
        assert_eq!(plain.kind, ContextKind::Text);
        assert_eq!(plain.label, "hello world");

        // 剪贴板上下文保留完整原文供显式命令使用，但标签不得回显可能的密码/令牌。
        let secret = LauncherContext::from_clipboard_text("p@ssw0rd-秘密");
        assert_eq!(secret.kind, ContextKind::Text);
        assert_eq!(secret.input, "p@ssw0rd-秘密");
        assert_eq!(secret.label, "剪贴板文本 · 11 字符");
        assert!(!secret.label.contains("p@ssw0rd"));
        let pasted_json = LauncherContext::from_clipboard_text("{\"token\":\"secret\"}");
        assert_eq!(pasted_json.kind, ContextKind::Json);
        assert_eq!(pasted_json.label, "剪贴板JSON · 18 字符");

        // 路径按宿主平台构造，使 Windows 反斜杠与 Unix 正斜杠实现都验证真实
        // Path::file_name 行为，同时保持“标签只保留纯文件名”的同一断言强度。
        let base = if cfg!(windows) { r"C:\demo" } else { "/demo" };
        let sep = std::path::MAIN_SEPARATOR;
        let file_path = format!("{base}{sep}文档{sep}报告.pdf");
        let file = LauncherContext::from_paths(&[file_path.as_str()]).expect("文件上下文");
        assert_eq!(file.kind, ContextKind::File);
        assert_eq!(file.label, "报告.pdf");
        assert_eq!(file.origin_paths, vec![file_path.clone()]);
        assert!(!file.label.contains("demo"));
        assert!(!file.label.contains(sep));
        let image_path = format!("{base}{sep}图片{sep}截图.PNG");
        let image = LauncherContext::from_paths(&[image_path.as_str()]).expect("图片上下文");
        assert_eq!(image.kind, ContextKind::Image);
        let first = format!("{base}{sep}a.txt");
        let second = format!("{base}{sep}b.txt");
        let files = LauncherContext::from_paths(&[first.as_str(), second.as_str()])
            .expect("文件集合上下文");
        assert_eq!(files.kind, ContextKind::Files);
        assert_eq!(files.label, "a.txt 等 2 个文件");

        // 拖入/选择默认 Drop；显式剪贴板文件构造保持相同隐私标签/顺序，只标记 Clipboard。
        assert_eq!(file.path_origin(), LauncherContextOrigin::Drop);
        assert_eq!(files.path_origin(), LauncherContextOrigin::Drop);
        let clipboard_file =
            LauncherContext::from_clipboard_paths(&[file_path.as_str()]).expect("粘贴文件上下文");
        assert_eq!(clipboard_file.kind, ContextKind::File);
        assert_eq!(clipboard_file.label, "报告.pdf");
        assert_eq!(clipboard_file.input, file.input);
        assert_eq!(clipboard_file.origin_paths, vec![file_path.clone()]);
        assert_eq!(
            clipboard_file.path_origin(),
            LauncherContextOrigin::Clipboard
        );
        assert_eq!(
            clipboard_file.clone().path_origin(),
            LauncherContextOrigin::Clipboard,
            "克隆上下文必须保留来源标记"
        );
        let clipboard_image = LauncherContext::from_clipboard_paths(&[image_path.as_str()])
            .expect("粘贴图片文件上下文");
        assert_eq!(clipboard_image.kind, ContextKind::Image);
        assert_eq!(
            clipboard_image.path_origin(),
            LauncherContextOrigin::Clipboard
        );
        let clipboard_files =
            LauncherContext::from_clipboard_paths(&[first.as_str(), second.as_str()])
                .expect("粘贴多文件上下文");
        assert_eq!(clipboard_files.kind, ContextKind::Files);
        assert_eq!(clipboard_files.label, "a.txt 等 2 个文件");
        assert_eq!(clipboard_files.origin_paths, files.origin_paths);
        assert_eq!(
            clipboard_files.path_origin(),
            LauncherContextOrigin::Clipboard
        );
        assert!(
            LauncherContext::from_clipboard_paths::<&str>(&[]).is_none(),
            "空路径列表不得凭空产生剪贴板上下文"
        );
        assert_eq!(
            LauncherContext::from_text("hello").path_origin(),
            LauncherContextOrigin::Drop
        );
        assert_eq!(
            LauncherContext::image_handle("stage-token", None).path_origin(),
            LauncherContextOrigin::Drop,
            "内存图片来源由资源层暂存表决定，不误读路径来源"
        );
    }
}
