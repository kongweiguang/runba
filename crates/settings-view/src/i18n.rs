// @author kongweiguang

//! 简体中文/英文界面文案与系统语言解析。
//!
//! 视图只渲染这里的固定标签，不自行判断系统语言；系统语言由宿主以 `system_locale`
//! 注入，使隔离测试和不同平台的默认值一致。动态数据（插件名、权限说明）沿用契约
//! 或管理器原文，不在此重复翻译。

use crate::model::LanguageSetting;

/// 实际渲染语言；系统语言只解析到这两种受支持语言之一。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Lang {
    ZhCn,
    EnUs,
}

impl Lang {
    /// 输出稳定语言标签，供测试与诊断标注当前界面语言。
    pub fn as_str(self) -> &'static str {
        match self {
            Self::ZhCn => "zh-CN",
            Self::EnUs => "en-US",
        }
    }
}

/// 将用户语言设置与系统 locale 解析为实际界面语言。
///
/// `System` 仅在 locale 以 `en` 开头时选择英文，其余回退简体中文，保证未知或空
/// 系统语言仍显示项目默认中文而不是空白。
pub fn resolve_language(setting: LanguageSetting, system_locale: &str) -> Lang {
    match setting {
        LanguageSetting::ZhCn => Lang::ZhCn,
        LanguageSetting::EnUs => Lang::EnUs,
        LanguageSetting::System => {
            let normalized = system_locale.trim().to_ascii_lowercase();
            if normalized.starts_with("en") {
                Lang::EnUs
            } else {
                Lang::ZhCn
            }
        }
    }
}

/// 查询界面固定文案；未知键回退键名本身，便于测试尽早发现遗漏。
pub fn tr(lang: Lang, key: &'static str) -> &'static str {
    match (lang, key) {
        (_, "app.title") => match lang {
            Lang::ZhCn => "设置",
            Lang::EnUs => "Settings",
        },
        (_, "app.local_config") => match lang {
            Lang::ZhCn => "本地配置",
            Lang::EnUs => "Local config",
        },
        (_, "nav.footer") => match lang {
            Lang::ZhCn => "配置保存在本机\n不会上传或同步。",
            Lang::EnUs => "Saved on this device.\nNothing is uploaded or synced.",
        },
        (_, "nav.general") => match lang {
            Lang::ZhCn => "通用",
            Lang::EnUs => "General",
        },
        (_, "nav.appearance") => match lang {
            Lang::ZhCn => "外观",
            Lang::EnUs => "Appearance",
        },
        (_, "nav.shortcuts") => match lang {
            Lang::ZhCn => "快捷键",
            Lang::EnUs => "Shortcuts",
        },
        (_, "nav.search") => match lang {
            Lang::ZhCn => "搜索",
            Lang::EnUs => "Search",
        },
        (_, "nav.commands") => match lang {
            Lang::ZhCn => "命令",
            Lang::EnUs => "Commands",
        },
        (_, "nav.plugins") => match lang {
            Lang::ZhCn => "插件",
            Lang::EnUs => "Plugins",
        },
        (_, "nav.privacy") => match lang {
            Lang::ZhCn => "隐私",
            Lang::EnUs => "Privacy",
        },
        (_, "nav.config") => match lang {
            Lang::ZhCn => "配置",
            Lang::EnUs => "Config",
        },
        (_, "page.general.desc") => match lang {
            Lang::ZhCn => "语言与开机启动；修改立即生效并回读确认。",
            Lang::EnUs => "Language and launch at login; changes apply and are read back.",
        },
        (_, "page.appearance.desc") => match lang {
            Lang::ZhCn => "主题、字号、密度与动效，修改立即应用。",
            Lang::EnUs => "Theme, typography, density and motion, applied immediately.",
        },
        (_, "page.shortcuts.desc") => match lang {
            Lang::ZhCn => "全局唤起快捷键冲突时保留原键并给出可用候选。",
            Lang::EnUs => "Keep the active hotkey on conflict and offer usable alternatives.",
        },
        (_, "page.search.desc") => match lang {
            Lang::ZhCn => "追加索引目录与忽略列表；系统默认来源仍由宿主管理。",
            Lang::EnUs => {
                "Add index folders and ignore patterns; system sources stay managed by the host."
            }
        },
        (_, "page.commands.desc") => match lang {
            Lang::ZhCn => "独立命令、别名、网址搜索、目录与文本模板。",
            Lang::EnUs => "Standalone commands, aliases, web searches, folders and text templates.",
        },
        (_, "page.plugins.desc") => match lang {
            Lang::ZhCn => "查看真实插件权限并可授权或撤销；开发者模式与权限分开保存。",
            Lang::EnUs => "Review real plugin permissions; developer mode is stored separately.",
        },
        (_, "page.privacy.desc") => match lang {
            Lang::ZhCn => "搜索历史保留策略与就地清除；不读取系统剪贴板。",
            Lang::EnUs => {
                "History retention and on-device clearing; system clipboard is never read here."
            }
        },
        (_, "page.config.desc") => match lang {
            Lang::ZhCn => "配置导入导出、备份与恢复；导入永远不会提升插件权限。",
            Lang::EnUs => {
                "Import, export, backup and restore; imports never elevate plugin permissions."
            }
        },
        (_, "general.language") => match lang {
            Lang::ZhCn => "界面语言",
            Lang::EnUs => "Language",
        },
        (_, "general.language.desc") => match lang {
            Lang::ZhCn => "简体中文或英文；默认跟随系统。",
            Lang::EnUs => "Simplified Chinese or English; follows the system by default.",
        },
        (_, "general.language.system") => match lang {
            Lang::ZhCn => "跟随系统",
            Lang::EnUs => "System",
        },
        (_, "general.language.zh") => match lang {
            Lang::ZhCn => "简体中文",
            Lang::EnUs => "简体中文",
        },
        (_, "general.language.en") => match lang {
            Lang::ZhCn => "English",
            Lang::EnUs => "English",
        },
        (_, "general.startup") => match lang {
            Lang::ZhCn => "开机启动",
            Lang::EnUs => "Launch at login",
        },
        (_, "general.startup.desc") => match lang {
            Lang::ZhCn => "只保存意图并交由宿主端口应用和回读；设置页不直接修改系统登录项。",
            Lang::EnUs => {
                "Stored as intent and applied/read back by a host port; this UI never edits system login items."
            }
        },
        (_, "general.local.title") => match lang {
            Lang::ZhCn => "本地优先",
            Lang::EnUs => "Local first",
        },
        (_, "general.local.desc") => match lang {
            Lang::ZhCn => {
                "设置保存在 P06 SQLite 的 app/settings.v1。应用失败会回滚原设置与宿主状态；配置中不包含插件权限或令牌。"
            }
            Lang::EnUs => {
                "Stored in P06 SQLite app/settings.v1. Failed applies roll back settings and host state; plugin permissions and tokens are never stored here."
            }
        },
        (_, "general.version") => match lang {
            Lang::ZhCn => "Runba 设置模块",
            Lang::EnUs => "Runba settings module",
        },
        (_, "appearance.theme") => match lang {
            Lang::ZhCn => "主题",
            Lang::EnUs => "Theme",
        },
        (_, "appearance.theme.desc") => match lang {
            Lang::ZhCn => "跟随系统，或固定亮色 / 暗色。",
            Lang::EnUs => "Follow the system, or pin light / dark.",
        },
        (_, "appearance.theme.system") => match lang {
            Lang::ZhCn => "跟随系统",
            Lang::EnUs => "System",
        },
        (_, "appearance.theme.light") => match lang {
            Lang::ZhCn => "亮色",
            Lang::EnUs => "Light",
        },
        (_, "appearance.theme.dark") => match lang {
            Lang::ZhCn => "暗色",
            Lang::EnUs => "Dark",
        },
        (_, "appearance.font") => match lang {
            Lang::ZhCn => "字号",
            Lang::EnUs => "Text size",
        },
        (_, "appearance.font.desc") => match lang {
            Lang::ZhCn => "调整输入与图标名称的文字大小。",
            Lang::EnUs => "Adjust input and item name text size.",
        },
        (_, "appearance.font.compact") => match lang {
            Lang::ZhCn => "紧凑",
            Lang::EnUs => "Compact",
        },
        (_, "appearance.font.standard") => match lang {
            Lang::ZhCn => "标准",
            Lang::EnUs => "Standard",
        },
        (_, "appearance.font.large") => match lang {
            Lang::ZhCn => "大",
            Lang::EnUs => "Large",
        },
        (_, "appearance.density") => match lang {
            Lang::ZhCn => "图标密度",
            Lang::EnUs => "Icon density",
        },
        (_, "appearance.density.desc") => match lang {
            Lang::ZhCn => "自动按窗口宽度切换；也可以固定六列或八列。",
            Lang::EnUs => "Switch by window width, or pin six or eight columns.",
        },
        (_, "appearance.density.auto") => match lang {
            Lang::ZhCn => "自动",
            Lang::EnUs => "Auto",
        },
        (_, "appearance.density.six") => match lang {
            Lang::ZhCn => "六列",
            Lang::EnUs => "6 cols",
        },
        (_, "appearance.density.eight") => match lang {
            Lang::ZhCn => "八列",
            Lang::EnUs => "8 cols",
        },
        (_, "appearance.width") => match lang {
            Lang::ZhCn => "窗口宽度",
            Lang::EnUs => "Window width",
        },
        (_, "appearance.width.desc") => match lang {
            Lang::ZhCn => "紧凑模式适合小屏或分屏。",
            Lang::EnUs => "Compact suits small screens or split view.",
        },
        (_, "appearance.width.standard") => match lang {
            Lang::ZhCn => "标准 800",
            Lang::EnUs => "Standard 800",
        },
        (_, "appearance.width.compact") => match lang {
            Lang::ZhCn => "紧凑 680",
            Lang::EnUs => "Compact 680",
        },
        (_, "appearance.motion") => match lang {
            Lang::ZhCn => "动效",
            Lang::EnUs => "Motion",
        },
        (_, "appearance.motion.desc") => match lang {
            Lang::ZhCn => "面板过渡与选中反馈约 100–160 ms。",
            Lang::EnUs => "Panel and selection feedback around 100–160 ms.",
        },
        (_, "appearance.motion.system") => match lang {
            Lang::ZhCn => "跟随系统",
            Lang::EnUs => "System",
        },
        (_, "appearance.motion.always") => match lang {
            Lang::ZhCn => "始终",
            Lang::EnUs => "Always",
        },
        (_, "appearance.motion.reduced") => match lang {
            Lang::ZhCn => "减弱",
            Lang::EnUs => "Reduced",
        },
        (_, "appearance.preview.title") => match lang {
            Lang::ZhCn => "首页预览",
            Lang::EnUs => "Home preview",
        },
        (_, "appearance.preview.desc") => match lang {
            Lang::ZhCn => "实时反映主题、字号、列数与宽度。",
            Lang::EnUs => "Reflects theme, text size, columns and width live.",
        },
        (_, "appearance.preview.placeholder") => match lang {
            Lang::ZhCn => "搜索应用、插件和文件夹…",
            Lang::EnUs => "Search apps, plugins and folders…",
        },
        (_, "shortcuts.global") => match lang {
            Lang::ZhCn => "全局快捷键",
            Lang::EnUs => "Global hotkey",
        },
        (_, "shortcuts.global.desc") => match lang {
            Lang::ZhCn => "当前生效的全局唤起键；默认 Alt+Space。",
            Lang::EnUs => "Active global show/hide shortcut; defaults to Alt+Space.",
        },
        (_, "shortcuts.new") => match lang {
            Lang::ZhCn => "改键",
            Lang::EnUs => "Change hotkey",
        },
        (_, "shortcuts.new.desc") => match lang {
            Lang::ZhCn => {
                "点击录入后直接按组合键，Esc 取消；也可手动编辑后点击应用；冲突时保留原键并给出候选。"
            }
            Lang::EnUs => {
                "Click Record to press a combo (Esc cancels), or edit manually then Apply; conflicts keep the old key and offer candidates."
            }
        },
        (_, "shortcuts.record") => match lang {
            Lang::ZhCn => "录入",
            Lang::EnUs => "Record",
        },
        (_, "shortcuts.recording") => match lang {
            Lang::ZhCn => "按键中…",
            Lang::EnUs => "Press keys…",
        },
        (_, "shortcuts.apply") => match lang {
            Lang::ZhCn => "应用",
            Lang::EnUs => "Apply",
        },
        (_, "shortcuts.capture.placeholder") => match lang {
            Lang::ZhCn => "按下组合键（Esc 取消）",
            Lang::EnUs => "Press shortcut (Esc cancels)",
        },
        (_, "shortcuts.target.placeholder") => match lang {
            Lang::ZhCn => "选择条目（按名称搜索）",
            Lang::EnUs => "Choose item (search by name)",
        },
        (_, "shortcuts.new.placeholder") => match lang {
            Lang::ZhCn => "Ctrl+Alt+Space",
            Lang::EnUs => "Ctrl+Alt+Space",
        },
        (_, "shortcuts.rebind") => match lang {
            Lang::ZhCn => "改键",
            Lang::EnUs => "Rebind",
        },
        (_, "shortcuts.conflict.title") => match lang {
            Lang::ZhCn => "快捷键冲突",
            Lang::EnUs => "Shortcut conflict",
        },
        (_, "shortcuts.conflict.desc") => match lang {
            Lang::ZhCn => "请求的组合已被占用，原快捷键保持生效；点击候选可直接重试。",
            Lang::EnUs => {
                "The requested combination is taken and the old hotkey stays active; click a suggestion to retry."
            }
        },
        (_, "shortcuts.item.title") => match lang {
            Lang::ZhCn => "独立快捷键",
            Lang::EnUs => "Item shortcuts",
        },
        (_, "shortcuts.item.desc") => match lang {
            Lang::ZhCn => "按名称选择应用、插件命令或自定义条目；支持直接录入组合键或手动编辑。",
            Lang::EnUs => {
                "Choose an app, plugin command or custom entry by name; record a shortcut or edit manually."
            }
        },
        (_, "shortcuts.shortcut.label") => match lang {
            Lang::ZhCn => "快捷键",
            Lang::EnUs => "Shortcut",
        },
        (_, "shortcuts.shortcut.desc") => match lang {
            Lang::ZhCn => "点击录入直接按组合键，Esc 取消；也可手动编辑后点击添加。",
            Lang::EnUs => {
                "Click Record and press a combo (Esc cancels), or edit manually then Add."
            }
        },
        (_, "shortcuts.item.id") => match lang {
            Lang::ZhCn => "条目 ID（如 app:demo.zed）",
            Lang::EnUs => "Item ID (e.g. app:demo.zed)",
        },
        (_, "shortcuts.item.shortcut") => match lang {
            Lang::ZhCn => "快捷键（如 Ctrl+Shift+K）",
            Lang::EnUs => "Shortcut (e.g. Ctrl+Shift+K)",
        },
        (_, "shortcuts.add") => match lang {
            Lang::ZhCn => "添加",
            Lang::EnUs => "Add",
        },
        (_, "shortcuts.remove") => match lang {
            Lang::ZhCn => "移除",
            Lang::EnUs => "Remove",
        },
        (_, "shortcuts.empty") => match lang {
            Lang::ZhCn => "尚未绑定独立快捷键。",
            Lang::EnUs => "No item shortcuts yet.",
        },
        (_, "search.index.title") => match lang {
            Lang::ZhCn => "索引目录",
            Lang::EnUs => "Index folders",
        },
        (_, "search.index.desc") => match lang {
            Lang::ZhCn => "额外扫描的绝对路径目录；系统开始菜单、桌面与 App Paths 来源仍保留。",
            Lang::EnUs => {
                "Extra absolute folders to scan; system Start Menu, desktop and App Paths stay enabled."
            }
        },
        (_, "search.index.placeholder") => match lang {
            Lang::ZhCn => "输入目录绝对路径",
            Lang::EnUs => "Absolute folder path",
        },
        (_, "search.index.add") => match lang {
            Lang::ZhCn => "添加目录",
            Lang::EnUs => "Add folder",
        },
        (_, "search.index.empty") => match lang {
            Lang::ZhCn => "尚未添加额外索引目录。",
            Lang::EnUs => "No extra index folders.",
        },
        (_, "search.ignore.title") => match lang {
            Lang::ZhCn => "忽略列表",
            Lang::EnUs => "Ignore list",
        },
        (_, "search.ignore.desc") => match lang {
            Lang::ZhCn => "按名称、路径片段或通配模式忽略索引条目。",
            Lang::EnUs => "Ignore entries by name, path fragment or wildcard pattern.",
        },
        (_, "search.ignore.placeholder") => match lang {
            Lang::ZhCn => "如 *.tmp 或 便携版",
            Lang::EnUs => "e.g. *.tmp or Portable",
        },
        (_, "search.ignore.add") => match lang {
            Lang::ZhCn => "添加忽略",
            Lang::EnUs => "Add ignore",
        },
        (_, "search.ignore.empty") => match lang {
            Lang::ZhCn => "尚未添加忽略条目。",
            Lang::EnUs => "No ignore patterns.",
        },
        (_, "commands.tab.web") => match lang {
            Lang::ZhCn => "网址搜索",
            Lang::EnUs => "Web search",
        },
        (_, "commands.tab.folder") => match lang {
            Lang::ZhCn => "目录",
            Lang::EnUs => "Folder",
        },
        (_, "commands.tab.template") => match lang {
            Lang::ZhCn => "文本模板",
            Lang::EnUs => "Template",
        },
        (_, "commands.tab.command") => match lang {
            Lang::ZhCn => "独立命令",
            Lang::EnUs => "Command",
        },
        (_, "commands.tab.alias") => match lang {
            Lang::ZhCn => "别名",
            Lang::EnUs => "Alias",
        },
        (_, "commands.name") => match lang {
            Lang::ZhCn => "名称",
            Lang::EnUs => "Name",
        },
        (_, "commands.name.placeholder") => match lang {
            Lang::ZhCn => "如 GitHub 搜索",
            Lang::EnUs => "e.g. GitHub search",
        },
        (_, "commands.keyword") => match lang {
            Lang::ZhCn => "触发词",
            Lang::EnUs => "Keyword",
        },
        (_, "commands.keyword.placeholder") => match lang {
            Lang::ZhCn => "如 gh",
            Lang::EnUs => "e.g. gh",
        },
        (_, "commands.url") => match lang {
            Lang::ZhCn => "网址模板（含 {query}）",
            Lang::EnUs => "URL template (with {query})",
        },
        (_, "commands.url.placeholder") => match lang {
            Lang::ZhCn => "https://example.com/search?q={query}",
            Lang::EnUs => "https://example.com/search?q={query}",
        },
        (_, "commands.path") => match lang {
            Lang::ZhCn => "目录绝对路径",
            Lang::EnUs => "Absolute folder path",
        },
        (_, "commands.template") => match lang {
            Lang::ZhCn => "模板内容（可含 {query}）",
            Lang::EnUs => "Template text (may include {query})",
        },
        (_, "commands.program") => match lang {
            Lang::ZhCn => "程序路径",
            Lang::EnUs => "Program path",
        },
        (_, "commands.args") => match lang {
            Lang::ZhCn => "参数（空格分隔，可含 {query}，不经过 Shell）",
            Lang::EnUs => "Arguments (space-separated, may include {query}; no shell)",
        },
        (_, "commands.item_id") => match lang {
            Lang::ZhCn => "条目 ID",
            Lang::EnUs => "Item ID",
        },
        (_, "commands.item_id.placeholder") => match lang {
            Lang::ZhCn => "如 app:demo.zed",
            Lang::EnUs => "e.g. app:demo.zed",
        },
        (_, "commands.alias") => match lang {
            Lang::ZhCn => "别名",
            Lang::EnUs => "Alias",
        },
        (_, "commands.alias.placeholder") => match lang {
            Lang::ZhCn => "如 editor",
            Lang::EnUs => "e.g. editor",
        },
        (_, "commands.add") => match lang {
            Lang::ZhCn => "添加条目",
            Lang::EnUs => "Add entry",
        },
        (_, "commands.add.alias") => match lang {
            Lang::ZhCn => "添加别名",
            Lang::EnUs => "Add alias",
        },
        (_, "commands.target.label") => match lang {
            Lang::ZhCn => "条目",
            Lang::EnUs => "Item",
        },
        (_, "commands.target.desc") => match lang {
            Lang::ZhCn => "按名称搜索应用、插件命令或自定义条目，无需输入内部 ID。",
            Lang::EnUs => {
                "Search apps, plugin commands or custom entries by name; no internal ID needed."
            }
        },
        (_, "commands.target.placeholder") => match lang {
            Lang::ZhCn => "选择条目（按名称搜索）",
            Lang::EnUs => "Choose item (search by name)",
        },
        (_, "target_picker.shortcut.title") => match lang {
            Lang::ZhCn => "选择快捷键条目",
            Lang::EnUs => "Choose item for shortcut",
        },
        (_, "target_picker.alias.title") => match lang {
            Lang::ZhCn => "选择别名条目",
            Lang::EnUs => "Choose item for alias",
        },
        (_, "target_picker.search.placeholder") => match lang {
            Lang::ZhCn => "搜索应用、插件命令或自定义条目…",
            Lang::EnUs => "Search apps, plugin commands or custom entries…",
        },
        (_, "target_picker.empty") => match lang {
            Lang::ZhCn => "没有匹配的条目；可清空搜索词或由桌面传入更多名称候选。",
            Lang::EnUs => {
                "No matching entries; clear the search or have the desktop pass more targets."
            }
        },
        (_, "target_picker.hint") => match lang {
            Lang::ZhCn => "↑↓ 选择 · Enter 确认 · Esc 取消",
            Lang::EnUs => "↑↓ select · Enter confirm · Esc cancel",
        },
        (_, "target_picker.source.unknown") => match lang {
            Lang::ZhCn => "条目",
            Lang::EnUs => "Item",
        },
        (_, "commands.empty") => match lang {
            Lang::ZhCn => "当前类型尚无条目。",
            Lang::EnUs => "No entries of this type yet.",
        },
        (_, "commands.aliases.empty") => match lang {
            Lang::ZhCn => "尚未设置条目别名。",
            Lang::EnUs => "No aliases yet.",
        },
        (_, "plugins.dev_mode") => match lang {
            Lang::ZhCn => "开发者模式",
            Lang::EnUs => "Developer mode",
        },
        (_, "plugins.dev_mode.desc") => match lang {
            Lang::ZhCn => "开启后在插件页显示只读调试详情；不会自动授予或撤销任何插件权限。",
            Lang::EnUs => {
                "Shows read-only plugin debug details below without granting or revoking permissions."
            }
        },
        (_, "plugins.debug.title") => match lang {
            Lang::ZhCn => "调试详情（只读）",
            Lang::EnUs => "Debug details (read-only)",
        },
        (_, "plugins.debug.runtime") => match lang {
            Lang::ZhCn => "运行时",
            Lang::EnUs => "Runtime",
        },
        (_, "plugins.debug.scope") => match lang {
            Lang::ZhCn => "当前生效权限",
            Lang::EnUs => "Effective scope",
        },
        (_, "plugins.debug.commands") => match lang {
            Lang::ZhCn => "已声明命令",
            Lang::EnUs => "Declared commands",
        },
        (_, "plugins.debug.empty") => match lang {
            Lang::ZhCn => "清单未声明命令。",
            Lang::EnUs => "No commands declared in the manifest.",
        },
        (_, "plugins.debug.contexts") => match lang {
            Lang::ZhCn => "上下文",
            Lang::EnUs => "Contexts",
        },
        (_, "plugins.debug.permissions") => match lang {
            Lang::ZhCn => "权限范围",
            Lang::EnUs => "Permission scope",
        },
        (_, "plugins.permissions") => match lang {
            Lang::ZhCn => "插件权限",
            Lang::EnUs => "Plugin permissions",
        },
        (_, "plugins.permissions.desc") => match lang {
            Lang::ZhCn => "来自 P11 真实管理器；授权与撤销立即持久化并回读确认。",
            Lang::EnUs => {
                "Backed by the real P11 manager; grants and revocations persist and are read back."
            }
        },
        (_, "plugins.none") => match lang {
            Lang::ZhCn => "尚未安装任何插件；插件权限列表为空。",
            Lang::EnUs => "No plugins installed; there are no plugin permissions to manage.",
        },
        (_, "plugins.grant") => match lang {
            Lang::ZhCn => "授权",
            Lang::EnUs => "Grant",
        },
        (_, "plugins.revoke") => match lang {
            Lang::ZhCn => "撤销",
            Lang::EnUs => "Revoke",
        },
        (_, "plugins.effective") => match lang {
            Lang::ZhCn => "已生效",
            Lang::EnUs => "Effective",
        },
        (_, "plugins.not_effective") => match lang {
            Lang::ZhCn => "未生效",
            Lang::EnUs => "Inactive",
        },
        (_, "plugins.revoked") => match lang {
            Lang::ZhCn => "已撤销",
            Lang::EnUs => "Revoked",
        },
        (_, "plugins.clear_data") => match lang {
            Lang::ZhCn => "清除数据",
            Lang::EnUs => "Clear data",
        },
        (_, "plugins.state") => match lang {
            Lang::ZhCn => "状态",
            Lang::EnUs => "State",
        },
        (_, "plugins.state.active") => match lang {
            Lang::ZhCn => "已启用",
            Lang::EnUs => "Active",
        },
        (_, "plugins.state.disabled") => match lang {
            Lang::ZhCn => "已禁用",
            Lang::EnUs => "Disabled",
        },
        (_, "plugins.state.failed") => match lang {
            Lang::ZhCn => "需修复",
            Lang::EnUs => "Failed",
        },
        (_, "plugins.epoch") => match lang {
            Lang::ZhCn => "授权代次",
            Lang::EnUs => "Auth epoch",
        },
        (_, "privacy.history") => match lang {
            Lang::ZhCn => "保留搜索历史",
            Lang::EnUs => "Keep search history",
        },
        (_, "privacy.history.desc") => match lang {
            Lang::ZhCn => "关闭后隐藏最近使用与历史排序；已有数据可另行清除。",
            Lang::EnUs => {
                "When off, recent items and history ranking are hidden; existing data can be cleared separately."
            }
        },
        (_, "privacy.clear.title") => match lang {
            Lang::ZhCn => "清除搜索历史",
            Lang::EnUs => "Clear search history",
        },
        (_, "privacy.clear.desc") => match lang {
            Lang::ZhCn => {
                "清空 P10 的最近使用与历史记录，保留别名和固定项；清除前自动备份并回读确认。"
            }
            Lang::EnUs => {
                "Clears P10 recent items and history while preserving aliases and pins; backs up first and reads back."
            }
        },
        (_, "privacy.clear.button") => match lang {
            Lang::ZhCn => "清除历史",
            Lang::EnUs => "Clear history",
        },
        (_, "privacy.note.title") => match lang {
            Lang::ZhCn => "隐私边界",
            Lang::EnUs => "Privacy boundary",
        },
        (_, "privacy.note.desc") => match lang {
            Lang::ZhCn => {
                "普通搜索不读取系统剪贴板；配置导出不包含插件权限、授权代次或任何凭据。日志与数据库目录由宿主隔离。"
            }
            Lang::EnUs => {
                "Ordinary search never reads the system clipboard; config exports contain no plugin permissions, auth epochs or credentials. Logs and database folders stay isolated by the host."
            }
        },
        (_, "history.history") => match lang {
            Lang::ZhCn => "历史",
            Lang::EnUs => "history",
        },
        (_, "history.recent") => match lang {
            Lang::ZhCn => "最近使用",
            Lang::EnUs => "recent",
        },
        (_, "commands.path.placeholder") => match lang {
            Lang::ZhCn => "C:\\Tools",
            Lang::EnUs => "C:\\Tools",
        },
        (_, "privacy.last_clear") => match lang {
            Lang::ZhCn => "上次清除",
            Lang::EnUs => "Last clear",
        },
        (_, "config.export.title") => match lang {
            Lang::ZhCn => "导出配置",
            Lang::EnUs => "Export config",
        },
        (_, "config.export.desc") => match lang {
            Lang::ZhCn => "写入带格式版本与 SHA-256 摘要的 JSON 文件；不包含插件权限。",
            Lang::EnUs => {
                "Writes versioned JSON with a SHA-256 digest; never includes plugin permissions."
            }
        },
        (_, "config.export.path") => match lang {
            Lang::ZhCn => "导出文件路径",
            Lang::EnUs => "Export file path",
        },
        (_, "config.export.button") => match lang {
            Lang::ZhCn => "导出",
            Lang::EnUs => "Export",
        },
        (_, "config.import.title") => match lang {
            Lang::ZhCn => "导入配置",
            Lang::EnUs => "Import config",
        },
        (_, "config.import.desc") => match lang {
            Lang::ZhCn => "校验摘要与字段后先创建备份；应用失败会回滚配置与宿主状态。",
            Lang::EnUs => {
                "Verifies digest and fields, backs up first, and rolls back config and host state on failure."
            }
        },
        (_, "config.import.path") => match lang {
            Lang::ZhCn => "导入文件路径",
            Lang::EnUs => "Import file path",
        },
        (_, "config.import.button") => match lang {
            Lang::ZhCn => "导入",
            Lang::EnUs => "Import",
        },
        (_, "config.backup.title") => match lang {
            Lang::ZhCn => "备份与恢复",
            Lang::EnUs => "Backup and restore",
        },
        (_, "config.backup.desc") => match lang {
            Lang::ZhCn => {
                "导入与恢复默认前生成 P06 数据库备份；完整数据库恢复由宿主在释放存储句柄后执行。"
            }
            Lang::EnUs => {
                "P06 database backups are created before import/defaults; full DB restore runs in the host after storage is released."
            }
        },
        (_, "config.backup.create") => match lang {
            Lang::ZhCn => "创建备份",
            Lang::EnUs => "Create backup",
        },
        (_, "config.backup.restore_defaults") => match lang {
            Lang::ZhCn => "恢复默认设置",
            Lang::EnUs => "Restore defaults",
        },
        (_, "config.backup.list") => match lang {
            Lang::ZhCn => "可用备份",
            Lang::EnUs => "Available backups",
        },
        (_, "config.backup.none") => match lang {
            Lang::ZhCn => "尚无数据库备份。",
            Lang::EnUs => "No database backups yet.",
        },
        (_, "config.backup.restore") => match lang {
            Lang::ZhCn => "恢复",
            Lang::EnUs => "Restore",
        },
        (_, "config.note") => match lang {
            Lang::ZhCn => {
                "权限不可通过导入提升：导入只改宿主设置，P11 权限记录与授权代次保持不变。"
            }
            Lang::EnUs => {
                "Imports cannot elevate permissions: only host settings change; P11 grants and epochs stay unchanged."
            }
        },
        (_, "common.applied") => match lang {
            Lang::ZhCn => "已应用并回读确认",
            Lang::EnUs => "Applied and read back",
        },
        (_, "common.dismiss") => match lang {
            Lang::ZhCn => "关闭提示",
            Lang::EnUs => "Dismiss",
        },
        (_, "common.load_error") => match lang {
            Lang::ZhCn => "设置读取失败，当前显示默认值；原件保留。",
            Lang::EnUs => {
                "Failed to read settings; defaults are shown and the original is preserved."
            }
        },
        (_, "common.working") => match lang {
            Lang::ZhCn => "正在应用…",
            Lang::EnUs => "Applying…",
        },
        (_, "common.suggested") => match lang {
            Lang::ZhCn => "建议改用：",
            Lang::EnUs => "Try instead:",
        },
        _ => key,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 系统语言解析只支持简英两种回退，不因未知 locale 产生空界面。
    #[test]
    fn resolves_system_locale_to_supported_languages() {
        assert_eq!(
            resolve_language(LanguageSetting::System, "en-US"),
            Lang::EnUs
        );
        assert_eq!(
            resolve_language(LanguageSetting::System, "en_GB"),
            Lang::EnUs
        );
        assert_eq!(
            resolve_language(LanguageSetting::System, "zh-CN"),
            Lang::ZhCn
        );
        assert_eq!(resolve_language(LanguageSetting::System, ""), Lang::ZhCn);
        assert_eq!(resolve_language(LanguageSetting::EnUs, "zh-CN"), Lang::EnUs);
        assert_eq!(resolve_language(LanguageSetting::ZhCn, "en-US"), Lang::ZhCn);
    }

    /// 关键导航与按钮文案在两种语言下都必须有正式翻译，不能泄露键名。
    #[test]
    fn labels_cover_both_languages() {
        for lang in [Lang::ZhCn, Lang::EnUs] {
            for key in [
                "nav.appearance",
                "shortcuts.conflict.title",
                "plugins.permissions",
                "plugins.debug.title",
                "plugins.debug.scope",
                "config.import.button",
            ] {
                assert_ne!(tr(lang, key), key);
            }
        }
        assert_eq!(tr(Lang::EnUs, "nav.appearance"), "Appearance");
    }
}
