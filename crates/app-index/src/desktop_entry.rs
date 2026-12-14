// @author kongweiguang

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use crate::discovery::RootScanItem;
use crate::model::{
    ApplicationSource, Candidate, IconSource, IndexPlatform, LaunchTarget, normalize_absolute_path,
    validate_launch_arguments,
};

/// 单个 `.desktop` 文件输入。`desktop_id` 用于 XDG 目录优先级覆盖：用户目录
/// 同名 desktop ID 会屏蔽系统目录的旧版本，即使旧版本是 Hidden 或无效条目。
#[derive(Debug, Clone)]
pub(crate) struct DesktopFileInput {
    pub desktop_id: String,
    pub content: String,
}

pub(crate) struct DesktopOptions<'a> {
    pub locale: Option<&'a str>,
    pub desktop_environments: &'a [String],
    pub path_env: Option<&'a str>,
    pub icon_roots: &'a [PathBuf],
    /// 目标存在性探测由调用方注入，测试可用纯闭包验证三端规则而不依赖宿主路径。
    pub exists: &'a dyn Fn(&Path) -> bool,
    /// 当前根目录对应的契约来源（XDG、Flatpak 或用户自定义目录）。
    pub source: ApplicationSource,
}

#[derive(Debug, Default)]
pub(crate) struct DesktopPlan {
    pub items: Vec<RootScanItem>,
    pub skipped: usize,
}

#[derive(Debug, Clone, Default)]
struct DesktopEntry {
    entry_type: String,
    names: BTreeMap<String, String>,
    exec: String,
    icon: Option<String>,
    working_dir: Option<String>,
    try_exec: Option<String>,
    hidden: bool,
    no_display: bool,
    terminal: bool,
    only_show_in: Vec<String>,
    not_show_in: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct DesktopExec {
    pub program: String,
    pub args: Vec<String>,
    pub env: BTreeMap<String, String>,
}

/// 按桌面条目规范解析 `[Desktop Entry]` 子集：只读取应用展示名、启动命令、
/// 图标与显示条件；跳过注释、其他分组和不受支持的键，避免误把动作或链接当应用。
fn parse_desktop_content(content: &str, locale: Option<&str>) -> Option<DesktopEntry> {
    let mut entry = DesktopEntry::default();
    let mut in_desktop_group = false;
    let mut saw_group = false;
    let mut saw_type = false;
    for raw_line in content.trim_start_matches('\u{feff}').lines() {
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if line.starts_with('[') && line.ends_with(']') {
            saw_group = true;
            in_desktop_group = &line[1..line.len() - 1] == "Desktop Entry";
            continue;
        }
        if !in_desktop_group || !saw_group {
            continue;
        }
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        let key = key.trim();
        let value = value.trim();
        match key {
            "Type" => {
                entry.entry_type = value.to_owned();
                saw_type = true;
            }
            "Exec" => entry.exec = value.to_owned(),
            "Icon" => entry.icon = Some(unescape_desktop_value(value)),
            "Path" => entry.working_dir = Some(unescape_desktop_value(value)),
            "TryExec" => entry.try_exec = Some(unescape_desktop_value(value)),
            "Hidden" => entry.hidden = value.eq_ignore_ascii_case("true"),
            "NoDisplay" => entry.no_display = value.eq_ignore_ascii_case("true"),
            "Terminal" => entry.terminal = value.eq_ignore_ascii_case("true"),
            "OnlyShowIn" => entry.only_show_in = split_list(value),
            "NotShowIn" => entry.not_show_in = split_list(value),
            _ if key == "Name" || key.starts_with("Name[") => {
                entry
                    .names
                    .insert(key.to_owned(), unescape_desktop_value(value));
            }
            _ => {}
        }
    }
    if !saw_type {
        return None;
    }
    let _ = locale;
    Some(entry)
}

/// 解析桌面条目本地化名称：优先当前语言国家变体，其次语言主干，最后回退
/// 默认 `Name`，确保中文桌面能显示中文名称而不依赖外部库。
fn localized_name(entry: &DesktopEntry, locale: Option<&str>) -> Option<String> {
    if let Some(locale) = locale
        .map(normalize_locale)
        .filter(|value| !value.is_empty())
    {
        if let Some(name) = entry.names.get(&format!("Name[{locale}]")) {
            return Some(name.clone());
        }
        if let Some((language, _)) = locale.split_once('_')
            && let Some(name) = entry.names.get(&format!("Name[{language}]"))
        {
            return Some(name.clone());
        }
    }
    entry.names.get("Name").cloned()
}

fn normalize_locale(raw: &str) -> String {
    let trimmed = raw.trim();
    let without_modifier = trimmed.split('@').next().unwrap_or(trimmed);
    without_modifier
        .split('.')
        .next()
        .unwrap_or(without_modifier)
        .to_owned()
}

fn split_list(value: &str) -> Vec<String> {
    value
        .split(';')
        .map(str::trim)
        .filter(|item| !item.is_empty())
        .map(str::to_owned)
        .collect()
}

/// 解码 Values 转义：`\s` 表示空格，`\n/\t/\r` 表示控制字符，`\\` 表示反斜杠；
/// 其他反斜杠保留原样，避免吞掉 Windows 路径或正则式内容。
fn unescape_desktop_value(value: &str) -> String {
    let mut output = String::with_capacity(value.len());
    let mut chars = value.chars();
    while let Some(ch) = chars.next() {
        if ch != '\\' {
            output.push(ch);
            continue;
        }
        match chars.next() {
            Some('s') => output.push(' '),
            Some('n') => output.push('\n'),
            Some('t') => output.push('\t'),
            Some('r') => output.push('\r'),
            Some('\\') => output.push('\\'),
            Some(other) => {
                output.push('\\');
                output.push(other);
            }
            None => output.push('\\'),
        }
    }
    output
}

/// 按桌面条目规范拆分 Exec：支持单双引号、反斜杠转义、`%%` 与字段码移除；
/// 字段码（文件、URL、图标等）一律剔除，启动器不向应用注入未选择的文件。
pub(crate) fn parse_exec(raw: &str) -> Option<DesktopExec> {
    let mut tokens = tokenize_exec(raw);
    tokens = tokens
        .iter()
        .map(|token| strip_field_codes(token))
        .filter(|token| !token.is_empty())
        .collect();
    if tokens.is_empty() {
        return None;
    }
    let mut env = BTreeMap::new();
    let mut index = 0;
    if tokens[0] == "env" || tokens[0].ends_with("/env") {
        index = 1;
        while index < tokens.len() {
            let token = &tokens[index];
            if token == "--" {
                index += 1;
                break;
            }
            if token.starts_with('-') {
                let takes_value =
                    matches!(token.as_str(), "-u" | "-C" | "-S" | "--unset" | "--chdir");
                index += 1;
                if takes_value && index < tokens.len() {
                    index += 1;
                }
                continue;
            }
            if let Some((key, value)) = token.split_once('=')
                && is_env_key(key)
            {
                if !value.chars().any(char::is_control) && !is_desktop_hint_env(key) {
                    env.insert(key.to_owned(), value.to_owned());
                }
                index += 1;
                continue;
            }
            break;
        }
    }
    if index >= tokens.len() {
        return None;
    }
    let program = tokens[index].clone();
    let args = tokens[index + 1..].to_vec();
    if args.len() > 16 || !validate_launch_arguments(&args) {
        return None;
    }
    Some(DesktopExec { program, args, env })
}

fn tokenize_exec(raw: &str) -> Vec<String> {
    let mut tokens = Vec::new();
    let mut current = String::new();
    let mut has_token = false;
    let mut in_quotes = false;
    let mut quote_char = '"';
    let mut chars = raw.chars();
    while let Some(ch) = chars.next() {
        match ch {
            '\\' if in_quotes && quote_char == '"' => {
                if let Some(next) = chars.next() {
                    current.push(next);
                }
                has_token = true;
            }
            '\\' if !in_quotes => {
                if let Some(next) = chars.next() {
                    current.push(next);
                }
                has_token = true;
            }
            '"' | '\'' if !in_quotes => {
                in_quotes = true;
                quote_char = ch;
                has_token = true;
            }
            ch if in_quotes && ch == quote_char => {
                in_quotes = false;
                has_token = true;
            }
            ch if !in_quotes && ch.is_whitespace() => {
                if has_token {
                    tokens.push(std::mem::take(&mut current));
                    has_token = false;
                }
            }
            other => {
                current.push(other);
                has_token = true;
            }
        }
    }
    if has_token {
        tokens.push(current);
    }
    tokens
}

fn strip_field_codes(token: &str) -> String {
    let chars: Vec<char> = token.chars().collect();
    let mut output = String::with_capacity(token.len());
    let mut index = 0;
    while index < chars.len() {
        if chars[index] == '%' && index + 1 < chars.len() {
            let next = chars[index + 1];
            if next == '%' {
                output.push('%');
                index += 2;
                continue;
            }
            if "fFuUdDnNickvm".contains(next) {
                index += 2;
                continue;
            }
        }
        output.push(chars[index]);
        index += 1;
    }
    output
}

fn is_env_key(key: &str) -> bool {
    let mut chars = key.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    (first.is_ascii_alphabetic() || first == '_')
        && chars.all(|ch| ch.is_ascii_alphanumeric() || ch == '_')
}

/// 桌面会话注入的提示变量只用于窗口归属，不应让同一应用因不同启动路径
/// 被拆成多个入口；其余用户环境变量保留用于真实启动和去重。
fn is_desktop_hint_env(key: &str) -> bool {
    matches!(
        key,
        "BAMF_DESKTOP_FILE_HINT"
            | "GIO_LAUNCHED_DESKTOP_FILE"
            | "GIO_LAUNCHED_DESKTOP_FILE_PID"
            | "DESKTOP_STARTUP_ID"
    )
}

fn resolve_program(
    raw: &str,
    path_env: Option<&str>,
    exists: &dyn Fn(&Path) -> bool,
) -> Option<PathBuf> {
    if raw.contains('/') {
        let path = normalize_absolute_path(raw, IndexPlatform::Linux)?;
        return exists(&path).then_some(path);
    }
    let path_env = path_env?;
    for directory in path_env.split(':') {
        let directory = directory.trim();
        if directory.is_empty() || !directory.starts_with('/') {
            continue;
        }
        let Some(candidate) =
            normalize_absolute_path(&format!("{directory}/{raw}"), IndexPlatform::Linux)
        else {
            continue;
        };
        if exists(&candidate) {
            return Some(candidate);
        }
    }
    None
}

/// 应用桌面条目规则并生成候选：先按 XDG 桌面 ID 顺序去重与隐藏屏蔽由上层
/// 汇总，再逐项检查 Type/Hidden/NoDisplay/Terminal/显示桌面/TryExec/参数，
/// 任一不满足只记一次跳过，不中断同目录其他应用。
pub(crate) fn plan_desktop_files(
    inputs: &[DesktopFileInput],
    options: &DesktopOptions<'_>,
) -> DesktopPlan {
    let mut plan = DesktopPlan::default();
    for input in inputs {
        let desktop_id = Some(input.desktop_id.clone());
        let Some(entry) = parse_desktop_content(&input.content, options.locale) else {
            plan.skipped += 1;
            plan.items.push(RootScanItem {
                desktop_id,
                candidate: None,
            });
            continue;
        };
        if !entry.entry_type.eq_ignore_ascii_case("Application")
            || entry.hidden
            || entry.no_display
            || entry.terminal
        {
            plan.skipped += 1;
            plan.items.push(RootScanItem {
                desktop_id,
                candidate: None,
            });
            continue;
        }
        if !desktop_visible(&entry, options.desktop_environments) {
            plan.skipped += 1;
            plan.items.push(RootScanItem {
                desktop_id,
                candidate: None,
            });
            continue;
        }
        if let Some(try_exec) = &entry.try_exec
            && resolve_program(try_exec, options.path_env, options.exists).is_none()
        {
            plan.skipped += 1;
            plan.items.push(RootScanItem {
                desktop_id,
                candidate: None,
            });
            continue;
        }
        let Some(exec) = parse_exec(&entry.exec) else {
            plan.skipped += 1;
            plan.items.push(RootScanItem {
                desktop_id,
                candidate: None,
            });
            continue;
        };
        let Some(program) = resolve_program(&exec.program, options.path_env, options.exists) else {
            plan.skipped += 1;
            plan.items.push(RootScanItem {
                desktop_id,
                candidate: None,
            });
            continue;
        };
        let Some(title) = localized_name(&entry, options.locale) else {
            plan.skipped += 1;
            plan.items.push(RootScanItem {
                desktop_id,
                candidate: None,
            });
            continue;
        };
        let working_dir = entry.working_dir.as_deref().and_then(|raw| {
            normalize_absolute_path(raw, IndexPlatform::Linux).filter(|path| path.is_dir())
        });
        let icon = entry.icon.as_deref().and_then(|raw| {
            if raw.is_empty() {
                None
            } else if raw.starts_with('/') {
                normalize_absolute_path(raw, IndexPlatform::Linux)
                    .map(|path| IconSource::File { path, index: None })
            } else if raw.contains('/') || raw.contains('\\') || raw.contains("..") {
                None
            } else {
                Some(IconSource::Theme {
                    name: raw.to_owned(),
                    roots: options.icon_roots.to_vec(),
                })
            }
        });
        plan.items.push(RootScanItem {
            desktop_id,
            candidate: Some(Candidate {
                title,
                source: options.source,
                launch: LaunchTarget::Program {
                    path: program,
                    env: exec.env,
                },
                arguments: exec.args,
                working_dir,
                icon,
            }),
        });
    }
    plan
}

fn desktop_visible(entry: &DesktopEntry, current: &[String]) -> bool {
    let current: Vec<String> = current
        .iter()
        .map(|item| item.to_ascii_uppercase())
        .collect();
    let allowed = entry.only_show_in.is_empty()
        || entry
            .only_show_in
            .iter()
            .any(|item| current.iter().any(|env| env == &item.to_ascii_uppercase()));
    let blocked = entry
        .not_show_in
        .iter()
        .any(|item| current.iter().any(|env| env == &item.to_ascii_uppercase()));
    allowed && !blocked
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::ApplicationSource;

    fn input(id: &str, content: &str) -> DesktopFileInput {
        DesktopFileInput {
            desktop_id: id.to_owned(),
            content: content.to_owned(),
        }
    }

    fn options<'a>(
        exists: &'a dyn Fn(&Path) -> bool,
        environments: &'a [String],
        icons: &'a [PathBuf],
        locale: Option<&'a str>,
    ) -> DesktopOptions<'a> {
        DesktopOptions {
            locale,
            desktop_environments: environments,
            path_env: Some("/usr/local/bin:/usr/bin"),
            icon_roots: icons,
            exists,
            source: ApplicationSource::XdgData,
        }
    }

    /// Exec 拆分支持引号、字段码移除、%% 还原和 env 前缀变量提升；桌面会话
    /// 提示变量被剔除，使同一真实目标能跨入口去重。
    #[test]
    fn parses_exec_quoting_field_codes_and_env() {
        let parsed = parse_exec(r#"env BAMF_DESKTOP_FILE_HINT=x GIO_LAUNCHED_DESKTOP_FILE=y LANG=zh_CN "/usr/bin/app" --name "two words" %U %%"#)
            .expect("Exec 应解析成功");
        assert_eq!(parsed.program, "/usr/bin/app");
        assert_eq!(
            parsed.args,
            vec!["--name".to_owned(), "two words".to_owned(), "%".to_owned()]
        );
        assert_eq!(parsed.env.get("LANG").map(String::as_str), Some("zh_CN"));
        assert!(!parsed.env.contains_key("BAMF_DESKTOP_FILE_HINT"));
        assert!(!parsed.env.contains_key("GIO_LAUNCHED_DESKTOP_FILE"));

        let quoted =
            parse_exec(r#"'/opt/My App/run' --x="a b" --literal 'c d'"#).expect("引号解析");
        assert_eq!(quoted.program, "/opt/My App/run");
        assert_eq!(
            quoted.args,
            vec![
                "--x=a b".to_owned(),
                "--literal".to_owned(),
                "c d".to_owned()
            ]
        );

        let file_code = parse_exec("/usr/bin/editor %F").expect("文件字段码移除");
        assert_eq!(file_code.args, Vec::<String>::new());
        assert!(parse_exec("   ").is_none());
        assert!(parse_exec("env A=1").is_none());
    }

    /// 桌面条目隐藏、终端程序、错误类型、显示条件不满足或 TryExec 缺失都必须
    /// 被跳过；本地化名称优先当前语言，图标绝对路径与主题名分别生成延迟来源。
    #[test]
    fn planner_filters_entries_and_resolves_localized_candidates() {
        let exists = |path: &Path| !path.to_string_lossy().contains("missing-tool");
        let icons = vec![PathBuf::from("/usr/share/icons")];
        let envs = vec!["GNOME".to_owned()];
        let files = vec![
            input(
                "ok.desktop",
                "[Desktop Entry]\nType=Application\nName=Editor\nName[zh_CN]=编辑器\nExec=\"/usr/bin/editor\" --new %F\nIcon=editor-icon\nPath=/tmp\n",
            ),
            input(
                "hidden.desktop",
                "[Desktop Entry]\nType=Application\nName=Hidden\nExec=/usr/bin/hidden\nHidden=true\n",
            ),
            input(
                "nodisplay.desktop",
                "[Desktop Entry]\nType=Application\nName=NoDisplay\nExec=/usr/bin/nodisplay\nNoDisplay=true\n",
            ),
            input(
                "terminal.desktop",
                "[Desktop Entry]\nType=Application\nName=Terminal\nExec=/usr/bin/terminal\nTerminal=true\n",
            ),
            input(
                "link.desktop",
                "[Desktop Entry]\nType=Link\nName=Link\nExec=/usr/bin/link\n",
            ),
            input(
                "kde.desktop",
                "[Desktop Entry]\nType=Application\nName=KdeOnly\nExec=/usr/bin/kde\nOnlyShowIn=KDE;\n",
            ),
            input(
                "notgnome.desktop",
                "[Desktop Entry]\nType=Application\nName=NotGnome\nExec=/usr/bin/notgnome\nNotShowIn=GNOME;\n",
            ),
            input(
                "badtry.desktop",
                "[Desktop Entry]\nType=Application\nName=BadTry\nExec=/usr/bin/app\nTryExec=missing-tool\n",
            ),
            input(
                "absolute-icon.desktop",
                "[Desktop Entry]\nType=Application\nName=Abs\nExec=/usr/bin/abs\nIcon=/opt/abs/icon.png\n",
            ),
        ];
        let planned = plan_desktop_files(
            &files,
            &options(&exists, &envs, &icons, Some("zh_CN.UTF-8")),
        );
        assert_eq!(planned.items.len(), files.len());
        let candidates: Vec<&Candidate> = planned
            .items
            .iter()
            .filter_map(|item| item.candidate.as_ref())
            .collect();
        assert_eq!(candidates.len(), 2);
        assert_eq!(planned.skipped, files.len() - 2);
        let editor = candidates
            .iter()
            .find(|candidate| candidate.title == "编辑器")
            .expect("中文名称应被选中");
        assert_eq!(editor.source, ApplicationSource::XdgData);
        assert_eq!(editor.arguments, vec!["--new".to_owned()]);
        assert_eq!(editor.working_dir.as_deref(), Some(Path::new("/tmp")));
        match editor.icon.as_ref().expect("主题图标") {
            IconSource::Theme { name, roots } => {
                assert_eq!(name, "editor-icon");
                assert_eq!(roots, &icons);
            }
            other => panic!("不期望的图标来源：{other:?}"),
        }
        match &editor.launch {
            LaunchTarget::Program { path, env } => {
                assert_eq!(path, Path::new("/usr/bin/editor"));
                assert!(env.is_empty());
            }
            other => panic!("不期望的启动目标：{other:?}"),
        }
        let abs = candidates
            .iter()
            .find(|candidate| candidate.title == "Abs")
            .expect("绝对图标条目");
        match abs.icon.as_ref().expect("图标存在") {
            IconSource::File { path, index } => {
                assert_eq!(path, Path::new("/opt/abs/icon.png"));
                assert!(index.is_none());
            }
            other => panic!("不期望的图标来源：{other:?}"),
        }
        // 每个文件（包括隐藏/无效）都带有 desktop_id，供上层做覆盖屏蔽。
        assert!(planned.items.iter().all(|item| item.desktop_id.is_some()));
    }

    /// PATH 中查找 Exec 程序必须使用传入的存在性探测，且相对/不存在程序
    /// 不会生成候选；这样扫描阶段无需执行任何程序即可验证目标可用性。
    #[test]
    fn resolves_program_via_path_probe_without_running_it() {
        let probe = |path: &Path| {
            path == Path::new("/usr/bin/only-here") || path == Path::new("/opt/direct/app")
        };
        let envs: Vec<String> = Vec::new();
        let icons: Vec<PathBuf> = Vec::new();
        let files = vec![
            input(
                "name.desktop",
                "[Desktop Entry]\nType=Application\nName=ByName\nExec=only-here\n",
            ),
            input(
                "abs.desktop",
                "[Desktop Entry]\nType=Application\nName=Direct\nExec=/opt/direct/app\n",
            ),
            input(
                "missing.desktop",
                "[Desktop Entry]\nType=Application\nName=Missing\nExec=not-on-path\n",
            ),
        ];
        let planned = plan_desktop_files(&files, &options(&probe, &envs, &icons, None));
        let candidates: Vec<&Candidate> = planned
            .items
            .iter()
            .filter_map(|item| item.candidate.as_ref())
            .collect();
        assert_eq!(candidates.len(), 2);
        let by_name = candidates
            .iter()
            .find(|c| c.title == "ByName")
            .expect("PATH 解析");
        match &by_name.launch {
            LaunchTarget::Program { path, .. } => assert_eq!(path, Path::new("/usr/bin/only-here")),
            other => panic!("不期望启动目标：{other:?}"),
        }
        assert!(planned.items.iter().any(|item| {
            item.desktop_id.as_deref() == Some("missing.desktop") && item.candidate.is_none()
        }));
    }

    /// 未知 Icon 名称包含路径分隔符时丢弃而不是生成可越界读取的主题图标。
    #[test]
    fn rejects_icon_names_containing_path_traversal() {
        let exists = |_path: &Path| true;
        let icons: Vec<PathBuf> = Vec::new();
        let envs: Vec<String> = Vec::new();
        let files = vec![input(
            "bad.desktop",
            "[Desktop Entry]\nType=Application\nName=BadIcon\nExec=/usr/bin/app\nIcon=../../etc/passwd\n",
        )];
        let planned = plan_desktop_files(&files, &options(&exists, &envs, &icons, None));
        let candidate = planned.items[0]
            .candidate
            .as_ref()
            .expect("条目存在但无图标");
        assert!(candidate.icon.is_none());
    }
}
