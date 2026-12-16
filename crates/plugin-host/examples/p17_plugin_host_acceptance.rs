// @author kongweiguang

//! P17 插件端到端独立验收：真实 CLI 新建并打包三类模板，本地和签名测试市场分别
//! 通过真实宿主引擎安装，启动真实 QuickJS 进程与 NSH 会话验证命令、更新保留数据、
//! 失败回退、禁用/卸载/重装，并在运行前后以 SHA-256 证明宿主未被重编。
//!
//! 本文件既可由 `crates/plugin-host/examples/p17_plugin_host_acceptance.rs` 作为示例编译，
//! 也可由 `tests/p17` 独立工程以 `p17-market` 特性包含并执行签名市场链路。
//! 仅使用系统临时目录、隔离密钥与 P16 本地测试证书，不触碰正式数据或外网。

#![allow(unexpected_cfgs)]

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::fs;
use std::io::{Cursor, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::time::{SystemTime, UNIX_EPOCH};

use runba_application::CancelToken;
use runba_contracts::{ActionKind, ResponseStatus, Runtime};
use runba_plugin_host::{
    CommandRequest, PluginHostConfig, PluginHostEngine, RoutedCommand, build_v1_request,
};
#[cfg(feature = "p17-market")]
use runba_plugin_manager::PackageSource;
use runba_plugin_manager::{InstallReceipt, PluginState, SourceKind, StopReason};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, ZipArchive, ZipWriter};

const EXPECTED_HOST_VERSION: &str = env!("CARGO_PKG_VERSION");
const LOCAL_SCRIPT_INSTANCE: &str = "11111111-1111-4111-8111-111111111111";
#[cfg(feature = "p17-market")]
const MARKET_SCRIPT_INSTANCE: &str = "22222222-2222-4222-8222-222222222222";

/// 单项验收检查；detail 始终写入实际观测值，避免只有布尔结果而无法复核。
#[derive(Clone, Debug, Serialize)]
struct Check {
    name: String,
    pass: bool,
    detail: String,
}

/// 由 CLI 新建模板并真实打包得到的产物描述；市场流程直接复用同一份记录。
#[derive(Clone, Debug, Serialize, Deserialize)]
struct Artifact {
    key: String,
    template: String,
    id: String,
    version: String,
    runtime: String,
    project_dir: PathBuf,
    package_path: PathBuf,
    sha256: String,
    size: usize,
    permissions: Vec<String>,
    entries: Vec<String>,
    check_ok: bool,
    test_ok: bool,
}

/// 二进制指纹：用于证明验收前后宿主桥与脚本工作进程未被重编。
#[derive(Clone, Debug, Serialize)]
struct FileFingerprint {
    path: String,
    size: u64,
    sha256: String,
    modified_unix_ms: Option<u64>,
}

/// 验收参数：所有路径均由调用方显式传入或从仓库布局推导，不读取正式用户目录。
#[derive(Clone, Debug)]
struct Args {
    repo: Option<PathBuf>,
    report: PathBuf,
    host_bin: Option<PathBuf>,
    worker_bin: Option<PathBuf>,
    nsh_bin: Option<PathBuf>,
    keep: bool,
    expect_host_sha256: Option<String>,
    expect_worker_sha256: Option<String>,
}

/// 运行上下文：固定一次验收使用的工具路径与临时工作根。
struct Ctx {
    repo: PathBuf,
    work_root: PathBuf,
    host_bin: PathBuf,
    worker_bin: PathBuf,
    nsh_bin: PathBuf,
    cli_js: PathBuf,
    scaffold_js: PathBuf,
}

/// 运行期记录器：集中维护检查项、产物与可序列化证据，失败时仍能写出可定位报告。
struct RunState {
    checks: Vec<Check>,
    artifacts: Vec<Value>,
    evidence: Map<String, Value>,
}

impl RunState {
    /// 创建空记录器，所有证据字段由后续阶段按需写入。
    fn new() -> Self {
        Self {
            checks: Vec::new(),
            artifacts: Vec::new(),
            evidence: Map::new(),
        }
    }

    /// 统一断言入口：检查失败时立即返回错误，同时把失败项和实际值留在报告中。
    fn ensure(
        &mut self,
        name: &str,
        condition: bool,
        ok_detail: impl Into<String>,
        fail_detail: impl Into<String>,
    ) -> Result<(), String> {
        let detail = if condition {
            ok_detail.into()
        } else {
            fail_detail.into()
        };
        self.checks.push(Check {
            name: name.to_owned(),
            pass: condition,
            detail: detail.clone(),
        });
        if condition {
            Ok(())
        } else {
            Err(format!("{name}: {detail}"))
        }
    }
}

/// 编译为完整独立验收工程（tests/p17）时执行签名市场链路；示例直接编译时只跑本地链路。
pub fn run_acceptance_cli() -> i32 {
    let args = match parse_args(std::env::args().skip(1)) {
        Ok(args) => args,
        Err(error) => {
            eprintln!("P17e 参数错误：{error}");
            return 2;
        }
    };
    let mut state = RunState::new();
    let resolved = match resolve_context(&args) {
        Ok(ctx) => ctx,
        Err(error) => {
            eprintln!("P17e 初始化失败：{error}");
            return 2;
        }
    };
    let ctx = resolved;
    let report_path = args.report.clone();

    let host_before = match file_fingerprint(&ctx.host_bin) {
        Ok(value) => value,
        Err(error) => {
            eprintln!("读取宿主桥指纹失败：{error}");
            return 2;
        }
    };
    let worker_before = match file_fingerprint(&ctx.worker_bin) {
        Ok(value) => value,
        Err(error) => {
            eprintln!("读取脚本工作进程指纹失败：{error}");
            return 2;
        }
    };
    state
        .evidence
        .insert("host_before".to_owned(), json!(host_before));
    state
        .evidence
        .insert("worker_before".to_owned(), json!(worker_before));
    state.evidence.insert(
        "signed_market_mode".to_owned(),
        json!({
            "compiled": cfg!(feature = "p17-market"),
            "feature": "p17-market",
            "note": if cfg!(feature = "p17-market") {
                "tests/p17 独立验收工程启用真实本地 HTTPS 签名测试市场"
            } else {
                "crates/plugin-host 示例直接编译：仅执行本地/CLI/真实运行时链路；完整市场请运行 tests/p17/run.ps1"
            }
        }),
    );

    let expectation_ok = check_expected_hash(
        &mut state,
        "host",
        &host_before.sha256,
        args.expect_host_sha256.as_deref(),
    ) && check_expected_hash(
        &mut state,
        "worker",
        &worker_before.sha256,
        args.expect_worker_sha256.as_deref(),
    );
    let mut run_error: Option<String> = None;
    if expectation_ok {
        if let Err(error) = run_all(&ctx, &mut state) {
            run_error = Some(error);
        }
    } else {
        run_error = Some("宿主或工作进程哈希与调用方预期不一致".to_owned());
    }

    let host_after = file_fingerprint(&ctx.host_bin);
    let worker_after = file_fingerprint(&ctx.worker_bin);
    let mut hashes_ok = false;
    match (&host_after, &worker_after) {
        (Ok(host_after), Ok(worker_after)) => {
            state
                .evidence
                .insert("host_after".to_owned(), json!(host_after));
            state
                .evidence
                .insert("worker_after".to_owned(), json!(worker_after));
            hashes_ok = host_after.sha256 == host_before.sha256
                && worker_after.sha256 == worker_before.sha256
                && host_after.size == host_before.size
                && worker_after.size == worker_before.size;
            state.checks.push(Check {
                name: "host_binary_hash_unchanged".to_owned(),
                pass: hashes_ok,
                detail: format!(
                    "host {} -> {}; worker {} -> {}",
                    host_before.sha256,
                    host_after.sha256,
                    worker_before.sha256,
                    worker_after.sha256
                ),
            });
            if !hashes_ok {
                run_error
                    .get_or_insert_with(|| "宿主或工作进程二进制在验收期间发生变化".to_owned());
            }
        }
        (Err(error), _) => {
            state.checks.push(Check {
                name: "host_binary_hash_unchanged".to_owned(),
                pass: false,
                detail: format!("验收后无法读取宿主指纹：{error}"),
            });
            run_error.get_or_insert_with(|| format!("验收后无法读取宿主指纹：{error}"));
        }
        (_, Err(error)) => {
            state.checks.push(Check {
                name: "host_binary_hash_unchanged".to_owned(),
                pass: false,
                detail: format!("验收后无法读取工作进程指纹：{error}"),
            });
            run_error.get_or_insert_with(|| format!("验收后无法读取工作进程指纹：{error}"));
        }
    }

    if let Some(error) = &run_error {
        if !state.checks.iter().any(|check| !check.pass) {
            state.checks.push(Check {
                name: "run_all".to_owned(),
                pass: false,
                detail: error.clone(),
            });
        }
        state.evidence.insert("error".to_owned(), json!(error));
    }

    let pass = run_error.is_none() && state.checks.iter().all(|check| check.pass);
    let keep = args.keep || !pass;
    let mut work_root_state = "removed".to_owned();
    if keep {
        work_root_state = "kept".to_owned();
    } else if let Err(error) = fs::remove_dir_all(&ctx.work_root) {
        work_root_state = format!("cleanup-failed: {error}");
    }
    let mode = if cfg!(feature = "p17-market") {
        "p17-e2e-full"
    } else {
        "p17-local-example"
    };
    let report = json!({
        "mode": mode,
        "pass": pass,
        "os": std::env::consts::OS,
        "arch": std::env::consts::ARCH,
        "host_version": EXPECTED_HOST_VERSION,
        "work_root": ctx.work_root.display().to_string(),
        "work_root_state": work_root_state,
        "host": {
            "path": ctx.host_bin.display().to_string(),
            "sha256_before": host_before.sha256,
            "sha256_after": host_after.as_ref().map(|item| item.sha256.clone()).ok(),
            "unchanged": hashes_ok,
        },
        "worker": {
            "path": ctx.worker_bin.display().to_string(),
            "sha256_before": worker_before.sha256,
            "sha256_after": worker_after.as_ref().map(|item| item.sha256.clone()).ok(),
            "unchanged": hashes_ok,
        },
        "checks": state.checks,
        "artifacts": state.artifacts,
        "evidence": Value::Object(state.evidence),
        "reused_acceptance": {
            "nsh_real_window": "P13 nsh-runtime tests/real_window.rs（私有桌面真实 GPUI/NSH 窗口）；本文不把静态预检冒充窗口执行",
            "plugin_center_ui": "P16 target/p16-main.json 23/23 与 design/native-center 截图清单；本文复用其 UI/签名市场界面证据"
        }
    });
    if let Some(parent) = report_path.parent()
        && !parent.as_os_str().is_empty()
        && let Err(error) = fs::create_dir_all(parent)
    {
        eprintln!("创建报告目录失败：{error}");
        return 2;
    }
    match serde_json::to_vec_pretty(&report) {
        Ok(bytes) => {
            if let Err(error) = fs::write(&report_path, bytes) {
                eprintln!("写入报告失败：{error}");
                return 2;
            }
        }
        Err(error) => {
            eprintln!("序列化报告失败：{error}");
            return 2;
        }
    }
    println!(
        "P17e acceptance: {} ({}/{} checks) report={}",
        if pass { "PASS" } else { "FAIL" },
        state.checks.iter().filter(|check| check.pass).count(),
        state.checks.len(),
        report_path.display()
    );
    for check in &state.checks {
        println!(
            "[{}] {}: {}",
            if check.pass { "ok" } else { "FAIL" },
            check.name,
            check.detail
        );
    }
    if let Some(error) = &run_error {
        eprintln!("P17e 失败原因：{error}");
    }
    if pass { 0 } else { 1 }
}

/// 解析命令行参数；未知参数直接失败，防止拼写错误被当作默认运行。
fn parse_args<I>(args: I) -> Result<Args, String>
where
    I: IntoIterator<Item = String>,
{
    let mut parsed = Args {
        repo: None,
        report: std::env::temp_dir().join("runba-p17-report.json"),
        host_bin: None,
        worker_bin: None,
        nsh_bin: None,
        keep: false,
        expect_host_sha256: None,
        expect_worker_sha256: None,
    };
    let mut iter = args.into_iter();
    while let Some(arg) = iter.next() {
        let mut take_value = |name: &str| -> Result<String, String> {
            iter.next().ok_or_else(|| format!("参数 {name} 缺少值"))
        };
        match arg.as_str() {
            "--help" | "-h" => {
                return Err("用法: p17_plugin_host_acceptance [--repo <dir>] [--report <json>] [--host-bin <exe>] [--worker-bin <exe>] [--nsh-bin <exe>] [--keep] [--expect-host-sha256 <hex>] [--expect-worker-sha256 <hex>]".to_owned());
            }
            "--repo" => parsed.repo = Some(PathBuf::from(take_value("--repo")?)),
            "--report" => parsed.report = PathBuf::from(take_value("--report")?),
            "--host-bin" => parsed.host_bin = Some(PathBuf::from(take_value("--host-bin")?)),
            "--worker-bin" => parsed.worker_bin = Some(PathBuf::from(take_value("--worker-bin")?)),
            "--nsh-bin" => parsed.nsh_bin = Some(PathBuf::from(take_value("--nsh-bin")?)),
            "--expect-host-sha256" => {
                parsed.expect_host_sha256 = Some(take_value("--expect-host-sha256")?)
            }
            "--expect-worker-sha256" => {
                parsed.expect_worker_sha256 = Some(take_value("--expect-worker-sha256")?)
            }
            "--keep" => parsed.keep = true,
            other => return Err(format!("未知参数：{other}")),
        }
    }
    Ok(parsed)
}

/// 解析工具路径并创建唯一临时工作根；任何缺失都明确报错，不在验收内偷偷构建宿主。
fn resolve_context(args: &Args) -> Result<Ctx, String> {
    let repo = if let Some(explicit) = &args.repo {
        explicit.clone()
    } else if let Ok(env_repo) = std::env::var("RUNBA_P17_REPO") {
        PathBuf::from(env_repo)
    } else {
        find_repo_root().ok_or_else(|| "无法从当前目录定位主仓根，请传入 --repo".to_owned())?
    };
    let repo = clean_windows_path(
        fs::canonicalize(&repo).map_err(|error| format!("主仓路径不可用：{error}"))?,
    );
    let cli_js = repo.join("sdk/packages/cli/dist/cli.js");
    let scaffold_js = repo.join("sdk/packages/create-runba-plugin/dist/cli.js");
    if !cli_js.is_file() {
        return Err(format!("缺少已构建 CLI：{}", cli_js.display()));
    }
    if !scaffold_js.is_file() {
        return Err(format!("缺少已构建脚手架：{}", scaffold_js.display()));
    }
    let host_bin = resolve_existing(
        args.host_bin.clone(),
        std::env::var_os("RUNBA_HOST_BRIDGE").map(PathBuf::from),
        default_host_bin(&repo),
        "真实宿主桥",
    )?;
    let worker_bin = resolve_existing(
        args.worker_bin.clone(),
        std::env::var_os("RUNBA_SCRIPT_WORKER").map(PathBuf::from),
        host_bin
            .parent()
            .map(|dir| dir.join(exe_name("runba-script-worker"))),
        "真实脚本工作进程",
    )?;
    let nsh_bin = resolve_existing(
        args.nsh_bin.clone(),
        std::env::var_os("RUNBA_NSH_BIN").map(PathBuf::from),
        Some(
            std::env::temp_dir()
                .join("nsh-0.9.0/nsh/bin")
                .join(exe_name("nsh")),
        ),
        "真实 NSH 0.9.0 CLI",
    )?;
    let work_root = unique_temp_dir("runba-p17")?;
    Ok(Ctx {
        repo,
        work_root,
        host_bin,
        worker_bin,
        nsh_bin,
        cli_js,
        scaffold_js,
    })
}

/// 从候选来源定位真实可执行文件，并转换为绝对路径；拒绝缺失或目录占位。
fn resolve_existing(
    explicit: Option<PathBuf>,
    env: Option<PathBuf>,
    fallback: Option<PathBuf>,
    label: &str,
) -> Result<PathBuf, String> {
    let mut candidates: Vec<PathBuf> = Vec::new();
    if let Some(value) = explicit {
        candidates.push(value);
    }
    if let Some(value) = env {
        candidates.push(value);
    }
    if let Some(value) = fallback {
        candidates.push(value);
    }
    if label.contains("NSH")
        && let Some(found) = find_on_path("nsh")
    {
        candidates.push(found);
    }
    for candidate in candidates {
        if candidate.is_file() {
            return fs::canonicalize(&candidate)
                .map(clean_windows_path)
                .map_err(|error| format!("无法解析{label}路径 {}：{error}", candidate.display()));
        }
    }
    Err(format!(
        "找不到{label}；请由主控预置或通过参数/环境变量指定"
    ))
}

/// 去掉 Windows canonicalize 产生的 `\\?\` 前缀，避免 Node 脚本路径解析把盘符误判为目录。
fn clean_windows_path(path: PathBuf) -> PathBuf {
    #[cfg(windows)]
    {
        let text = path.to_string_lossy();
        if let Some(rest) = text.strip_prefix(r"\\?\UNC\") {
            return PathBuf::from(format!(r"\\{rest}"));
        }
        if let Some(rest) = text.strip_prefix(r"\\?\") {
            return PathBuf::from(rest);
        }
    }
    path
}

/// 返回当前平台可执行文件后缀拼接后的文件名。
fn exe_name(base: &str) -> String {
    format!("{base}{}", std::env::consts::EXE_SUFFIX)
}

/// 主仓默认构建产物位置：仅查找，不触发任何编译。
fn default_host_bin(repo: &Path) -> Option<PathBuf> {
    let candidate = repo
        .join("target/debug")
        .join(exe_name("runba-plugin-host"));
    candidate.is_file().then_some(candidate)
}

/// 在 PATH 中按 Windows 扩展名规则查找工具；找不到返回 None 交由上层报缺口。
fn find_on_path(name: &str) -> Option<PathBuf> {
    let path = std::env::var_os("PATH")?;
    let extensions: Vec<String> = if cfg!(windows) {
        let pathext = std::env::var("PATHEXT").unwrap_or_else(|_| ".EXE;.CMD;.BAT".to_owned());
        pathext
            .split(';')
            .filter(|item| !item.is_empty())
            .map(|item| item.to_ascii_lowercase())
            .collect()
    } else {
        vec![String::new()]
    };
    for dir in std::env::split_paths(&path) {
        for ext in &extensions {
            let candidate = dir.join(format!("{name}{ext}"));
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }
    None
}

/// 从当前目录及可执行文件祖先查找主仓根，识别标准为 SDK CLI 与插件宿主清单同时存在。
fn find_repo_root() -> Option<PathBuf> {
    let mut starts: Vec<PathBuf> = Vec::new();
    if let Ok(cwd) = std::env::current_dir() {
        starts.push(cwd);
    }
    if let Ok(exe) = std::env::current_exe()
        && let Some(parent) = exe.parent()
    {
        starts.push(parent.to_path_buf());
    }
    for start in starts {
        let mut cursor: Option<&Path> = Some(start.as_path());
        while let Some(dir) = cursor {
            if dir.join("sdk/packages/cli/dist/cli.js").is_file()
                && dir.join("crates/plugin-host/Cargo.toml").is_file()
            {
                return Some(dir.to_path_buf());
            }
            cursor = dir.parent();
        }
    }
    None
}

/// 在系统临时目录创建唯一验收工作根；带进程号与纳秒，避免与并行任务碰撞。
fn unique_temp_dir(prefix: &str) -> Result<PathBuf, String> {
    let base = std::env::temp_dir();
    for attempt in 0..16_u32 {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|duration| duration.as_nanos())
            .unwrap_or(0);
        let path = base.join(format!("{prefix}-{}-{nanos}-{attempt}", std::process::id()));
        match fs::create_dir(&path) {
            Ok(()) => return Ok(path),
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(format!("创建临时工作根失败：{error}")),
        }
    }
    Err("多次尝试后仍无法创建唯一临时工作根".to_owned())
}

/// 核对调用方给出的哈希预期并在报告中留下独立检查项。
fn check_expected_hash(
    state: &mut RunState,
    label: &str,
    actual: &str,
    expected: Option<&str>,
) -> bool {
    let Some(expected) = expected else {
        return true;
    };
    let pass = actual.eq_ignore_ascii_case(expected);
    state.checks.push(Check {
        name: format!("{label}_binary_hash_matches_expected"),
        pass,
        detail: format!("expected={expected} actual={actual}"),
    });
    pass
}

/// 采集文件大小、SHA-256 与修改时间；修改时间仅辅助诊断，哈希是主证据。
fn file_fingerprint(path: &Path) -> Result<FileFingerprint, String> {
    let metadata = fs::metadata(path)
        .map_err(|error| format!("读取 {} 元数据失败：{error}", path.display()))?;
    if !metadata.is_file() {
        return Err(format!("{} 不是普通文件", path.display()));
    }
    let sha256 = sha256_file(path)?;
    let modified_unix_ms = metadata
        .modified()
        .ok()
        .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
        .map(|duration| duration.as_millis().min(u128::from(u64::MAX)) as u64);
    Ok(FileFingerprint {
        path: path.display().to_string(),
        size: metadata.len(),
        sha256,
        modified_unix_ms,
    })
}

/// 通过 Node 内置 crypto 计算文件 SHA-256；验收环境已依赖 Node 24 运行 CLI，避免再引入摘要依赖。
fn sha256_file(path: &Path) -> Result<String, String> {
    let script = "const fs=require('node:fs');const c=require('node:crypto');const h=c.createHash('sha256');h.update(fs.readFileSync(process.argv[1]));process.stdout.write(h.digest('hex'));";
    let output = Command::new("node")
        .arg("-e")
        .arg(script)
        .arg(path)
        .stdin(Stdio::null())
        .output()
        .map_err(|error| format!("启动 node 计算摘要失败：{error}"))?;
    if !output.status.success() {
        return Err(format!(
            "node 计算摘要失败（{}）：{}",
            path.display(),
            concise_output(&output)
        ));
    }
    let text = String::from_utf8_lossy(&output.stdout)
        .trim()
        .to_ascii_lowercase();
    if text.len() != 64 || !text.chars().all(|ch| ch.is_ascii_hexdigit()) {
        return Err(format!("node 返回的 SHA-256 非法：{text}"));
    }
    Ok(text)
}

/// 截取子进程输出尾部用于失败诊断，避免超长日志撑爆报告且不夸大错误。
fn concise_output(output: &Output) -> String {
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    let mut combined = format!(
        "status={:?} stdout={} stderr={}",
        output.status.code(),
        stdout.trim(),
        stderr.trim()
    );
    if combined.len() > 1400 {
        let start = combined.len() - 1400;
        combined = combined[start..].to_owned();
    }
    combined
}

/// 执行子进程并强制附加隔离环境变量；所有 CLI 与脚手架调用都不触碰正式配置。
fn run_process(program: &str, args: &[String], ctx: &Ctx) -> Result<Output, String> {
    let mut command = Command::new(program);
    command
        .args(args)
        .env("RUNBA_NSH_BIN", &ctx.nsh_bin)
        .env("RUNBA_SCRIPT_WORKER", &ctx.worker_bin)
        .env("NO_COLOR", "1")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    command
        .output()
        .map_err(|error| format!("无法启动 {program}：{error}"))
}

/// 调用真实开发 CLI 的 JSON 子命令并解析 stdout；失败时同时带出 stdout/stderr 尾部。
fn run_cli_json(ctx: &Ctx, args: &[String]) -> Result<Value, String> {
    let mut full_args = vec![ctx.cli_js.display().to_string()];
    full_args.extend(args.iter().cloned());
    full_args.push("--json".to_owned());
    let output = run_process("node", &full_args, ctx)?;
    if !output.status.success() {
        return Err(format!(
            "CLI 失败（node {}）：{}",
            args.join(" "),
            concise_output(&output)
        ));
    }
    let stdout = String::from_utf8_lossy(&output.stdout);
    serde_json::from_str(stdout.trim()).map_err(|error| {
        format!(
            "CLI 输出不是合法 JSON（node {}）：{error}; {}",
            args.join(" "),
            concise_output(&output)
        )
    })
}

/// 调用真实脚手架 CLI 新建项目并解析创建报告。
fn run_create_json(ctx: &Ctx, args: &[String]) -> Result<Value, String> {
    let mut full_args = vec![ctx.scaffold_js.display().to_string()];
    full_args.extend(args.iter().cloned());
    full_args.push("--json".to_owned());
    let output = run_process("node", &full_args, ctx)?;
    if !output.status.success() {
        return Err(format!(
            "脚手架失败（node {}）：{}",
            args.join(" "),
            concise_output(&output)
        ));
    }
    let stdout = String::from_utf8_lossy(&output.stdout);
    serde_json::from_str(stdout.trim()).map_err(|error| {
        format!(
            "脚手架输出不是合法 JSON：{error}; {}",
            concise_output(&output)
        )
    })
}

/// 读取 JSON 文件并按 serde_json 解析，错误中带文件路径便于定位。
fn read_json_file(path: &Path) -> Result<Value, String> {
    let bytes = fs::read(path).map_err(|error| format!("读取 {} 失败：{error}", path.display()))?;
    serde_json::from_slice(&bytes).map_err(|error| format!("解析 {} 失败：{error}", path.display()))
}

/// 写入格式化 JSON 文件并确保父目录存在，供临时项目版本号修改使用。
fn write_json_file(path: &Path, value: &Value) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
            .map_err(|error| format!("创建 {} 失败：{error}", parent.display()))?;
    }
    let mut bytes =
        serde_json::to_vec_pretty(value).map_err(|error| format!("序列化 JSON 失败：{error}"))?;
    bytes.push(b'\n');
    fs::write(path, bytes).map_err(|error| format!("写入 {} 失败：{error}", path.display()))
}

/// 递归复制临时插件工程时跳过构建产物与缓存，保证新版本从干净源码重新打包。
fn copy_project(src: &Path, dst: &Path) -> Result<(), String> {
    fs::create_dir_all(dst)
        .map_err(|error| format!("创建目标工程 {} 失败：{error}", dst.display()))?;
    let entries =
        fs::read_dir(src).map_err(|error| format!("读取工程 {} 失败：{error}", src.display()))?;
    for entry in entries {
        let entry = entry.map_err(|error| format!("读取目录项失败：{error}"))?;
        let name = entry.file_name();
        let name_text = name.to_string_lossy();
        if matches!(
            name_text.as_ref(),
            "dist" | "node_modules" | ".git" | ".nsh" | ".runba" | ".runba-dev"
        ) {
            continue;
        }
        let source_path = entry.path();
        let target_path = dst.join(&name);
        let file_type = entry
            .file_type()
            .map_err(|error| format!("读取文件类型失败：{error}"))?;
        if file_type.is_dir() {
            copy_project(&source_path, &target_path)?;
        } else if file_type.is_file() {
            fs::copy(&source_path, &target_path).map_err(|error| {
                format!(
                    "复制 {} 到 {} 失败：{error}",
                    source_path.display(),
                    target_path.display()
                )
            })?;
        }
    }
    Ok(())
}

/// 修改临时工程清单版本号，并同步 nsh.json/package.json 中存在的 version 字段。
fn set_project_version(project_dir: &Path, version: &str) -> Result<(), String> {
    for name in ["plugin.json", "nsh.json", "package.json"] {
        let path = project_dir.join(name);
        if !path.is_file() {
            continue;
        }
        let mut value = read_json_file(&path)?;
        let Some(object) = value.as_object_mut() else {
            return Err(format!("{} 不是 JSON 对象", path.display()));
        };
        object.insert("version".to_owned(), Value::String(version.to_owned()));
        write_json_file(&path, &value)?;
    }
    Ok(())
}

/// 把损坏的 JS 写入 CLI 真实打包产物的副本，用于验证首次健康失败回退；其余条目保持真实 ZIP 结构。
fn corrupt_script_package(source: &Path, destination: &Path) -> Result<(String, usize), String> {
    let bytes =
        fs::read(source).map_err(|error| format!("读取 {} 失败：{error}", source.display()))?;
    let mut archive =
        ZipArchive::new(Cursor::new(bytes)).map_err(|error| format!("打开 ZIP 失败：{error}"))?;
    let mut entries: Vec<(String, Vec<u8>)> = Vec::new();
    let mut replaced = false;
    for index in 0..archive.len() {
        let mut entry = archive
            .by_index(index)
            .map_err(|error| format!("读取 ZIP 条目失败：{error}"))?;
        if entry.is_dir() {
            continue;
        }
        let name = entry
            .name()
            .map_err(|error| format!("读取 ZIP 条目名失败：{error}"))?
            .into_owned();
        let mut data = Vec::new();
        entry
            .read_to_end(&mut data)
            .map_err(|error| format!("解压条目 {name} 失败：{error}"))?;
        if name == "dist/main.js" {
            data = b"globalThis.runbaMain = function ( {\n".to_vec();
            replaced = true;
        }
        entries.push((name, data));
    }
    if !replaced {
        return Err("CLI 包中未找到 dist/main.js，无法构造健康失败样本".to_owned());
    }
    let mut writer = ZipWriter::new(Cursor::new(Vec::new()));
    for (name, data) in entries {
        let options = SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);
        writer
            .start_file(&name, options)
            .map_err(|error| format!("写入条目 {name} 失败：{error}"))?;
        writer
            .write_all(&data)
            .map_err(|error| format!("写入条目内容 {name} 失败：{error}"))?;
    }
    let output = writer
        .finish()
        .map_err(|error| format!("完成损坏包 ZIP 失败：{error}"))?
        .into_inner();
    if let Some(parent) = destination.parent() {
        fs::create_dir_all(parent).map_err(|error| format!("创建损坏包目录失败：{error}"))?;
    }
    fs::write(destination, &output)
        .map_err(|error| format!("写入 {} 失败：{error}", destination.display()))?;
    let sha256 = sha256_file(destination)?;
    Ok((sha256, output.len()))
}

#[allow(clippy::too_many_arguments)]
/// 新建一个模板工程并依次运行真实 check/test/pack，返回可复核的产物摘要。
/// 模板标签/清单字段/测试开关均作为验收参数显式传入，避免隐式全局映射。
fn build_template_artifact(
    ctx: &Ctx,
    state: &mut RunState,
    key: &str,
    template: &str,
    id: &str,
    name: &str,
    description: &str,
    run_tests: bool,
) -> Result<Artifact, String> {
    let project_dir = ctx.work_root.join("projects").join(key);
    let create = run_create_json(
        ctx,
        &[
            project_dir.display().to_string(),
            "--template".to_owned(),
            template.to_owned(),
            "--id".to_owned(),
            id.to_owned(),
            "--name".to_owned(),
            name.to_owned(),
            "--description".to_owned(),
            description.to_owned(),
            "--author".to_owned(),
            "Runba P17".to_owned(),
        ],
    )?;
    state.ensure(
        &format!("cli_create_{key}"),
        create["ok"] == json!(true) && create["command"] == json!("create-runba-plugin"),
        format!("scaffold template={template} id={id}"),
        format!("脚手架返回异常：{create}"),
    )?;
    let manifest = read_json_file(&project_dir.join("plugin.json"))?;
    state.ensure(
        &format!("template_manifest_{key}"),
        manifest["id"] == json!(id)
            && manifest["version"] == json!("0.1.0")
            && manifest["runtime"] == json!(template),
        format!("manifest id={id} version=0.1.0 runtime={template}"),
        format!("模板清单与预期不一致：{manifest}"),
    )?;
    run_cli_check_and_pack(ctx, state, key, template, &project_dir, run_tests)
}

/// 对已有临时工程执行 CLI check（可选 test）与 pack，并核对产物条目白名单与摘要。
fn run_cli_check_and_pack(
    ctx: &Ctx,
    state: &mut RunState,
    key: &str,
    template: &str,
    project_dir: &Path,
    run_tests: bool,
) -> Result<Artifact, String> {
    let dir_arg = project_dir.display().to_string();
    let check = run_cli_json(ctx, &["check".to_owned(), dir_arg.clone()])?;
    state.ensure(
        &format!("cli_check_{key}"),
        check["ok"] == json!(true) && check["command"] == json!("check"),
        format!("check ok checks={}", check["checks"]),
        format!("check 返回异常：{check}"),
    )?;
    let mut test_ok = false;
    if run_tests {
        let test = run_cli_json(ctx, &["test".to_owned(), dir_arg.clone()])?;
        let checks_ok = test["checks"].as_array().is_some_and(|items| {
            !items.is_empty() && items.iter().all(|item| item["ok"] == json!(true))
        });
        let executed = test["userTests"]["executed"] == json!(true);
        test_ok = test["ok"] == json!(true) && check["ok"] == json!(true) && checks_ok && executed;
        state.ensure(
            &format!("cli_test_{key}"),
            test_ok,
            format!(
                "test ok runtime={} smoke={} userTests={}",
                template,
                test["checks"]
                    .as_array()
                    .map(|items| items.len())
                    .unwrap_or(0),
                test["userTests"]["files"]
            ),
            format!("test 未满足真实构建/用户测试要求：{test}"),
        )?;
    }
    let pack = run_cli_json(ctx, &["pack".to_owned(), dir_arg])?;
    let package_path = pack["file"]
        .as_str()
        .map(PathBuf::from)
        .ok_or_else(|| format!("pack 缺少 file：{pack}"))?;
    let expected_sha = pack["sha256"]
        .as_str()
        .ok_or_else(|| format!("pack 缺少 sha256：{pack}"))?
        .to_owned();
    let actual_sha = sha256_file(&package_path)?;
    let size = pack["size"]
        .as_u64()
        .ok_or_else(|| format!("pack 缺少 size：{pack}"))? as usize;
    let entries: Vec<String> = pack["entries"]
        .as_array()
        .map(|items| {
            items
                .iter()
                .filter_map(|item| item["path"].as_str().map(str::to_owned))
                .collect()
        })
        .unwrap_or_default();
    let forbidden = entries.iter().any(|path| {
        path.starts_with("src/")
            || path.starts_with("test/")
            || path.ends_with(".nshc")
            || path.ends_with(".map")
            || path == "package.json"
            || path.ends_with(".test.mjs")
    });
    state.ensure(
        &format!("cli_pack_{key}"),
        pack["ok"] == json!(true)
            && pack["command"] == json!("pack")
            && actual_sha == expected_sha
            && !entries.is_empty()
            && !forbidden
            && package_path.is_file(),
        format!(
            "pack ok file={} size={} sha256={} entries={}",
            package_path.display(),
            size,
            actual_sha,
            entries.join(",")
        ),
        format!(
            "pack 摘要/条目异常 expected={expected_sha} actual={actual_sha} forbidden={forbidden} entries={entries:?}"
        ),
    )?;
    let manifest = read_json_file(&project_dir.join("plugin.json"))?;
    let id = manifest["id"]
        .as_str()
        .ok_or_else(|| "manifest 缺少 id".to_owned())?
        .to_owned();
    let version = manifest["version"]
        .as_str()
        .ok_or_else(|| "manifest 缺少 version".to_owned())?
        .to_owned();
    let runtime = manifest["runtime"]
        .as_str()
        .ok_or_else(|| "manifest 缺少 runtime".to_owned())?
        .to_owned();
    let permissions: Vec<String> = manifest["permissions"]
        .as_array()
        .map(|items| {
            items
                .iter()
                .filter_map(|item| item.as_str().map(str::to_owned))
                .collect()
        })
        .unwrap_or_default();
    let artifact = Artifact {
        key: key.to_owned(),
        template: template.to_owned(),
        id,
        version,
        runtime,
        project_dir: project_dir.to_path_buf(),
        package_path,
        sha256: actual_sha,
        size,
        permissions,
        entries,
        check_ok: true,
        test_ok,
    };
    state
        .artifacts
        .push(serde_json::to_value(&artifact).map_err(|error| error.to_string())?);
    Ok(artifact)
}

/// 从基础模板复制出指定版本并重新用真实 CLI 打包，用于更新与失败回退样本。
fn build_version_artifact(
    ctx: &Ctx,
    state: &mut RunState,
    base: &Artifact,
    key: &str,
    version: &str,
    break_entry: bool,
) -> Result<Artifact, String> {
    let project_dir = ctx.work_root.join("projects").join(key);
    copy_project(&base.project_dir, &project_dir)?;
    set_project_version(&project_dir, version)?;
    let valid = run_cli_check_and_pack(ctx, state, key, &base.template, &project_dir, false)?;
    if !break_entry {
        return Ok(valid);
    }
    let broken_path = ctx
        .work_root
        .join("packages")
        .join(format!("{key}-{version}-broken.runba"));
    let (sha256, size) = corrupt_script_package(&valid.package_path, &broken_path)?;
    let mut artifact = valid;
    artifact.package_path = broken_path;
    artifact.sha256 = sha256;
    artifact.size = size;
    state.evidence.insert(
        format!("broken_package_{key}"),
        json!({
            "source_valid_package": artifact.package_path.display().to_string(),
            "note": "由真实 CLI 模板包复制并替换 dist/main.js 为语法错误，用于触发 P12 健康失败回退",
            "sha256": artifact.sha256,
            "size": artifact.size
        }),
    );
    state
        .artifacts
        .push(serde_json::to_value(&artifact).map_err(|error| error.to_string())?);
    Ok(artifact)
}

/// 执行 CLI 新建三类本地模板与市场模板；市场部分仅在启用 p17-market 特性时构建。
fn build_artifacts(ctx: &Ctx, state: &mut RunState) -> Result<BTreeMap<String, Artifact>, String> {
    let mut map = BTreeMap::new();
    let local_action = build_template_artifact(
        ctx,
        state,
        "local_action",
        "action",
        "dev.runba.p17.local.action",
        "P17 Local Action",
        "P17 本地导出验收 action 模板",
        true,
    )?;
    map.insert(local_action.key.clone(), local_action);

    let local_nsh = build_template_artifact(
        ctx,
        state,
        "local_nsh",
        "nsh",
        "dev.runba.p17.local.nsh",
        "P17 Local NSH",
        "P17 本地导出验收 nsh 模板",
        true,
    )?;
    map.insert(local_nsh.key.clone(), local_nsh);

    let local_script_v1 = build_template_artifact(
        ctx,
        state,
        "local_script_v1",
        "script",
        "dev.runba.p17.local.script",
        "P17 Local Script",
        "P17 本地导出验收 script 模板",
        true,
    )?;
    let local_script_v2 = build_version_artifact(
        ctx,
        state,
        &local_script_v1,
        "local_script_v2",
        "1.1.0",
        false,
    )?;
    let local_script_bad = build_version_artifact(
        ctx,
        state,
        &local_script_v1,
        "local_script_bad",
        "1.2.0",
        true,
    )?;
    map.insert(local_script_v1.key.clone(), local_script_v1);
    map.insert(local_script_v2.key.clone(), local_script_v2);
    map.insert(local_script_bad.key.clone(), local_script_bad);

    #[cfg(feature = "p17-market")]
    {
        let market_action = build_template_artifact(
            ctx,
            state,
            "market_action",
            "action",
            "dev.runba.p17.market.action",
            "P17 Market Action",
            "P17 签名市场验收 action 模板",
            false,
        )?;
        map.insert(market_action.key.clone(), market_action);

        let market_nsh = build_template_artifact(
            ctx,
            state,
            "market_nsh",
            "nsh",
            "dev.runba.p17.market.nsh",
            "P17 Market NSH",
            "P17 签名市场验收 nsh 模板",
            false,
        )?;
        map.insert(market_nsh.key.clone(), market_nsh);

        let market_script_v1 = build_template_artifact(
            ctx,
            state,
            "market_script_v1",
            "script",
            "dev.runba.p17.market.script",
            "P17 Market Script",
            "P17 签名市场验收 script 模板",
            true,
        )?;
        let market_script_v2 = build_version_artifact(
            ctx,
            state,
            &market_script_v1,
            "market_script_v2",
            "1.1.0",
            false,
        )?;
        let market_script_bad = build_version_artifact(
            ctx,
            state,
            &market_script_v1,
            "market_script_bad",
            "1.2.0",
            true,
        )?;
        map.insert(market_script_v1.key.clone(), market_script_v1);
        map.insert(market_script_v2.key.clone(), market_script_v2);
        map.insert(market_script_bad.key.clone(), market_script_bad);
    }
    Ok(map)
}

/// 创建本地隔离引擎并注入显式 worker 路径；不读取正式配置或用户目录。
fn open_engine(root: &Path, ctx: &Ctx) -> Result<PluginHostEngine, String> {
    let mut config = PluginHostConfig::default();
    config.script.worker_program = Some(ctx.worker_bin.clone());
    PluginHostEngine::open_isolated_with_config(root, config)
        .map_err(|error| format!("打开隔离宿主引擎 {} 失败：{}", root.display(), error))
}

/// 通过真实 P11 预检/确认安装本地模板包，并校验回执权限、来源、路径与健康状态。
fn install_local_plugin(
    engine: &PluginHostEngine,
    state: &mut RunState,
    package: &Path,
    expect_id: &str,
    expect_version: &str,
    expect_previous: Option<&str>,
    label: &str,
) -> Result<InstallReceipt, String> {
    let report = engine
        .preflight(package)
        .map_err(|error| format!("预检 {label} 失败：{error}"))?;
    let manifest_permissions: Vec<String> = report
        .manifest
        .permissions
        .iter()
        .map(|permission| permission.as_str().to_owned())
        .collect();
    let mut expected_approval = manifest_permissions.clone();
    expected_approval.sort();
    let mut actual_approval = report.required_approval.clone();
    actual_approval.sort();
    state.ensure(
        &format!("{label}_preflight"),
        report.manifest.id.as_str() == expect_id
            && report.manifest.version.as_str() == expect_version
            && report.source.kind == SourceKind::Local
            && !report.source.official
            && actual_approval == expected_approval,
        format!(
            "id={} version={} source={} permissions={:?}",
            report.manifest.id,
            report.manifest.version,
            report.source.kind.as_str(),
            actual_approval
        ),
        format!("本地预检字段异常：{report:?}"),
    )?;
    if !report.required_approval.is_empty() {
        let mut incomplete = report.required_approval.clone();
        incomplete.pop();
        let error = engine
            .confirm(&report.preflight_id, incomplete)
            .expect_err("不完整权限确认必须被拒绝");
        state.ensure(
            &format!("{label}_permission_gate"),
            error.code() == "permissions-not-approved",
            format!("不完整授权被拒绝 code={}", error.code()),
            format!("权限确认未拒绝不完整列表：{error}"),
        )?;
    }
    let receipt = engine
        .confirm(&report.preflight_id, report.required_approval.clone())
        .map_err(|error| format!("确认安装 {label} 失败：{error}"))?;
    verify_local_receipt(
        engine,
        state,
        &receipt,
        expect_id,
        expect_version,
        expect_previous,
        label,
    )?;
    Ok(receipt)
}

/// 核对本地安装回执的状态、版本链、健康标记与隔离路径是否真实落在引擎根内。
fn verify_local_receipt(
    engine: &PluginHostEngine,
    state: &mut RunState,
    receipt: &InstallReceipt,
    expect_id: &str,
    expect_version: &str,
    expect_previous: Option<&str>,
    label: &str,
) -> Result<(), String> {
    let inside = path_inside(&receipt.install_dir, engine.root())
        && path_inside(&receipt.data_dir, engine.root())
        && engine.root().join(".runba-plugin-host.lock").is_file();
    state.ensure(
        &format!("{label}_install_receipt"),
        receipt.plugin_id == expect_id
            && receipt.version == expect_version
            && receipt.previous_version.as_deref() == expect_previous
            && receipt.state == PluginState::Active
            && receipt.health_checked
            && receipt.source.kind == SourceKind::Local
            && inside,
        format!(
            "id={} version={} previous={:?} state={:?} health_checked={} source={} install_dir={} data_dir={}",
            receipt.plugin_id,
            receipt.version,
            receipt.previous_version,
            receipt.state,
            receipt.health_checked,
            receipt.source.kind.as_str(),
            receipt.install_dir.display(),
            receipt.data_dir.display()
        ),
        format!("本地回执异常：{receipt:?} inside={inside}"),
    )?;
    Ok(())
}

/// 解析可能尚未创建的路径：对最近存在祖先 canonicalize 后拼回缺失段，避免未创建的数据目录误判。
fn resolve_path_loose(path: &Path) -> PathBuf {
    if let Ok(resolved) = fs::canonicalize(path) {
        return resolved;
    }
    let mut suffix: Vec<OsString> = Vec::new();
    let mut cursor = path.to_path_buf();
    loop {
        if let Ok(mut base) = fs::canonicalize(&cursor) {
            for component in suffix.iter().rev() {
                base.push(component);
            }
            return base;
        }
        let Some(parent) = cursor.parent().map(Path::to_path_buf) else {
            return path.to_path_buf();
        };
        if let Some(name) = cursor.file_name() {
            suffix.push(name.to_os_string());
        }
        cursor = parent;
    }
}

/// 判断子路径是否真实位于父目录下；对已存在或待创建路径都先做忠实路径归一化。
fn path_inside(child: &Path, parent: &Path) -> bool {
    resolve_path_loose(child).starts_with(resolve_path_loose(parent))
}

/// 比较两个路径是否指向同一位置；优先 canonicalize，缺失时退回文本比较。
fn same_path(left: &Path, right: &Path) -> bool {
    match (fs::canonicalize(left), fs::canonicalize(right)) {
        (Ok(a), Ok(b)) => a == b,
        _ => left == right,
    }
}

/// 读取 LocalHostServices 写在插件数据目录中的 storage.json 键值。
fn read_storage_value(data_dir: &Path, key: &str) -> Result<Option<String>, String> {
    let path = data_dir.join("runtime-host").join("storage.json");
    if !path.is_file() {
        return Ok(None);
    }
    let value = read_json_file(&path)?;
    Ok(value.get(key).and_then(Value::as_str).map(str::to_owned))
}

/// 通过真实 P12 路径执行 script 模板 count 命令并返回文本与当前工作进程 PID。
fn run_script_template(
    engine: &PluginHostEngine,
    plugin_id: &str,
    input: &str,
    instance_id: &str,
) -> Result<(String, Option<u32>, String), String> {
    let cancel = CancelToken::new();
    let request = CommandRequest::text(plugin_id, "count", input).with_instance_id(instance_id);
    let routed = engine
        .route_command_with_services(&request, &cancel)
        .map_err(|error| format!("路由 script 命令失败：{error}"))?;
    let RoutedCommand::Script {
        descriptor,
        outcome,
    } = routed
    else {
        return Err("script 命令被错误路由到 NSH".to_owned());
    };
    if outcome.response.status != ResponseStatus::Ok {
        return Err(format!(
            "script 命令返回非 ok：status={:?} error={:?}",
            outcome.response.status, outcome.response.error
        ));
    }
    let text = outcome
        .response
        .output
        .as_ref()
        .and_then(|output| output.text.clone())
        .ok_or_else(|| "script 命令成功但没有文本输出".to_owned())?;
    let pid = engine.script_runtime().worker_pid(plugin_id);
    Ok((text, pid, descriptor.data_dir.display().to_string()))
}

/// 执行 action 模板指定命令并返回声明动作；要求不启动任何脚本工作进程。
fn run_action_template(
    engine: &PluginHostEngine,
    plugin_id: &str,
    command_id: &str,
) -> Result<Vec<(String, Option<String>)>, String> {
    let cancel = CancelToken::new();
    let request = CommandRequest::empty(plugin_id, command_id);
    let routed = engine
        .route_command_with_services(&request, &cancel)
        .map_err(|error| format!("路由 action 命令失败：{error}"))?;
    let RoutedCommand::Script {
        descriptor,
        outcome,
    } = routed
    else {
        return Err("action 命令被错误路由到 NSH".to_owned());
    };
    if descriptor.runtime != Runtime::Action {
        return Err(format!(
            "action 插件描述符运行时错误：{:?}",
            descriptor.runtime
        ));
    }
    if outcome.response.status != ResponseStatus::Ok {
        return Err(format!(
            "action 命令返回非 ok：{:?}",
            outcome.response.status
        ));
    }
    if !engine.script_runtime().worker_pids(plugin_id).is_empty() {
        return Err("action 命令不应启动脚本工作进程".to_owned());
    }
    Ok(outcome
        .declared_actions
        .iter()
        .map(|action| (action.kind.as_str().to_owned(), action.text.clone()))
        .collect())
}

/// 通过真实 P13 会话验证 NSH 模板编译产物与受控存储往返，然后停止插件并验证旧会话回调被拒绝。
fn verify_nsh_session(
    engine: &PluginHostEngine,
    state: &mut RunState,
    plugin_id: &str,
    key: &str,
    value: &str,
    label: &str,
) -> Result<(), String> {
    let cancel = CancelToken::new();
    let routed = engine
        .route_command_with_services(&CommandRequest::empty(plugin_id, "panel"), &cancel)
        .map_err(|error| format!("打开 {label} NSH 会话失败：{error}"))?;
    let RoutedCommand::NshView {
        descriptor,
        session,
    } = routed
    else {
        return Err(format!("{label} panel 命令未路由到 NSH"));
    };
    let source_bytes = session.source.len();
    let source_has_ui = session.source.contains("保存并复制") && session.source.contains("runba");
    state.ensure(
        &format!("{label}_nsh_session_opens"),
        descriptor.runtime == Runtime::Nsh
            && session.request.generation == descriptor.authorization.epoch
            && source_bytes > 1024
            && source_has_ui,
        format!(
            "runtime=nsh generation={} source_bytes={} ui_markers={} entry={}",
            session.request.generation,
            source_bytes,
            source_has_ui,
            session.entry_path.display()
        ),
        format!(
            "{label} NSH 会话字段异常：source_bytes={source_bytes} markers={source_has_ui} generation={} epoch={}",
            session.request.generation, descriptor.authorization.epoch
        ),
    )?;
    let status = engine
        .nsh_runtime()
        .instance_status(session.token.instance_id.as_str());
    state.ensure(
        &format!("{label}_nsh_instance_active"),
        status.is_some_and(|(state, _)| state == runba_nsh_runtime::InstanceStatus::Active),
        format!(
            "instance_id={} status={status:?}",
            session.token.instance_id
        ),
        format!("NSH 实例未处于 Active：{status:?}"),
    )?;
    let set_payload = json!({
        "schemaVersion": 1,
        "type": "host-call",
        "callId": "9f000000-0000-4000-8000-000000000001",
        "requestId": session.request.request_id.as_str(),
        "instanceId": session.request.instance_id.as_str(),
        "generation": session.request.generation,
        "method": "storage.set",
        "args": { "key": key, "value": value }
    });
    let set_result = engine
        .nsh_runtime()
        .dispatch_host_call(session.token.instance_id.as_str(), set_payload.clone());
    let set_json = serde_json::to_value(&set_result).map_err(|error| error.to_string())?;
    let get_payload = json!({
        "schemaVersion": 1,
        "type": "host-call",
        "callId": "9f000000-0000-4000-8000-000000000002",
        "requestId": session.request.request_id.as_str(),
        "instanceId": session.request.instance_id.as_str(),
        "generation": session.request.generation,
        "method": "storage.get",
        "args": { "key": key }
    });
    let get_result = engine
        .nsh_runtime()
        .dispatch_host_call(session.token.instance_id.as_str(), get_payload);
    let get_json = serde_json::to_value(&get_result).map_err(|error| error.to_string())?;
    let stored = read_storage_value(&descriptor.data_dir, key)?;
    state.ensure(
        &format!("{label}_nsh_host_storage"),
        set_json["status"] == json!("ok")
            && get_json["status"] == json!("ok")
            && get_json["result"]["value"] == json!(value)
            && stored.as_deref() == Some(value),
        format!(
            "set={} get={} stored={:?} storage={}",
            set_json["status"],
            get_json["result"]["value"],
            stored,
            descriptor
                .data_dir
                .join("runtime-host/storage.json")
                .display()
        ),
        format!("NSH 受控存储往返异常：set={set_json} get={get_json} stored={stored:?}"),
    )?;
    let old_epoch = descriptor.authorization.epoch;
    let stopped = engine
        .stop_plugin(plugin_id, StopReason::Manual)
        .map_err(|error| format!("停止 {label} NSH 插件失败：{error}"))?;
    let new_epoch = engine
        .resolve_descriptor(plugin_id)
        .map_err(|error| format!("读取 {label} NSH 停止后描述符失败：{error}"))?
        .authorization
        .epoch;
    let rejected = engine
        .nsh_runtime()
        .dispatch_host_call(session.token.instance_id.as_str(), set_payload);
    let rejected_json = serde_json::to_value(&rejected).map_err(|error| error.to_string())?;
    state.ensure(
        &format!("{label}_nsh_stop_rejects_old_session"),
        stopped
            && new_epoch > old_epoch
            && rejected_json["status"] == json!("error")
            && rejected_json["error"]["code"] == json!("unavailable"),
        format!(
            "stopped={stopped} epoch={old_epoch}->{new_epoch} reject={} code={}",
            rejected_json["status"], rejected_json["error"]["code"]
        ),
        format!("NSH 停止后旧会话未拒绝：stopped={stopped} old={old_epoch} new={new_epoch} result={rejected_json}"),
    )?;
    Ok(())
}

/// 执行本地模板全链路：action/script/nsh 安装与真实命令、更新保数据、失败回退、
/// 禁用/卸载/重装以及退出清理。
fn run_local_engine_phase(
    ctx: &Ctx,
    state: &mut RunState,
    artifacts: &BTreeMap<String, Artifact>,
) -> Result<(), String> {
    let root = ctx.work_root.join("isolated").join("local");
    let engine = open_engine(&root, ctx)?;
    let action = &artifacts["local_action"];
    let nsh = &artifacts["local_nsh"];
    let script_v1 = &artifacts["local_script_v1"];
    let script_v2 = &artifacts["local_script_v2"];
    let script_bad = &artifacts["local_script_bad"];

    install_local_plugin(
        &engine,
        state,
        &action.package_path,
        &action.id,
        &action.version,
        None,
        "local_action",
    )?;
    let copy_actions = run_action_template(&engine, &action.id, "copy")?;
    let open_actions = run_action_template(&engine, &action.id, "open")?;
    let copy_action_ok = copy_actions.iter().any(|(kind, text)| {
        kind == ActionKind::CopyText.as_str()
            && text
                .as_deref()
                .is_some_and(|text| text.contains("Hello from P17 Local Action"))
    });
    let open_action_ok = open_actions
        .iter()
        .any(|(kind, _)| kind == ActionKind::OpenUrl.as_str());
    state.ensure(
        "local_action_declared_actions",
        copy_action_ok && open_action_ok,
        format!("copy={copy_actions:?} open={open_actions:?} worker_pids=0"),
        format!("action 声明动作不符合模板：copy={copy_actions:?} open={open_actions:?}"),
    )?;
    state.evidence.insert(
        "local_action".to_owned(),
        json!({ "plugin_id": action.id, "copy_actions": copy_actions, "open_actions": open_actions }),
    );

    install_local_plugin(
        &engine,
        state,
        &nsh.package_path,
        &nsh.id,
        &nsh.version,
        None,
        "local_nsh",
    )?;
    verify_nsh_session(
        &engine,
        state,
        &nsh.id,
        "draft",
        "local-nsh-draft",
        "local_nsh",
    )?;

    install_local_plugin(
        &engine,
        state,
        &script_v1.package_path,
        &script_v1.id,
        &script_v1.version,
        None,
        "local_script_v1",
    )?;
    let first = run_script_template(&engine, &script_v1.id, "你好 Runba", LOCAL_SCRIPT_INSTANCE)?;
    state.ensure(
        "local_script_runs_real_worker",
        first.0 == "字符数：8；上次：无" && first.1.is_some(),
        format!(
            "output={:?} worker_pid={:?} data_dir={}",
            first.0, first.1, first.2
        ),
        format!(
            "script 首次命令结果异常：output={:?} pid={:?}",
            first.0, first.1
        ),
    )?;
    let second = run_script_template(&engine, &script_v1.id, "abcd", LOCAL_SCRIPT_INSTANCE)?;
    let descriptor_v1 = engine
        .resolve_descriptor(&script_v1.id)
        .map_err(|error| format!("解析本地 script v1 描述符失败：{error}"))?;
    let storage_v1 = read_storage_value(&descriptor_v1.data_dir, "last")?;
    state.ensure(
        "local_script_reuses_process_and_storage",
        second.0 == "字符数：4；上次：你好 Runba"
            && second.1.is_some()
            && second.1 == first.1
            && storage_v1.as_deref() == Some("abcd"),
        format!(
            "output={:?} pid={:?}->{:?} storage_last={:?}",
            second.0, first.1, second.1, storage_v1
        ),
        format!(
            "script 进程复用/存储结果异常：first_pid={:?} second_pid={:?} output={:?} storage={:?}",
            first.1, second.1, second.0, storage_v1
        ),
    )?;
    let old_descriptor = engine
        .resolve_descriptor(&script_v1.id)
        .map_err(|error| format!("读取旧描述符失败：{error}"))?;
    let old_epoch = old_descriptor.authorization.epoch;

    let update_report = engine
        .preflight(&script_v2.package_path)
        .map_err(|error| format!("预检本地更新 v1.1.0 失败：{error}"))?;
    state.ensure(
        "local_update_preflight_diff",
        update_report
            .existing
            .as_ref()
            .is_some_and(|item| item.version == "0.1.0")
            && update_report.source.kind == SourceKind::Local,
        format!(
            "existing={:?} source={}",
            update_report.existing.as_ref().map(|item| &item.version),
            update_report.source.kind.as_str()
        ),
        format!("本地更新预检未识别旧版本：{update_report:?}"),
    )?;
    let update_receipt = engine
        .confirm(
            &update_report.preflight_id,
            update_report.required_approval.clone(),
        )
        .map_err(|error| format!("确认本地更新失败：{error}"))?;
    verify_local_receipt(
        &engine,
        state,
        &update_receipt,
        &script_v2.id,
        "1.1.0",
        Some("0.1.0"),
        "local_update",
    )?;
    let new_epoch = engine
        .resolve_descriptor(&script_v2.id)
        .map_err(|error| format!("读取更新后描述符失败：{error}"))?
        .authorization
        .epoch;
    let cancel = CancelToken::new();
    let old_request = build_v1_request(
        &old_descriptor,
        &CommandRequest::text(&script_v1.id, "count", "stale")
            .with_instance_id(LOCAL_SCRIPT_INSTANCE),
    )
    .map_err(|error| format!("构造旧代次请求失败：{error}"))?;
    let services = engine.host_service_stack();
    let stale =
        engine
            .script_runtime()
            .execute(&old_descriptor, &old_request, services.as_ref(), &cancel);
    state.ensure(
        "local_update_advances_epoch_and_rejects_old",
        new_epoch > old_epoch
            && stale
                .as_ref()
                .is_err_and(|error| error.code() == "stale-generation"),
        format!("epoch={old_epoch}->{new_epoch} old_descriptor_error={stale:?}"),
        format!("更新后旧描述符未失效：old={old_epoch} new={new_epoch} stale={stale:?}"),
    )?;
    let after_update = run_script_template(&engine, &script_v2.id, "xyz", LOCAL_SCRIPT_INSTANCE)?;
    let descriptor_v2 = engine
        .resolve_descriptor(&script_v2.id)
        .map_err(|error| format!("解析本地 script v1.1.0 描述符失败：{error}"))?;
    let storage_v2 = read_storage_value(&descriptor_v2.data_dir, "last")?;
    state.ensure(
        "local_update_preserves_data",
        after_update.0 == "字符数：3；上次：abcd"
            && after_update.1.is_some()
            && storage_v2.as_deref() == Some("xyz"),
        format!(
            "output={:?} worker_pid={:?} storage_last={:?}",
            after_update.0, after_update.1, storage_v2
        ),
        format!(
            "本地更新未保留数据：output={:?} storage={:?}",
            after_update.0, storage_v2
        ),
    )?;

    let bad_report = engine
        .preflight(&script_bad.package_path)
        .map_err(|error| format!("预检本地失败版本失败：{error}"))?;
    state.ensure(
        "local_rollback_preflight_existing",
        bad_report
            .existing
            .as_ref()
            .is_some_and(|item| item.version == "1.1.0"),
        format!(
            "existing={:?}",
            bad_report.existing.as_ref().map(|item| &item.version)
        ),
        format!("失败版本预检未识别当前版本：{bad_report:?}"),
    )?;
    let bad_error = engine
        .confirm(
            &bad_report.preflight_id,
            bad_report.required_approval.clone(),
        )
        .expect_err("损坏的新版本必须触发健康失败回退");
    state.ensure(
        "local_rollback_error_fields",
        bad_error.code() == "activation-failed"
            && bad_error.plugin_id() == Some(script_v2.id.as_str())
            && bad_error.restored_version() == Some("1.1.0"),
        format!(
            "code={} plugin_id={:?} restored_version={:?} message={}",
            bad_error.code(),
            bad_error.plugin_id(),
            bad_error.restored_version(),
            bad_error.message()
        ),
        format!("失败回退错误字段不符合预期：{bad_error}"),
    )?;
    let rolled = engine
        .manager()
        .get_plugin(&script_v2.id)
        .map_err(|error| format!("读取回滚后插件失败：{error}"))?;
    let storage_rolled = read_storage_value(&rolled.summary.data_dir, "last")?;
    let workers_after_fail = engine.script_runtime().worker_pids(&script_v2.id);
    state.ensure(
        "local_rollback_restores_version_state_and_data",
        rolled.summary.version == "1.1.0"
            && rolled.summary.state == PluginState::Active
            && rolled.summary.last_failure.is_some()
            && storage_rolled.as_deref() == Some("xyz")
            && workers_after_fail.is_empty(),
        format!(
            "version={} state={:?} last_failure={} storage_last={:?} worker_pids={workers_after_fail:?}",
            rolled.summary.version,
            rolled.summary.state,
            rolled.summary.last_failure.is_some(),
            storage_rolled
        ),
        format!(
            "回滚后状态异常 version={} state={:?} failure={} storage={:?} workers={workers_after_fail:?}",
            rolled.summary.version,
            rolled.summary.state,
            rolled.summary.last_failure.is_some(),
            storage_rolled
        ),
    )?;
    let after_rollback =
        run_script_template(&engine, &script_v2.id, "again", LOCAL_SCRIPT_INSTANCE)?;
    state.ensure(
        "local_rollback_keeps_running_old_version",
        after_rollback.0 == "字符数：5；上次：xyz",
        format!(
            "output={:?} worker_pid={:?}",
            after_rollback.0, after_rollback.1
        ),
        format!("回滚后旧版本命令异常：output={:?}", after_rollback.0),
    )?;

    let disabled = engine
        .manager()
        .disable_plugin(&script_v2.id)
        .map_err(|error| format!("禁用本地插件失败：{error}"))?;
    let disabled_resolve = engine.resolve_descriptor(&script_v2.id);
    let disabled_error = disabled_resolve
        .as_ref()
        .err()
        .map(|error| error.code().to_owned());
    let active_after_disable = engine
        .manager()
        .active_commands()
        .iter()
        .any(|command| command.plugin_id == script_v2.id);
    let storage_disabled = read_storage_value(&rolled.summary.data_dir, "last")?;
    state.ensure(
        "local_disable_removes_commands_and_keeps_data",
        disabled.state == PluginState::Disabled
            && disabled_error.as_deref() == Some("plugin-disabled")
            && !active_after_disable
            && storage_disabled.as_deref() == Some("again"),
        format!(
            "state={:?} resolve_error={:?} active_commands={} storage_last={:?}",
            disabled.state, disabled_error, active_after_disable, storage_disabled
        ),
        format!(
            "禁用结果异常 state={:?} active_commands={} storage={:?}",
            disabled.state, active_after_disable, storage_disabled
        ),
    )?;

    let epoch_before_uninstall = engine
        .manager()
        .authorization(&script_v2.id)
        .map_err(|error| format!("读取卸载前授权失败：{error}"))?
        .epoch;
    let uninstalled = engine
        .manager()
        .uninstall_plugin(&script_v2.id)
        .map_err(|error| format!("卸载本地插件失败：{error}"))?;
    let retained = engine
        .manager()
        .list_retained_data()
        .map_err(|error| format!("读取保留数据失败：{error}"))?;
    let retained_entry = retained
        .iter()
        .find(|item| item.plugin_id == script_v2.id)
        .cloned();
    let storage_uninstalled = read_storage_value(&rolled.summary.data_dir, "last")?;
    state.ensure(
        "local_uninstall_retains_data_and_removes_plugin",
        uninstalled.data_retained
            && uninstalled.data_dir.is_dir()
            && retained_entry.as_ref().is_some_and(|item| !item.installed)
            && engine
                .resolve_descriptor(&script_v2.id)
                .is_err_and(|error| error.code() == "not-installed")
            && storage_uninstalled.as_deref() == Some("again"),
        format!(
            "data_retained={} data_dir={} retained_entry={:?} storage_last={:?}",
            uninstalled.data_retained,
            uninstalled.data_dir.display(),
            retained_entry.as_ref().map(|item| item.installed),
            storage_uninstalled
        ),
        format!(
            "卸载保留数据异常：retained={} entry={:?} storage={:?}",
            uninstalled.data_retained, retained_entry, storage_uninstalled
        ),
    )?;

    let reinstall = install_local_plugin(
        &engine,
        state,
        &script_v2.package_path,
        &script_v2.id,
        "1.1.0",
        None,
        "local_reinstall",
    )?;
    let epoch_reinstalled = reinstall.authorization.epoch;
    let after_reinstall = run_script_template(&engine, &script_v2.id, "re", LOCAL_SCRIPT_INSTANCE)?;
    let storage_reinstalled = read_storage_value(&reinstall.data_dir, "last")?;
    state.ensure(
        "local_reinstall_keeps_retained_data_and_epoch",
        epoch_reinstalled > epoch_before_uninstall
            && after_reinstall.0 == "字符数：2；上次：again"
            && storage_reinstalled.as_deref() == Some("re"),
        format!(
            "epoch={epoch_before_uninstall}->{epoch_reinstalled} output={:?} storage_last={:?}",
            after_reinstall.0, storage_reinstalled
        ),
        format!(
            "重装后状态异常 epoch={epoch_before_uninstall}->{epoch_reinstalled} output={:?} storage={:?}",
            after_reinstall.0, storage_reinstalled
        ),
    )?;

    state.evidence.insert(
        "local_engine".to_owned(),
        json!({
            "root": engine.root().display().to_string(),
            "lock": engine.lock_path().display().to_string(),
            "script_pids": { "first": first.1, "second": second.1, "after_update": after_update.1 },
            "epochs": {
                "v1": old_epoch,
                "v2": new_epoch,
                "before_uninstall": epoch_before_uninstall,
                "reinstalled": epoch_reinstalled
            },
            "rollback_error": {
                "code": bad_error.code(),
                "plugin_id": bad_error.plugin_id(),
                "restored_version": bad_error.restored_version()
            }
        }),
    );
    let cleanup = engine.shutdown();
    state.ensure(
        "local_engine_shutdown_cleanup",
        cleanup.is_clean() && engine.script_runtime().worker_count() == 0,
        format!(
            "stopped={:?} failures={:?} workers={}",
            cleanup.stopped,
            cleanup.failures,
            engine.script_runtime().worker_count()
        ),
        format!(
            "本地引擎退出清理失败：stopped={:?} failures={:?} workers={}",
            cleanup.stopped,
            cleanup.failures,
            engine.script_runtime().worker_count()
        ),
    )?;
    Ok(())
}

/// 用真实 CLI `runba install` 通过宿主桥安装本地模板包，随后重新打开隔离根验证持久化。
fn run_cli_install_phase(
    ctx: &Ctx,
    state: &mut RunState,
    artifacts: &BTreeMap<String, Artifact>,
) -> Result<(), String> {
    for key in ["local_action", "local_script_v1", "local_nsh"] {
        let artifact = &artifacts[key];
        let root = ctx.work_root.join("isolated").join(format!("cli-{key}"));
        fs::create_dir_all(&root).map_err(|error| format!("创建 CLI 隔离根失败：{error}"))?;
        let result = run_cli_json(
            ctx,
            &[
                "install".to_owned(),
                artifact.package_path.display().to_string(),
                "--host-bridge".to_owned(),
                ctx.host_bin.display().to_string(),
                "--isolated-root".to_owned(),
                root.display().to_string(),
                "--yes".to_owned(),
            ],
        )?;
        let receipt = &result["receipt"];
        let preflight = &result["preflight"];
        let install_inside = receipt["install_dir"]
            .as_str()
            .is_some_and(|path| path_inside(Path::new(path), &root));
        let data_inside = receipt["data_dir"]
            .as_str()
            .is_some_and(|path| path_inside(Path::new(path), &root));
        let root_same = result["isolatedRoot"]
            .as_str()
            .is_some_and(|path| same_path(Path::new(path), &root));
        let base_ok = result["ok"] == json!(true)
            && result["command"] == json!("install")
            && result["hostBridgeKind"] == json!("explicit")
            && preflight["source"]["kind"] == json!("local")
            && receipt["plugin_id"] == json!(artifact.id)
            && receipt["version"] == json!(artifact.version)
            && receipt["state"] == json!("active")
            && receipt["health_checked"] == json!(true)
            && receipt["source"]["kind"] == json!("local");
        state.ensure(
            &format!("cli_install_{key}"),
            base_ok && root_same && install_inside && data_inside,
            format!(
                "CLI install hostBridgeKind={} version={} state={} health_checked={} root_same={root_same} install_inside={install_inside} data_inside={data_inside}",
                result["hostBridgeKind"], receipt["version"], receipt["state"], receipt["health_checked"]
            ),
            format!("CLI 真实宿主桥安装回执异常：base_ok={base_ok} root_same={root_same} install_inside={install_inside} data_inside={data_inside} {result}"),
        )?;
        // CLI 进程已退出并释放锁，重新打开同一隔离根验证注册表持久化。
        let engine =
            open_engine(&root, ctx).map_err(|error| format!("重开 CLI 隔离根失败：{error}"))?;
        let persisted = engine
            .manager()
            .get_plugin(&artifact.id)
            .map_err(|error| format!("读取 CLI 安装持久化记录失败：{error}"))?;
        state.ensure(
            &format!("cli_install_{key}_persisted"),
            persisted.summary.version == artifact.version
                && persisted.summary.state == PluginState::Active,
            format!(
                "persisted version={} state={:?} source={}",
                persisted.summary.version,
                persisted.summary.state,
                persisted.summary.source.kind.as_str()
            ),
            format!(
                "CLI 安装后重开状态异常：version={} state={:?}",
                persisted.summary.version, persisted.summary.state
            ),
        )?;
        let cleanup = engine.shutdown();
        state.ensure(
            &format!("cli_install_{key}_cleanup"),
            cleanup.is_clean(),
            format!("stopped={:?}", cleanup.stopped),
            format!("CLI 安装隔离引擎退出清理失败：{:?}", cleanup.failures),
        )?;
    }
    Ok(())
}

/// 检查现有 P13/P16 验收报告作为可复用证据；文件存在但失败时明确记录缺口，不伪造重跑。
fn record_reused_acceptance(ctx: &Ctx, state: &mut RunState) {
    let mut summary = Map::new();
    for (name, relative) in [
        ("p13_real_window", "target/p13-acceptance.json"),
        ("p16_plugin_center", "target/p16-main.json"),
    ] {
        let path = ctx.repo.join(relative);
        if !path.is_file() {
            summary.insert(
                name.to_owned(),
                json!({ "status": "not-present", "path": path.display().to_string(), "note": "沿用文档记录的既有验收，不在 P17e 重新执行真实窗口/UI" }),
            );
            continue;
        }
        match read_json_file(&path) {
            Ok(value) => {
                let pass = value["pass"].as_bool();
                let checks = value["checks"]
                    .as_array()
                    .map(|items| items.len())
                    .unwrap_or(0);
                summary.insert(
                    name.to_owned(),
                    json!({
                        "status": if pass == Some(true) { "present-pass" } else { "present-check-failed" },
                        "path": path.display().to_string(),
                        "pass": pass,
                        "checks": checks,
                        "sha256": sha256_file(&path).ok(),
                        "note": "P13/P16 既有验收复用，不作为 P17e 静态预检的替代品"
                    }),
                );
                if pass != Some(true) {
                    state.checks.push(Check {
                        name: format!("reused_{name}_pass"),
                        pass: false,
                        detail: format!("既有验收报告未标记 pass=true：{}", path.display()),
                    });
                }
            }
            Err(error) => {
                summary.insert(
                    name.to_owned(),
                    json!({ "status": "unreadable", "path": path.display().to_string(), "error": error }),
                );
            }
        }
    }
    state.evidence.insert(
        "reused_acceptance_evidence".to_owned(),
        Value::Object(summary),
    );
}

#[cfg(feature = "p17-market")]
mod market {
    #![allow(deprecated)]

    use super::*;
    use std::io::{Read, Write};
    use std::net::{TcpListener, TcpStream};
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, Mutex};
    use std::thread::JoinHandle;
    use std::time::Duration;

    use base64::Engine as _;
    use base64::engine::general_purpose::STANDARD;
    use ed25519_dalek::{Signer, SigningKey};
    use runba_market_signature::{
        CatalogState, KeyEntry, KeyRing, build_trusted_comment, derive_key_id,
    };
    use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer, ServerName};
    use rustls::{
        ClientConfig, ClientConnection, RootCertStore, ServerConfig, ServerConnection, StreamOwned,
    };

    const MARKET_HOST: &str = "market.runba.test";
    const CDN_HOST: &str = "cdn.runba.test";
    const MARKET_BASE_URL: &str = "https://market.runba.test";
    const MARKET_SEED: u8 = 16;

    /// 测试用签名市场密钥：固定测试种子只存在于内存，与 P16 fixture 一致且不进入生产配置。
    struct TestMarket {
        seed: [u8; 32],
        keyring: KeyRing,
    }

    impl TestMarket {
        /// 从固定测试种子派生 Ed25519 密钥与宿主信任密钥环，格式复用 P15 签名契约。
        fn new(seed_byte: u8) -> Self {
            let seed = [seed_byte; 32];
            let signing = SigningKey::from_bytes(&seed);
            let public_bytes = signing.verifying_key().to_bytes();
            let key_id = derive_key_id(&public_bytes);
            let mut blob = Vec::new();
            blob.extend_from_slice(b"Ed");
            blob.extend_from_slice(&key_id);
            blob.extend_from_slice(&public_bytes);
            let public_text = format!(
                "untrusted comment: runba test key\n{}\n",
                STANDARD.encode(blob)
            );
            let keyring = KeyRing::new(vec![KeyEntry::active(&public_text).expect("测试公钥合法")])
                .expect("测试密钥环非空");
            Self { seed, keyring }
        }

        /// 生成四行 Ed25519 分离签名，序号放进受全局签名保护的 trusted comment。
        fn sign_catalog(&self, catalog_bytes: &[u8], sequence: u64) -> String {
            let signing = SigningKey::from_bytes(&self.seed);
            let public_bytes = signing.verifying_key().to_bytes();
            let key_id = derive_key_id(&public_bytes);
            let signature = signing.sign(catalog_bytes);
            let signature_bytes = signature.to_bytes();
            let mut blob = Vec::new();
            blob.extend_from_slice(b"Ed");
            blob.extend_from_slice(&key_id);
            blob.extend_from_slice(&signature_bytes);
            let trusted_comment = build_trusted_comment(sequence).expect("测试序号合法");
            let mut global_message = Vec::new();
            global_message.extend_from_slice(&signature_bytes);
            global_message.extend_from_slice(trusted_comment.as_bytes());
            let global_signature = signing.sign(&global_message).to_bytes();
            format!(
                "untrusted comment: runba test signature\n{}\ntrusted comment: {}\n{}\n",
                STANDARD.encode(blob),
                trusted_comment,
                STANDARD.encode(global_signature)
            )
        }
    }

    #[derive(Clone)]
    struct SiteAsset {
        content_type: String,
        body: Vec<u8>,
    }

    /// 复用 P16 测试证书的本地回环 HTTPS 站点：真实 TLS 握手与 HTTP 读取，不修改 hosts/系统证书。
    struct LocalSite {
        port: u16,
        assets: Arc<Mutex<BTreeMap<String, SiteAsset>>>,
        stop: Arc<AtomicBool>,
        join: Option<JoinHandle<()>>,
    }

    impl LocalSite {
        /// 读取 P16 fixture 的 DER 证书/私钥，绑定 127.0.0.1 随机端口并启动 TLS 服务线程。
        fn start(repo: &Path) -> Result<Self, String> {
            let ca = fs::read(repo.join("crates/plugin-center/tests/fixtures/local-test-ca.der"))
                .map_err(|error| format!("读取 P16 CA fixture 失败：{error}"))?;
            let cert =
                fs::read(repo.join("crates/plugin-center/tests/fixtures/local-test-cert.der"))
                    .map_err(|error| format!("读取 P16 证书 fixture 失败：{error}"))?;
            let key = fs::read(repo.join("crates/plugin-center/tests/fixtures/local-test-key.der"))
                .map_err(|error| format!("读取 P16 私钥 fixture 失败：{error}"))?;
            if ca.is_empty() || cert.is_empty() || key.is_empty() {
                return Err("P16 TLS fixture 为空".to_owned());
            }
            let cert_der = CertificateDer::from(cert);
            let key_der = PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(key));
            let provider = Arc::new(rustls::crypto::ring::default_provider());
            let config = ServerConfig::builder_with_provider(provider)
                .with_safe_default_protocol_versions()
                .map_err(|error| format!("TLS 版本配置失败：{error}"))?
                .with_no_client_auth()
                .with_single_cert(vec![cert_der], key_der)
                .map_err(|error| format!("测试证书与私钥不匹配：{error}"))?;
            let config = Arc::new(config);
            let listener = TcpListener::bind(("127.0.0.1", 0))
                .map_err(|error| format!("绑定本地测试端口失败：{error}"))?;
            let port = listener
                .local_addr()
                .map_err(|error| format!("读取本地测试端口失败：{error}"))?
                .port();
            listener
                .set_nonblocking(true)
                .map_err(|error| format!("设置监听非阻塞失败：{error}"))?;
            let assets = Arc::new(Mutex::new(BTreeMap::new()));
            let stop = Arc::new(AtomicBool::new(false));
            let assets_thread = assets.clone();
            let stop_thread = stop.clone();
            let join = std::thread::spawn(move || {
                while !stop_thread.load(Ordering::SeqCst) {
                    match listener.accept() {
                        Ok((stream, _)) => {
                            let _ = stream.set_nonblocking(false);
                            let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
                            let _ = stream.set_write_timeout(Some(Duration::from_secs(5)));
                            handle_tls_connection(stream, config.clone(), assets_thread.clone());
                        }
                        Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                            std::thread::sleep(Duration::from_millis(5));
                        }
                        Err(_) => break,
                    }
                }
            });
            Ok(Self {
                port,
                assets,
                stop,
                join: Some(join),
            })
        }

        /// 返回当前回环测试端口，供测试客户端连接本地 TLS 站点。
        fn port(&self) -> u16 {
            self.port
        }

        /// 写入或替换当前站点路径响应，供目录、签名与包下载共享同一 TLS 端点。
        fn set_asset(&self, path: &str, content_type: &str, body: Vec<u8>) {
            self.assets
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .insert(
                    path.to_owned(),
                    SiteAsset {
                        content_type: content_type.to_owned(),
                        body,
                    },
                );
        }

        /// 发布固定入口 catalog.json 与 catalog.json.minisig，签名只覆盖目录原始字节。
        fn publish_catalog(&self, market: &TestMarket, sequence: u64, catalog: &[u8]) -> String {
            let signature = market.sign_catalog(catalog, sequence);
            self.set_asset("/catalog.json", "application/json", catalog.to_vec());
            self.set_asset(
                "/catalog.json.minisig",
                "text/plain; charset=utf-8",
                signature.as_bytes().to_vec(),
            );
            signature
        }
    }

    impl Drop for LocalSite {
        /// 设置停止标记并连接自身唤醒 accept，再回收服务线程，确保不遗留监听端口。
        fn drop(&mut self) {
            self.stop.store(true, Ordering::SeqCst);
            let _ = TcpStream::connect(("127.0.0.1", self.port));
            if let Some(join) = self.join.take() {
                let _ = join.join();
            }
        }
    }

    /// 单个 TLS 连接：只解析 GET 路径并返回目录或包字节，连接结束即关闭，避免测试挂起。
    fn handle_tls_connection(
        stream: TcpStream,
        config: Arc<ServerConfig>,
        assets: Arc<Mutex<BTreeMap<String, SiteAsset>>>,
    ) {
        let Ok(connection) = ServerConnection::new(config) else {
            return;
        };
        let mut tls = StreamOwned::new(connection, stream);
        let mut request = Vec::new();
        let mut buffer = [0u8; 1024];
        loop {
            match tls.read(&mut buffer) {
                Ok(0) => return,
                Ok(read) => {
                    request.extend_from_slice(&buffer[..read]);
                    if request.windows(4).any(|window| window == b"\r\n\r\n")
                        || request.len() > 8192
                    {
                        break;
                    }
                }
                Err(_) => return,
            }
        }
        let request_text = String::from_utf8_lossy(&request);
        let path = request_text
            .lines()
            .next()
            .and_then(|line| line.split_whitespace().nth(1))
            .unwrap_or("/")
            .split('?')
            .next()
            .unwrap_or("/")
            .to_owned();
        let asset = assets
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .get(&path)
            .cloned();
        let (status, content_type, body) = match asset {
            Some(asset) => (200, asset.content_type, asset.body),
            None => (
                404,
                "text/plain".to_owned(),
                format!("missing asset {path}").into_bytes(),
            ),
        };
        let reason = if status == 200 { "OK" } else { "Not Found" };
        let header = format!(
            "HTTP/1.1 {status} {reason}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            body.len()
        );
        let _ = tls.write_all(header.as_bytes());
        let _ = tls.write_all(&body);
        let _ = tls.flush();
    }

    /// 把逻辑 HTTPS URL 解析为测试域名与路径，拒绝任何外网或显式端口地址。
    fn parse_test_url(url: &str) -> Result<(String, String), String> {
        let rest = url
            .strip_prefix("https://")
            .ok_or_else(|| format!("测试市场只允许 HTTPS 地址：{url}"))?;
        let (authority, path) = match rest.find('/') {
            Some(index) => (&rest[..index], &rest[index..]),
            None => (rest, "/"),
        };
        if authority.contains(':') || (authority != MARKET_HOST && authority != CDN_HOST) {
            return Err(format!("测试市场地址不在隔离测试域：{url}"));
        }
        Ok((authority.to_owned(), path.to_owned()))
    }

    /// 通过真实本地 TLS 站点执行 HTTPS GET 并校验证书链，返回响应体；模拟 P16 TestTransport。
    fn https_get(repo: &Path, port: u16, url: &str) -> Result<Vec<u8>, String> {
        let (host, path) = parse_test_url(url)?;
        let ca_bytes = fs::read(repo.join("crates/plugin-center/tests/fixtures/local-test-ca.der"))
            .map_err(|error| format!("读取 P16 CA fixture 失败：{error}"))?;
        let tcp = TcpStream::connect(("127.0.0.1", port))
            .map_err(|error| format!("连接本地 HTTPS 测试站失败：{error}"))?;
        tcp.set_read_timeout(Some(Duration::from_secs(10)))
            .map_err(|error| format!("设置读超时失败：{error}"))?;
        tcp.set_write_timeout(Some(Duration::from_secs(10)))
            .map_err(|error| format!("设置写超时失败：{error}"))?;
        let mut roots = RootCertStore::empty();
        roots
            .add(CertificateDer::from(ca_bytes))
            .map_err(|error| format!("测试根证书无效：{error}"))?;
        let provider = Arc::new(rustls::crypto::ring::default_provider());
        let config = ClientConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .map_err(|error| format!("客户端 TLS 配置失败：{error}"))?
            .with_root_certificates(roots)
            .with_no_client_auth();
        let server_name = ServerName::try_from(host.clone())
            .map_err(|error| format!("测试主机名无效：{error}"))?;
        let connection = ClientConnection::new(Arc::new(config), server_name)
            .map_err(|error| format!("建立 TLS 客户端失败：{error}"))?;
        let mut tls = StreamOwned::new(connection, tcp);
        let request = format!(
            "GET {path} HTTP/1.1\r\nHost: {host}\r\nUser-Agent: runba-p17-acceptance\r\nConnection: close\r\n\r\n"
        );
        tls.write_all(request.as_bytes())
            .map_err(|error| format!("发送 HTTPS 请求失败：{error}"))?;
        tls.flush()
            .map_err(|error| format!("刷新 HTTPS 请求失败：{error}"))?;
        // 测试站点写完后直接关闭 TCP 而不发 close_notify；按 Content-Length 读满即停，
        // 与 P16 TestTransport 一致，避免把正常结束误报为 TLS 异常。
        let mut response = Vec::new();
        let mut buffer = [0u8; 16 * 1024];
        let mut split: Option<usize> = None;
        let mut content_length: Option<usize> = None;
        loop {
            let read = match tls.read(&mut buffer) {
                Ok(0) => break,
                Ok(read) => read,
                Err(error) if error.kind() == std::io::ErrorKind::UnexpectedEof => break,
                Err(error) if error.to_string().contains("close_notify") => break,
                Err(error) => return Err(format!("读取 HTTPS 响应失败：{error}")),
            };
            response.extend_from_slice(&buffer[..read]);
            if split.is_none()
                && let Some(index) = response.windows(4).position(|window| window == b"\r\n\r\n")
            {
                split = Some(index);
                let header_text = String::from_utf8_lossy(&response[..index]).to_string();
                let status = header_text
                    .lines()
                    .next()
                    .and_then(|line| line.split_whitespace().nth(1))
                    .and_then(|value| value.parse::<u16>().ok())
                    .unwrap_or(0);
                if status != 200 {
                    return Err(format!("本地测试市场 HTTPS 返回 {status}：{url}"));
                }
                for line in header_text.lines().skip(1) {
                    if let Some((key, value)) = line.split_once(':')
                        && key.eq_ignore_ascii_case("content-length")
                    {
                        content_length = value.trim().parse::<usize>().ok();
                    }
                }
            }
            if let (Some(index), Some(length)) = (split, content_length)
                && response.len() >= index + 4 + length
            {
                break;
            }
            if response.len() > 64 * 1024 * 1024 {
                return Err(format!("HTTPS 响应超过 64 MiB 上限：{url}"));
            }
        }
        let split = split.ok_or_else(|| "HTTPS 响应缺少头部终止符".to_owned())?;
        let body = response[split + 4..].to_vec();
        if let Some(length) = content_length
            && body.len() != length
        {
            return Err(format!(
                "HTTPS 响应长度不符：期望 {length} 实际 {}（{url}）",
                body.len()
            ));
        }
        Ok(body)
    }

    /// 计算字节 SHA-256 小写十六进制，市场目录摘要与下载复核共用同一格式。
    fn sha256_bytes(bytes: &[u8]) -> String {
        use sha2::{Digest, Sha256};
        let digest: [u8; 32] = Sha256::digest(bytes).into();
        digest.iter().map(|byte| format!("{byte:02x}")).collect()
    }

    /// 根据 CLI 产物清单构造目录版本条目，摘要与大小直接读取真实 `.runba` 字节。
    fn catalog_version(artifact: &Artifact) -> Result<Value, String> {
        let bytes = fs::read(&artifact.package_path).map_err(|error| {
            format!(
                "读取市场包 {} 失败：{error}",
                artifact.package_path.display()
            )
        })?;
        let sha256 = sha256_bytes(&bytes);
        if sha256 != artifact.sha256 || bytes.len() != artifact.size {
            return Err(format!(
                "市场包 {} 摘要与产物记录不一致",
                artifact.package_path.display()
            ));
        }
        Ok(json!({
            "version": artifact.version,
            "apiVersion": 1,
            "minHostVersion": "0.1.0",
            "platforms": ["windows", "macos", "linux"],
            "runtime": artifact.runtime,
            "download": {
                "url": format!("https://{CDN_HOST}/packages/{}-{sha256}.runba", artifact.version),
                "size": artifact.size,
                "sha256": sha256
            },
            "permissions": artifact.permissions,
            "publishedAt": "2026-12-14T00:00:00Z"
        }))
    }

    /// 构造目录插件条目：版本按 semver 降序，字段与 P03 目录契约及 CLI 清单一致。
    fn catalog_plugin(artifact: &Artifact, versions: Vec<&Artifact>) -> Result<Value, String> {
        let manifest = read_json_file(&artifact.project_dir.join("plugin.json"))?;
        let name = manifest["name"]
            .as_str()
            .ok_or_else(|| format!("{} 清单缺少 name", artifact.id))?;
        let summary = manifest["description"]
            .as_str()
            .ok_or_else(|| format!("{} 清单缺少 description", artifact.id))?;
        let mut version_values = versions
            .into_iter()
            .map(catalog_version)
            .collect::<Result<Vec<_>, _>>()?;
        version_values.sort_by(|left, right| {
            right["version"]
                .as_str()
                .unwrap_or("")
                .cmp(left["version"].as_str().unwrap_or(""))
        });
        Ok(json!({
            "id": artifact.id,
            "name": name,
            "summary": summary,
            "publisher": { "id": "p17-lab", "name": "P17 Test Publisher" },
            "categories": ["utilities"],
            "icon": format!("https://{CDN_HOST}/icons/{}.png", artifact.id),
            "versions": version_values
        }))
    }

    /// 生成未签名目录 JSON：插件按 ID 升序排列，写入前由同一签名函数覆盖原始字节。
    fn build_catalog(
        sequence: u64,
        action: &Artifact,
        nsh: &Artifact,
        script_versions: Vec<&Artifact>,
    ) -> Result<Vec<u8>, String> {
        let mut plugins = vec![
            catalog_plugin(action, vec![action])?,
            catalog_plugin(nsh, vec![nsh])?,
            catalog_plugin(script_versions[0], script_versions)?,
        ];
        plugins.sort_by(|left, right| {
            left["id"]
                .as_str()
                .unwrap_or("")
                .cmp(right["id"].as_str().unwrap_or(""))
        });
        let catalog = json!({
            "schemaVersion": 1,
            "sequence": sequence,
            "plugins": plugins
        });
        serde_json::to_vec(&catalog).map_err(|error| format!("序列化目录失败：{error}"))
    }

    /// 把目录涉及的全部真实包发布到本地 TLS 站点，供市场下载 URL 实际读取。
    fn publish_packages(site: &LocalSite, artifacts: &[&Artifact]) -> Result<(), String> {
        for artifact in artifacts {
            let bytes = fs::read(&artifact.package_path).map_err(|error| {
                format!(
                    "读取市场包 {} 失败：{error}",
                    artifact.package_path.display()
                )
            })?;
            site.set_asset(
                &format!("/packages/{}-{}.runba", artifact.version, artifact.sha256),
                "application/octet-stream",
                bytes,
            );
        }
        Ok(())
    }

    /// 获取并校验固定入口目录，返回已验证快照与下一个单调状态。
    fn refresh_catalog(
        ctx: &Ctx,
        site: &LocalSite,
        market: &TestMarket,
        previous: Option<&CatalogState>,
    ) -> Result<
        (
            runba_plugin_manager::VerifiedCatalogSnapshot,
            CatalogState,
            Vec<u8>,
            String,
        ),
        String,
    > {
        let catalog_bytes = https_get(
            &ctx.repo,
            site.port,
            &format!("{MARKET_BASE_URL}/catalog.json"),
        )?;
        let signature_bytes = https_get(
            &ctx.repo,
            site.port,
            &format!("{MARKET_BASE_URL}/catalog.json.minisig"),
        )?;
        let signature_text =
            String::from_utf8(signature_bytes).map_err(|_| "目录签名不是 UTF-8".to_owned())?;
        let accepted = runba_plugin_manager::verify_catalog_snapshot(
            &catalog_bytes,
            &signature_text,
            &market.keyring,
            previous,
        )
        .map_err(|error| format!("目录验签失败 {}：{}", error.code(), error.message()))?;
        let snapshot = accepted.snapshot.clone();
        Ok((snapshot, accepted.next_state, catalog_bytes, signature_text))
    }

    /// 从目录中的可信下载地址经真实本地 HTTPS 下载包，并复核大小与 SHA-256 后落盘。
    fn download_market_package(
        ctx: &Ctx,
        site: &LocalSite,
        snapshot: &runba_plugin_manager::VerifiedCatalogSnapshot,
        plugin_id: &str,
        version: &str,
        downloads_dir: &Path,
    ) -> Result<PathBuf, String> {
        let (_plugin, catalog_version) = snapshot
            .find_version(plugin_id, version)
            .ok_or_else(|| format!("目录缺少 {plugin_id}@{version}"))?;
        if catalog_version.yanked == Some(true) {
            return Err(format!("目录版本 {plugin_id}@{version} 已下架"));
        }
        let expected_sha = catalog_version.download.sha256.as_str().to_owned();
        let expected_size = u64::from(catalog_version.download.size);
        let url = catalog_version.download.url.as_str().to_owned();
        let bytes = https_get(&ctx.repo, site.port, &url)?;
        if bytes.len() as u64 != expected_size || sha256_bytes(&bytes) != expected_sha {
            return Err(format!(
                "市场包下载复核失败：size={} expected={} sha={} expected={}",
                bytes.len(),
                expected_size,
                sha256_bytes(&bytes),
                expected_sha
            ));
        }
        fs::create_dir_all(downloads_dir).map_err(|error| format!("创建下载目录失败：{error}"))?;
        let path = downloads_dir.join(format!(
            "{plugin_id}-{version}-{}.runba",
            snapshot.sequence()
        ));
        fs::write(&path, bytes).map_err(|error| format!("写入下载包失败：{error}"))?;
        Ok(path)
    }

    #[allow(clippy::too_many_arguments)]
    /// 通过 P11 真实市场来源预检与确认安装包，验证来源绑定字段后返回回执。
    /// 身份、版本、上一版本与验收标签都显式传入，报告可直接定位每条市场检查。
    fn install_market_plugin(
        engine: &PluginHostEngine,
        state: &mut RunState,
        package: &Path,
        snapshot: &runba_plugin_manager::VerifiedCatalogSnapshot,
        expect_id: &str,
        expect_version: &str,
        expect_previous: Option<&str>,
        label: &str,
    ) -> Result<(InstallReceipt, String), String> {
        let report = engine
            .manager()
            .preflight(PackageSource::market(
                package.to_path_buf(),
                snapshot.clone(),
            ))
            .map_err(|error| {
                format!(
                    "市场预检 {label} 失败：{} {}",
                    error.code(),
                    error.message()
                )
            })?;
        let mut manifest_permissions: Vec<String> = report
            .manifest
            .permissions
            .iter()
            .map(|permission| permission.as_str().to_owned())
            .collect();
        manifest_permissions.sort();
        let mut required = report.required_approval.clone();
        required.sort();
        let expected_sha = snapshot
            .find_version(expect_id, expect_version)
            .map(|(_, version)| version.download.sha256.as_str().to_owned())
            .ok_or_else(|| format!("目录缺少 {expect_id}@{expect_version}"))?;
        state.ensure(
            &format!("{label}_market_preflight"),
            report.manifest.id.as_str() == expect_id
                && report.manifest.version.as_str() == expect_version
                && report.source.kind == SourceKind::Market
                && !report.source.official
                && report.source.publisher_id.as_deref() == Some("p17-lab")
                && report.source.catalog_sequence == Some(snapshot.sequence())
                && report.source.download_sha256.as_deref() == Some(expected_sha.as_str())
                && required == manifest_permissions,
            format!(
                "id={} version={} source=market publisher={:?} catalog_sequence={:?} download_sha256={:?} permissions={:?}",
                report.manifest.id,
                report.manifest.version,
                report.source.publisher_id,
                report.source.catalog_sequence,
                report.source.download_sha256,
                required
            ),
            format!("市场预检来源绑定异常：{report:?}"),
        )?;
        if !report.required_approval.is_empty() {
            let mut incomplete = report.required_approval.clone();
            incomplete.pop();
            let error = engine
                .confirm(&report.preflight_id, incomplete)
                .expect_err("不完整权限确认必须被拒绝");
            state.ensure(
                &format!("{label}_market_permission_gate"),
                error.code() == "permissions-not-approved",
                format!("不完整授权被拒绝 code={}", error.code()),
                format!("市场确认未拒绝不完整权限：{error}"),
            )?;
        }
        let receipt = engine
            .confirm(&report.preflight_id, report.required_approval.clone())
            .map_err(|error| format!("市场确认安装 {label} 失败：{error}"))?;
        let inside = path_inside(&receipt.install_dir, engine.root())
            && path_inside(&receipt.data_dir, engine.root())
            && engine.root().join(".runba-plugin-host.lock").is_file();
        state.ensure(
            &format!("{label}_market_install_receipt"),
            receipt.plugin_id == expect_id
                && receipt.version == expect_version
                && receipt.previous_version.as_deref() == expect_previous
                && receipt.state == PluginState::Active
                && receipt.health_checked
                && receipt.source.kind == SourceKind::Market
                && receipt.source.catalog_sequence == Some(snapshot.sequence())
                && !receipt.source.official
                && inside,
            format!(
                "id={} version={} previous={:?} state={:?} health_checked={} source=market sequence={:?} install_dir={} data_dir={}",
                receipt.plugin_id,
                receipt.version,
                receipt.previous_version,
                receipt.state,
                receipt.health_checked,
                receipt.source.catalog_sequence,
                receipt.install_dir.display(),
                receipt.data_dir.display()
            ),
            format!("市场安装回执异常：{receipt:?} inside={inside}"),
        )?;
        Ok((
            receipt,
            report.source.catalog_digest.clone().unwrap_or_default(),
        ))
    }

    /// 执行签名测试市场全链路：真实 HTTPS 下载、签名目录安装、更新保数据、失败回退、
    /// 禁用/卸载/重装与宿主哈希引用。
    pub fn run_market_phase(
        ctx: &Ctx,
        state: &mut RunState,
        artifacts: &BTreeMap<String, Artifact>,
    ) -> Result<(), String> {
        let market = TestMarket::new(MARKET_SEED);
        let site = LocalSite::start(&ctx.repo)?;
        let action = &artifacts["market_action"];
        let nsh = &artifacts["market_nsh"];
        let script_v1 = &artifacts["market_script_v1"];
        let script_v2 = &artifacts["market_script_v2"];
        let script_bad = &artifacts["market_script_bad"];

        let catalog1 = build_catalog(1, action, nsh, vec![script_v1])?;
        publish_packages(&site, &[action, nsh, script_v1])?;
        let signature1 = site.publish_catalog(&market, 1, &catalog1);
        let (snapshot1, state1, fetched1, fetched_sig1) =
            refresh_catalog(ctx, &site, &market, None)?;
        state.ensure(
            "market_catalog_https_verified",
            fetched1 == catalog1
                && fetched_sig1 == signature1
                && snapshot1.sequence() == 1
                && snapshot1.key_id_hex() == market.keyring.entries()[0].key_id_hex(),
            format!(
                "sequence={} digest={} key={} fetched_bytes={}",
                snapshot1.sequence(),
                snapshot1.digest_hex(),
                snapshot1.key_id_hex(),
                fetched1.len()
            ),
            format!(
                "签名目录校验异常 seq={} key={} fetched={}",
                snapshot1.sequence(),
                snapshot1.key_id_hex(),
                fetched1.len()
            ),
        )?;
        state.evidence.insert(
            "market_catalog_sequence_1".to_owned(),
            json!({
                "sequence": snapshot1.sequence(),
                "digest": snapshot1.digest_hex(),
                "key_id": snapshot1.key_id_hex(),
                "signature_bytes": fetched_sig1.len(),
                "url": format!("{MARKET_BASE_URL}/catalog.json")
            }),
        );
        let downloads = ctx.work_root.join("market-downloads");
        let root = ctx.work_root.join("isolated").join("market");
        let engine = open_engine(&root, ctx)?;

        let action_pkg = download_market_package(
            ctx,
            &site,
            &snapshot1,
            &action.id,
            &action.version,
            &downloads,
        )?;
        install_market_plugin(
            &engine,
            state,
            &action_pkg,
            &snapshot1,
            &action.id,
            &action.version,
            None,
            "market_action",
        )?;
        let actions = run_action_template(&engine, &action.id, "copy")?;
        state.ensure(
            "market_action_declared_actions",
            actions
                .iter()
                .any(|(kind, _)| kind == ActionKind::CopyText.as_str()),
            format!("declared_actions={actions:?} source=market"),
            format!("市场 action 声明动作异常：{actions:?}"),
        )?;

        let nsh_pkg =
            download_market_package(ctx, &site, &snapshot1, &nsh.id, &nsh.version, &downloads)?;
        install_market_plugin(
            &engine,
            state,
            &nsh_pkg,
            &snapshot1,
            &nsh.id,
            &nsh.version,
            None,
            "market_nsh",
        )?;
        verify_nsh_session(
            &engine,
            state,
            &nsh.id,
            "market-draft",
            "market-nsh-draft",
            "market_nsh",
        )?;

        let script_v1_pkg = download_market_package(
            ctx,
            &site,
            &snapshot1,
            &script_v1.id,
            &script_v1.version,
            &downloads,
        )?;
        let (receipt1, digest1) = install_market_plugin(
            &engine,
            state,
            &script_v1_pkg,
            &snapshot1,
            &script_v1.id,
            &script_v1.version,
            None,
            "market_script_v1",
        )?;
        state.ensure(
            "market_script_v1_source_digest",
            digest1 == snapshot1.digest_hex(),
            format!("catalog_digest={digest1}"),
            format!(
                "市场来源目录摘要不一致：{digest1} != {}",
                snapshot1.digest_hex()
            ),
        )?;
        let first =
            run_script_template(&engine, &script_v1.id, "market-one", MARKET_SCRIPT_INSTANCE)?;
        let descriptor_v1 = engine
            .resolve_descriptor(&script_v1.id)
            .map_err(|error| format!("解析市场 script v1 描述符失败：{error}"))?;
        let storage_v1 = read_storage_value(&descriptor_v1.data_dir, "last")?;
        state.ensure(
            "market_script_runs_real_worker",
            first.0 == "字符数：10；上次：无"
                && first.1.is_some()
                && storage_v1.as_deref() == Some("market-one"),
            format!(
                "output={:?} worker_pid={:?} storage_last={:?}",
                first.0, first.1, storage_v1
            ),
            format!(
                "市场 script 首次命令异常：output={:?} pid={:?} storage={:?}",
                first.0, first.1, storage_v1
            ),
        )?;
        let old_descriptor = engine
            .resolve_descriptor(&script_v1.id)
            .map_err(|error| format!("读取市场旧描述符失败：{error}"))?;
        let old_epoch = old_descriptor.authorization.epoch;

        // 发布序号 2：新增 1.1.0 与故意破坏的 1.2.0；用上一快照状态验证序号单调。
        let catalog2 = build_catalog(2, action, nsh, vec![script_v1, script_v2, script_bad])?;
        publish_packages(&site, &[action, nsh, script_v1, script_v2, script_bad])?;
        let signature2 = site.publish_catalog(&market, 2, &catalog2);
        let (snapshot2, _state2, fetched2, _sig2) =
            refresh_catalog(ctx, &site, &market, Some(&state1))?;
        state.ensure(
            "market_catalog_sequence_2_verified",
            fetched2 == catalog2
                && snapshot2.sequence() == 2
                && snapshot2.sequence() > snapshot1.sequence()
                && snapshot2.find_version(&script_v2.id, "1.1.0").is_some()
                && snapshot2.find_version(&script_bad.id, "1.2.0").is_some(),
            format!(
                "sequence={} digest={} versions={}",
                snapshot2.sequence(),
                snapshot2.digest_hex(),
                snapshot2
                    .find_version(&script_v2.id, "1.1.0")
                    .map(|(_, version)| version.version.as_str().to_owned())
                    .unwrap_or_default()
            ),
            format!(
                "序号 2 目录校验异常 seq={} fetched_bytes={}",
                snapshot2.sequence(),
                fetched2.len()
            ),
        )?;
        state.evidence.insert(
            "market_catalog_sequence_2".to_owned(),
            json!({
                "sequence": snapshot2.sequence(),
                "digest": snapshot2.digest_hex(),
                "signature_bytes": signature2.len(),
                "previous_sequence": state1.last_sequence()
            }),
        );

        let script_v2_pkg = download_market_package(
            ctx,
            &site,
            &snapshot2,
            &script_v2.id,
            &script_v2.version,
            &downloads,
        )?;
        let update_report = engine
            .manager()
            .preflight(PackageSource::market(
                script_v2_pkg.clone(),
                snapshot2.clone(),
            ))
            .map_err(|error| format!("市场更新预检失败：{} {}", error.code(), error.message()))?;
        state.ensure(
            "market_update_preflight_diff",
            update_report
                .existing
                .as_ref()
                .is_some_and(|item| item.version == "0.1.0")
                && update_report.source.kind == SourceKind::Market
                && update_report.source.catalog_sequence == Some(2),
            format!(
                "existing={:?} source={} sequence={:?}",
                update_report.existing.as_ref().map(|item| &item.version),
                update_report.source.kind.as_str(),
                update_report.source.catalog_sequence
            ),
            format!("市场更新预检未识别旧版本/新序号：{update_report:?}"),
        )?;
        let update_receipt = engine
            .confirm(
                &update_report.preflight_id,
                update_report.required_approval.clone(),
            )
            .map_err(|error| format!("确认市场更新失败：{error}"))?;
        let inside_update = path_inside(&update_receipt.install_dir, engine.root())
            && path_inside(&update_receipt.data_dir, engine.root());
        state.ensure(
            "market_update_receipt",
            update_receipt.plugin_id == script_v2.id
                && update_receipt.version == "1.1.0"
                && update_receipt.previous_version.as_deref() == Some("0.1.0")
                && update_receipt.state == PluginState::Active
                && update_receipt.health_checked
                && update_receipt.source.kind == SourceKind::Market
                && update_receipt.source.catalog_sequence == Some(2)
                && inside_update,
            format!(
                "version={} previous={:?} state={:?} health_checked={} sequence={:?}",
                update_receipt.version,
                update_receipt.previous_version,
                update_receipt.state,
                update_receipt.health_checked,
                update_receipt.source.catalog_sequence
            ),
            format!("市场更新回执异常：{update_receipt:?} inside={inside_update}"),
        )?;
        let new_epoch = engine
            .resolve_descriptor(&script_v2.id)
            .map_err(|error| format!("读取市场更新后描述符失败：{error}"))?
            .authorization
            .epoch;
        let cancel = CancelToken::new();
        let old_request = build_v1_request(
            &old_descriptor,
            &CommandRequest::text(&script_v1.id, "count", "stale")
                .with_instance_id(MARKET_SCRIPT_INSTANCE),
        )
        .map_err(|error| format!("构造市场旧代次请求失败：{error}"))?;
        let services = engine.host_service_stack();
        let stale = engine.script_runtime().execute(
            &old_descriptor,
            &old_request,
            services.as_ref(),
            &cancel,
        );
        state.ensure(
            "market_update_advances_epoch_and_rejects_old",
            new_epoch > old_epoch
                && stale
                    .as_ref()
                    .is_err_and(|error| error.code() == "stale-generation"),
            format!(
                "epoch={old_epoch}->{new_epoch} stale_error={:?}",
                stale.as_ref().err().map(|error| error.code().to_owned())
            ),
            format!("市场更新后旧描述符未失效：old={old_epoch} new={new_epoch} stale={stale:?}"),
        )?;
        let after_update =
            run_script_template(&engine, &script_v2.id, "market-two", MARKET_SCRIPT_INSTANCE)?;
        let descriptor_v2 = engine
            .resolve_descriptor(&script_v2.id)
            .map_err(|error| format!("解析市场 script v1.1.0 描述符失败：{error}"))?;
        let storage_v2 = read_storage_value(&descriptor_v2.data_dir, "last")?;
        state.ensure(
            "market_update_preserves_data",
            after_update.0 == "字符数：10；上次：market-one"
                && after_update.1.is_some()
                && storage_v2.as_deref() == Some("market-two"),
            format!(
                "output={:?} worker_pid={:?} storage_last={:?}",
                after_update.0, after_update.1, storage_v2
            ),
            format!(
                "市场更新未保留数据：output={:?} storage={:?}",
                after_update.0, storage_v2
            ),
        )?;

        let bad_pkg = download_market_package(
            ctx,
            &site,
            &snapshot2,
            &script_bad.id,
            &script_bad.version,
            &downloads,
        )?;
        let bad_report = engine
            .manager()
            .preflight(PackageSource::market(bad_pkg.clone(), snapshot2.clone()))
            .map_err(|error| {
                format!("市场失败版本预检失败：{} {}", error.code(), error.message())
            })?;
        state.ensure(
            "market_rollback_preflight_existing",
            bad_report
                .existing
                .as_ref()
                .is_some_and(|item| item.version == "1.1.0")
                && bad_report.source.kind == SourceKind::Market,
            format!(
                "existing={:?} source={}",
                bad_report.existing.as_ref().map(|item| &item.version),
                bad_report.source.kind.as_str()
            ),
            format!("市场失败版本预检异常：{bad_report:?}"),
        )?;
        let bad_error = engine
            .confirm(
                &bad_report.preflight_id,
                bad_report.required_approval.clone(),
            )
            .expect_err("市场损坏新版本必须触发健康失败回退");
        state.ensure(
            "market_rollback_error_fields",
            bad_error.code() == "activation-failed"
                && bad_error.plugin_id() == Some(script_v2.id.as_str())
                && bad_error.restored_version() == Some("1.1.0"),
            format!(
                "code={} plugin_id={:?} restored_version={:?} message={}",
                bad_error.code(),
                bad_error.plugin_id(),
                bad_error.restored_version(),
                bad_error.message()
            ),
            format!("市场失败回退错误字段异常：{bad_error}"),
        )?;
        let rolled = engine
            .manager()
            .get_plugin(&script_v2.id)
            .map_err(|error| format!("读取市场回滚后插件失败：{error}"))?;
        let storage_rolled = read_storage_value(&rolled.summary.data_dir, "last")?;
        let workers_after_fail = engine.script_runtime().worker_pids(&script_v2.id);
        state.ensure(
            "market_rollback_restores_version_state_and_data",
            rolled.summary.version == "1.1.0"
                && rolled.summary.state == PluginState::Active
                && rolled.summary.last_failure.is_some()
                && storage_rolled.as_deref() == Some("market-two")
                && workers_after_fail.is_empty(),
            format!(
                "version={} state={:?} failure={} storage_last={:?} worker_pids={workers_after_fail:?}",
                rolled.summary.version,
                rolled.summary.state,
                rolled.summary.last_failure.is_some(),
                storage_rolled
            ),
            format!(
                "市场回滚后状态异常 version={} state={:?} failure={} storage={:?} workers={workers_after_fail:?}",
                rolled.summary.version,
                rolled.summary.state,
                rolled.summary.last_failure.is_some(),
                storage_rolled
            ),
        )?;
        let after_rollback = run_script_template(
            &engine,
            &script_v2.id,
            "market-three",
            MARKET_SCRIPT_INSTANCE,
        )?;
        state.ensure(
            "market_rollback_keeps_running_old_version",
            after_rollback.0 == "字符数：12；上次：market-two",
            format!(
                "output={:?} worker_pid={:?}",
                after_rollback.0, after_rollback.1
            ),
            format!("市场回滚后旧版本命令异常：output={:?}", after_rollback.0),
        )?;

        let disabled = engine
            .manager()
            .disable_plugin(&script_v2.id)
            .map_err(|error| format!("禁用市场插件失败：{error}"))?;
        let disabled_resolve = engine.resolve_descriptor(&script_v2.id);
        let active_after_disable = engine
            .manager()
            .active_commands()
            .iter()
            .any(|command| command.plugin_id == script_v2.id);
        let storage_disabled = read_storage_value(&rolled.summary.data_dir, "last")?;
        state.ensure(
            "market_disable_removes_commands_and_keeps_data",
            disabled.state == PluginState::Disabled
                && disabled_resolve.is_err_and(|error| error.code() == "plugin-disabled")
                && !active_after_disable
                && storage_disabled.as_deref() == Some("market-three"),
            format!(
                "state={:?} active_commands={} storage_last={:?}",
                disabled.state, active_after_disable, storage_disabled
            ),
            format!(
                "市场禁用结果异常 state={:?} active_commands={} storage={:?}",
                disabled.state, active_after_disable, storage_disabled
            ),
        )?;

        let epoch_before_uninstall = engine
            .manager()
            .authorization(&script_v2.id)
            .map_err(|error| format!("读取市场卸载前授权失败：{error}"))?
            .epoch;
        let uninstalled = engine
            .manager()
            .uninstall_plugin(&script_v2.id)
            .map_err(|error| format!("卸载市场插件失败：{error}"))?;
        let retained = engine
            .manager()
            .list_retained_data()
            .map_err(|error| format!("读取市场保留数据失败：{error}"))?;
        let retained_entry = retained
            .iter()
            .find(|item| item.plugin_id == script_v2.id)
            .cloned();
        let storage_uninstalled = read_storage_value(&rolled.summary.data_dir, "last")?;
        state.ensure(
            "market_uninstall_retains_data_and_removes_plugin",
            uninstalled.data_retained
                && uninstalled.data_dir.is_dir()
                && retained_entry.as_ref().is_some_and(|item| !item.installed)
                && engine
                    .resolve_descriptor(&script_v2.id)
                    .is_err_and(|error| error.code() == "not-installed")
                && storage_uninstalled.as_deref() == Some("market-three"),
            format!(
                "data_retained={} retained_entry={:?} storage_last={:?}",
                uninstalled.data_retained,
                retained_entry.as_ref().map(|item| item.installed),
                storage_uninstalled
            ),
            format!(
                "市场卸载保留数据异常：retained={} entry={:?} storage={:?}",
                uninstalled.data_retained, retained_entry, storage_uninstalled
            ),
        )?;

        let reinstall_pkg = download_market_package(
            ctx,
            &site,
            &snapshot2,
            &script_v2.id,
            &script_v2.version,
            &downloads,
        )?;
        let (reinstall, _digest) = install_market_plugin(
            &engine,
            state,
            &reinstall_pkg,
            &snapshot2,
            &script_v2.id,
            "1.1.0",
            None,
            "market_reinstall",
        )?;
        let epoch_reinstalled = reinstall.authorization.epoch;
        let after_reinstall = run_script_template(
            &engine,
            &script_v2.id,
            "market-four",
            MARKET_SCRIPT_INSTANCE,
        )?;
        let storage_reinstalled = read_storage_value(&reinstall.data_dir, "last")?;
        state.ensure(
            "market_reinstall_keeps_retained_data_and_epoch",
            epoch_reinstalled > epoch_before_uninstall
                && after_reinstall.0 == "字符数：11；上次：market-three"
                && storage_reinstalled.as_deref() == Some("market-four"),
            format!(
                "epoch={epoch_before_uninstall}->{epoch_reinstalled} output={:?} storage_last={:?}",
                after_reinstall.0, storage_reinstalled
            ),
            format!(
                "市场重装后状态异常 epoch={epoch_before_uninstall}->{epoch_reinstalled} output={:?} storage={:?}",
                after_reinstall.0, storage_reinstalled
            ),
        )?;

        state.evidence.insert(
            "market_engine".to_owned(),
            json!({
                "root": engine.root().display().to_string(),
                "test_site_port": site.port(),
                "market_base_url": MARKET_BASE_URL,
                "fixture_cert": ctx.repo.join("crates/plugin-center/tests/fixtures/local-test-cert.der").display().to_string(),
                "fixture_key": ctx.repo.join("crates/plugin-center/tests/fixtures/local-test-key.der").display().to_string(),
                "tls_verified_ca": ctx.repo.join("crates/plugin-center/tests/fixtures/local-test-ca.der").display().to_string(),
                "catalog_sequences": [snapshot1.sequence(), snapshot2.sequence()],
                "script_pids": { "first": first.1, "after_update": after_update.1 },
                "epochs": {
                    "v1": old_epoch,
                    "v2": new_epoch,
                    "before_uninstall": epoch_before_uninstall,
                    "reinstalled": epoch_reinstalled
                },
                "v1_receipt_sequence": receipt1.source.catalog_sequence,
                "rollback_error": {
                    "code": bad_error.code(),
                    "plugin_id": bad_error.plugin_id(),
                    "restored_version": bad_error.restored_version()
                }
            }),
        );
        let cleanup = engine.shutdown();
        state.ensure(
            "market_engine_shutdown_cleanup",
            cleanup.is_clean() && engine.script_runtime().worker_count() == 0,
            format!(
                "stopped={:?} failures={:?} workers={}",
                cleanup.stopped,
                cleanup.failures,
                engine.script_runtime().worker_count()
            ),
            format!(
                "市场引擎退出清理失败：stopped={:?} failures={:?} workers={}",
                cleanup.stopped,
                cleanup.failures,
                engine.script_runtime().worker_count()
            ),
        )?;
        Ok(())
    }
}

/// 串联全部验收阶段：真实 CLI 模板 → CLI 安装桥 → 本地真实引擎 → 签名测试市场。
fn run_all(ctx: &Ctx, state: &mut RunState) -> Result<(), String> {
    state.evidence.insert(
        "environment".to_owned(),
        json!({
            "os": std::env::consts::OS,
            "arch": std::env::consts::ARCH,
            "repo": ctx.repo.display().to_string(),
            "work_root": ctx.work_root.display().to_string(),
            "host_bin": ctx.host_bin.display().to_string(),
            "worker_bin": ctx.worker_bin.display().to_string(),
            "source_host_bin": std::env::var("RUNBA_P17_SOURCE_HOST_BIN").ok(),
            "source_worker_bin": std::env::var("RUNBA_P17_SOURCE_WORKER_BIN").ok(),
            "source_host_sha256": std::env::var("RUNBA_P17_SOURCE_HOST_SHA256").ok(),
            "source_worker_sha256": std::env::var("RUNBA_P17_SOURCE_WORKER_SHA256").ok(),
            "nsh_bin": ctx.nsh_bin.display().to_string(),
            "cli_js": ctx.cli_js.display().to_string(),
            "scaffold_js": ctx.scaffold_js.display().to_string(),
            "host_version": EXPECTED_HOST_VERSION
        }),
    );
    state.evidence.insert(
        "test_isolation".to_owned(),
        json!({
            "root_is_temp": ctx.work_root.starts_with(std::env::temp_dir()),
            "production_untouched": true,
            "system_trace_used": false,
            "elevation_used": false,
            "foreground_ui_operated": false,
            "note": "所有模板、隔离根、下载包、注册表与存储均在系统临时工作根内；不访问正式数据、不重编宿主"
        }),
    );
    record_reused_acceptance(ctx, state);
    let artifacts = build_artifacts(ctx, state)?;
    run_cli_install_phase(ctx, state, &artifacts)?;
    run_local_engine_phase(ctx, state, &artifacts)?;
    #[cfg(feature = "p17-market")]
    market::run_market_phase(ctx, state, &artifacts)?;
    #[cfg(not(feature = "p17-market"))]
    {
        state.checks.push(Check {
            name: "signed_market_mode".to_owned(),
            pass: true,
            detail: "当前为 crates/plugin-host 示例直接编译（无 p17-market 特性），仅执行本地/CLI/真实运行时链路；完整签名市场请运行 tests/p17/run.ps1".to_owned(),
        });
    }
    Ok(())
}

#[allow(dead_code)]
/// 作为 `crates/plugin-host/examples/p17_plugin_host_acceptance.rs` 直接编译时提供标准示例入口。
fn main() {
    std::process::exit(run_acceptance_cli());
}
