// @author kongweiguang

//! P21 设置数据模型、校验、配置导入导出信封与纯展开规则。
//!
//! 所有持久化与导入导出都走同一组带 `deny_unknown_fields` 的结构，确保导入无法
//! 夹带插件权限、插件授权代次或任意未知字段；展开网址搜索/模板/结构化命令时
//! 只替换 `{query}` 占位符，不经过 Shell，避免把用户输入当命令解释。

use std::collections::BTreeSet;
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

use runba_platform::Shortcut;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::error::{SettingsError, SettingsErrorKind};

/// P06 宿主设置命名空间，与 `SettingsStore` 约定一致。
pub const SETTINGS_NAMESPACE: &str = "app";
/// 宿主设置快照键；单行 JSON 便于导入导出、回滚与版本演进。
pub const SETTINGS_KEY: &str = "settings.v1";
/// P10 启动器状态键；隐私清除只读取/改写其中历史字段并保留别名与固定项。
pub const LAUNCHER_STATE_KEY: &str = "launcher.state.v1";
/// 当前配置 Schema 版本；不兼容版本必须显式拒绝而不是静默忽略字段。
pub const SETTINGS_SCHEMA_VERSION: u32 = 1;
/// 导入导出信封格式标识。
pub const SETTINGS_EXPORT_FORMAT: &str = "runba-settings";
/// 配置导入上限，避免大文件拖慢界面或占用无界内存。
pub const MAX_IMPORT_BYTES: usize = 1024 * 1024;

const MAX_DIRECTORIES: usize = 64;
const MAX_IGNORE_PATTERNS: usize = 256;
const MAX_ALIASES: usize = 256;
const MAX_CUSTOM_ENTRIES: usize = 128;
const MAX_ITEM_SHORTCUTS: usize = 64;

/// 设置分组标识；服务按分组持久化、应用、回读与失败回滚。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum SettingsSection {
    General,
    Appearance,
    Shortcut,
    Search,
    Custom,
    Privacy,
    Plugins,
}

impl SettingsSection {
    /// 所有分组的固定顺序；导入/恢复默认按此顺序应用与逆序回滚，保证顺序可复现。
    pub const ALL: [Self; 7] = [
        Self::General,
        Self::Appearance,
        Self::Shortcut,
        Self::Search,
        Self::Custom,
        Self::Privacy,
        Self::Plugins,
    ];

    /// 输出稳定标签，供错误、事件与诊断引用。
    pub fn as_str(self) -> &'static str {
        match self {
            Self::General => "general",
            Self::Appearance => "appearance",
            Self::Shortcut => "shortcut",
            Self::Search => "search",
            Self::Custom => "custom",
            Self::Privacy => "privacy",
            Self::Plugins => "plugins",
        }
    }
}

/// 界面语言：默认跟随系统，可固定简体中文或英文。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum LanguageSetting {
    #[default]
    System,
    ZhCn,
    EnUs,
}

impl LanguageSetting {
    /// 输出稳定配置值。
    pub fn as_str(self) -> &'static str {
        match self {
            Self::System => "system",
            Self::ZhCn => "zh-cn",
            Self::EnUs => "en-us",
        }
    }
}

/// 外观主题：跟随系统、固定亮色或固定暗色。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ThemeSetting {
    #[default]
    System,
    Light,
    Dark,
}

impl ThemeSetting {
    /// 输出稳定配置值。
    pub fn as_str(self) -> &'static str {
        match self {
            Self::System => "system",
            Self::Light => "light",
            Self::Dark => "dark",
        }
    }
}

/// 文字与图标名称字号档位；视图按比例缩放文字，不改窗口固定布局度量。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum FontSize {
    Compact,
    #[default]
    Standard,
    Large,
}

impl FontSize {
    /// 视图文字缩放系数；限制在 0.92..=1.08，避免紧凑档过小或大字号撑破卡片。
    pub fn scale(self) -> f32 {
        match self {
            Self::Compact => 0.92,
            Self::Standard => 1.0,
            Self::Large => 1.08,
        }
    }
}

/// 图标密度：自动按宽度切换，或固定六列/八列。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum IconDensity {
    #[default]
    Auto,
    Six,
    Eight,
}

impl IconDensity {
    /// 计算指定窗口宽度下的列数；自动档沿用原型 680→6、800→8 的约定。
    pub fn columns(self, width: WindowWidth) -> usize {
        match self {
            Self::Auto => match width {
                WindowWidth::Compact => 6,
                WindowWidth::Standard => 8,
            },
            Self::Six => 6,
            Self::Eight => 8,
        }
    }
}

/// 主窗口逻辑宽度档位；对应界面设计 800 标准与 680 紧凑。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum WindowWidth {
    #[default]
    Standard,
    Compact,
}

impl WindowWidth {
    /// 逻辑像素宽度，供宿主调整真实窗口与设置页预览共用。
    pub fn pixels(self) -> f32 {
        match self {
            Self::Standard => 800.0,
            Self::Compact => 680.0,
        }
    }
}

/// 动效档位：跟随系统、始终启用或减弱；是否真正播放由宿主按系统设置解析。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum MotionSetting {
    #[default]
    System,
    Always,
    Reduced,
}

impl MotionSetting {
    /// 返回在给定系统“减弱动效”状态下的实际动效开关。
    pub fn enabled(self, system_reduced: bool) -> bool {
        match self {
            Self::System => !system_reduced,
            Self::Always => true,
            Self::Reduced => false,
        }
    }
}

/// 通用设置：语言与开机启动意图。
///
/// 开机启动只保存用户意图并由宿主端口回读真实结果；本 crate 不写注册表、
/// LaunchAgents 或 systemd，自动化测试只注入内存端口。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct GeneralSettings {
    pub language: LanguageSetting,
    pub start_on_boot: bool,
}

impl Default for GeneralSettings {
    /// 默认跟随系统语言与关闭开机启动。
    fn default() -> Self {
        Self {
            language: LanguageSetting::System,
            start_on_boot: false,
        }
    }
}

/// 外观设置：主题、字号、图标密度、窗口宽度与动效。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AppearanceSettings {
    pub theme: ThemeSetting,
    pub font_size: FontSize,
    pub icon_density: IconDensity,
    pub window_width: WindowWidth,
    pub motion: MotionSetting,
}

impl Default for AppearanceSettings {
    /// 默认值取自 P02 已验收原型。
    fn default() -> Self {
        Self {
            theme: ThemeSetting::System,
            font_size: FontSize::Standard,
            icon_density: IconDensity::Auto,
            window_width: WindowWidth::Standard,
            motion: MotionSetting::System,
        }
    }
}

/// 单个条目的独立快捷键绑定；稳定条目 ID 与规范化快捷键一一对应。
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ItemShortcut {
    pub item_id: String,
    pub shortcut: String,
}

/// 快捷键设置：全局唤起键与独立条目快捷键。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ShortcutSettings {
    pub global: String,
    pub item_shortcuts: Vec<ItemShortcut>,
}

impl Default for ShortcutSettings {
    /// 默认全局快捷键来自平台层唯一来源 `Shortcut::default_shortcut()`。
    fn default() -> Self {
        Self {
            global: Shortcut::default_shortcut().normalized(),
            item_shortcuts: Vec::new(),
        }
    }
}

/// 搜索设置：额外索引目录与忽略列表；系统默认来源仍由 P07 管理。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SearchSettings {
    pub index_directories: Vec<String>,
    pub ignore_patterns: Vec<String>,
}

impl Default for SearchSettings {
    /// 默认不追加目录、不忽略任何条目。
    fn default() -> Self {
        Self {
            index_directories: Vec::new(),
            ignore_patterns: Vec::new(),
        }
    }
}

/// 条目别名绑定；由宿主同步到 P08 搜索与 P10 固定/最近重放。
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AliasBinding {
    pub item_id: String,
    pub alias: String,
}

/// 独立自定义条目的动作类型；每种动作有独立字段，导入时必须完全匹配。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(
    tag = "type",
    rename_all = "kebab-case",
    rename_all_fields = "camelCase"
)]
pub enum CustomAction {
    /// 结构化参数启动，不拼接 Shell；参数中的 `{query}` 作为单个参数替换。
    Command { program: String, args: Vec<String> },
    /// 网址搜索，模板必须包含 `{query}`，替换时对查询做 UTF-8 百分号编码。
    WebSearch { url_template: String },
    /// 本地目录入口，路径必须是绝对路径。
    Folder { path: String },
    /// 文本模板，`{query}` 原样替换为查询文本。
    TextTemplate { content: String },
}

/// 独立自定义条目：稳定 ID、名称、触发词、启用状态与动作。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CustomEntry {
    pub id: String,
    pub name: String,
    pub keyword: String,
    pub enabled: bool,
    pub action: CustomAction,
}

/// 自定义设置：别名与独立命令/网址搜索/目录/文本模板。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CustomSettings {
    pub aliases: Vec<AliasBinding>,
    pub entries: Vec<CustomEntry>,
}

impl Default for CustomSettings {
    /// 默认无自定义条目与别名，保持全新安装只展示真实索引来源。
    fn default() -> Self {
        Self {
            aliases: Vec::new(),
            entries: Vec::new(),
        }
    }
}

/// 隐私设置：是否保留搜索历史/最近使用由宿主按此开关持久化。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PrivacySettings {
    pub keep_search_history: bool,
}

impl Default for PrivacySettings {
    /// 默认保留搜索历史，与 P09/P10 默认行为一致；关闭后宿主隐藏最近使用组。
    fn default() -> Self {
        Self {
            keep_search_history: true,
        }
    }
}

/// 插件相关宿主设置；插件权限与授权代次只存 P11 管理器，绝不进入本配置或导入导出。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PluginSettings {
    pub developer_mode: bool,
}

impl Default for PluginSettings {
    /// 默认关闭开发者模式，保持正式安装体验。
    fn default() -> Self {
        Self {
            developer_mode: false,
        }
    }
}

/// 完整设置快照；单行 JSON 存于 P06 `app/settings.v1` 并作为导入导出主体。
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SettingsState {
    pub general: GeneralSettings,
    pub appearance: AppearanceSettings,
    pub shortcut: ShortcutSettings,
    pub search: SearchSettings,
    pub custom: CustomSettings,
    pub privacy: PrivacySettings,
    pub plugins: PluginSettings,
}

impl SettingsState {
    /// 返回指定分组的只读克隆，供宿主端口按分组应用和回读校验使用。
    pub fn section(&self, section: SettingsSection) -> SectionValue {
        match section {
            SettingsSection::General => SectionValue::General(self.general.clone()),
            SettingsSection::Appearance => SectionValue::Appearance(self.appearance.clone()),
            SettingsSection::Shortcut => SectionValue::Shortcut(self.shortcut.clone()),
            SettingsSection::Search => SectionValue::Search(self.search.clone()),
            SettingsSection::Custom => SectionValue::Custom(self.custom.clone()),
            SettingsSection::Privacy => SectionValue::Privacy(self.privacy.clone()),
            SettingsSection::Plugins => SectionValue::Plugins(self.plugins.clone()),
        }
    }

    /// 校验整份配置结构、字段与唯一性约束；导入在写库前先调用，避免半非法状态落盘。
    pub fn validate(&self) -> Result<(), SettingsError> {
        validate_state(self)
    }
}

/// 分组值枚举，用于纯比较和宿主端口往返；不包含插件权限字段。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "section", content = "value", rename_all = "kebab-case")]
pub enum SectionValue {
    General(GeneralSettings),
    Appearance(AppearanceSettings),
    Shortcut(ShortcutSettings),
    Search(SearchSettings),
    Custom(CustomSettings),
    Privacy(PrivacySettings),
    Plugins(PluginSettings),
}

/// 快捷键被占用时返回给界面和错误的可执行信息。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ShortcutConflict {
    pub requested: String,
    pub active: String,
    pub suggestions: Vec<String>,
}

/// 桌面传入的名称候选：把稳定内部 ID 映射为可搜索名称，供独立快捷键与别名选择。
///
/// `id` 仍写回现有 `ItemShortcut.item_id`/`AliasBinding.item_id`，因此不改变任何
/// 持久化结构或服务 API；`source` 与 `keywords` 只用于界面展示与搜索排序。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CommandTarget {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub source: String,
    #[serde(default)]
    pub keywords: Vec<String>,
}

impl CommandTarget {
    /// 用稳定 ID 与显示名称构造候选；其它字段为空，可由 builder 追加。
    pub fn new(id: impl Into<String>, name: impl Into<String>) -> Self {
        Self {
            id: id.into(),
            name: name.into(),
            source: String::new(),
            keywords: Vec::new(),
        }
    }

    /// 设置来源标签（如“应用”“插件命令”“自定义命令”），仅用于展示。
    pub fn with_source(mut self, source: impl Into<String>) -> Self {
        self.source = source.into();
        self
    }

    /// 追加搜索关键词，便于用英文命令名、拼音首字母或别名检索候选。
    pub fn with_keywords(mut self, keywords: &[&str]) -> Self {
        self.keywords = keywords.iter().map(|item| (*item).to_owned()).collect();
        self
    }
}

/// 规范化桌面传入的候选：去首尾空白、丢弃空 ID/名称与控制字符、按 ID 去重。
///
/// 去重保留首次出现的候选，避免桌面重复投递同一应用或插件命令导致列表重复；
/// 该约束只在视图层处理，不改变已持久化的快捷键或别名键。
pub fn normalize_command_targets(targets: Vec<CommandTarget>) -> Vec<CommandTarget> {
    let mut result = Vec::new();
    let mut seen = BTreeSet::new();
    for mut target in targets {
        target.id = target.id.trim().to_owned();
        target.name = target.name.trim().to_owned();
        target.source = target.source.trim().to_owned();
        target.keywords = target
            .keywords
            .into_iter()
            .map(|keyword| keyword.trim().to_owned())
            .filter(|keyword| !keyword.is_empty() && !keyword.chars().any(|ch| ch.is_control()))
            .collect();
        if target.id.is_empty()
            || target.name.is_empty()
            || target.id.len() > 256
            || target.name.len() > 128
            || target.id.chars().any(|ch| ch.is_control())
            || target.name.chars().any(|ch| ch.is_control())
        {
            continue;
        }
        if seen.insert(target.id.clone()) {
            result.push(target);
        }
    }
    result
}

/// 按名称/关键词/ID 搜索候选；空查询保留原顺序，非空查询按前缀优先稳定排序。
///
/// 名称与关键词优先于内部 ID 命中，使界面始终鼓励按名称选择而不是记内部 ID；
/// 同分项保持桌面传入顺序，避免每次筛选结果跳动。
pub fn search_command_targets(targets: &[CommandTarget], query: &str) -> Vec<CommandTarget> {
    let query = query.trim().to_lowercase();
    if query.is_empty() {
        return targets.to_vec();
    }
    let mut scored: Vec<(u8, usize, CommandTarget)> = Vec::new();
    for (index, target) in targets.iter().enumerate() {
        let name = target.name.to_lowercase();
        let id = target.id.to_lowercase();
        let source = target.source.to_lowercase();
        let keywords: Vec<String> = target
            .keywords
            .iter()
            .map(|keyword| keyword.to_lowercase())
            .collect();
        let score = if name.starts_with(&query) {
            Some(0)
        } else if keywords.iter().any(|keyword| keyword.starts_with(&query)) {
            Some(1)
        } else if name.contains(&query) {
            Some(2)
        } else if keywords.iter().any(|keyword| keyword.contains(&query)) {
            Some(3)
        } else if id.contains(&query) {
            Some(4)
        } else if source.contains(&query) {
            Some(5)
        } else {
            None
        };
        if let Some(score) = score {
            scored.push((score, index, target.clone()));
        }
    }
    scored.sort_by_key(|(score, index, _)| (*score, *index));
    scored.into_iter().map(|(_, _, target)| target).collect()
}

/// 把 GPUI 按键事件的分键名与修饰键转换为规范快捷键文本。
///
/// 支持字母、数字、空格、Tab、Enter、F1–F24 与至少一个修饰键；系统保留组合与
/// 不支持的符号返回中文原因供界面就地提示，Esc 取消由视图在进入本函数前处理。
pub fn shortcut_from_key_parts(
    key: &str,
    ctrl: bool,
    alt: bool,
    shift: bool,
    win: bool,
) -> Result<String, String> {
    let mut parts = Vec::with_capacity(5);
    if ctrl {
        parts.push("Ctrl".to_owned());
    }
    if alt {
        parts.push("Alt".to_owned());
    }
    if shift {
        parts.push("Shift".to_owned());
    }
    if win {
        parts.push("Win".to_owned());
    }
    if parts.is_empty() {
        return Err("至少需要一个修饰键（Ctrl/Alt/Shift/Win）".to_owned());
    }
    let trimmed = key.trim();
    if trimmed.is_empty() {
        return Err("缺少主键".to_owned());
    }
    let lower = trimmed.to_ascii_lowercase();
    let label = match lower.as_str() {
        "space" | "空格" => "Space".to_owned(),
        "tab" => "Tab".to_owned(),
        "enter" | "return" => "Enter".to_owned(),
        other => {
            if let Some(number) = other.strip_prefix('f') {
                match number.parse::<u8>() {
                    Ok(index) if (1..=24).contains(&index) => format!("F{index}"),
                    _ => return Err(format!("不支持的按键 `{trimmed}`")),
                }
            } else {
                let mut chars = trimmed.chars();
                let first = chars.next().unwrap_or('\0');
                if chars.next().is_some()
                    || !(first.is_ascii_alphabetic() || first.is_ascii_digit())
                {
                    return Err(format!("不支持的按键 `{trimmed}`"));
                }
                first.to_ascii_uppercase().to_string()
            }
        }
    };
    parts.push(label);
    let raw = parts.join("+");
    let parsed = Shortcut::parse(&raw).map_err(|reason| format!("无法识别组合键：{reason}"))?;
    if parsed.is_reserved() {
        return Err(format!(
            "快捷键 {} 属于系统保留组合，请换一个组合",
            parsed.normalized()
        ));
    }
    Ok(parsed.normalized())
}

/// 配置导出信封；`sha256` 为 `state` 规范化 JSON 字节的 SHA-256，导入时重算比对。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SettingsExport {
    pub format: String,
    pub version: u32,
    pub exported_at_unix_ms: u64,
    pub app_version: String,
    pub state: SettingsState,
    pub sha256: String,
}

/// 校验整份设置；每个字段都做有限长度、控制字符与语义检查。
pub fn validate_state(state: &SettingsState) -> Result<(), SettingsError> {
    validate_language(state.general.language);
    validate_appearance(&state.appearance);
    validate_shortcut_settings(&state.shortcut)?;
    validate_search_settings(&state.search)?;
    validate_custom_settings(&state.custom)?;
    // 布尔开关无需范围检查，但保留显式校验入口便于未来扩展。
    let _ = (
        state.general.start_on_boot,
        state.privacy.keep_search_history,
        state.plugins.developer_mode,
    );
    Ok(())
}

/// 校验语言枚举值始终合法（枚举本身已由反序列化保证，留给未来扩展）。
pub fn validate_language(_language: LanguageSetting) {}

/// 校验外观分组所有枚举值始终在支持集合内。
pub fn validate_appearance(_appearance: &AppearanceSettings) {}

/// 校验快捷键分组：全局键与条目键必须可解析、规范写法、非系统保留且互不冲突。
pub fn validate_shortcut_settings(shortcut: &ShortcutSettings) -> Result<(), SettingsError> {
    let global = validate_shortcut_text("shortcut.global", &shortcut.global)?;
    if shortcut.item_shortcuts.len() > MAX_ITEM_SHORTCUTS {
        return Err(SettingsError::invalid(
            "shortcut.itemShortcuts",
            format!("独立快捷键不能超过 {MAX_ITEM_SHORTCUTS} 条"),
        ));
    }
    let mut item_ids = BTreeSet::new();
    let mut used_shortcuts = BTreeSet::new();
    used_shortcuts.insert(global.to_ascii_lowercase());
    for (index, item) in shortcut.item_shortcuts.iter().enumerate() {
        validate_item_id("shortcut.itemShortcuts.itemId", &item.item_id)?;
        if !item_ids.insert(item.item_id.clone()) {
            return Err(SettingsError::invalid(
                "shortcut.itemShortcuts.itemId",
                format!("条目 `{}` 已存在独立快捷键", item.item_id),
            ));
        }
        let parsed = validate_shortcut_text(
            &format!("shortcut.itemShortcuts[{index}].shortcut"),
            &item.shortcut,
        )?;
        let folded = parsed.to_ascii_lowercase();
        if !used_shortcuts.insert(folded) {
            return Err(SettingsError::invalid(
                "shortcut.itemShortcuts.shortcut",
                format!("快捷键 {parsed} 已被其他条目或全局快捷键占用"),
            ));
        }
    }
    if global.is_empty() {
        return Err(SettingsError::invalid(
            "shortcut.global",
            "全局快捷键不能为空",
        ));
    }
    Ok(())
}

/// 校验单个快捷键文本并返回规范写法；拒绝系统保留键，避免绑定后无法注册。
pub fn validate_shortcut_text(field: &str, text: &str) -> Result<String, SettingsError> {
    if text.trim() != text || text.is_empty() {
        return Err(SettingsError::invalid(
            field,
            "快捷键不能为空且首尾不能有空白",
        ));
    }
    let parsed = Shortcut::parse(text).map_err(|reason| SettingsError::invalid(field, reason))?;
    if parsed.is_reserved() {
        return Err(SettingsError::invalid(
            field,
            format!(
                "快捷键 {} 属于系统保留组合，请换一个组合",
                parsed.normalized()
            ),
        ));
    }
    let normalized = parsed.normalized();
    if normalized != text {
        return Err(SettingsError::invalid(
            field,
            format!("快捷键请使用规范写法 {normalized}"),
        ));
    }
    Ok(normalized)
}

/// 规范化用户输入并校验快捷键；服务层在构造候选值前调用以减少无意义写库。
pub fn normalize_shortcut_input(field: &str, text: &str) -> Result<String, SettingsError> {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return Err(SettingsError::invalid(field, "快捷键不能为空"));
    }
    let parsed =
        Shortcut::parse(trimmed).map_err(|reason| SettingsError::invalid(field, reason))?;
    if parsed.is_reserved() {
        return Err(SettingsError::invalid(
            field,
            format!(
                "快捷键 {} 属于系统保留组合，请换一个组合",
                parsed.normalized()
            ),
        ));
    }
    Ok(parsed.normalized())
}

/// 校验搜索设置：额外目录必须绝对且去重，忽略模式非空且去重。
pub fn validate_search_settings(search: &SearchSettings) -> Result<(), SettingsError> {
    if search.index_directories.len() > MAX_DIRECTORIES {
        return Err(SettingsError::invalid(
            "search.indexDirectories",
            format!("索引目录不能超过 {MAX_DIRECTORIES} 个"),
        ));
    }
    let mut seen_dirs = BTreeSet::new();
    for (index, entry) in search.index_directories.iter().enumerate() {
        validate_path_text(
            &format!("search.indexDirectories[{index}]"),
            entry,
            1024,
            true,
        )?;
        // Windows 路径大小写不敏感，统一折叠后去重；Unix 上折叠也不会误合并不同大小写路径。
        let folded = entry.to_ascii_lowercase();
        if !seen_dirs.insert(folded) {
            return Err(SettingsError::invalid(
                "search.indexDirectories",
                format!("目录 `{entry}` 已存在"),
            ));
        }
    }
    if search.ignore_patterns.len() > MAX_IGNORE_PATTERNS {
        return Err(SettingsError::invalid(
            "search.ignorePatterns",
            format!("忽略条目不能超过 {MAX_IGNORE_PATTERNS} 个"),
        ));
    }
    let mut seen_patterns = BTreeSet::new();
    for (index, pattern) in search.ignore_patterns.iter().enumerate() {
        validate_plain_text(
            &format!("search.ignorePatterns[{index}]"),
            pattern,
            256,
            false,
        )?;
        if !seen_patterns.insert(pattern.to_ascii_lowercase()) {
            return Err(SettingsError::invalid(
                "search.ignorePatterns",
                format!("忽略条目 `{pattern}` 已存在"),
            ));
        }
    }
    Ok(())
}

/// 校验自定义设置：别名唯一，条目 ID、触发词与动作字段完整且互不冲突。
pub fn validate_custom_settings(custom: &CustomSettings) -> Result<(), SettingsError> {
    if custom.aliases.len() > MAX_ALIASES {
        return Err(SettingsError::invalid(
            "custom.aliases",
            format!("别名不能超过 {MAX_ALIASES} 条"),
        ));
    }
    let mut item_ids = BTreeSet::new();
    let mut aliases = BTreeSet::new();
    for (index, binding) in custom.aliases.iter().enumerate() {
        validate_item_id(&format!("custom.aliases[{index}].itemId"), &binding.item_id)?;
        validate_plain_text(
            &format!("custom.aliases[{index}].alias"),
            &binding.alias,
            64,
            false,
        )?;
        if binding.alias.chars().any(char::is_whitespace) {
            return Err(SettingsError::invalid(
                &format!("custom.aliases[{index}].alias"),
                "别名不能包含空白字符",
            ));
        }
        if !item_ids.insert(binding.item_id.clone()) {
            return Err(SettingsError::invalid(
                "custom.aliases",
                format!("条目 `{}` 已有别名", binding.item_id),
            ));
        }
        if !aliases.insert(binding.alias.to_ascii_lowercase()) {
            return Err(SettingsError::invalid(
                "custom.aliases",
                format!("别名 `{}` 已被占用", binding.alias),
            ));
        }
    }
    if custom.entries.len() > MAX_CUSTOM_ENTRIES {
        return Err(SettingsError::invalid(
            "custom.entries",
            format!("独立自定义条目不能超过 {MAX_CUSTOM_ENTRIES} 个"),
        ));
    }
    let mut entry_ids = BTreeSet::new();
    let mut keywords = BTreeSet::new();
    for (index, entry) in custom.entries.iter().enumerate() {
        validate_entry_id(&format!("custom.entries[{index}].id"), &entry.id)?;
        validate_plain_text(
            &format!("custom.entries[{index}].name"),
            &entry.name,
            64,
            false,
        )?;
        validate_keyword(&format!("custom.entries[{index}].keyword"), &entry.keyword)?;
        if !entry_ids.insert(entry.id.clone()) {
            return Err(SettingsError::invalid(
                "custom.entries",
                format!("条目 ID `{}` 已存在", entry.id),
            ));
        }
        if !keywords.insert(entry.keyword.to_ascii_lowercase()) {
            return Err(SettingsError::invalid(
                "custom.entries.keyword",
                format!("触发词 `{}` 已被其他条目占用", entry.keyword),
            ));
        }
        validate_custom_action(index, &entry.action)?;
    }
    Ok(())
}

/// 校验单条自定义动作，确保网址模板、目录绝对路径、命令参数与模板都满足约束。
fn validate_custom_action(index: usize, action: &CustomAction) -> Result<(), SettingsError> {
    let prefix = format!("custom.entries[{index}].action");
    match action {
        CustomAction::Command { program, args } => {
            validate_path_text(&format!("{prefix}.program"), program, 512, false).map_err(
                |_| {
                    SettingsError::invalid(
                        &format!("{prefix}.program"),
                        "程序路径不能为空、超长或包含控制字符",
                    )
                },
            )?;
            if args.len() > 32 {
                return Err(SettingsError::invalid(
                    &format!("{prefix}.args"),
                    "命令参数不能超过 32 个",
                ));
            }
            for (arg_index, arg) in args.iter().enumerate() {
                if arg.len() > 512 || arg.chars().any(|ch| ch.is_control() || ch == '\0') {
                    return Err(SettingsError::invalid(
                        &format!("{prefix}.args[{arg_index}]"),
                        "命令参数不能超过 512 字节或包含控制字符",
                    ));
                }
            }
        }
        CustomAction::WebSearch { url_template } => {
            validate_url_template(&format!("{prefix}.urlTemplate"), url_template)?;
        }
        CustomAction::Folder { path } => {
            validate_path_text(&format!("{prefix}.path"), path, 1024, true)?;
        }
        CustomAction::TextTemplate { content } => {
            if content.is_empty() || content.len() > 8192 {
                return Err(SettingsError::invalid(
                    &format!("{prefix}.content"),
                    "模板内容不能为空且不能超过 8192 字节",
                ));
            }
            if content
                .chars()
                .any(|ch| ch == '\0' || (ch.is_control() && ch != '\n' && ch != '\t'))
            {
                return Err(SettingsError::invalid(
                    &format!("{prefix}.content"),
                    "模板内容包含不支持的控制字符",
                ));
            }
        }
    }
    Ok(())
}

/// 校验网址模板：必须 http(s)、包含 `{query}` 且除占位符外不得有额外花括号或空白。
pub fn validate_url_template(field: &str, template: &str) -> Result<(), SettingsError> {
    if template.is_empty() || template.len() > 1024 {
        return Err(SettingsError::invalid(
            field,
            "网址模板不能为空且不能超过 1024 字节",
        ));
    }
    if template
        .chars()
        .any(|ch| ch.is_control() || ch.is_whitespace())
    {
        return Err(SettingsError::invalid(
            field,
            "网址模板不能包含空白或控制字符",
        ));
    }
    if !template.starts_with("https://") && !template.starts_with("http://") {
        return Err(SettingsError::invalid(
            field,
            "网址模板必须以 https:// 或 http:// 开头",
        ));
    }
    if !template.contains("{query}") {
        return Err(SettingsError::invalid(
            field,
            "网址模板必须包含 {query} 占位符",
        ));
    }
    let remainder = template.replace("{query}", "");
    if remainder.contains('{') || remainder.contains('}') {
        return Err(SettingsError::invalid(
            field,
            "网址模板只支持 {query} 占位符",
        ));
    }
    let after_scheme = template
        .strip_prefix("https://")
        .or_else(|| template.strip_prefix("http://"))
        .unwrap_or("");
    let host_end = after_scheme
        .find(['/', '?', '#'])
        .unwrap_or(after_scheme.len());
    let host = &after_scheme[..host_end];
    if host.is_empty() || host.contains("{query}") || host.starts_with(':') {
        return Err(SettingsError::invalid(
            field,
            "网址模板必须包含有效主机名且占位符不能位于主机部分",
        ));
    }
    Ok(())
}

/// 校验条目 ID：非空、长度受限、无控制字符；允许稳定键常见冒号与点号。
pub fn validate_item_id(field: &str, item_id: &str) -> Result<(), SettingsError> {
    validate_plain_text(field, item_id, 256, false)
}

/// 校验自定义条目 ID，限制安全字符集避免生成难以诊断的标识。
pub fn validate_entry_id(field: &str, id: &str) -> Result<(), SettingsError> {
    if id.is_empty() || id.len() > 96 {
        return Err(SettingsError::invalid(
            field,
            "条目 ID 不能为空且不能超过 96 字节",
        ));
    }
    if !id
        .chars()
        .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_' | '.' | ':'))
    {
        return Err(SettingsError::invalid(
            field,
            "条目 ID 只能包含字母、数字、点号、冒号、短横线和下划线",
        ));
    }
    Ok(())
}

/// 校验触发词：非空、无空白、长度受限，且大小写折叠后唯一。
pub fn validate_keyword(field: &str, keyword: &str) -> Result<(), SettingsError> {
    validate_plain_text(field, keyword, 32, false)?;
    if keyword.chars().any(char::is_whitespace) {
        return Err(SettingsError::invalid(field, "触发词不能包含空白字符"));
    }
    Ok(())
}

/// 校验路径文本：必须规范无首尾空白、无控制字符，并按需要求绝对路径。
pub fn validate_path_text(
    field: &str,
    value: &str,
    max_len: usize,
    require_absolute: bool,
) -> Result<(), SettingsError> {
    validate_plain_text(field, value, max_len, false)?;
    if require_absolute && !Path::new(value).is_absolute() {
        return Err(SettingsError::invalid(field, "路径必须是绝对路径"));
    }
    Ok(())
}

/// 通用文本校验：非空、长度受限、首尾无空白、无控制字符（可选允许换行由调用方单独处理）。
pub fn validate_plain_text(
    field: &str,
    value: &str,
    max_len: usize,
    allow_newlines: bool,
) -> Result<(), SettingsError> {
    if value.is_empty() {
        return Err(SettingsError::invalid(field, "内容不能为空"));
    }
    if value.len() > max_len {
        return Err(SettingsError::invalid(
            field,
            format!("内容长度不能超过 {max_len} 字节"),
        ));
    }
    if value.trim() != value {
        return Err(SettingsError::invalid(field, "内容首尾不能有空白"));
    }
    let has_control = value.chars().any(|ch| {
        if allow_newlines {
            ch == '\0' || (ch.is_control() && ch != '\n' && ch != '\t')
        } else {
            ch == '\0' || ch.is_control()
        }
    });
    if has_control {
        return Err(SettingsError::invalid(field, "内容不能包含控制字符"));
    }
    Ok(())
}

/// 返回当前 Unix 毫秒时间；系统时钟异常时回退 0，不影响导出内容校验。
pub fn now_unix_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_millis() as u64)
        .unwrap_or(0)
}

/// 计算状态规范 JSON 的 SHA-256 十六进制摘要；导入导出共用避免摘要算法分叉。
pub fn state_digest(state: &SettingsState) -> Result<String, SettingsError> {
    let bytes = serde_json::to_vec(state).map_err(|error| {
        SettingsError::new(
            SettingsErrorKind::ExportFailed,
            "export-digest",
            format!("配置序列化失败：{error}"),
        )
    })?;
    Ok(sha256_hex(&bytes))
}

/// 对任意字节计算 SHA-256 十六进制文本。
pub fn sha256_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    let mut output = String::with_capacity(digest.len() * 2);
    for byte in digest {
        output.push_str(&format!("{byte:02x}"));
    }
    output
}

/// 生成可导出的配置信封 JSON；导出前先校验状态，避免把非法配置写成“成功”。
pub fn build_export_json(
    state: &SettingsState,
    exported_at_unix_ms: u64,
    app_version: &str,
) -> Result<String, SettingsError> {
    validate_state(state).map_err(|error| {
        SettingsError::new(
            SettingsErrorKind::ExportFailed,
            "export-validate",
            error.message(),
        )
    })?;
    let envelope = SettingsExport {
        format: SETTINGS_EXPORT_FORMAT.to_owned(),
        version: SETTINGS_SCHEMA_VERSION,
        exported_at_unix_ms,
        app_version: app_version.to_owned(),
        state: state.clone(),
        sha256: state_digest(state)?,
    };
    serde_json::to_string_pretty(&envelope).map_err(|error| {
        SettingsError::new(
            SettingsErrorKind::ExportFailed,
            "export-serialize",
            format!("配置导出序列化失败：{error}"),
        )
    })
}

/// 解析并验证导入信封：拒绝未知字段、格式错误、摘要不符与状态非法。
pub fn parse_export_json(text: &str) -> Result<SettingsState, SettingsError> {
    if text.len() > MAX_IMPORT_BYTES {
        return Err(SettingsError::new(
            SettingsErrorKind::ImportInvalid,
            "import-parse",
            format!("配置文件超过 {MAX_IMPORT_BYTES} 字节上限"),
        ));
    }
    let envelope: SettingsExport = serde_json::from_str(text).map_err(|error| {
        SettingsError::new(
            SettingsErrorKind::ImportInvalid,
            "import-parse",
            format!("配置文件格式无效：{error}"),
        )
    })?;
    if envelope.format != SETTINGS_EXPORT_FORMAT {
        return Err(SettingsError::new(
            SettingsErrorKind::ImportInvalid,
            "import-parse",
            "配置文件不是 Runba 设置导出",
        ));
    }
    if envelope.version != SETTINGS_SCHEMA_VERSION {
        return Err(SettingsError::new(
            SettingsErrorKind::ImportInvalid,
            "import-parse",
            format!(
                "不支持的配置版本 {}（当前支持 {}）",
                envelope.version, SETTINGS_SCHEMA_VERSION
            ),
        ));
    }
    let expected = state_digest(&envelope.state)?;
    if expected != envelope.sha256 {
        return Err(SettingsError::new(
            SettingsErrorKind::ImportInvalid,
            "import-parse",
            "配置摘要不匹配，文件可能已损坏或被修改",
        ));
    }
    envelope.state.validate().map_err(|error| {
        SettingsError::new(
            SettingsErrorKind::ImportInvalid,
            "import-validate",
            format!("配置字段无效：{}", error.message()),
        )
        .with_field(error.field().unwrap_or("config"))
    })?;
    Ok(envelope.state)
}

/// 对查询做 UTF-8 百分号编码；空格编码为 %20 而不是 +，确保路径/查询语义一致。
pub fn encode_query_component(query: &str) -> String {
    let mut encoded = String::with_capacity(query.len());
    for byte in query.as_bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~') {
            encoded.push(*byte as char);
        } else {
            encoded.push_str(&format!("%{byte:02X}"));
        }
    }
    encoded
}

/// 展开网址搜索模板，把 `{query}` 替换为编码后的查询文本。
pub fn web_search_url(template: &str, query: &str) -> String {
    template.replace("{query}", &encode_query_component(query))
}

/// 展开文本模板，把 `{query}` 原样替换为查询文本。
pub fn expand_text_template(template: &str, query: &str) -> String {
    template.replace("{query}", query)
}

/// 展开结构化命令参数：每个参数独立替换 `{query}`，不进行任何 Shell 分词或解释。
pub fn expand_command_args(args: &[String], query: &str) -> Vec<String> {
    args.iter()
        .map(|arg| arg.replace("{query}", query))
        .collect()
}

/// 解析表单里的命令参数文本：支持空白分隔与双引号包裹，不执行环境变量或通配符展开。
pub fn parse_command_args(input: &str) -> Result<Vec<String>, SettingsError> {
    let mut args = Vec::new();
    let mut current = String::new();
    let mut in_quotes = false;
    let mut escaped = false;
    let mut has_token = false;
    for ch in input.chars() {
        if escaped {
            current.push(ch);
            has_token = true;
            escaped = false;
            continue;
        }
        match ch {
            '\\' if in_quotes => {
                escaped = true;
            }
            '"' => {
                in_quotes = !in_quotes;
                has_token = true;
            }
            '\0' | '\n' | '\r' => {
                return Err(SettingsError::invalid(
                    "command.args",
                    "命令参数不能包含换行或空字符",
                ));
            }
            ch if ch.is_whitespace() && !in_quotes => {
                if has_token {
                    args.push(current.clone());
                    current.clear();
                    has_token = false;
                }
            }
            other => {
                current.push(other);
                has_token = true;
            }
        }
    }
    if escaped || in_quotes {
        return Err(SettingsError::invalid(
            "command.args",
            "命令参数引号或转义未闭合",
        ));
    }
    if has_token {
        args.push(current);
    }
    if args.len() > 32 {
        return Err(SettingsError::invalid(
            "command.args",
            "命令参数不能超过 32 个",
        ));
    }
    Ok(args)
}

/// 生成下一个未占用的自定义条目 ID；使用确定性序号避免导入/测试出现随机差异。
pub fn next_custom_entry_id(custom: &CustomSettings) -> String {
    let mut index = 1usize;
    loop {
        let candidate = format!("custom:{index}");
        if !custom.entries.iter().any(|entry| entry.id == candidate) {
            return candidate;
        }
        index = index.saturating_add(1);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 默认设置必须通过完整校验且快捷键采用唯一来源 Alt+Space。
    #[test]
    fn defaults_are_valid_and_use_platform_shortcut() {
        let state = SettingsState::default();
        state.validate().expect("默认设置应合法");
        assert_eq!(state.shortcut.global, "Alt+Space");
        assert_eq!(state.general.language, LanguageSetting::System);
        assert_eq!(state.appearance.window_width.pixels(), 800.0);
        assert_eq!(
            state
                .appearance
                .icon_density
                .columns(state.appearance.window_width),
            8
        );
    }

    /// 导入导出信封必须摘要匹配，任何未知字段（例如试图夹带权限）都会被拒绝。
    #[test]
    fn export_roundtrip_rejects_tamper_and_unknown_fields() {
        let mut state = SettingsState::default();
        state.custom.entries.push(CustomEntry {
            id: "custom:1".to_owned(),
            name: "GitHub".to_owned(),
            keyword: "gh".to_owned(),
            enabled: true,
            action: CustomAction::WebSearch {
                url_template: "https://github.com/search?q={query}".to_owned(),
            },
        });
        let json = build_export_json(&state, 42, "0.1.0").expect("导出");
        assert_eq!(parse_export_json(&json).expect("导入"), state);

        let mut tampered = json.clone();
        tampered = tampered.replace("GitHub", "Hacked");
        let error = parse_export_json(&tampered).expect_err("修改内容后摘要应不匹配");
        assert_eq!(error.kind(), SettingsErrorKind::ImportInvalid);

        let value: serde_json::Value = serde_json::from_str(&json).expect("解析 JSON");
        let mut forged = value.clone();
        forged["pluginPermissions"] = serde_json::json!(["clipboard.read"]);
        let forged_text = serde_json::to_string(&forged).expect("序列化");
        assert!(parse_export_json(&forged_text).is_err());

        let mut forged_state = value;
        forged_state["state"]["plugins"]["permissions"] = serde_json::json!(["storage"]);
        let forged_state_text = serde_json::to_string(&forged_state).expect("序列化");
        assert!(parse_export_json(&forged_state_text).is_err());
    }

    /// 网址搜索必须对查询做百分号编码并保留模板其余部分，避免注入额外参数。
    #[test]
    fn web_search_encodes_query_component() {
        let template = "https://example.com/search?q={query}&lang=zh";
        assert_eq!(
            web_search_url(template, "rust 运行时&x=1"),
            "https://example.com/search?q=rust%20%E8%BF%90%E8%A1%8C%E6%97%B6%26x%3D1&lang=zh"
        );
        assert_eq!(expand_text_template("结果：{query}", "a b"), "结果：a b");
        assert_eq!(
            expand_command_args(&["--q".to_owned(), "{query}".to_owned()], "a b; rm"),
            vec!["--q".to_owned(), "a b; rm".to_owned()]
        );
        assert!(validate_url_template("custom.url", "javascript:{query}").is_err());
        assert!(validate_url_template("custom.url", "https://example.com/").is_err());
    }

    /// 命令参数解析支持引号，但未闭合引号或换行必须拒绝。
    #[test]
    fn command_args_parser_is_structured_not_shell() {
        assert_eq!(
            parse_command_args(r#"--query "{query}" --flag"#).expect("解析"),
            vec![
                "--query".to_owned(),
                "{query}".to_owned(),
                "--flag".to_owned()
            ]
        );
        assert_eq!(
            parse_command_args("").expect("空参数"),
            Vec::<String>::new()
        );
        assert!(parse_command_args("\"oops").is_err());
        assert!(parse_command_args("a\nb").is_err());
    }

    /// 快捷键校验拒绝非法、保留与重复组合，独立快捷键与全局键冲突必须报错。
    #[test]
    fn shortcut_validation_rejects_conflicts_and_reserved() {
        let mut state = SettingsState::default();
        assert!(validate_shortcut_text("shortcut.global", "Win+L").is_err());
        assert!(validate_shortcut_text("shortcut.global", "alt+space").is_err());
        assert_eq!(
            validate_shortcut_text("shortcut.global", "Alt+Space").expect("规范写法"),
            "Alt+Space"
        );
        state.shortcut.item_shortcuts.push(ItemShortcut {
            item_id: "app:demo".to_owned(),
            shortcut: "Alt+Space".to_owned(),
        });
        let error = state.validate().expect_err("与全局键冲突应拒绝");
        assert_eq!(error.kind(), SettingsErrorKind::InvalidInput);
    }

    /// 直接录入组合键应支持常见按键与修饰键，并拒绝无修饰键、非法键和系统保留键。
    #[test]
    fn shortcut_capture_converts_key_parts_and_rejects_invalid() {
        assert_eq!(
            shortcut_from_key_parts("k", true, true, false, false).expect("组合键"),
            "Ctrl+Alt+K"
        );
        assert_eq!(
            shortcut_from_key_parts("space", false, true, false, false).expect("空格"),
            "Alt+Space"
        );
        assert_eq!(
            shortcut_from_key_parts("f12", true, false, false, false).expect("功能键"),
            "Ctrl+F12"
        );
        assert_eq!(
            shortcut_from_key_parts("1", false, false, false, true).expect("Win 数字"),
            "Win+1"
        );
        assert!(shortcut_from_key_parts("k", false, false, false, false).is_err());
        assert!(shortcut_from_key_parts("!", true, false, false, false).is_err());
        assert!(shortcut_from_key_parts("f25", true, false, false, false).is_err());
        let reserved =
            shortcut_from_key_parts("l", false, false, false, true).expect_err("Win+L 应拒绝");
        assert!(reserved.contains("保留"));
    }

    /// 命令候选规范化丢弃空项/控制字符并按 ID 去重；搜索按名称前缀、关键词与 ID 稳定排序。
    #[test]
    fn command_targets_normalize_and_search_by_name() {
        let targets = normalize_command_targets(vec![
            CommandTarget::new(" app:demo.zed ", " Zed ")
                .with_source(" 应用 ")
                .with_keywords(&["editor", "编辑器"]),
            CommandTarget::new("app:demo.zed", "重复"),
            CommandTarget::new("", "无 ID"),
            CommandTarget::new("plugin:calc:calc", "计算稿纸")
                .with_source("插件命令")
                .with_keywords(&["calc", "calculator"]),
        ]);
        assert_eq!(targets.len(), 2);
        assert_eq!(targets[0].id, "app:demo.zed");
        assert_eq!(targets[0].name, "Zed");
        assert_eq!(targets[0].source, "应用");
        assert!(targets[0].keywords.contains(&"编辑器".to_owned()));

        let by_name = search_command_targets(&targets, "计");
        assert_eq!(by_name.len(), 1);
        assert_eq!(by_name[0].id, "plugin:calc:calc");
        let by_keyword = search_command_targets(&targets, "edit");
        assert_eq!(by_keyword[0].id, "app:demo.zed");
        let by_id = search_command_targets(&targets, "calc");
        assert_eq!(by_id[0].id, "plugin:calc:calc");
        assert_eq!(search_command_targets(&targets, "").len(), 2);
        assert!(search_command_targets(&targets, "missing").is_empty());
    }

    /// 自定义条目校验覆盖重复触发词、相对目录与空白别名等边界。
    #[test]
    fn custom_validation_rejects_duplicates_and_relative_paths() {
        let mut state = SettingsState::default();
        let entry = |id: &str, keyword: &str, action: CustomAction| CustomEntry {
            id: id.to_owned(),
            name: "Demo".to_owned(),
            keyword: keyword.to_owned(),
            enabled: true,
            action,
        };
        state.custom.entries.push(entry(
            "custom:1",
            "demo",
            CustomAction::Folder {
                path: "relative/path".to_owned(),
            },
        ));
        assert!(state.validate().is_err());
        state.custom.entries[0].action = CustomAction::TextTemplate {
            content: "hello {query}".to_owned(),
        };
        assert!(state.validate().is_ok());
        state.custom.entries.push(entry(
            "custom:2",
            "DEMO",
            CustomAction::TextTemplate {
                content: "x".to_owned(),
            },
        ));
        assert!(state.validate().is_err());
        state.custom.aliases.push(AliasBinding {
            item_id: "app:demo".to_owned(),
            alias: "demo alias".to_owned(),
        });
        assert!(state.validate().is_err());
    }
}
