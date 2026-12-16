// @author kongweiguang

//! P17 真实桌面插件接线接口。
//!
//! 启动器主链路只通过本 trait 接触插件命令、上下文匹配、即时结果与宿主入口动作；
//! 默认 `NoPlugins` 仍保留为空实现，供 P10 回归与隔离测试使用。真实 `runba` 默认
//! 注入 [`LivePlugins`](super::plugins::LivePlugins)，在同一共享执行器上打开
//! P14 `PluginHostEngine`，并复用其中的 P11 管理器、P12/P13 运行时、P16 插件中心
//! 与 P21 设置服务。所有耗时执行都在后台完成，回调只回传纯数据到主线程队列。

use std::path::PathBuf;

use base64::Engine as _;
use runba_contracts::{CommandMode, Context, ContextKind, HttpUrl};
use runba_infrastructure::{StoragePaths, StorageService};
use runba_launcher_view::{InstantResult, LauncherContext, LauncherItem};
use runba_search::CommandItem;
use tokio::runtime::Handle;

use std::sync::Arc;

use super::plugins::LivePlugins;
use super::system::DesktopSystemPort;

/// 一个活动插件命令在启动器侧的全部视图元数据。
///
/// `search` 供 P08 索引与排序，`item` 进入目录/最近/固定与上下文匹配，`accepts`
/// 与 `mode` 决定何时把用户输入或上下文交给插件；只在用户选中或插件声明为即时
/// 命令时才会读取必要内容，普通搜索不会广播给所有插件。
#[derive(Clone, Debug)]
pub struct PluginCommand {
    pub search: CommandItem,
    pub item: LauncherItem,
    pub accepts: Vec<String>,
    pub mode: CommandMode,
    pub plugin_id: String,
    pub command_id: String,
}

/// 后台插件命令执行回传到启动器主线程的结果。
#[derive(Clone, Debug)]
pub enum PluginCallResult {
    /// 命令成功完成；`hide_for_launch` 为 false 表示已嵌入插件面板，启动器保持可见。
    Completed { hide_for_launch: bool },
    /// 执行失败，保留在界面错误卡中展示可恢复原因。
    Failed {
        title: Option<String>,
        reason: String,
    },
}

/// 后台任务完成后向启动器后端投递结果的回调；实现必须发送纯数据且不触碰 GPUI。
pub type PluginCallCallback = Box<dyn FnOnce(PluginCallResult) + Send + 'static>;

/// 后台即时计算完成后向启动器后端投递结果的回调；代次用于丢弃迟到结果。
pub type InstantCallback = Box<dyn FnOnce(u64, Option<InstantResult>) + Send + 'static>;

/// 插件接线向 GPUI 主线程提交的宿主动作。
///
/// 打开窗口、嵌入 NSH 面板与返回启动器需要窗口/平台上下文，不能从后台线程直接
/// 调用；`LauncherRuntime::tick` 在主线程排空该队列并执行。回调随面板动作一起
/// 传递，确保面板真正创建成功或被拒绝后才回写历史/错误卡。
pub enum HostAction {
    /// 打开插件中心；`import` 非空时立即在后台预检该 `.runba` 包。
    OpenPluginCenter {
        query: Option<String>,
        import: Option<PathBuf>,
    },
    /// 打开或聚焦设置窗口。
    OpenSettings,
    /// 插件中心“立即使用”：在启动器窗口打开插件面板或执行首个可用命令。
    UsePlugin { plugin_id: String, version: String },
    /// 在主线程以当前窗口创建真实 NSH 面板；成功/失败才回调启动器后端。
    OpenNshPanel {
        item_id: String,
        query: String,
        plugin_id: String,
        command_id: String,
        context: Box<runba_contracts::Context>,
        done: PluginCallCallback,
    },
}

/// 插件命令、上下文匹配、即时结果与宿主外壳动作的接线接口。
///
/// 所有回调都可能从后台线程触发；实现方若做耗时工作必须交给共享执行器/阻塞池，
/// 不得阻塞 GPUI 主线程。真实实现见 `LivePlugins`；`NoPlugins` 明确不提供命令。
pub trait PluginIntegration: Send + Sync {
    /// 返回当前活动插件命令（已安装且启用）；P10 默认空列表。
    fn commands(&self) -> Vec<PluginCommand> {
        Vec::new()
    }

    /// 根据上下文（文本、JSON、网址、文件等）返回可处理命令；只做清单匹配，不读内容。
    fn context_matches(&self, _context: &LauncherContext) -> Vec<LauncherItem> {
        Vec::new()
    }

    /// 异步执行选中的非应用条目；默认退回同步 `execute` 以兼容无插件实现。
    fn start_execute(
        &self,
        item: &LauncherItem,
        context: Option<&LauncherContext>,
        query: &str,
        done: PluginCallCallback,
    ) {
        let _ = (context, query);
        match self.execute(item) {
            Ok(()) => done(PluginCallResult::Completed {
                hide_for_launch: true,
            }),
            Err(reason) => done(PluginCallResult::Failed {
                title: None,
                reason,
            }),
        }
    }

    /// P10 同步执行入口，保留给无插件默认实现与旧测试；真实插件一律走异步委托。
    fn execute(&self, _item: &LauncherItem) -> Result<(), String> {
        Err("插件运行时尚未接入".to_owned())
    }

    /// 为当前查询计算即时结果行；仅调用清单声明为 instant 的命令。
    fn start_instant(&self, _query: &str, generation: u64, done: InstantCallback) {
        done(generation, None);
    }

    /// 执行即时结果行（如计算稿纸）；真实实现按打开目标路由到面板或脚本命令。
    fn execute_instant(
        &self,
        expression: &str,
        result: &str,
        open: &LauncherItem,
        done: PluginCallCallback,
    ) {
        let _ = (expression, result);
        match self.execute(open) {
            Ok(()) => done(PluginCallResult::Completed {
                hide_for_launch: true,
            }),
            Err(reason) => done(PluginCallResult::Failed {
                title: Some(open.title.clone()),
                reason: format!("尚无已安装的即时命令插件：{reason}"),
            }),
        }
    }

    /// P16 插件中心入口；真实实现排队到主线程打开独立窗口。
    fn open_plugin_center(&self, _query: Option<&str>) {}

    /// 拖入本地 `.runba` 包：在插件中心直接进入后台预检。
    fn open_plugin_package(&self, _path: PathBuf) {}

    /// P21 设置入口。
    fn open_settings(&self) {}

    /// P24 手动检查更新接线点；真实实现由 `LivePlugins` 在共享阻塞池执行并给出可见反馈。
    fn check_updates(&self) {}

    /// P21 独立快捷键设置接线点；`LivePlugins` 会打开设置窗口并预选该条目，
    /// 真实绑定仍走设置服务与平台事务式注册；`NoPlugins` 保持空实现。
    fn request_shortcut(&self, _item_id: &str) {}

    /// P20 受控剪贴板接线点；由用户显式菜单动作触发。
    /// `LivePlugins` 异步写入并回填成功/失败反馈；`NoPlugins` 不读写真实系统剪贴板。
    fn copy_text(&self, _text: &str, _label: &str) {}

    /// P20 受控粘贴接线点；只有用户显式 Ctrl+V 才请求读取剪贴板，`token` 是视图请求令牌。
    /// `LivePlugins` 读取文本后原样回填令牌与原子结果；`NoPlugins` 不自动读取系统剪贴板。
    fn paste_requested(&self, _token: u64) {}

    /// 取消进行中的即时计算（查询清空/切换/退出时）；默认无操作。
    fn cancel_instant(&self) {}

    /// 诊断入口接线点；宿主同时记录脱敏诊断事件。
    fn diagnose(&self, _item_id: Option<&str>) {}

    /// 排空后台插件任务排队的 GPUI 宿主动作；仅主线程调用。
    fn take_host_actions(&self) -> Vec<HostAction> {
        Vec::new()
    }

    /// 暴露真实组合根供 `LauncherRuntime` 访问共享引擎/窗口服务；`NoPlugins` 返回 None。
    fn as_live_plugins(&self) -> Option<&LivePlugins> {
        None
    }

    /// 返回桌面系统端口（隔离或真实）；无插件实现返回 None 时运行时会回退安全隔离端口。
    fn system_port(&self) -> Option<Arc<dyn DesktopSystemPort>> {
        None
    }

    /// 在共享运行时阻塞池上初始化插件引擎与中心/设置服务；失败显示可重试启动错误。
    fn initialize_services(
        &self,
        _handle: Handle,
        _storage: StorageService,
        _paths: StoragePaths,
    ) -> Result<(), String> {
        Ok(())
    }

    /// 停止插件实例与后台即时任务；由桌面退出流程在关闭共享 Tokio 运行时前调用。
    fn shutdown(&self) {}
}

/// 默认无插件实现：不注册命令、不执行插件动作，保证干净安装只展示真实应用。
#[derive(Clone, Copy, Debug, Default)]
pub struct NoPlugins;

impl PluginIntegration for NoPlugins {}

/// 用户明确选择命令后优先提供已声明的结构类型。允许文本或空输入的命令仍保留原来的兜底能力。
pub(crate) fn select_context_kind(accepts: &[ContextKind], query: &str) -> Option<ContextKind> {
    let text = query.trim();
    if let Some(kind) = query_input_kind(text) {
        if accepts.contains(&kind) {
            return Some(kind);
        }
        if kind == ContextKind::Number
            && accepts.contains(&ContextKind::Expression)
            && context_kind_valid(ContextKind::Expression, text)
        {
            return Some(ContextKind::Expression);
        }
        if accepts.contains(&ContextKind::Text) && context_kind_valid(ContextKind::Text, text) {
            return Some(ContextKind::Text);
        }
    }
    accepts
        .contains(&ContextKind::Empty)
        .then_some(ContextKind::Empty)
}

/// 每轮只识别一次输入类型。普通搜索只展示通用分享动作，或精确关键词指向的文本命令。
/// 文件和图片必须由显式上下文提供，不能将搜索栏里的路径字符串当作已获授权的文件。
pub(crate) fn query_accepts_command(
    accepts: &[String],
    keywords: &[String],
    query: &str,
    kind: ContextKind,
) -> bool {
    let has = |candidate: ContextKind| accepts.iter().any(|name| name == candidate.as_str());
    if kind != ContextKind::Text && has(kind) {
        return true;
    }
    has(ContextKind::Text)
        && (has(ContextKind::Url)
            || (kind == ContextKind::Text
                && keywords.iter().any(|word| word.eq_ignore_ascii_case(query))))
}

/// 根据 v1 校验器先识别结构化类型，普通文本不靠长度、字符类别或插件身份推断意图。
pub(crate) fn query_input_kind(query: &str) -> Option<ContextKind> {
    let text = query.trim();
    if text.is_empty() {
        return None;
    }
    if (text.starts_with('{') || text.starts_with('['))
        && context_kind_valid(ContextKind::Json, text)
    {
        return Some(ContextKind::Json);
    }
    if (text.starts_with("http://") || text.starts_with("https://"))
        && context_kind_valid(ContextKind::Url, text)
    {
        return Some(ContextKind::Url);
    }
    if context_kind_valid(ContextKind::Date, text) {
        return Some(ContextKind::Date);
    }
    if text.starts_with('#') && context_kind_valid(ContextKind::Color, text) {
        return Some(ContextKind::Color);
    }
    if context_kind_valid(ContextKind::Number, text) {
        return Some(ContextKind::Number);
    }
    if looks_like_expression(text) && context_kind_valid(ContextKind::Expression, text) {
        return Some(ContextKind::Expression);
    }
    context_kind_valid(ContextKind::Text, text).then_some(ContextKind::Text)
}

/// 只有宿主能确认格式的输入才可自动分发，泛 text、整条网址和显式粘贴均不在此路径。
/// 编码类型在 v1 中用 text 承载，必须再核对命令自己的格式关键词。
#[derive(Clone, Copy)]
pub(crate) struct InstantInput {
    pub kind: ContextKind,
    encoding: Option<&'static str>,
    timestamp: bool,
}

impl InstantInput {
    /// 提交前与执行时共享输入边界。包含协议的完整地址一律留在宿主，避免将文件地址、
    /// 非标准 URL 或带令牌的网址因局部转义交给编码命令。
    pub(crate) fn classify(query: &str) -> Option<Self> {
        let text = query.trim();
        if text.contains("://") {
            return None;
        }
        let kind = query_input_kind(text)?;
        let mut input = Self {
            kind,
            encoding: None,
            timestamp: false,
        };
        match kind {
            ContextKind::Number => {
                // Unix 秒与毫秒的数值区间对应转换器自动模式，其他数字按清单顺序匹配。
                input.timestamp = text.parse::<i64>().ok().is_some_and(|value| {
                    let magnitude = value.unsigned_abs();
                    (1_000_000_000..10_000_000_000).contains(&magnitude)
                        || (1_000_000_000_000..10_000_000_000_000).contains(&magnitude)
                });
            }
            ContextKind::Expression => {}
            ContextKind::Text => {
                input.encoding = Some(
                    if text.ends_with('=')
                        && base64::engine::general_purpose::STANDARD
                            .decode(text)
                            .is_ok_and(|decoded| readable_text(&decoded))
                    {
                        "base64"
                    } else if looks_like_percent_encoding(text) {
                        "url"
                    } else if looks_like_unicode_escape(text) {
                        "unicode"
                    } else if looks_like_encoded_hex(text) {
                        "hex"
                    } else {
                        return None;
                    },
                );
            }
            _ => return None,
        }
        Some(input)
    }

    /// 后端缓存和 P11 清单的 accepts 表示不同，统一对照 v1 类型名、模式和编码能力。
    /// 返回优先级只代表类型匹配，实际调用前还须核验当前版本的有效授权。
    pub(super) fn match_priority<'a>(
        self,
        mode: CommandMode,
        accepts: impl IntoIterator<Item = &'a str>,
        keywords: &[String],
    ) -> Option<u8> {
        if mode != CommandMode::Instant
            || !accepts.into_iter().any(|kind| kind == self.kind.as_str())
        {
            return None;
        }
        self.priority(keywords)
    }

    /// 编码命令必须声明对应关键词，时间戳转换优先于同样接受数字的通用计算。
    fn priority(self, keywords: &[String]) -> Option<u8> {
        let declared = |name: &str| keywords.iter().any(|word| word.eq_ignore_ascii_case(name));
        if self.encoding.is_some_and(|name| !declared(name)) {
            return None;
        }
        let convert_time =
            self.timestamp && (declared("时间戳") || declared("timestamp") || declared("epoch"));
        Some(u8::from(!convert_time))
    }
}

/// 仅把能解码为可见文本的内容视为编码结果，避免二进制巧合或普通搜索词触发插件。
fn readable_text(bytes: &[u8]) -> bool {
    std::str::from_utf8(bytes).ok().is_some_and(|value| {
        !value.is_empty()
            && value
                .chars()
                .all(|ch| !ch.is_control() || matches!(ch, '\n' | '\r' | '\t'))
    })
}

/// 按 percent 编码规范验证转义和 UTF-8，避免裸百分号或坏序列触发 URL 即时插件。
fn looks_like_percent_encoding(text: &str) -> bool {
    let input = text.as_bytes();
    let mut decoded = Vec::with_capacity(input.len());
    let mut found = false;
    let mut index = 0;
    while index < input.len() {
        if input[index] == b'%' {
            let Some(pair) = input.get(index + 1..index + 3) else {
                return false;
            };
            let Some(high) = (pair[0] as char).to_digit(16) else {
                return false;
            };
            let Some(low) = (pair[1] as char).to_digit(16) else {
                return false;
            };
            decoded.push((high * 16 + low) as u8);
            found = true;
            index += 3;
        } else {
            // 只接受编码组件。完整 URL、查询参数、JSON 或正文中的零散转义不能带出其余输入。
            if !input[index].is_ascii_alphanumeric() && !b"-._~".contains(&input[index]) {
                return false;
            }
            decoded.push(input[index]);
            index += 1;
        }
    }
    found && readable_text(&decoded)
}

/// 只接受整串 Unicode 转义，避免因正文中的单个转义把其余文本一并发给插件。
fn looks_like_unicode_escape(mut text: &str) -> bool {
    if text.is_empty() {
        return false;
    }
    while let Some(rest) = text.strip_prefix(r"\u") {
        if let Some(braced) = rest.strip_prefix('{') {
            let Some((digits, tail)) = braced.split_once('}') else {
                return false;
            };
            if digits.len() > 6
                || !digits.bytes().all(|ch| ch.is_ascii_hexdigit())
                || u32::from_str_radix(digits, 16)
                    .ok()
                    .and_then(char::from_u32)
                    .is_none()
            {
                return false;
            }
            text = tail;
        } else {
            let Some((digits, tail)) = rest.split_at_checked(4) else {
                return false;
            };
            if !digits.bytes().all(|ch| ch.is_ascii_hexdigit()) {
                return false;
            }
            text = tail;
        }
    }
    text.is_empty()
}

/// 十六进制必须有前缀或数位混合。只解码完整字节对，防止忽略末尾半字节后误触发即时插件。
fn looks_like_encoded_hex(text: &str) -> bool {
    let prefixed = text.starts_with("0x") || text.starts_with("0X");
    let digits = if prefixed { &text[2..] } else { text };
    if digits.is_empty()
        || !digits.bytes().all(|byte| byte.is_ascii_hexdigit())
        || (!prefixed
            && !(digits.bytes().any(|byte| byte.is_ascii_digit())
                && digits.bytes().any(|byte| byte.is_ascii_alphabetic())))
    {
        return false;
    }
    let (pairs, []) = digits.as_bytes().as_chunks::<2>() else {
        return false;
    };
    let mut decoded = Vec::with_capacity(pairs.len());
    for &[high, low] in pairs {
        let Some(high) = (high as char).to_digit(16) else {
            return false;
        };
        let Some(low) = (low as char).to_digit(16) else {
            return false;
        };
        decoded.push((high * 16 + low) as u8);
    }
    readable_text(&decoded)
}

/// 构造对应种类的契约上下文，并交给 v1 校验器确认内容合法。
///
/// 与执行路径复用同一校验规则，避免界面展示的动作在真正传递时被插件宿主以
/// 非法上下文拒绝；文件/图片等需要资源句柄的类型不在查询文本匹配范围内。
fn context_kind_valid(kind: ContextKind, text: &str) -> bool {
    let context = match kind {
        ContextKind::Url => Context {
            kind,
            handle: None,
            handles: None,
            text: None,
            url: Some(HttpUrl(text.to_owned())),
        },
        ContextKind::Text
        | ContextKind::Json
        | ContextKind::Number
        | ContextKind::Date
        | ContextKind::Expression
        | ContextKind::Color => Context {
            kind,
            handle: None,
            handles: None,
            text: Some(text.to_owned()),
            url: None,
        },
        _ => return false,
    };
    runba_contracts::validate_context(&context).is_ok()
}

/// 保守判断查询是否像算式：普通短词、中文和自然语言不视为表达式。
///
/// 只接受带运算符的算式，避免普通词、数字片段以及以百分号开头的编码组件
/// 被误交给计算插件。合法的裸数字已由 v1 Number 类型优先识别，
/// 保证 `123*456`、`sqrt(9)`、`50%` 可命中而 `wx`、`hello` 不会。
fn looks_like_expression(query: &str) -> bool {
    const KNOWN_IDENTIFIERS: &[&str] = &[
        "sqrt", "abs", "round", "floor", "ceil", "sin", "cos", "tan", "ln", "log", "exp", "pi", "e",
    ];
    let trimmed = query.trim();
    if trimmed.is_empty()
        || trimmed.len() > 4096
        || trimmed.contains('\n')
        || trimmed.starts_with('%')
    {
        return false;
    }
    if !trimmed.chars().all(|ch| {
        ch.is_ascii_alphanumeric()
            || ch.is_ascii_whitespace()
            || matches!(
                ch,
                '+' | '-' | '*' | '/' | '%' | '^' | '(' | ')' | '.' | ',' | '='
            )
    }) {
        return false;
    }
    let mut identifiers = Vec::new();
    let mut current = String::new();
    for ch in trimmed.chars() {
        if ch.is_ascii_alphabetic() {
            current.push(ch.to_ascii_lowercase());
        } else if !current.is_empty() {
            identifiers.push(std::mem::take(&mut current));
        }
    }
    if !current.is_empty() {
        identifiers.push(current);
    }
    if identifiers
        .iter()
        .any(|identifier| !KNOWN_IDENTIFIERS.contains(&identifier.as_str()))
    {
        return false;
    }
    let has_digit = trimmed.chars().any(|ch| ch.is_ascii_digit());
    let has_operator = trimmed
        .chars()
        .any(|ch| matches!(ch, '+' | '-' | '*' | '/' | '%' | '^' | '(' | ')' | '='));
    has_operator && (has_digit || !identifiers.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 覆盖通用分享、结构化能力与完整命令关键词。显式选中后仍可传入普通文本。
    #[test]
    fn query_accepts_command_distinguishes_text_and_structured_inputs() {
        let matches = |accepts: &[&str], query: &str| {
            let accepts = accepts
                .iter()
                .map(|name| name.to_string())
                .collect::<Vec<_>>();
            query_input_kind(query)
                .is_some_and(|kind| query_accepts_command(&accepts, &["panel".into()], query, kind))
        };
        for query in [
            "wx",
            "weixin",
            "微信电脑版",
            "notepad",
            "微信 电脑版",
            "SGVsbG8=",
        ] {
            assert!(matches(&["empty", "text", "url"], query));
            for capability in [
                "empty",
                "number",
                "expression",
                "json",
                "file",
                "files",
                "image",
            ] {
                assert!(!matches(&["text", capability], query));
            }
        }
        assert!(matches(&["text", "json"], r#"{"a":1}"#));
        assert!(!matches(&["text", "json"], "123*456"));
        assert!(matches(&["text", "number"], "42"));
        assert!(!matches(&["text", "number"], "0.1 + 0.2"));
        assert!(matches(&["text", "json", "file"], "panel"));
        assert!(!matches(&["file"], "panel"));
        assert!(matches(&["text", "expression"], "sqrt(9)"));
        assert!(matches(&["url"], "https://example.com/a"));
        assert!(!matches(&["empty", "text", "url"], "  "));
        assert_eq!(
            select_context_kind(&[ContextKind::Json, ContextKind::Text], "wx"),
            Some(ContextKind::Text)
        );
        assert_eq!(
            select_context_kind(&[ContextKind::Text, ContextKind::Expression], "123*456"),
            Some(ContextKind::Expression)
        );
    }

    /// 编码要求格式与声明一致，显式协议地址、普通文本和局部转义均不能触发即时命令。
    #[test]
    fn instant_policy_requires_structured_capability_and_explicit_encoding_keyword() {
        for query in [
            "wx",
            "weixin",
            "微信电脑版",
            "微信 电脑版",
            "notepad",
            "hello===",
            "%ZZ",
            "https://example.test/?token=a%20b",
            "http://example.test/path%20name?secret=private",
            "file:///C:/private%20data/file.txt",
            "HTTP://example.test/?secret=private",
            "123 456",
            "e3",
            "private%41=value",
            r"note\u0041",
            r"\u0041tail",
            r#"{"secret":"\u0041"}"#,
            "0xFFFF",
            "0x414", // 完整前缀 41 可读，剩余半字节仍应使整串失效。
        ] {
            assert!(InstantInput::classify(query).is_none(), "{query}");
        }
        for (word, sample) in [
            ("base64", "SGVsbG8="),
            ("url", "%E4%BD%A0%E5%A5%BD"),
            ("url", "Hello%20World"),
            ("url", "%41%42"),
            ("unicode", r"\u4f60\u597d"),
            ("unicode", r"\u{1F600}"),
            ("hex", "48656c6c6f"),
        ] {
            let input = InstantInput::classify(sample).unwrap();
            assert_eq!(input.kind, ContextKind::Text);
            let keywords = [word.to_owned()];
            assert!(
                input
                    .match_priority(CommandMode::Instant, ["text", "url"], &keywords)
                    .is_some()
            );
            assert_eq!(
                input.match_priority(CommandMode::View, ["text"], &keywords),
                None
            );
            assert_eq!(
                input.match_priority(CommandMode::Instant, ["url"], &keywords),
                None
            );
            assert_eq!(
                input.match_priority(CommandMode::Instant, ["text"], &["hash".into()]),
                None
            );
        }
        let time = ["timestamp".to_owned()];
        let calc = ["calc".to_owned()];
        for sample in ["1700000000", "1700000000000"] {
            let input = InstantInput::classify(sample).unwrap();
            assert_eq!(input.kind, ContextKind::Number);
            assert!(input.priority(&time).unwrap() < input.priority(&calc).unwrap());
        }
        let number = InstantInput::classify("42").unwrap();
        assert_eq!(number.priority(&time), number.priority(&calc));
        assert_eq!(
            InstantInput::classify("123*456").unwrap().kind,
            ContextKind::Expression
        );
    }

    /// JSON、URL、日期、颜色、数字与表达式分类使用 v1 校验器，非法格式不会被误认。
    #[test]
    fn context_kind_selection_validates_structured_inputs() {
        let calls = |kind| [kind];
        assert_eq!(
            select_context_kind(&calls(ContextKind::Json), "{\"a\":1}"),
            Some(ContextKind::Json)
        );
        assert_eq!(
            select_context_kind(&calls(ContextKind::Url), "https://example.com/a"),
            Some(ContextKind::Url)
        );
        assert_eq!(
            select_context_kind(&calls(ContextKind::Date), "2026-12-15"),
            Some(ContextKind::Date)
        );
        assert_eq!(
            select_context_kind(&calls(ContextKind::Color), "#1b1c20ff"),
            Some(ContextKind::Color)
        );
        assert_eq!(
            select_context_kind(&calls(ContextKind::Number), "-12.5e3"),
            Some(ContextKind::Number)
        );
        assert_eq!(
            select_context_kind(&calls(ContextKind::Expression), "50%"),
            Some(ContextKind::Expression)
        );
        assert_eq!(
            select_context_kind(&calls(ContextKind::Expression), "wx"),
            None
        );
        assert_eq!(
            select_context_kind(&calls(ContextKind::Json), "{broken"),
            None
        );
        assert_eq!(
            select_context_kind(&calls(ContextKind::Date), "2026-02-30"),
            None
        );
    }
}
