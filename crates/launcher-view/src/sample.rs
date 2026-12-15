// @author kongweiguang

//! 演示与测试样本数据；仅在演示二进制、验收示例与测试中使用，不进入真实宿主数据路径。
//!
//! 目录条目与原型 `design/assets/data.js` 的应用、插件和入口一一对应，名称与图标是可辨识的
//! 原创样例，路径、网址均为虚构占位；`k` 搜索结果直接来自 P03 v1 契约 `ResultSet` 样本
//! `fixtures/search-k.json` 并经 `runba_contracts::decode_result_set` 校验。真实宿主（P10）
//! 应传入自己的 `LauncherData` 与 `SearchOutcome`，不依赖本模块。

use std::sync::OnceLock;

use crate::model::{
    ContextKind, InstantResult, ItemKind, ItemSource, LauncherContext, LauncherData, LauncherItem,
    SearchHit, SearchOutcome, TextHighlight,
};

/// 演示里模拟“快捷方式指向的文件已被移动或删除”的条目 ID。
pub const BROKEN_ITEM_ID: &str = "app:v2rayn";
/// 演示启动失败时展示的原因文案，与原型 `activateItem` 一致。
pub const BROKEN_REASON: &str =
    "快捷方式指向的文件已被移动或删除。可以重新扫描，或到系统中确认目标位置。";

const SEARCH_K_FIXTURE: &str = include_str!("../fixtures/search-k.json");

/// 演示目录条目：条目本身加原型权重与拼音数组，仅供样例搜索使用。
struct SampleEntry {
    item: LauncherItem,
    weight: u32,
    pinyin: &'static [&'static str],
}

impl SampleEntry {
    /// 简化样例目录声明：图标名、标题、权重与可选拼音，路径和来源按原型样例补齐。
    ///
    /// 这里是集中声明 50 余个样例条目的内部构造器，参数保持显式以便逐行对照原型数据，
    /// 不为了满足参数个数阈值再包装一层只在此处使用的构造类型。
    #[allow(clippy::too_many_arguments)]
    fn new(
        id: &str,
        title: &str,
        icon: &str,
        kind: ItemKind,
        source: ItemSource,
        target: &str,
        weight: u32,
        pinyin: &'static [&'static str],
    ) -> Self {
        Self {
            item: LauncherItem {
                id: id.to_owned(),
                title: title.to_owned(),
                subtitle: None,
                icon: crate::model::IconSpec::Named(icon.to_owned()),
                kind,
                source,
                target: Some(target.to_owned()),
                accepts: Vec::new(),
                highlights: Vec::new(),
            },
            weight,
            pinyin,
        }
    }

    /// 声明样例命令可处理的上下文类型，供演示上下文匹配与搜索匹配使用。
    fn accepts(mut self, accepts: &[&str]) -> Self {
        self.item.accepts = accepts.iter().map(|value| (*value).to_owned()).collect();
        self
    }
}

/// 应用条目快捷构造：应用索引来源、可启动目标、图标与权重。
fn app(
    key: &str,
    title: &str,
    icon: &str,
    target: &str,
    weight: u32,
    pinyin: &'static [&'static str],
) -> SampleEntry {
    SampleEntry::new(
        &format!("app:{key}"),
        title,
        icon,
        ItemKind::Application,
        ItemSource::AppIndex,
        target,
        weight,
        pinyin,
    )
}

/// 插件命令条目快捷构造：`plugin:<pluginId>:<commandId>` 稳定 ID 与调用目标一致。
fn command(plugin: &str, command_id: &str, title: &str, icon: &str, weight: u32) -> SampleEntry {
    let stable = format!("plugin:{plugin}:{command_id}");
    SampleEntry::new(
        &stable,
        title,
        icon,
        ItemKind::Command,
        ItemSource::Plugin,
        &stable,
        weight,
        &[],
    )
}

/// 内置入口或文件夹快捷构造：自定义条目、内置来源。
fn custom(
    key: &str,
    title: &str,
    icon: &str,
    target: &str,
    weight: u32,
    pinyin: &'static [&'static str],
) -> SampleEntry {
    SampleEntry::new(
        &format!("builtin:{key}"),
        title,
        icon,
        ItemKind::Custom,
        ItemSource::Builtin,
        target,
        weight,
        pinyin,
    )
}

/// 演示用完整目录（进程内只构建一次）；顺序即样例匹配的权重顺序。
fn sample_catalog() -> &'static [SampleEntry] {
    static CATALOG: OnceLock<Vec<SampleEntry>> = OnceLock::new();
    CATALOG.get_or_init(|| {
        vec![
            app(
                "zed",
                "Zed",
                "zed",
                r"C:\Users\demo\AppData\Local\Programs\Zed\zed.exe",
                10,
                &[],
            ),
            app(
                "kerminal",
                "Kerminal",
                "kerminal",
                r"C:\Program Files\Kerminal\kerminal.exe",
                11,
                &[],
            ),
            app(
                "vscode",
                "Visual Studio Code",
                "vscode",
                r"C:\Users\demo\AppData\Local\Programs\Microsoft VS Code\Code.exe",
                12,
                &[],
            ),
            app(
                "chrome",
                "Google Chrome",
                "chrome",
                r"C:\Program Files\Google\Chrome\Application\chrome.exe",
                13,
                &[],
            ),
            app(
                "wechat",
                "微信",
                "wechat",
                r"C:\Program Files\Tencent\WeChat\WeChat.exe",
                14,
                &["wei", "xin"],
            ),
            app(
                "obsidian",
                "Obsidian",
                "obsidian",
                r"C:\Users\demo\AppData\Local\Obsidian\Obsidian.exe",
                15,
                &[],
            ),
            command("runba.calculator", "calc", "计算稿纸", "calculator", 60)
                .accepts(&["text", "json", "url"]),
            app(
                "dbx",
                "DBX",
                "dbx",
                r"C:\Program Files\DBX\dbx.exe",
                16,
                &[],
            ),
            app(
                "nndesk",
                "nnDesk",
                "nndesk",
                r"C:\Program Files\nnDesk\nndesk.exe",
                17,
                &[],
            ),
            app(
                "cockpit",
                "Cockpit Tools",
                "cockpit",
                r"C:\Program Files\Cockpit\cockpit-tools.exe",
                18,
                &[],
            ),
            app(
                "ego",
                "ego (lite)",
                "ego",
                r"C:\Program Files\ego\ego.exe",
                19,
                &[],
            ),
            app(
                "v2rayn",
                "v2rayN.exe - 快捷方式",
                "v2ray",
                r"C:\Users\demo\Desktop\v2rayN.exe - 快捷方式",
                20,
                &[],
            ),
            app(
                "settings",
                "设置",
                "settings",
                "ms-settings:",
                21,
                &["she", "zhi"],
            ),
            app(
                "control",
                "控制面板",
                "control",
                "control.exe",
                22,
                &["kong", "zhi", "mian", "ban"],
            ),
            app(
                "startup",
                "开机启动",
                "startup",
                "ms-settings:startupapps",
                23,
                &["kai", "ji", "qi", "dong"],
            ),
            app(
                "features",
                "可选功能",
                "features",
                "ms-settings:optionalfeatures",
                24,
                &["ke", "xuan", "gong", "neng"],
            ),
            app(
                "dev-settings",
                "开发者设置",
                "settings",
                "ms-settings:developers",
                25,
                &["kai", "fa", "zhe", "she", "zhi"],
            ),
            app(
                "assistant",
                "快捷助手",
                "assistant",
                "ms-settings:assist",
                26,
                &["kuai", "jie", "zhu", "shou"],
            ),
            app(
                "quark",
                "夸克浏览器",
                "quark",
                r"C:\Users\demo\AppData\Local\Quark\quark.exe",
                27,
                &["kua", "ke", "liu", "lan", "qi"],
            ),
            app(
                "photos",
                "看图工具",
                "photos",
                r"C:\Program Files\Photos\viewer.exe",
                28,
                &["kan", "tu", "gong", "ju"],
            ),
            app(
                "disk",
                "磁盘清理",
                "disk",
                "cleanmgr.exe",
                29,
                &["ci", "pan", "qing", "li"],
            ),
            app(
                "notes",
                "快速笔记",
                "notes",
                r"C:\Program Files\QuickNote\note.exe",
                30,
                &["kuai", "su", "bi", "ji"],
            ),
            app(
                "quick-notes",
                "快速笔记",
                "notes",
                r"C:\Program Files\QuickNote\note.exe",
                30,
                &["kuai", "su", "bi", "ji"],
            ),
            app(
                "krita",
                "Krita",
                "krita",
                r"C:\Program Files\Krita\krita.exe",
                31,
                &[],
            ),
            app(
                "kimi",
                "Kimi",
                "kimi",
                r"C:\Users\demo\AppData\Local\Kimi\kimi.exe",
                32,
                &[],
            ),
            app(
                "keepass",
                "KeePass",
                "keepass",
                r"C:\Program Files\KeePass\KeePass.exe",
                33,
                &[],
            ),
            app(
                "kotlin-notes",
                "Kotlin 学习笔记",
                "notes",
                r"D:\Archive\notes\kotlin.md",
                34,
                &[],
            ),
            app(
                "kubernetes-dashboard",
                "Kubernetes Dashboard",
                "k8s",
                "https://k8s.example.com/",
                35,
                &[],
            ),
            app(
                "reliability-monitor",
                "可靠性监视器",
                "monitor",
                "perfmon.exe /rel",
                36,
                &["ke", "kao", "xing", "jian", "shi", "qi"],
            ),
            app(
                "shortcut-settings",
                "快捷键设置",
                "keyboard",
                "ms-settings:keyboard",
                37,
                &["kuai", "jie", "jian", "she", "zhi"],
            ),
            app(
                "console",
                "控制台",
                "console",
                "cmd.exe",
                38,
                &["kong", "zhi", "tai"],
            ),
            app(
                "explorer",
                "文件资源管理器",
                "folder",
                "explorer.exe",
                40,
                &["wen", "jian", "zi", "yuan", "guan", "li", "qi"],
            ),
            app(
                "taskmgr",
                "任务管理器",
                "taskmgr",
                "taskmgr.exe",
                41,
                &["ren", "wu", "guan", "li", "qi"],
            ),
            app(
                "terminal",
                "Windows Terminal",
                "terminal",
                r"C:\Users\demo\AppData\Local\Microsoft\WindowsApps\wt.exe",
                42,
                &[],
            ),
            app(
                "screenshot",
                "截图工具",
                "screenshot",
                "ms-screenclip:",
                43,
                &["jie", "tu", "gong", "ju"],
            ),
            app(
                "services",
                "服务",
                "settings",
                "services.msc",
                44,
                &["fu", "wu"],
            ),
            app(
                "event-viewer",
                "事件查看器",
                "monitor",
                "eventvwr.msc",
                45,
                &["shi", "jian", "cha", "kan", "qi"],
            ),
            app(
                "system-info",
                "系统信息",
                "monitor",
                "msinfo32.exe",
                46,
                &["xi", "tong", "xin", "xi"],
            ),
            app(
                "security",
                "安全中心",
                "security",
                "windowsdefender:",
                47,
                &["an", "quan", "zhong", "xin"],
            ),
            app(
                "devices",
                "设备管理器",
                "devices",
                "devmgmt.msc",
                48,
                &["she", "bei", "guan", "li", "qi"],
            ),
            custom(
                "docs",
                "Runba 文档",
                "url",
                "https://runba.dev/docs",
                70,
                &[],
            ),
            custom(
                "projects",
                "runba",
                "folder",
                r"C:\Workspace\runba",
                71,
                &[],
            ),
            custom(
                "downloads",
                "下载",
                "folder",
                r"C:\Users\demo\Downloads",
                72,
                &["xia", "zai"],
            ),
            custom(
                "archive",
                "归档 2026",
                "folder",
                r"D:\Archive\2026",
                73,
                &["gui", "dang"],
            ),
            custom(
                "market",
                "插件应用市场",
                "market",
                "runba://market",
                50,
                &["cha", "jian", "ying", "yong", "shi", "chang"],
            ),
            custom(
                "translate",
                "翻译",
                "translate",
                "runba://translate",
                51,
                &["fan", "yi"],
            ),
            custom(
                "floating",
                "文本悬浮中转",
                "floating",
                "runba://text-float",
                52,
                &["wen", "ben", "xuan", "fu", "zhong", "zhuan"],
            ),
            command(
                "runba.code-helper",
                "convert",
                "编码小助手",
                "codehelper",
                61,
            )
            .accepts(&["text"]),
            command("runba.password", "generate", "随机密码", "password", 62),
            command("runba.json-editor", "format", "JSON 编辑器", "json", 63)
                .accepts(&["text", "json", "file"]),
            command("runba.clipboard", "history", "剪贴板历史", "clipboard", 64),
            command("runba.qrcode", "generate", "二维码工具", "qrcode", 65)
                .accepts(&["text", "url", "image", "file", "files"]),
            command(
                "runba.market",
                "search",
                "插件应用市场 搜一搜",
                "market",
                99,
            )
            .accepts(&["text", "json", "url", "image", "file", "files"]),
        ]
    })
}

/// 按稳定 ID 查找样例条目（含所有目录项）；仅演示和测试使用。
pub fn sample_item(id: &str) -> Option<LauncherItem> {
    sample_catalog()
        .iter()
        .find(|entry| entry.item.id == id)
        .map(|entry| entry.item.clone())
}

/// 从原型键名映射到本样例的稳定 ID，避免 recent/pinned 列表重复维护两套 ID。
fn catalog_id(proto_key: &str) -> String {
    match proto_key {
        "plugin:calculator" => "plugin:runba.calculator:calc".to_owned(),
        "plugin:clipboard" => "plugin:runba.clipboard:history".to_owned(),
        "plugin:codeHelper" => "plugin:runba.code-helper:convert".to_owned(),
        "plugin:jsonEditor" => "plugin:runba.json-editor:format".to_owned(),
        "marketEntry" => "builtin:market".to_owned(),
        "devSettings" => "app:dev-settings".to_owned(),
        "docs" => "builtin:docs".to_owned(),
        "projects" => "builtin:projects".to_owned(),
        "downloads" => "builtin:downloads".to_owned(),
        "archive" => "builtin:archive".to_owned(),
        "eventViewer" => "app:event-viewer".to_owned(),
        "systemInfo" => "app:system-info".to_owned(),
        "reliability" => "app:reliability-monitor".to_owned(),
        "shortcutSettings" => "app:shortcut-settings".to_owned(),
        "kotlin" => "app:kotlin-notes".to_owned(),
        "k8s" => "app:kubernetes-dashboard".to_owned(),
        other => format!("app:{other}"),
    }
}

/// 解析列表：原型键名 → 样例条目，找不到的项跳过以模拟“未安装/已失效入口”收起。
fn resolve_list(keys: &[&str]) -> Vec<LauncherItem> {
    keys.iter()
        .filter_map(|key| sample_item(&catalog_id(key)))
        .collect()
}

/// 原型 `recentIds` 的 26 项最近使用（两行 8 列为 16 项，展开显示全部）。
const RECENT_KEYS: &[&str] = &[
    "zed",
    "kerminal",
    "vscode",
    "chrome",
    "wechat",
    "obsidian",
    "plugin:calculator",
    "dbx",
    "nndesk",
    "cockpit",
    "ego",
    "v2rayn",
    "settings",
    "control",
    "startup",
    "devSettings",
    "assistant",
    "screenshot",
    "explorer",
    "plugin:clipboard",
    "plugin:codeHelper",
    "plugin:jsonEditor",
    "taskmgr",
    "terminal",
    "docs",
    "projects",
];

/// 原型 `pinnedIds` 的 10 项已固定（收起一行，全部展开两行）。
const PINNED_KEYS: &[&str] = &[
    "marketEntry",
    "screenshot",
    "plugin:clipboard",
    "plugin:calculator",
    "plugin:jsonEditor",
    "downloads",
    "terminal",
    "settings",
    "kerminal",
    "plugin:codeHelper",
];

/// 原型 `firstRunIds`：全新安装时的“开始使用”推荐入口。
const FIRST_RUN_KEYS: &[&str] = &[
    "marketEntry",
    "settings",
    "explorer",
    "terminal",
    "taskmgr",
    "screenshot",
    "control",
    "devices",
];

/// 原型 `firstRunTools`：全新安装时已在本机发现的系统工具。
const FIRST_RUN_TOOL_KEYS: &[&str] = &[
    "disk",
    "services",
    "eventViewer",
    "systemInfo",
    "security",
    "notes",
];

/// 返回日常首页样例数据（最近使用 26 项、已固定 10 项）；不含预设搜索结果。
pub fn sample_data() -> LauncherData {
    LauncherData {
        recent: resolve_list(RECENT_KEYS),
        pinned: resolve_list(PINNED_KEYS),
        suggested: Vec::new(),
        discovered_tools: Vec::new(),
        first_run: false,
        search: None,
        context_matches: Vec::new(),
        aliases: Default::default(),
    }
}

/// 返回全新安装样例数据：最近使用与已固定为空，展示“开始使用”与“系统工具”。
pub fn sample_first_run_data() -> LauncherData {
    LauncherData {
        recent: Vec::new(),
        pinned: Vec::new(),
        suggested: resolve_list(FIRST_RUN_KEYS),
        discovered_tools: resolve_list(FIRST_RUN_TOOL_KEYS),
        first_run: true,
        search: None,
        context_matches: Vec::new(),
        aliases: Default::default(),
    }
}

/// 把契约 `ResultItem` 转为样例条目，并覆盖样例命令的 accepts 以便上下文演示与原型一致。
fn sample_item_from_contract(item: &runba_contracts::ResultItem) -> LauncherItem {
    let mut converted = LauncherItem::from_contract(item);
    converted.accepts = sample_accepts(&converted.id);
    converted
}

/// 样例命令可处理的上下文类型；与原型插件定义对齐（仅演示匹配，不代表真实插件清单）。
fn sample_accepts(id: &str) -> Vec<String> {
    match id {
        "plugin:runba.calculator:calc" => vec!["text", "json", "url"],
        "plugin:runba.code-helper:convert" => vec!["text", "json", "url"],
        "plugin:runba.json-editor:format" => vec!["text", "json", "url", "file", "files"],
        "plugin:runba.market:search" => vec!["text", "json", "url", "image", "file", "files"],
        "plugin:runba.qrcode:generate" => vec!["text", "url", "image", "file", "files"],
        _ => Vec::new(),
    }
    .into_iter()
    .map(str::to_owned)
    .collect()
}

/// 解码 P03 v1 契约样本 `fixtures/search-k.json` 为 `k` 搜索的 `SearchOutcome`。
///
/// 样本通过 `runba_contracts::decode_result_set` 完整校验后转换；命令条目进入“匹配结果”，
/// 应用条目带契约命中范围进入“搜索结果”。解析失败返回 `None`，由调用方回退到样例匹配，
/// 不会在界面里显示半解码数据。
pub fn sample_contract_k_outcome() -> Option<SearchOutcome> {
    let decoded = runba_contracts::decode_result_set(SEARCH_K_FIXTURE.as_bytes()).ok()?;
    let mut results = Vec::new();
    let mut matches = Vec::new();
    for item in &decoded.items {
        let converted = sample_item_from_contract(item);
        if converted.kind == ItemKind::Command {
            matches.push(converted);
        } else {
            results.push(SearchHit::new(converted));
        }
    }
    Some(SearchOutcome {
        query: "k".to_owned(),
        results,
        matches,
        instant: sample_instant("k"),
    })
}

/// 演示样例搜索：`k` 使用已校验契约样本，其余查询按原型排序权重和拼音规则匹配。
///
/// 真实搜索由 P08/P10 实现；这里只保证演示与测试能复现已验收原型的时间线，
/// 排序按命中层级与权重稳定排序，命中位置只标实际命中的原字符。
pub fn sample_search(query: &str) -> SearchOutcome {
    let trimmed = query.trim();
    if trimmed.is_empty() {
        return SearchOutcome::empty(String::new());
    }
    if trimmed.eq_ignore_ascii_case("k")
        && let Some(outcome) = sample_contract_k_outcome()
    {
        return outcome;
    }
    let lower = trimmed.to_lowercase();
    let instant = sample_instant(trimmed);
    let structured = instant.is_some()
        || lower.starts_with('{')
        || lower.starts_with('[')
        || lower.starts_with("http://")
        || lower.starts_with("https://");
    let mut matched: Vec<(u32, u32, String, LauncherItem, Option<TextHighlight>)> = Vec::new();
    for entry in sample_catalog() {
        if let Some((tier, highlight)) = sample_match_info(entry, &lower) {
            let mut item = entry.item.clone();
            if let Some(hit) = highlight {
                item.highlights = vec![hit];
            }
            matched.push((
                tier,
                entry.weight,
                entry.item.title.clone(),
                item,
                highlight,
            ));
        }
    }
    matched.sort_by(|a, b| {
        a.0.cmp(&b.0)
            .then_with(|| a.1.cmp(&b.1))
            .then_with(|| a.2.cmp(&b.2))
    });
    let results: Vec<SearchHit> = matched
        .iter()
        .map(|(_, _, _, item, _)| SearchHit::new(item.clone()))
        .collect();
    let mut matches = Vec::new();
    if !results.is_empty() || structured {
        let accepted_key = if lower.starts_with('{') || lower.starts_with('[') {
            "json"
        } else if lower.starts_with("http://") || lower.starts_with("https://") {
            "url"
        } else {
            "text"
        };
        let result_ids: std::collections::HashSet<&str> =
            results.iter().map(|hit| hit.item.id.as_str()).collect();
        for entry in sample_catalog() {
            if !entry.item.id.starts_with("plugin:") {
                continue;
            }
            if result_ids.contains(entry.item.id.as_str()) {
                continue;
            }
            if entry
                .item
                .accepts
                .iter()
                .any(|accept| accept == accepted_key)
            {
                let mut item = entry.item.clone();
                item.highlights.clear();
                matches.push(item);
            }
        }
    }
    let results = if results.is_empty() && !structured {
        Vec::new()
    } else {
        results
    };
    SearchOutcome {
        query: trimmed.to_owned(),
        results,
        matches,
        instant,
    }
}

/// 样例名称/拼音匹配（仅演示）：返回命中层级与要标色的原字符，模糊匹配不标色。
fn sample_match_info(entry: &SampleEntry, query: &str) -> Option<(u32, Option<TextHighlight>)> {
    let name = entry.item.title.to_lowercase();
    let query_chars: Vec<char> = query.chars().collect();
    if query.is_empty() {
        return None;
    }
    if name.starts_with(query) {
        return Some((0, Some(TextHighlight::new(0, query_chars.len()))));
    }
    if !entry.pinyin.is_empty() {
        let chars: Vec<char> = entry.item.title.chars().collect();
        if chars.len() == entry.pinyin.len() {
            for (index, syllable) in entry.pinyin.iter().enumerate() {
                if syllable.starts_with(query) {
                    return Some((1, Some(TextHighlight::new(index, 1))));
                }
            }
            let initials: String = entry
                .pinyin
                .iter()
                .filter_map(|syllable| syllable.chars().next())
                .collect();
            if let Some(index) = initials.find(query) {
                let char_index = initials[..index].chars().count();
                return Some((1, Some(TextHighlight::new(char_index, 1))));
            }
            let joined: String = entry.pinyin.concat();
            if let Some(index) = joined.find(query) {
                let mut offset = 0usize;
                for (char_index, syllable) in entry.pinyin.iter().enumerate() {
                    if index < offset + syllable.len() {
                        return Some((1, Some(TextHighlight::new(char_index, 1))));
                    }
                    offset += syllable.len();
                }
            }
        }
    }
    if let Some(index) = name.find(query) {
        let boundary = index == 0
            || matches!(
                name.as_bytes().get(index.wrapping_sub(1)),
                Some(b' ' | b'-' | b'_')
            );
        let char_index = name[..index].chars().count();
        return Some((
            if boundary { 0 } else { 2 },
            Some(TextHighlight::new(char_index, query_chars.len())),
        ));
    }
    if query_chars.len() >= 2 {
        let mut cursor = 0usize;
        for ch in name.chars() {
            if Some(&ch) == query_chars.get(cursor) {
                cursor += 1;
                if cursor == query_chars.len() {
                    return Some((3, None));
                }
            }
        }
    }
    None
}

/// 演示上下文匹配：返回能处理当前内容的已安装命令，并始终追加插件中心搜索入口。
///
/// 排序和集合与原型 `buildContextGroups` 一致；真实宿主会换成 P10/P11 的插件命令数据。
pub fn sample_context_matches(context: &LauncherContext) -> Vec<LauncherItem> {
    let key = context.kind.accepts_key();
    let mut matches: Vec<LauncherItem> = Vec::new();
    for entry in sample_catalog() {
        if !entry.item.id.starts_with("plugin:") {
            continue;
        }
        if entry.item.id == "plugin:runba.market:search" {
            continue;
        }
        let accepts = match context.kind {
            ContextKind::Text | ContextKind::Json | ContextKind::Url => entry
                .item
                .accepts
                .iter()
                .any(|accept| accept.as_str() == key),
            ContextKind::Image => entry.item.accepts.iter().any(|accept| accept == "image"),
            ContextKind::File | ContextKind::Files => entry
                .item
                .accepts
                .iter()
                .any(|accept| accept == "file" || accept == "files"),
        };
        if accepts {
            matches.push(entry.item.clone());
        }
    }
    if let Some(market) = sample_item("plugin:runba.market:search") {
        matches.push(market);
    }
    matches
}

/// 样例即时结果：支持四则、括号、幂与百分号后缀的受限算术表达式。
///
/// 只用于演示“即时结果”行的呈现；计算稿纸的正式高精度解析由 P18 插件负责，
/// 这里刻意限制长度与字符集，不调用 `eval` 或任何系统能力。
pub fn sample_instant(query: &str) -> Option<InstantResult> {
    let trimmed = query.trim();
    if trimmed.len() < 3
        || trimmed.len() > 80
        || !trimmed.chars().any(|ch| ch.is_ascii_digit())
        || !trimmed
            .chars()
            .any(|ch| matches!(ch, '+' | '-' | '*' | '/' | '%' | '^'))
        || !trimmed.chars().all(|ch| {
            ch.is_ascii_digit()
                || matches!(
                    ch,
                    '.' | '+' | '-' | '*' | '/' | '%' | '^' | '(' | ')' | ' '
                )
        })
    {
        return None;
    }
    let value = evaluate_arithmetic(trimmed).ok()?;
    if !value.is_finite() {
        return None;
    }
    let formatted = format_sample_number(value);
    let open = sample_item("plugin:runba.calculator:calc")?;
    Some(InstantResult {
        expression: trimmed.to_owned(),
        result: formatted,
        open,
    })
}

/// 按最多 10 位小数整理样例数值，去掉多余的 0；整数直接输出整数形式。
fn format_sample_number(value: f64) -> String {
    let rounded = (value * 1e10).round() / 1e10;
    if (rounded - rounded.round()).abs() < 1e-9 {
        return format!("{}", rounded.round() as i64);
    }
    let mut text = format!("{rounded:.10}");
    while text.ends_with('0') {
        text.pop();
    }
    if text.ends_with('.') {
        text.pop();
    }
    text
}

/// 递归下降样例算术求值；语法错误或除零返回 Err，不 panic。
fn evaluate_arithmetic(input: &str) -> Result<f64, ()> {
    let mut parser = ArithmeticParser {
        bytes: input.as_bytes(),
        position: 0,
    };
    let value = parser.parse_expression()?;
    parser.skip_spaces();
    if parser.position != parser.bytes.len() {
        return Err(());
    }
    Ok(value)
}

/// 样例算术解析器状态。
struct ArithmeticParser<'a> {
    bytes: &'a [u8],
    position: usize,
}

impl ArithmeticParser<'_> {
    /// 跳过空白字符。
    fn skip_spaces(&mut self) {
        while self.position < self.bytes.len() && self.bytes[self.position].is_ascii_whitespace() {
            self.position += 1;
        }
    }

    /// 查看当前字节但不消费。
    fn peek(&mut self) -> Option<u8> {
        self.skip_spaces();
        self.bytes.get(self.position).copied()
    }

    /// 解析加减表达式。
    fn parse_expression(&mut self) -> Result<f64, ()> {
        let mut value = self.parse_term()?;
        loop {
            match self.peek() {
                Some(b'+') => {
                    self.position += 1;
                    value += self.parse_term()?;
                }
                Some(b'-') => {
                    self.position += 1;
                    value -= self.parse_term()?;
                }
                _ => break,
            }
        }
        Ok(value)
    }

    /// 解析乘除与取模表达式。
    fn parse_term(&mut self) -> Result<f64, ()> {
        let mut value = self.parse_power()?;
        loop {
            match self.peek() {
                Some(b'*') => {
                    self.position += 1;
                    value *= self.parse_power()?;
                }
                Some(b'/') => {
                    self.position += 1;
                    let right = self.parse_power()?;
                    if right == 0.0 {
                        return Err(());
                    }
                    value /= right;
                }
                Some(b'%') => {
                    self.position += 1;
                    let right = self.parse_power()?;
                    if right == 0.0 {
                        return Err(());
                    }
                    value %= right;
                }
                _ => break,
            }
        }
        Ok(value)
    }

    /// 解析幂（右结合）。
    fn parse_power(&mut self) -> Result<f64, ()> {
        let base = self.parse_unary()?;
        if self.peek() == Some(b'^') {
            self.position += 1;
            let exponent = self.parse_power()?;
            return Ok(base.powf(exponent));
        }
        Ok(base)
    }

    /// 解析一元正负号与括号/数字。
    fn parse_unary(&mut self) -> Result<f64, ()> {
        match self.peek() {
            Some(b'-') => {
                self.position += 1;
                Ok(-self.parse_unary()?)
            }
            Some(b'+') => {
                self.position += 1;
                self.parse_unary()
            }
            Some(b'(') => {
                self.position += 1;
                let value = self.parse_expression()?;
                if self.peek() != Some(b')') {
                    return Err(());
                }
                self.position += 1;
                Ok(value)
            }
            Some(byte) if byte.is_ascii_digit() || byte == b'.' => {
                let start = self.position;
                let mut dots = 0;
                while self.position < self.bytes.len() {
                    let ch = self.bytes[self.position];
                    if ch == b'.' {
                        dots += 1;
                        self.position += 1;
                    } else if ch.is_ascii_digit() {
                        self.position += 1;
                    } else {
                        break;
                    }
                }
                if dots > 1 {
                    return Err(());
                }
                let text =
                    std::str::from_utf8(&self.bytes[start..self.position]).map_err(|_| ())?;
                if text == "." {
                    return Err(());
                }
                text.parse::<f64>().map_err(|_| ())
            }
            _ => Err(()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 契约样本必须能通过 v1 校验并转换出 19 项搜索结果与 4 项匹配命令，命中范围可映射到原字符。
    #[test]
    fn contract_fixture_decodes_into_k_search() {
        let outcome = sample_contract_k_outcome().expect("search-k 样本应通过契约校验");
        assert_eq!(outcome.query, "k");
        assert_eq!(outcome.results.len(), 19);
        assert_eq!(outcome.matches.len(), 4);
        let first = &outcome.results[0];
        assert_eq!(first.item.id, "app:kerminal");
        assert_eq!(first.highlights, vec![TextHighlight::new(0, 1)]);
        assert_eq!(
            first.highlights[0].byte_range(&first.item.title),
            Some(0..1)
        );
        let control = outcome
            .results
            .iter()
            .find(|hit| hit.item.title == "控制面板")
            .expect("控制面板应在样本中");
        assert_eq!(control.highlights, vec![TextHighlight::new(0, 1)]);
        assert_eq!(
            control.highlights[0].byte_range(&control.item.title),
            Some(0..3)
        );
        let calc = outcome
            .matches
            .iter()
            .find(|item| item.id == "plugin:runba.calculator:calc")
            .expect("计算稿纸应进入匹配结果");
        assert_eq!(calc.kind, ItemKind::Command);
        assert_eq!(
            calc.icon,
            crate::model::IconSpec::Named("calculator".to_owned())
        );
    }

    /// 契约样本的稳定 ID 必须与演示目录一一对应，避免 k 搜索切换后选中丢失或图标错位。
    #[test]
    fn fixture_ids_exist_in_catalog() {
        let outcome = sample_contract_k_outcome().expect("契约样本");
        for hit in &outcome.results {
            let catalog_item = sample_item(&hit.item.id).expect("结果条目应在样例目录中");
            assert_eq!(catalog_item.title, hit.item.title);
            assert_eq!(catalog_item.icon, hit.item.icon);
        }
        for item in &outcome.matches {
            let catalog_item = sample_item(&item.id).expect("命令条目应在样例目录中");
            assert_eq!(catalog_item.title, item.title);
            assert_eq!(catalog_item.icon, item.icon);
        }
    }

    /// 样例搜索覆盖拼音命中、结构化即时结果与真正的空态；不把乱码匹配到通用文本插件。
    #[test]
    fn sample_search_matches_prototype_behaviour() {
        let outcome = sample_search("k");
        assert_eq!(outcome.results.len(), 19);
        assert_eq!(outcome.matches.len(), 4);

        let pinyin = sample_search("kongzhi");
        assert!(
            pinyin
                .results
                .iter()
                .any(|hit| hit.item.title == "控制面板"),
            "拼音应命中控制面板"
        );
        let control = pinyin
            .results
            .iter()
            .find(|hit| hit.item.title == "控制面板")
            .expect("控制面板");
        assert_eq!(control.highlights[0].start, 0);

        let instant = sample_search("123*456");
        assert!(instant.results.is_empty());
        assert_eq!(
            instant.instant.as_ref().map(|r| r.result.as_str()),
            Some("56088")
        );
        assert!(!instant.matches.is_empty(), "结构化输入应给出可处理插件");
        assert!(
            instant
                .matches
                .iter()
                .any(|item| item.id == "plugin:runba.calculator:calc")
        );

        let empty = sample_search("zzzz");
        assert!(empty.results.is_empty());
        assert!(empty.matches.is_empty());
        assert!(empty.instant.is_none());
    }

    /// 样例算术只接受受限字符集，除零或非法表达式返回 None。
    #[test]
    fn sample_instant_rejects_invalid_and_handles_precedence() {
        assert_eq!(
            sample_instant("2 + 3 * 4").map(|r| r.result),
            Some("14".to_owned())
        );
        assert_eq!(
            sample_instant("(2 + 3) * 4").map(|r| r.result),
            Some("20".to_owned())
        );
        assert_eq!(
            sample_instant("0.1 + 0.2").map(|r| r.result),
            Some("0.3".to_owned())
        );
        assert_eq!(
            sample_instant("8 / 2 ^ 2").map(|r| r.result),
            Some("2".to_owned())
        );
        assert!(sample_instant("1 / 0").is_none());
        assert!(sample_instant("abc + 1").is_none());
        assert!(sample_instant("alert(1)").is_none());
    }

    /// 上下文匹配：文本有多个可处理命令且含插件中心入口；图片匹配二维码工具与插件中心入口。
    #[test]
    fn sample_context_matches_by_kind() {
        let text = sample_context_matches(&LauncherContext::from_text("hello"));
        assert!(text.len() >= 3);
        assert!(
            text.iter()
                .any(|item| item.id == "plugin:runba.calculator:calc")
        );
        assert!(
            text.iter()
                .any(|item| item.id == "plugin:runba.market:search")
        );
        let image =
            sample_context_matches(&LauncherContext::from_paths(&["C:\\demo\\a.png"]).unwrap());
        assert!(image.iter().all(|item| {
            item.accepts
                .iter()
                .any(|accept| accept == "image" || accept == "text")
        }));
        assert!(
            image
                .iter()
                .any(|item| item.id == "plugin:runba.qrcode:generate")
        );
        assert!(
            image
                .iter()
                .any(|item| item.id == "plugin:runba.market:search")
        );
    }
}
