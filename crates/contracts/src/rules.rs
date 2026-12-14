// @author kongweiguang

//! 协议语义规则：ID、版本、路径、URL、权限、日期和稳定键。
//!
//! 这些规则依赖 schema 中声明的正则（通过生成常量引用），但不用 serde 在字段级
//! 拦截，以便返回带路径的稳定错误码，并让 Rust 与 TypeScript 使用同一组样例。

use std::cmp::Ordering;
use std::sync::LazyLock;

use regex::Regex;
use url::Url;

use crate::generated::types::*;

const STORAGE_KEY_PATTERN: &str = "^[a-z0-9][a-z0-9._-]{0,63}$";
const NUMBER_PATTERN: &str =
    "^-?(?:0|[1-9][0-9]{0,17})(?:\\.[0-9]{1,18})?(?:[eE][+-]?[0-9]{1,3})?$";
const COLOR_PATTERN: &str = "^#[0-9a-fA-F]{6}(?:[0-9a-fA-F]{2})?$";
const DATE_TIME_PATTERN: &str =
    "^([0-9]{4})-([0-9]{2})-([0-9]{2})T([0-9]{2}):([0-9]{2}):([0-9]{2})Z$";
const CONTEXT_DATE_PATTERN: &str =
    "^([0-9]{4})-([0-9]{2})-([0-9]{2})(?:T([0-9]{2}):([0-9]{2}):([0-9]{2})(?:\\.[0-9]{1,9})?Z)?$";

static PLUGIN_ID_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(PLUGIN_ID_PATTERN).expect("plugin id pattern"));
static COMMAND_ID_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(COMMAND_ID_PATTERN).expect("command id pattern"));
static STORAGE_KEY_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(STORAGE_KEY_PATTERN).expect("storage key pattern"));
static NUMBER_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(NUMBER_PATTERN).expect("number pattern"));
static COLOR_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(COLOR_PATTERN).expect("color pattern"));
static DATE_TIME_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(DATE_TIME_PATTERN).expect("date time pattern"));
static CONTEXT_DATE_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(CONTEXT_DATE_PATTERN).expect("context date pattern"));
static MIME_TYPE_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(MIME_TYPE_PATTERN).expect("mime type pattern"));
static LOCALE_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(LOCALE_PATTERN).expect("locale pattern"));
static UUID_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(UUID_PATTERN).expect("uuid pattern"));
static SHA256_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(SHA256_PATTERN).expect("sha256 pattern"));
static BASE64_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new("^(?:[A-Za-z0-9+/]{4})*(?:[A-Za-z0-9+/]{2}==|[A-Za-z0-9+/]{3}=)?$")
        .expect("base64 pattern")
});

/// 在 result / 请求中使用的稳定键。
pub fn format_stable_key(plugin: &PluginId, command: &CommandId) -> String {
    format!("{}:{}", plugin.as_str(), command.as_str())
}

/// 解析稳定键；插件 ID 与命令 ID 都必须独立合法，避免一段字符串里塞多个冒号。
pub fn parse_stable_key(value: &str) -> Option<(PluginId, CommandId)> {
    let (plugin, command) = value.split_once(':')?;
    if is_plugin_id(plugin) && is_command_id(command) {
        Some((PluginId(plugin.to_owned()), CommandId(command.to_owned())))
    } else {
        None
    }
}

pub fn is_plugin_id(value: &str) -> bool {
    PLUGIN_ID_RE.is_match(value)
}

pub fn is_command_id(value: &str) -> bool {
    COMMAND_ID_RE.is_match(value)
}

pub fn is_storage_key(value: &str) -> bool {
    STORAGE_KEY_RE.is_match(value) && !value.contains("..") && !value.ends_with('.')
}

pub fn is_number_literal(value: &str) -> bool {
    NUMBER_RE.is_match(value)
}

pub fn is_color_literal(value: &str) -> bool {
    COLOR_RE.is_match(value)
}

pub fn is_mime_type(value: &str) -> bool {
    MIME_TYPE_RE.is_match(value)
}

pub fn is_locale(value: &str) -> bool {
    LOCALE_RE.is_match(value)
}

pub fn is_uuid(value: &str) -> bool {
    UUID_RE.is_match(value)
}

pub fn is_sha256(value: &str) -> bool {
    SHA256_RE.is_match(value)
}

/// 标准 Base64（含填充）；不接受 URL-safe 变体，避免宿主与插件对同一字符串理解不同。
pub fn is_base64(value: &str) -> bool {
    value.len() <= 8_388_608 && BASE64_RE.is_match(value)
}

/// 不解码也能得到字节数：4 字符一组对应 3 字节，末尾填充各减 1。
pub fn base64_decoded_len(value: &str) -> Option<usize> {
    if !is_base64(value) {
        return None;
    }
    let padding = value.bytes().rev().take_while(|byte| *byte == b'=').count();
    Some((value.len() / 4) * 3 - padding)
}

/// 宿主侧受信任动作的绝对路径。只接受 POSIX `/...` 或 Windows `C:\...`；拒绝 UNC、
/// 控制字符和 `.`/`..` 段，避免把网络路径或穿越路径交给受信任动作。
pub(crate) fn check_absolute_path(value: &str) -> Result<(), &'static str> {
    if value.is_empty() || char_len(value) > 4096 {
        return Err("path length is out of range");
    }
    if has_control(value, false) {
        return Err("path contains control characters");
    }
    let bytes = value.as_bytes();
    let windows_absolute = bytes.len() >= 3
        && bytes[0].is_ascii_alphabetic()
        && bytes[1] == b':'
        && (bytes[2] == b'\\' || bytes[2] == b'/');
    let posix_absolute = value.starts_with('/');
    if !windows_absolute && !posix_absolute {
        return Err("path must be absolute");
    }
    if value.starts_with("//") || value.starts_with("\\\\") {
        return Err("UNC paths are not allowed");
    }
    let body = if windows_absolute {
        &value[3..]
    } else {
        &value[1..]
    };
    let body = body.trim_end_matches(['/', '\\']);
    if body.is_empty() {
        return Ok(());
    }
    for segment in body.split(['/', '\\']) {
        if segment.is_empty() {
            return Err("path contains an empty segment");
        }
        if segment == "." || segment == ".." {
            return Err("path contains a traversal segment");
        }
    }
    Ok(())
}

pub fn char_len(value: &str) -> usize {
    value.chars().count()
}

/// 控制字符检查；普通展示文本不允许换行，错误说明和长文本可显式放开。
pub fn has_control(value: &str, allow_newline_tab: bool) -> bool {
    value.chars().any(|character| {
        if allow_newline_tab && (character == '\n' || character == '\t') {
            false
        } else {
            character.is_control()
        }
    })
}

pub fn is_trimmed(value: &str) -> bool {
    value.trim() == value
}

/// 包内相对路径。ZIP 在 Windows 上解包，因此同时拒绝反斜杠、盘符、
/// `..`、保留设备名和段尾点/空格，避免路径穿越或静默改名。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PathKind {
    Entry,
    Icon,
}

pub(crate) fn check_relative_path(value: &str, kind: PathKind) -> Result<(), &'static str> {
    if char_len(value) > 200 {
        return Err("path is longer than 200 characters");
    }
    if value.starts_with('/') || value.ends_with('/') {
        return Err("path must be relative and must not end with a slash");
    }
    if value.contains('\\') || value.contains(':') {
        return Err("path must use forward slashes and cannot contain a drive or stream");
    }
    if has_control(value, false) {
        return Err("path contains control characters");
    }
    for segment in value.split('/') {
        if segment.is_empty() {
            return Err("path contains an empty segment");
        }
        if segment == "." || segment == ".." {
            return Err("path contains a traversal segment");
        }
        if segment.starts_with(' ') || segment.ends_with(' ') {
            return Err("path segment starts or ends with a space");
        }
        if segment.ends_with('.') {
            return Err("path segment ends with a dot");
        }
        if is_windows_reserved(segment) {
            return Err("path uses a reserved Windows device name");
        }
    }
    match kind {
        PathKind::Entry => {
            if !value.starts_with("dist/") {
                return Err("entry must live under dist/");
            }
            if !value.ends_with(".js") {
                return Err("entry must be a JavaScript file");
            }
            if value.ends_with(".map") || value.ends_with(".nshc") {
                return Err("entry cannot be a source map or QuickJS bytecode");
            }
        }
        PathKind::Icon => {
            if !value.ends_with(".png") && !value.ends_with(".webp") {
                return Err("icon must be a PNG or WebP image");
            }
        }
    }
    Ok(())
}

fn is_windows_reserved(segment: &str) -> bool {
    let stem = segment
        .split('.')
        .next()
        .unwrap_or_default()
        .to_ascii_uppercase();
    matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL")
        || stem.strip_prefix("COM").is_some_and(|number| {
            matches!(number, "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9")
        })
        || stem.strip_prefix("LPT").is_some_and(|number| {
            matches!(number, "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9")
        })
}

/// 权限确认与执行范围来自 catalog 数据，不在此处硬编码白名单。
pub(crate) fn permission_parts(value: &str) -> (&str, Option<&str>) {
    match value.split_once(':') {
        Some((base, argument)) => (base, Some(argument)),
        None => (value, None),
    }
}

/// 判断一条已授予权限能否覆盖一次调用。network 用域名匹配，command.invoke 精确
/// 匹配目标插件；其他权限不允许携带参数，避免出现“storage:*”这类泛化写法。
pub(crate) fn grant_allows(
    grant: &str,
    required_base: &str,
    required_argument: Option<&str>,
) -> bool {
    let (base, argument) = permission_parts(grant);
    if base != required_base {
        return false;
    }
    match required_argument {
        None => argument.is_none(),
        Some(target) => match base {
            "network" => argument.is_some_and(|allowed| domain_matches(allowed, target)),
            _ => argument == Some(target),
        },
    }
}

/// 域名匹配支持精确 host 与单层前缀通配 `*.example.com`；不允许 `*` 出现在中间。
pub fn domain_matches(grant: &str, target: &str) -> bool {
    if let Some(suffix) = grant.strip_prefix("*.") {
        target.len() > suffix.len() + 1
            && target.ends_with(suffix)
            && target.as_bytes()[target.len() - suffix.len() - 1] == b'.'
    } else {
        grant == target
    }
}

/// 校验权限参数里的网络主机。拒绝 IP 字面量、localhost、私有命名和单段主机，
/// 因为 v1 没有本地网络代理；开发期需要本地服务时后续单独引入受控开发模式。
pub(crate) fn check_network_host(value: &str, allow_wildcard: bool) -> Result<(), &'static str> {
    if value.is_empty() || char_len(value) > 253 {
        return Err("host length is out of range");
    }
    if value != value.to_ascii_lowercase() {
        return Err("host must be lowercase");
    }
    let host = if allow_wildcard {
        match value.strip_prefix("*.") {
            Some(suffix) => {
                if suffix.contains('*') {
                    return Err("wildcard is only allowed as a leading *.");
                }
                suffix
            }
            None => value,
        }
    } else {
        if value.contains('*') {
            return Err("wildcard is not allowed here");
        }
        value
    };
    if host.starts_with('.') || host.ends_with('.') || host.contains("..") {
        return Err("host has an empty label");
    }
    if host.contains('/') || host.contains(':') || host.contains('@') || host.contains('?') {
        return Err("host must not contain scheme, port, path or credentials");
    }
    let labels: Vec<&str> = host.split('.').collect();
    if labels.len() < 2 {
        return Err("host needs at least two labels");
    }
    for label in &labels {
        if label.is_empty() || label.len() > 63 {
            return Err("host label length is out of range");
        }
        let mut characters = label.chars();
        let Some(first) = characters.next() else {
            return Err("host has an empty label");
        };
        let last = label.chars().last().unwrap_or(first);
        if !first.is_ascii_alphanumeric() || !last.is_ascii_alphanumeric() {
            return Err("host label must start and end with an ASCII letter or digit");
        }
        if !label
            .chars()
            .all(|character| character.is_ascii_alphanumeric() || character == '-')
        {
            return Err("host label contains an invalid character");
        }
    }
    let last = labels.last().copied().unwrap_or_default();
    if last.len() < 2
        || !last
            .chars()
            .any(|character| character.is_ascii_alphabetic())
    {
        return Err("host top-level label must not be numeric");
    }
    let lowered = host.to_ascii_lowercase();
    if lowered == "localhost"
        || lowered.ends_with(".localhost")
        || lowered.ends_with(".local")
        || lowered.ends_with(".internal")
        || lowered.ends_with(".localdomain")
        || lowered.ends_with(".home.arpa")
    {
        return Err("local or private host names are not allowed");
    }
    Ok(())
}

/// URL 使用场景决定协议、是否要求公网域名以及是否允许片段。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum UrlUse {
    Context,
    Action,
    Download,
    CatalogPage,
}

pub(crate) fn check_url(value: &str, usage: UrlUse) -> Result<(), &'static str> {
    let max = match usage {
        UrlUse::Download => 2048,
        _ => 8192,
    };
    if char_len(value) > max {
        return Err("url is longer than allowed");
    }
    let url = Url::parse(value).map_err(|_| "url cannot be parsed")?;
    let scheme = url.scheme();
    match usage {
        UrlUse::Context => {
            if scheme != "http" && scheme != "https" {
                return Err("url scheme must be http or https");
            }
        }
        _ => {
            if scheme != "https" {
                return Err("url scheme must be https");
            }
        }
    }
    if !url.username().is_empty() || url.password().is_some() {
        return Err("url must not embed credentials");
    }
    if has_explicit_port(value) {
        return Err("url must not use an explicit port");
    }
    if url.port().is_some() {
        return Err("url must not use an explicit port");
    }
    let Some(host) = url.host_str() else {
        return Err("url must have a host");
    };
    match usage {
        UrlUse::Context => {}
        _ => check_network_host(host, false)?,
    }
    if usage == UrlUse::Download {
        if url.fragment().is_some() {
            return Err("download url must not use a fragment");
        }
        if !url.path().ends_with(".runba") {
            return Err("download url path must end with .runba");
        }
    }
    Ok(())
}

/// 校验市场 publishedAt 使用的 UTC 秒级时间。
pub fn is_valid_date_time(value: &str) -> bool {
    let Some(captures) = DATE_TIME_RE.captures(value) else {
        return false;
    };
    date_time_parts_valid(&captures)
}

/// 上下文日期允许 date-only 或 UTC date-time（可选小数秒），不接受本地时区偏移，
/// 以保证插件看到的值在不同平台一致。
pub fn is_valid_context_date(value: &str) -> bool {
    let Some(captures) = CONTEXT_DATE_RE.captures(value) else {
        return false;
    };
    date_time_parts_valid(&captures)
}

fn date_time_parts_valid(captures: &regex::Captures<'_>) -> bool {
    let parse = |index: usize| {
        captures
            .get(index)
            .and_then(|part| part.as_str().parse::<u32>().ok())
    };
    let (Some(year), Some(month), Some(day)) = (parse(1), parse(2), parse(3)) else {
        return false;
    };
    if year == 0 || !(1..=12).contains(&month) || day == 0 || day > days_in_month(year, month) {
        return false;
    }
    let (Some(hour), Some(minute), Some(second)) = (parse(4), parse(5), parse(6)) else {
        return captures.get(4).is_none();
    };
    hour < 24 && minute < 60 && second < 60
}

fn days_in_month(year: u32, month: u32) -> u32 {
    match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 if year.is_multiple_of(4) && (!year.is_multiple_of(100) || year.is_multiple_of(400)) => {
            29
        }
        2 => 28,
        _ => 0,
    }
}

/// 语义化版本（不含构建元数据）。只用来比较顺序和最低宿主版本，语法已由 schema
/// 限定；解析失败会被校验器归为 invalid-version，而不是 panic。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Version {
    pub major: u64,
    pub minor: u64,
    pub patch: u64,
    prerelease: Vec<Prerelease>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Prerelease {
    Numeric(u64),
    Alpha(String),
}

pub fn parse_semver(value: &str) -> Option<Version> {
    if value.contains('+') {
        return None;
    }
    let (core, prerelease) = match value.split_once('-') {
        Some((core, prerelease)) => (core, Some(prerelease)),
        None => (value, None),
    };
    let mut parts = core.split('.');
    let major = parse_numeric_identifier(parts.next()?)?;
    let minor = parse_numeric_identifier(parts.next()?)?;
    let patch = parse_numeric_identifier(parts.next()?)?;
    if parts.next().is_some() {
        return None;
    }
    let mut identifiers = Vec::new();
    if let Some(prerelease) = prerelease {
        for identifier in prerelease.split('.') {
            if identifier.is_empty() {
                return None;
            }
            if identifier
                .chars()
                .all(|character| character.is_ascii_digit())
            {
                identifiers.push(Prerelease::Numeric(parse_numeric_identifier(identifier)?));
            } else {
                if !identifier
                    .chars()
                    .all(|character| character.is_ascii_alphanumeric() || character == '-')
                {
                    return None;
                }
                identifiers.push(Prerelease::Alpha(identifier.to_owned()));
            }
        }
    }
    Some(Version {
        major,
        minor,
        patch,
        prerelease: identifiers,
    })
}

fn parse_numeric_identifier(value: &str) -> Option<u64> {
    if value.is_empty() || !value.chars().all(|character| character.is_ascii_digit()) {
        return None;
    }
    if value.len() > 1 && value.starts_with('0') {
        return None;
    }
    value.parse().ok()
}

impl Ord for Version {
    fn cmp(&self, other: &Self) -> Ordering {
        self.major
            .cmp(&other.major)
            .then_with(|| self.minor.cmp(&other.minor))
            .then_with(|| self.patch.cmp(&other.patch))
            .then_with(
                || match (self.prerelease.is_empty(), other.prerelease.is_empty()) {
                    (true, true) => Ordering::Equal,
                    (true, false) => Ordering::Greater,
                    (false, true) => Ordering::Less,
                    (false, false) => compare_prerelease(&self.prerelease, &other.prerelease),
                },
            )
    }
}

impl PartialOrd for Version {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

fn compare_prerelease(left: &[Prerelease], right: &[Prerelease]) -> Ordering {
    for (left_item, right_item) in left.iter().zip(right.iter()) {
        let ordering = match (left_item, right_item) {
            (Prerelease::Numeric(left), Prerelease::Numeric(right)) => left.cmp(right),
            (Prerelease::Numeric(_), Prerelease::Alpha(_)) => Ordering::Less,
            (Prerelease::Alpha(_), Prerelease::Numeric(_)) => Ordering::Greater,
            (Prerelease::Alpha(left), Prerelease::Alpha(right)) => left.cmp(right),
        };
        if ordering != Ordering::Equal {
            return ordering;
        }
    }
    left.len().cmp(&right.len())
}

pub fn compare_semver(left: &str, right: &str) -> Option<Ordering> {
    Some(parse_semver(left)?.cmp(&parse_semver(right)?))
}

/// 宿主版本是否满足插件声明的 minHostVersion。
pub fn is_host_compatible(min_host_version: &str, host_version: &str) -> Option<bool> {
    compare_semver(host_version, min_host_version).map(|ordering| ordering != Ordering::Less)
}

/// 动作去重键：只比较会改变行为的目标，不比较展示文案。
pub(crate) fn action_key(action: &Action) -> String {
    match action.kind {
        ActionKind::OpenUrl => format!(
            "open-url:{}",
            action.url.as_ref().map_or("", HttpsUrl::as_str)
        ),
        ActionKind::CopyText => format!("copy-text:{}", action.text.as_deref().unwrap_or("")),
        ActionKind::LaunchApp => format!(
            "launch-app:{}:{}",
            action.app_id.as_ref().map_or("", AppId::as_str),
            action
                .arguments
                .as_ref()
                .map(|arguments| arguments.join("\u{1f}"))
                .unwrap_or_default()
        ),
        ActionKind::RevealApp => format!(
            "reveal-app:{}",
            action.app_id.as_ref().map_or("", AppId::as_str)
        ),
        ActionKind::OpenPath => format!(
            "open-path:{}",
            action.path.as_ref().map_or("", AbsolutePath::as_str)
        ),
        ActionKind::RevealPath => format!(
            "reveal-path:{}",
            action.path.as_ref().map_or("", AbsolutePath::as_str)
        ),
        ActionKind::InvokeCommand => format!(
            "invoke-command:{}:{}",
            action.plugin_id.as_ref().map_or("", PluginId::as_str),
            action.command_id.as_ref().map_or("", CommandId::as_str)
        ),
    }
}

/// 动作允许的范围。清单里的 action 插件只能打开 HTTPS 地址或复制文本；
/// 插件运行结果可以再调用自己的命令；启动、路径和定位动作只允许宿主结果。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ActionScope {
    Host,
    Manifest,
    Plugin,
}

pub(crate) fn action_allowed(scope: ActionScope, kind: ActionKind) -> bool {
    match scope {
        ActionScope::Host => true,
        ActionScope::Manifest => matches!(kind, ActionKind::OpenUrl | ActionKind::CopyText),
        ActionScope::Plugin => matches!(
            kind,
            ActionKind::OpenUrl | ActionKind::CopyText | ActionKind::InvokeCommand
        ),
    }
}

/// 禁止入口。未知权限本身也会被拒绝；这层清单用于给出明确诊断，
/// 并防止未来误把危险能力加进权限目录。
pub(crate) fn is_dangerous_permission(base: &str) -> bool {
    const NAMES: &[&str] = &[
        "shell",
        "exec",
        "spawn",
        "process",
        "native",
        "ffi",
        "admin",
        "root",
        "system",
        "filesystem",
        "registry",
        "powershell",
        "cmd",
        "bash",
        "python",
        "node",
        "eval",
        "os",
        "run",
        "launch",
    ];
    let first = base.split('.').next().unwrap_or(base);
    NAMES.contains(&base) || NAMES.contains(&first)
}

/// 解析 URL 的 host，用于 host-call 网络授权匹配。
pub(crate) fn url_host(value: &str) -> Option<String> {
    Url::parse(value)
        .ok()
        .and_then(|url| url.host_str().map(str::to_owned))
}

/// WHATWG/url 会把默认端口 `:443` 规范化为空，单看解析结果无法区分用户是否写了端口。
/// 这里直接检查 authority，连默认端口也拒绝，保持“地址不得带端口”的契约严格性。
fn has_explicit_port(value: &str) -> bool {
    let Some((_, rest)) = value.split_once("://") else {
        return false;
    };
    let authority = rest.split(['/', '?', '#']).next().unwrap_or_default();
    if let Some(rest) = authority.strip_prefix('[') {
        rest.find(']')
            .is_some_and(|end| rest[end + 1..].starts_with(':'))
    } else {
        authority.contains(':')
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn semver_orders_prerelease_before_release() {
        assert!(
            compare_semver("1.0.0-beta.2", "1.0.0-beta.11")
                .unwrap()
                .is_lt()
        );
        assert!(compare_semver("1.0.0-rc.1", "1.0.0").unwrap().is_lt());
        assert!(compare_semver("1.0.0", "1.0.0").unwrap().is_eq());
        assert!(compare_semver("1.0.0+build", "1.0.0").is_none());
        assert!(is_host_compatible("1.2.0", "1.10.0").unwrap());
        assert!(!is_host_compatible("2.0.0", "1.99.9").unwrap());
    }

    #[test]
    fn paths_reject_windows_traversal_and_bytecode() {
        assert!(check_relative_path("dist/main.js", PathKind::Entry).is_ok());
        assert!(check_relative_path("dist/../main.js", PathKind::Entry).is_err());
        assert!(check_relative_path("dist\\main.js", PathKind::Entry).is_err());
        assert!(check_relative_path("dist/main.nshc", PathKind::Entry).is_err());
        assert!(check_relative_path("C:/main.js", PathKind::Entry).is_err());
        assert!(check_relative_path("assets/CON.png", PathKind::Icon).is_err());
        assert!(check_relative_path("assets/icon.svg", PathKind::Icon).is_err());
    }

    #[test]
    fn network_permissions_are_narrow() {
        assert!(check_network_host("api.example.com", false).is_ok());
        assert!(check_network_host("*.example.com", true).is_ok());
        assert!(check_network_host("*.com", true).is_err());
        assert!(check_network_host("localhost", false).is_err());
        assert!(check_network_host("127.0.0.1", false).is_err());
        assert!(domain_matches("*.example.com", "api.example.com"));
        assert!(!domain_matches("*.example.com", "example.com"));
        assert!(!domain_matches("*.example.com", "evil-example.com"));
    }

    #[test]
    fn dates_are_calendar_checked() {
        assert!(is_valid_date_time("2026-02-28T10:00:00Z"));
        assert!(!is_valid_date_time("2026-02-30T10:00:00Z"));
        assert!(is_valid_context_date("2024-02-29"));
        assert!(!is_valid_context_date("2023-02-29"));
        assert!(is_valid_context_date("2026-01-01T00:00:00.123Z"));
    }

    #[test]
    fn urls_reject_default_ports_and_credentials() {
        assert!(check_url("https://example.com/x", UrlUse::Action).is_ok());
        assert!(check_url("https://example.com:443/x", UrlUse::Action).is_err());
        assert!(check_url("https://user:pass@example.com/x", UrlUse::Action).is_err());
        assert!(check_url("http://example.com/x", UrlUse::Context).is_ok());
    }
}
