// @author kongweiguang
//! P01 运行时技术验证的公共部分。
//!
//! 这里只放宿主无关的逻辑：外部 TSX 产物的装载、显式能力策略、事件日志和报告模型。
//! 真实 GPUI 窗口和 AppView 的编排留在二进制里，这样测试可以单独验证权限与策略，
//! 而不必启动图形窗口。

use std::{
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::Instant,
};

use anyhow::{Context as _, Result};
use nsh_core::access::Capabilities;
use nsh_engine::{Bundle, Policy};
use serde::Serialize;
use serde_json::Value;

/// P01 夹具的稳定应用标识，和 `fixtures/tsx-plugin/nsh.json` 保持一致。
pub const FIXTURE_APP_ID: &str = "dev.runba.p01.fixture";

/// 返回夹具根目录。
///
/// 优先 `RUNBA_P01_FIXTURES`，其次当前目录下的 `fixtures`，最后用编译期 crate 目录
/// 回退。这样从仓库根目录、crate 目录或测试进程运行都能找到同一份磁盘文件，
/// 同时允许验收时替换夹具而不重编译。
pub fn fixtures_root() -> PathBuf {
    if let Some(root) = std::env::var_os("RUNBA_P01_FIXTURES") {
        return PathBuf::from(root);
    }
    let cwd = PathBuf::from("fixtures");
    if cwd.is_dir() {
        return cwd;
    }
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures")
}

/// 解析夹具相对路径；只解析路径，不检查内容，便于报告区分“文件缺失”和“包损坏”。
pub fn fixture_path(relative: impl AsRef<Path>) -> PathBuf {
    fixtures_root().join(relative)
}

/// 读取 `nsh.json` 的 `capabilities` 作为声明集。
///
/// 声明集必须来自夹具清单，不能和宿主授予共用一份 Rust 列表；否则无法区分
/// “插件没声明”和“宿主收窄”。JSON 不合法或能力解析失败时返回原因，不静默放宽。
pub fn fixture_manifest_capabilities() -> Result<Capabilities> {
    let path = fixture_path("tsx-plugin/nsh.json");
    let text = std::fs::read_to_string(&path)
        .with_context(|| format!("读取夹具清单失败: {}", path.display()))?;
    let manifest: Value = serde_json::from_str(&text)
        .with_context(|| format!("解析夹具清单失败: {}", path.display()))?;
    let capabilities = manifest.get("capabilities").cloned().unwrap_or(Value::Null);
    Capabilities::from_json(&capabilities)
        .map_err(|error| anyhow::anyhow!("夹具清单 capabilities 无效: {error}"))
}

/// 由声明集推导 P01 的宿主授予：剪贴板收窄为拒绝，并去掉未授权的 host 名称。
///
/// 这是“声明多、授予少”的真实样本：fixture 声明 `clipboard: true` 和
/// `not.granted`，宿主只授予固定 host 名称、不授予剪贴板。每次读取清单，
/// 不维护第二份容易与 `nsh.json` 分叉的硬编码列表。
pub fn fixture_granted_capabilities() -> Result<Capabilities> {
    let mut granted = fixture_manifest_capabilities()?;
    granted.clipboard = false;
    granted.host.retain(|name| name != "not.granted");
    Ok(granted)
}

/// 从磁盘读取一版外部 JS Bundle，并同时施加声明和授予能力。
///
/// P01 必须验证真实运行时加载，而不是把 JS 用 `include_str!` 编进宿主；
/// 因此这里每次调用都读文件，路径错误会直接返回原因。`declared` 和 `granted`
/// 分别来自夹具清单和宿主策略，二者都显式设置，避免任一 `None` 放宽权限。
pub fn fixture_bundle(
    path: impl AsRef<Path>,
    declared: Capabilities,
    granted: Capabilities,
) -> Result<Bundle> {
    let path = path.as_ref();
    let code = std::fs::read_to_string(path)
        .with_context(|| format!("读取外置 JS 包失败: {}", path.display()))?;
    Ok(Bundle::source(code)
        .with_app_id(Some(FIXTURE_APP_ID))
        .with_policy(Policy {
            harden: true,
            declared: Some(declared),
            granted: Some(granted),
        }))
}

/// 宿主侧收集到的 NSH `host.post`/`host.call` 事件。
///
/// 引擎线程会直接写入，GPUI 主线程按时间轮询；用互斥锁而不是通道，是因为
/// 同一个事件可能被多个 AppView 的通道写入，且验证脚本需要反复按条件查找。
#[derive(Clone, Debug, Serialize)]
pub struct HostEvent {
    /// 产生事件的实例标签（P01 用 A/B 区分两个 AppView）。
    pub stream: String,
    /// 事件名，例如 `ready`、`theme`。
    pub name: String,
    /// 原始 JSON 负载。
    pub data: Value,
    /// 从场景开始到事件到达的毫秒数。
    pub at_ms: u64,
}

/// 线程安全的事件日志。
#[derive(Clone)]
pub struct EventLog {
    started: Instant,
    events: Arc<Mutex<Vec<HostEvent>>>,
}

impl EventLog {
    /// 创建空日志；时间原点只用于报告，不参与权限判断。
    pub fn new() -> Self {
        Self {
            started: Instant::now(),
            events: Arc::new(Mutex::new(Vec::new())),
        }
    }

    /// 记录一个宿主事件，保留原始 JSON，便于失败时回读证据。
    pub fn push(&self, stream: impl Into<String>, name: impl Into<String>, data: Value) {
        let event = HostEvent {
            stream: stream.into(),
            name: name.into(),
            data,
            at_ms: self.started.elapsed().as_millis() as u64,
        };
        self.events
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .push(event);
    }

    /// 复制当前事件快照，供断言和报告使用。
    pub fn snapshot(&self) -> Vec<HostEvent> {
        self.events
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }

    /// 当前日志时间（毫秒），用于区分同一事件名的先后实例。
    pub fn now_ms(&self) -> u64 {
        self.started.elapsed().as_millis() as u64
    }

    /// 查找第一条满足条件的事件；条件只读，避免调用方持锁跨越 await。
    pub fn find(&self, mut predicate: impl FnMut(&HostEvent) -> bool) -> Option<HostEvent> {
        self.events
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .iter()
            .find(|event| predicate(event))
            .cloned()
    }
}

impl Default for EventLog {
    fn default() -> Self {
        Self::new()
    }
}

/// 单项验证结果。
#[derive(Clone, Debug, Serialize)]
pub struct Check {
    /// 检查名，报告和命令行共享。
    pub name: String,
    /// 是否通过。
    pub pass: bool,
    /// 通过时的关键证据，或失败原因。
    pub detail: String,
}

impl Check {
    /// 生成通过项；`detail` 应包含可复核的版本、计数或事件内容。
    pub fn pass(name: impl Into<String>, detail: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            pass: true,
            detail: detail.into(),
        }
    }

    /// 生成失败项；失败也保留在报告里，便于主控定位。
    pub fn fail(name: impl Into<String>, detail: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            pass: false,
            detail: detail.into(),
        }
    }
}

/// P01 自测报告。
#[derive(Clone, Debug, Serialize)]
pub struct Report {
    /// 运行模式（`self-test`）。
    pub mode: String,
    /// 实际 rustc 版本。
    pub rustc: String,
    /// 关键依赖版本，由 Cargo 环境或手动记录。
    pub dependency_versions: Vec<(String, String)>,
    /// 每项验证。
    pub checks: Vec<Check>,
    /// 事件时间线，失败时是主要证据。
    pub events: Vec<HostEvent>,
    /// 是否全部通过。
    pub pass: bool,
}

impl Report {
    /// 汇总检查项；只要有一项失败，整体失败，避免报告只显示最后的成功步骤。
    pub fn from_checks(
        mode: impl Into<String>,
        dependency_versions: Vec<(String, String)>,
        checks: Vec<Check>,
        events: Vec<HostEvent>,
    ) -> Self {
        let pass = checks.iter().all(|check| check.pass);
        Self {
            mode: mode.into(),
            rustc: rustc_version(),
            dependency_versions,
            checks,
            events,
            pass,
        }
    }
}

/// 把报告写到磁盘；写入或序列化失败都返回错误，调用方必须让进程非零退出。
///
/// 报告是验收证据，不能像调试输出一样“打印失败但退出 0”；先写目标文件，
/// 失败时把原因交给调用方，避免把上一次的旧报告误认为本次通过。
pub fn write_report(path: &Path, report: &Report) -> Result<()> {
    if let Some(parent) = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
    {
        std::fs::create_dir_all(parent)
            .with_context(|| format!("创建报告目录失败: {}", parent.display()))?;
    }
    let bytes = serde_json::to_vec_pretty(report).context("序列化 P01 报告失败")?;
    std::fs::write(path, bytes)
        .with_context(|| format!("写入 P01 报告失败: {}", path.display()))?;
    Ok(())
}

/// 读取当前编译器的版本字符串；不在运行时调用外部 rustc，报告的是实际构建产物。
fn rustc_version() -> String {
    option_env!("RUSTC_VERSION")
        .unwrap_or(env!("CARGO_PKG_RUST_VERSION"))
        .to_owned()
}
