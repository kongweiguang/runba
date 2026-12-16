// @author kongweiguang

//! P22 性能治理基线基准（Windows 私有桌面 Release）。
//!
//! 在隔离私有桌面与临时数据根内启动真实 `LauncherRuntime` + `LivePlugins` + GPUI
//! D3D11 窗口，测量真实热键唤起至首帧、键入至结果帧可见、冷热启动与索引恢复、
//! 100 个插件清单、连续 1000 次唤起、插件开关 200 次、宿主与脚本工作进程空闲
//! CPU/私有内存以及资源回收。所有窗口与进程只运行在 `RunbaP22-*` 私有桌面与
//! 临时目录，不读写真实配置、剪贴板、桌面或系统启动项。
//!
//! 运行：`cargo run --release --locked -p runba-desktop --example p22_bench -- --report target/p22-bench.json`

#![cfg_attr(not(windows), allow(dead_code, unused_imports))]

use std::fs;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

/// 基准隔离根清理守卫：`run_all` 报错、结果缺失或提前返回时由 Drop 自动删除
/// 临时目录，保证异常路径不会遗留 `%TEMP%\runba-p22-bench-*` 数据。
#[cfg(windows)]
struct TempRootGuard {
    path: PathBuf,
    armed: bool,
}

#[cfg(windows)]
impl TempRootGuard {
    /// 绑定要清理的隔离根；目录可能尚未由子进程创建，drop 时忽略 NotFound。
    fn new(path: PathBuf) -> Self {
        Self { path, armed: true }
    }

    /// 主动清理并解除守卫；返回真实清理错误供基准报告记录。
    fn cleanup(&mut self) -> Option<String> {
        if !self.armed {
            return None;
        }
        self.armed = false;
        match fs::remove_dir_all(&self.path) {
            Ok(()) => None,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
            Err(error) => Some(format!(
                "清理隔离根失败（{}）：{error}",
                self.path.display()
            )),
        }
    }
}

#[cfg(windows)]
impl Drop for TempRootGuard {
    /// 提前返回/panic 路径兜底删除隔离根，避免只依赖正常路径的手工清理。
    fn drop(&mut self) {
        if self.armed {
            let _ = fs::remove_dir_all(&self.path);
            self.armed = false;
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct Check {
    name: String,
    required: bool,
    pass: bool,
    detail: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct SettingsReport {
    fixture_apps: usize,
    manifest_count: usize,
    wake_samples: usize,
    typing_samples: usize,
    toggle_samples: usize,
    idle_seconds: u64,
    refresh_interval_ms: u64,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct EnvironmentReport {
    os: String,
    arch: String,
    crate_version: String,
    desktop: String,
    cpu_identifier: Option<String>,
    logical_cores: Option<usize>,
    gpu: Option<String>,
    refresh_hz: Option<f64>,
    worker_exe: String,
    runba_exe: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct LatencyReport {
    samples: usize,
    min_ms: f64,
    p50_ms: f64,
    p95_ms: f64,
    max_ms: f64,
    mean_ms: f64,
    failed: usize,
    raw_ms: Vec<f64>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct StartupSample {
    total_to_first_frame_ms: f64,
    ready_observed_ms: f64,
    index_restored_from_snapshot: bool,
    index_rebuilt: bool,
    index_entries: usize,
    catalog_entries: usize,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct StartupReport {
    cold: StartupSample,
    warm: Vec<StartupSample>,
    warm_p50_ms: f64,
    warm_p95_ms: f64,
    cold_process_visible_ms: Option<f64>,
    warm_process_visible_ms: Vec<f64>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct IndexRecoveryReport {
    entries: usize,
    scan_rebuild_ms: f64,
    snapshot_restore_ms: f64,
    rebuilt: bool,
    restored_from_snapshot: bool,
    scan_entries: usize,
    restore_entries: usize,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct FramePixelStats {
    width: u32,
    height: u32,
    fnv1a: String,
    non_transparent_ratio: f64,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct FrameReadbackReport {
    available: bool,
    home: Option<FramePixelStats>,
    results: Option<FramePixelStats>,
    changed_pixel_ratio: f64,
    screenshot_dimensions: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct WakeReport {
    samples: usize,
    min_ms: f64,
    p50_ms: f64,
    p95_ms: f64,
    max_ms: f64,
    mean_ms: f64,
    failed: usize,
    raw_ms: Vec<f64>,
    first_frame_visible: bool,
    /// 首次使用窗口前懒加载 GPU 会话的首次显示至首帧毫秒数。
    lazy_first_show_ms: Option<f64>,
    /// 真实隐藏间隔 >2s 的多次热键唤起（含隐藏后首帧）统计。
    hidden_interval: Option<LatencyReport>,
    hidden_interval_gap_ms: u64,
    hidden_interval_min_gap_ms: f64,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct ManifestsReport {
    packages: usize,
    installed: usize,
    install_total_ms: f64,
    reopen_engine_ms: f64,
    list_plugins_ms: f64,
    active_commands_ms: f64,
    listed_plugins: usize,
    active_commands: usize,
    reload_engine_clean: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct PluginToggleReport {
    cycles: usize,
    completed: usize,
    p50_ms: f64,
    p95_ms: f64,
    max_ms: f64,
    mean_ms: f64,
    all_states_correct: bool,
    commands_before: usize,
    commands_disabled: usize,
    commands_enabled: usize,
    worker_count_end: usize,
    private_bytes_before: u64,
    private_bytes_after: u64,
    handles_before: u32,
    handles_after: u32,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct ProcessMetricsReport {
    pid: Option<u32>,
    private_bytes: u64,
    working_set_bytes: u64,
    handles: u32,
    gdi_objects: u32,
    user_objects: u32,
    cpu_time_ms: u64,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct IdleSampleReport {
    duration_s: f64,
    cpu_percent_avg: f64,
    /// 采样窗口的原始 CPU 时间差与平台计时分辨率，便于区分真实占用与量化。
    cpu_time_before_ms: u64,
    cpu_time_after_ms: u64,
    cpu_time_delta_ms: u64,
    worker_cpu_time_delta_ms: Option<u64>,
    combined_cpu_percent_avg: f64,
    combined_private_bytes: u64,
    combined_working_set_bytes: u64,
    process_count: usize,
    cpu_tick_resolution_ms: f64,
    cpu_resolution_percent: f64,
    host: ProcessMetricsReport,
    worker: Option<ProcessMetricsReport>,
    worker_cpu_percent_avg: Option<f64>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct WorkerRecoveryReport {
    worker_pids_before: Vec<u32>,
    worker_alive_after: bool,
    reclaim_ms: f64,
    worker_count_after: usize,
    catalog_removed: bool,
    host_private_bytes_before: u64,
    host_private_bytes_after: u64,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct IdleReport {
    host_no_plugins: IdleSampleReport,
    host_post_stress: IdleSampleReport,
    script_worker_idle: IdleSampleReport,
    worker_recovery: WorkerRecoveryReport,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct ResourceRecoveryReport {
    before: ProcessMetricsReport,
    after: ProcessMetricsReport,
    visible_windows_before: usize,
    visible_windows_after: usize,
    private_bytes_delta: i64,
    handles_delta: i64,
    gdi_delta: i64,
    user_delta: i64,
    worker_count_before: usize,
    worker_count_after: usize,
    cleanup_ui_closed: bool,
    cleanup_hotkey_unregistered: bool,
    cleanup_ipc_stopped: bool,
    cleanup_mutex_released: bool,
    host_error: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct ProcessReport {
    runba_exe: Option<String>,
    cold_start_to_visible_ms: Option<f64>,
    warm_start_to_visible_ms: Vec<f64>,
    warm_p50_ms: f64,
    warm_p95_ms: f64,
    idle_hidden: Option<IdleSampleReport>,
    idle_hidden_after_show: Option<IdleSampleReport>,
    cold_quit_clean: bool,
    warm_quit_clean: bool,
    skipped_reason: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct Report {
    mode: String,
    generated_at_unix_ms: u64,
    settings: SettingsReport,
    environment: EnvironmentReport,
    startup: StartupReport,
    index_recovery: IndexRecoveryReport,
    typing: LatencyReport,
    wake: WakeReport,
    frame_readback: FrameReadbackReport,
    manifests: ManifestsReport,
    plugin_toggles: PluginToggleReport,
    idle: IdleReport,
    resources: ResourceRecoveryReport,
    process: ProcessReport,
    checks: Vec<Check>,
    warnings: Vec<String>,
    failures: Vec<String>,
    targets_met: bool,
    pass: bool,
}

#[derive(Clone, Debug)]
struct Args {
    report: PathBuf,
    fixture_apps: usize,
    manifest_count: usize,
    wake_samples: usize,
    typing_samples: usize,
    toggle_samples: usize,
    idle_seconds: u64,
}

impl Default for Args {
    fn default() -> Self {
        Self {
            report: PathBuf::from("target/p22-bench.json"),
            fixture_apps: 500,
            manifest_count: 100,
            wake_samples: 1000,
            typing_samples: 100,
            toggle_samples: 200,
            idle_seconds: 60,
        }
    }
}

/// 解析基准参数；默认值对应验收口径，允许在本地调试时缩短样本数而不改变报告结构。
fn parse_args() -> Result<Args, String> {
    let mut args = Args::default();
    let mut iterator = std::env::args().skip(1);
    while let Some(arg) = iterator.next() {
        let mut value = |name: &str| -> Result<String, String> {
            iterator.next().ok_or_else(|| format!("{name} 缺少值"))
        };
        match arg.as_str() {
            "--report" => args.report = PathBuf::from(value("--report")?),
            "--fixture-apps" => {
                args.fixture_apps = value("--fixture-apps")?
                    .parse()
                    .map_err(|_| "--fixture-apps 必须是整数".to_owned())?
            }
            "--manifest-count" => {
                args.manifest_count = value("--manifest-count")?
                    .parse()
                    .map_err(|_| "--manifest-count 必须是整数".to_owned())?
            }
            "--wake-samples" => {
                args.wake_samples = value("--wake-samples")?
                    .parse()
                    .map_err(|_| "--wake-samples 必须是整数".to_owned())?
            }
            "--typing-samples" => {
                args.typing_samples = value("--typing-samples")?
                    .parse()
                    .map_err(|_| "--typing-samples 必须是整数".to_owned())?
            }
            "--toggle-samples" => {
                args.toggle_samples = value("--toggle-samples")?
                    .parse()
                    .map_err(|_| "--toggle-samples 必须是整数".to_owned())?
            }
            "--idle-seconds" => {
                args.idle_seconds = value("--idle-seconds")?
                    .parse()
                    .map_err(|_| "--idle-seconds 必须是整数".to_owned())?
            }
            "--help" | "-h" => return Err("help".to_owned()),
            other => return Err(format!("未知参数：{other}")),
        }
    }
    if args.wake_samples == 0
        || args.typing_samples == 0
        || args.toggle_samples == 0
        || args.fixture_apps < 10
        || args.manifest_count < 2
        || args.idle_seconds == 0
        || args.idle_seconds > 120
    {
        return Err(
            "样本数必须为正，fixture-apps>=10，manifest-count>=2，idle-seconds 在 1..=120"
                .to_owned(),
        );
    }
    Ok(args)
}

/// 构造最小合法 Windows `.lnk`，只写入隔离夹具目录供真实 P07 索引发现。
#[cfg(windows)]
fn write_lnk(directory: &Path, stem: &str, target: &Path, args: &str, icon: &Path) -> PathBuf {
    let target = target.to_string_lossy().into_owned();
    let icon = icon.to_string_lossy().into_owned();
    let flags = 0x0000_0002u32 | 0x0000_0080u32 | 0x0000_0020u32 | 0x0000_0040u32;
    let mut header = vec![0u8; 0x4C];
    header[0..4].copy_from_slice(&0x4Cu32.to_le_bytes());
    header[4..20].copy_from_slice(&[
        0x01, 0x14, 0x02, 0x00, 0x00, 0x00, 0x00, 0x00, 0xC0, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
        0x46,
    ]);
    header[20..24].copy_from_slice(&flags.to_le_bytes());
    let mut info = vec![0u8; 0x24];
    let mut data = Vec::new();
    for unit in target.encode_utf16() {
        data.extend_from_slice(&unit.to_le_bytes());
    }
    data.extend_from_slice(&0u16.to_le_bytes());
    let suffix_offset = 0x24u32 + data.len() as u32;
    data.extend_from_slice(&0u16.to_le_bytes());
    let info_size = (0x24 + data.len()) as u32;
    info[0..4].copy_from_slice(&info_size.to_le_bytes());
    info[4..8].copy_from_slice(&0x24u32.to_le_bytes());
    info[8..12].copy_from_slice(&1u32.to_le_bytes());
    info[16..20].copy_from_slice(&0x24u32.to_le_bytes());
    info[24..28].copy_from_slice(&suffix_offset.to_le_bytes());
    info[28..32].copy_from_slice(&0x24u32.to_le_bytes());
    info[32..36].copy_from_slice(&suffix_offset.to_le_bytes());
    info.extend_from_slice(&data);
    let mut strings = Vec::new();
    let mut push_string = |value: &str| {
        let units: Vec<u16> = value.encode_utf16().collect();
        strings.extend_from_slice(&(units.len() as u16).to_le_bytes());
        for unit in units {
            strings.extend_from_slice(&unit.to_le_bytes());
        }
    };
    // 各夹具使用不同参数，确保 P07 按真实启动目标去重时保留为独立条目。
    push_string(args);
    push_string(&icon);
    let mut bytes = header;
    bytes.extend_from_slice(&info);
    bytes.extend_from_slice(&strings);
    let path = directory.join(format!("{stem}.lnk"));
    fs::write(&path, bytes).expect("写入隔离快捷方式");
    path
}

/// 写出真实 Deflate `.runba` 包，只写当前基准临时目录。
fn write_runba_package(
    root: &Path,
    name: &str,
    manifest: &serde_json::Value,
    files: &[(&str, &[u8])],
) -> Result<PathBuf, String> {
    use zip::write::SimpleFileOptions;
    use zip::{CompressionMethod, ZipWriter};
    let mut writer = ZipWriter::new(std::io::Cursor::new(Vec::new()));
    let options = SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);
    let manifest_bytes = serde_json::to_vec(manifest).map_err(|error| error.to_string())?;
    writer
        .start_file("plugin.json", options)
        .map_err(|error| format!("写清单失败：{error}"))?;
    writer
        .write_all(&manifest_bytes)
        .map_err(|error| format!("写清单内容失败：{error}"))?;
    for (path, bytes) in files {
        writer
            .start_file(*path, options)
            .map_err(|error| format!("写包内文件 {path} 失败：{error}"))?;
        writer
            .write_all(bytes)
            .map_err(|error| format!("写包内文件内容 {path} 失败：{error}"))?;
    }
    let bytes = writer
        .finish()
        .map_err(|error| format!("完成 ZIP 失败：{error}"))?
        .into_inner();
    let path = root.join(name);
    fs::write(&path, bytes).map_err(|error| format!("写入测试包失败：{error}"))?;
    Ok(path)
}

/// 生成操作型清单夹具：每包一个 action 命令，权限为空，用于规模与开关压力。
#[cfg(windows)]
fn create_action_packages(root: &Path, count: usize) -> Result<Vec<PathBuf>, String> {
    let packages = root.join("packages");
    fs::create_dir_all(&packages).map_err(|error| format!("创建包目录失败：{error}"))?;
    let mut paths = Vec::with_capacity(count);
    for index in 0..count {
        let id = format!("dev.runba.p22.action.p{index:03}");
        let manifest = serde_json::json!({
            "schemaVersion": 1,
            "id": id,
            "name": format!("P22 动作 {index:03}"),
            "version": "1.0.0",
            "description": "P22 性能基准操作型清单夹具",
            "author": "Runba Test",
            "license": "MIT",
            "apiVersion": 1,
            "minHostVersion": "0.1.0",
            "platforms": ["windows", "macos", "linux"],
            "runtime": "action",
            "commands": [{
                "id": "run",
                "title": format!("P22 动作 {index:03}"),
                "keywords": [format!("p22act{index:03}")],
                "accepts": ["empty"],
                "mode": "action",
                "actions": [{ "kind": "copy-text", "text": "p22-action" }]
            }],
            "permissions": []
        });
        let path = write_runba_package(
            &packages,
            &format!("p22-action-{index:03}.runba"),
            &manifest,
            &[],
        )?;
        paths.push(path);
    }
    Ok(paths)
}

/// 生成带真实脚本入口的测试插件，用于验证工作进程空闲资源与回收。
#[cfg(windows)]
fn create_script_package(root: &Path) -> Result<PathBuf, String> {
    let packages = root.join("packages");
    fs::create_dir_all(&packages).map_err(|error| format!("创建包目录失败：{error}"))?;
    let manifest = serde_json::json!({
        "schemaVersion": 1,
        "id": "dev.runba.p22.script",
        "name": "P22 脚本工作进程",
        "version": "1.0.0",
        "description": "P22 宿主与脚本工作进程空闲资源验证",
        "author": "Runba Test",
        "license": "MIT",
        "apiVersion": 1,
        "minHostVersion": "0.1.0",
        "platforms": ["windows", "macos", "linux"],
        "runtime": "script",
        "entry": "dist/main.js",
        "commands": [{
            "id": "run",
            "title": "P22 脚本",
            "keywords": ["p22script"],
            "accepts": ["text"],
            "mode": "action",
            "permissions": []
        }],
        "permissions": []
    });
    write_runba_package(
        &packages,
        "p22-script.runba",
        &manifest,
        &[(
            "dist/main.js",
            br#"globalThis.runbaMain = async function (request) {
  var text = String(request.context && request.context.text ? request.context.text : "");
  return { kind: "text", text: "P22:" + text };
};"#,
        )],
    )
}

/// 生成固定数量的隔离应用快捷方式，供真实 P07 扫描、快照恢复与搜索渲染。
#[cfg(windows)]
fn create_fixture_apps(root: &Path, count: usize) -> Result<PathBuf, String> {
    let apps = root.join("apps");
    fs::create_dir_all(&apps).map_err(|error| format!("创建夹具应用目录失败：{error}"))?;
    let icon = root.join("fixture-icon.png");
    let icon_bytes: &[u8] = include_bytes!("../../launcher-view/assets/icons/calculator.png");
    fs::write(&icon, icon_bytes).map_err(|error| format!("写夹具图标失败：{error}"))?;
    let target =
        std::env::current_exe().map_err(|error| format!("获取当前程序路径失败：{error}"))?;
    for index in 0..count {
        write_lnk(
            &apps,
            &format!("P22 App {index:03}"),
            &target,
            &format!("--p22-fixture={index:03}"),
            &icon,
        );
    }
    Ok(apps)
}

/// 定位构建产物中的脚本工作进程；缺失时返回构建提示，不借用其他目录副本。
#[cfg(windows)]
fn resolve_script_worker() -> Result<PathBuf, String> {
    let exe_name = format!("runba-script-worker{}", std::env::consts::EXE_SUFFIX);
    if let Some(configured) = std::env::var_os("RUNBA_SCRIPT_WORKER") {
        let path = PathBuf::from(configured);
        if path.is_file() {
            return Ok(path);
        }
    }
    let current =
        std::env::current_exe().map_err(|error| format!("获取当前程序路径失败：{error}"))?;
    let mut directory = current.parent();
    for _ in 0..5 {
        let dir = directory.ok_or_else(|| "无法推导 target 目录".to_owned())?;
        let candidate = dir.join(&exe_name);
        if candidate.is_file() {
            return Ok(candidate);
        }
        directory = dir.parent();
    }
    Err("找不到 runba-script-worker：请先构建 cargo build --release --locked -p runba-script-runtime --bin runba-script-worker".to_owned())
}

/// 定位真实 `runba` 可执行文件；仅用于可选进程级冷热启动测量。
#[cfg(windows)]
fn resolve_runba_exe() -> Option<PathBuf> {
    if let Some(path) = std::env::var_os("CARGO_BIN_EXE_runba") {
        let path = PathBuf::from(path);
        if path.is_file() {
            return Some(path);
        }
    }
    let current = std::env::current_exe().ok()?;
    let release = current.parent()?.parent()?;
    let candidate = release.join(if cfg!(windows) { "runba.exe" } else { "runba" });
    candidate.is_file().then_some(candidate)
}

/// 计算分位数（最近秩），空样本返回 0，避免报告出现 NaN。
fn percentile(sorted: &[f64], p: f64) -> f64 {
    if sorted.is_empty() {
        return 0.0;
    }
    let rank = ((p * sorted.len() as f64).ceil() as usize).saturating_sub(1);
    sorted[rank.min(sorted.len() - 1)]
}

/// 汇总延迟样本，保持原始样本便于复核门限与回归波动。
fn summarize_latency(mut samples: Vec<f64>, failed: usize) -> LatencyReport {
    let count = samples.len();
    let mean_ms = if count == 0 {
        0.0
    } else {
        samples.iter().sum::<f64>() / count as f64
    };
    samples.sort_by(|a, b| a.total_cmp(b));
    LatencyReport {
        samples: count,
        min_ms: samples.first().copied().unwrap_or(0.0),
        p50_ms: percentile(&samples, 0.50),
        p95_ms: percentile(&samples, 0.95),
        max_ms: samples.last().copied().unwrap_or(0.0),
        mean_ms,
        failed,
        raw_ms: samples,
    }
}

/// 像素 FNV-1a 哈希与不透明占比：无需新增依赖即可验证真实 D3D 读回帧非空且随结果变化。
#[cfg(windows)]
fn image_stats(image: &image::RgbaImage) -> (FramePixelStats, Vec<u8>) {
    let mut hash: u64 = 0xcbf29ce484222325;
    let mut non_transparent = 0usize;
    let total = (image.width() as usize) * (image.height() as usize);
    for pixel in image.pixels() {
        if pixel[3] != 0 {
            non_transparent += 1;
        }
        for byte in pixel.0 {
            hash ^= u64::from(byte);
            hash = hash.wrapping_mul(0x100000001b3);
        }
    }
    let stats = FramePixelStats {
        width: image.width(),
        height: image.height(),
        fnv1a: format!("{hash:016x}"),
        non_transparent_ratio: if total == 0 {
            0.0
        } else {
            non_transparent as f64 / total as f64
        },
    };
    (stats, image.as_raw().clone())
}

/// 统计两张同尺寸截图发生变化的像素比例，确认搜索帧内容真实可见。
#[cfg(windows)]
fn changed_pixel_ratio(left: &[u8], right: &[u8]) -> f64 {
    let pixels = left.len().min(right.len()) / 4;
    if pixels == 0 {
        return 0.0;
    }
    let mut changed = 0usize;
    for index in 0..pixels {
        let offset = index * 4;
        if left[offset..offset + 4] != right[offset..offset + 4] {
            changed += 1;
        }
    }
    changed as f64 / pixels as f64
}

#[cfg(not(windows))]
fn main() {
    eprintln!("P22 性能基准当前只在 Windows 私有桌面主机运行");
    std::process::exit(2);
}

#[cfg(windows)]
mod win {
    use std::ffi::{OsStr, c_void};
    use std::mem::size_of;
    use std::ptr;

    use super::*;
    use std::os::windows::io::AsRawHandle;

    use windows_sys::Win32::Foundation::{
        CloseHandle, FILETIME, GetLastError, HANDLE, HANDLE_FLAG_INHERIT, HWND,
        SetHandleInformation, WAIT_OBJECT_0, WAIT_TIMEOUT,
    };
    use windows_sys::Win32::System::JobObjects::{
        AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
        JOBOBJECT_BASIC_ACCOUNTING_INFORMATION, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
        JobObjectBasicAccountingInformation, JobObjectExtendedLimitInformation,
        QueryInformationJobObject, SetInformationJobObject, TerminateJobObject,
    };
    use windows_sys::Win32::System::ProcessStatus::{
        K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS, PROCESS_MEMORY_COUNTERS_EX,
    };
    use windows_sys::Win32::System::StationsAndDesktops::{
        CloseDesktop, CreateDesktopW, GetThreadDesktop, GetUserObjectInformationW, UOI_NAME,
    };
    use windows_sys::Win32::System::Threading::{
        CREATE_NO_WINDOW, CREATE_SUSPENDED, CreateProcessW, GR_GDIOBJECTS, GR_USEROBJECTS,
        GetCurrentProcess, GetCurrentThreadId, GetExitCodeProcess, GetGuiResources,
        GetProcessHandleCount, GetProcessTimes, OpenProcess, PROCESS_INFORMATION,
        PROCESS_QUERY_INFORMATION, PROCESS_VM_READ, ResumeThread, STARTF_USESTDHANDLES,
        STARTUPINFOW, TerminateProcess, WaitForSingleObject,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        EnumWindows, GetClassNameW, GetWindowTextW, GetWindowThreadProcessId, IsWindowVisible,
        PostMessageW, WM_HOTKEY,
    };

    /// 转 NUL 结尾 UTF-16，供 Win32 W 接口使用。
    fn wide(text: &str) -> Vec<u16> {
        text.encode_utf16().chain(std::iter::once(0)).collect()
    }

    /// 按 Windows 命令行规则引用单个参数，避免空格路径破坏子进程启动。
    fn quote_arg(arg: &OsStr) -> String {
        let text = arg.to_string_lossy();
        if text.is_empty() {
            return "\"\"".to_owned();
        }
        if !text.chars().any(|ch| ch.is_whitespace() || ch == '"') {
            return text.into_owned();
        }
        let mut result = String::from("\"");
        let mut backslashes = 0usize;
        for ch in text.chars() {
            if ch == '\\' {
                backslashes += 1;
            } else if ch == '"' {
                result.extend(std::iter::repeat_n('\\', backslashes * 2 + 1));
                result.push('"');
                backslashes = 0;
            } else {
                result.extend(std::iter::repeat_n('\\', backslashes));
                result.push(ch);
                backslashes = 0;
            }
        }
        result.extend(std::iter::repeat_n('\\', backslashes * 2));
        result.push('"');
        result
    }

    /// 读取当前线程所属桌面名，确认基准只运行在私有桌面。
    pub fn current_desktop_name() -> Option<String> {
        // SAFETY: 只查询当前线程桌面只读对象名到栈上定长 UTF-16 缓冲区。
        unsafe {
            let desktop = GetThreadDesktop(GetCurrentThreadId());
            if desktop.is_null() {
                return None;
            }
            let mut buffer = [0u16; 256];
            let mut needed = 0u32;
            let ok = GetUserObjectInformationW(
                desktop as HANDLE,
                UOI_NAME,
                buffer.as_mut_ptr() as *mut c_void,
                (buffer.len() * size_of::<u16>()) as u32,
                &mut needed,
            );
            if ok == 0 {
                return None;
            }
            let len = buffer
                .iter()
                .position(|&unit| unit == 0)
                .unwrap_or(buffer.len());
            Some(String::from_utf16_lossy(&buffer[..len]))
        }
    }

    /// 私有桌面基准子进程最长运行时间；超时后终止整个 Job 树并清理临时根，
    /// 避免基准子进程挂起时父进程无限等待。
    const PRIVATE_DESKTOP_TIMEOUT: Duration = Duration::from_secs(30 * 60);

    /// 有界等待指定进程句柄；返回 WaitForSingleObject 的等待码，超时不等同失败。
    fn wait_process(handle: HANDLE, timeout: Duration) -> u32 {
        let wait_ms = timeout.as_millis().min(u32::MAX as u128) as u32;
        // SAFETY: 句柄由调用方持有且有效；等待不会修改进程状态。
        unsafe { WaitForSingleObject(handle, wait_ms) }
    }

    /// 有界等待 Job 活动进程归零，确认进程树回收后再关闭私有桌面/隔离根。
    fn wait_job_empty(job: &JobGuard, timeout: Duration) -> bool {
        let deadline = Instant::now() + timeout;
        loop {
            if matches!(job.active_processes(), Ok(0)) {
                return true;
            }
            if Instant::now() >= deadline {
                return false;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    /// 私有桌面/真实 runba 子进程共用的 Job Object 守卫。
    ///
    /// 创建时设置 `KILL_ON_JOB_CLOSE`，子进程先挂起创建再分配给 Job，随后才
    /// 恢复线程，保证进程第一条指令起就受 Job 生命周期约束；父进程被强杀、
    /// 超时终止或守卫释放句柄时，Windows 自动回收整棵进程树，不静默降级为
    /// 无 Job 保护的启动路径。
    struct JobGuard {
        handle: HANDLE,
    }

    impl JobGuard {
        /// 创建启用 `KILL_ON_JOB_CLOSE` 的匿名 Job；句柄创建或配置失败直接报错。
        fn create() -> Result<Self, String> {
            // SAFETY: 空安全属性与匿名对象名创建独立 Job；无效句柄按错误返回。
            let handle = unsafe { CreateJobObjectW(ptr::null(), ptr::null()) };
            if handle.is_null() {
                return Err(format!(
                    "CreateJobObjectW 失败：{}",
                    std::io::Error::last_os_error()
                ));
            }
            let job = Self { handle };
            let mut limits: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = unsafe { std::mem::zeroed() };
            limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
            // SAFETY: limits 为栈上有效结构，大小与信息类匹配；句柄由本守卫独占。
            let configured = unsafe {
                SetInformationJobObject(
                    job.handle,
                    JobObjectExtendedLimitInformation,
                    &limits as *const _ as *const c_void,
                    size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
                )
            };
            if configured == 0 {
                return Err(format!(
                    "SetInformationJobObject(KILL_ON_JOB_CLOSE) 失败：{}",
                    std::io::Error::last_os_error()
                ));
            }
            Ok(job)
        }

        /// 在恢复子进程线程前把其加入 Job；失败由调用方终止挂起进程并报错。
        fn assign(&self, process: HANDLE) -> Result<(), String> {
            // SAFETY: job.handle 与 process 均为有效且未关闭句柄。
            let assigned = unsafe { AssignProcessToJobObject(self.handle, process) };
            if assigned == 0 {
                return Err(format!(
                    "AssignProcessToJobObject 失败：{}",
                    std::io::Error::last_os_error()
                ));
            }
            Ok(())
        }

        /// 显式终止 Job 内所有进程；超时或等待失败路径用它立即回收整棵进程树。
        fn terminate(&self, exit_code: u32) -> Result<(), String> {
            // SAFETY: job.handle 有效；TerminateJobObject 结束 Job 内全部进程。
            let terminated = unsafe { TerminateJobObject(self.handle, exit_code) };
            if terminated == 0 {
                return Err(format!(
                    "TerminateJobObject 失败：{}",
                    std::io::Error::last_os_error()
                ));
            }
            Ok(())
        }

        /// 查询 Job 当前活动进程数，用于确认进程树已回收而不是只结束根进程。
        fn active_processes(&self) -> Result<u32, String> {
            let mut info: JOBOBJECT_BASIC_ACCOUNTING_INFORMATION = unsafe { std::mem::zeroed() };
            let mut returned = 0u32;
            // SAFETY: info 为栈上有效结构，大小与信息类匹配；只读查询 Job 计数。
            let queried = unsafe {
                QueryInformationJobObject(
                    self.handle,
                    JobObjectBasicAccountingInformation,
                    &mut info as *mut _ as *mut c_void,
                    size_of::<JOBOBJECT_BASIC_ACCOUNTING_INFORMATION>() as u32,
                    &mut returned,
                )
            };
            if queried == 0 {
                return Err(format!(
                    "QueryInformationJobObject 失败：{}",
                    std::io::Error::last_os_error()
                ));
            }
            Ok(info.ActiveProcesses)
        }
    }

    impl Drop for JobGuard {
        /// 关闭 Job 句柄；`KILL_ON_JOB_CLOSE` 在这里兜底终止任何仍存活的子进程树，
        /// 覆盖正常退出、超时、父进程提前返回及进程被终止时的句柄关闭路径。
        fn drop(&mut self) {
            // SAFETY: handle 由本守卫创建且仅关闭一次。
            unsafe { CloseHandle(self.handle) };
        }
    }

    /// 创建私有桌面并把自身重启到该桌面；退出/超时后终止 Job 树、关闭桌面并返回退出码。
    pub fn run_on_private_desktop() -> Result<u32, String> {
        let exe = std::env::current_exe().map_err(|error| format!("获取自身路径失败：{error}"))?;
        let desktop_name = format!("RunbaP22-{}", std::process::id());
        let desktop_wide = wide(&desktop_name);
        // 父进程预先生成隔离根路径并通过环境交给子进程：子进程被超时终止时
        // 无法执行自己的 RAII 清理，由父进程在 Job 回收后兜底删除临时数据。
        let root = std::env::temp_dir().join(format!(
            "runba-p22-bench-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|duration| duration.as_nanos())
                .unwrap_or(0)
        ));
        let mut root_guard = TempRootGuard::new(root.clone());
        let job = JobGuard::create()?;
        // SAFETY: 只设置当前基准父进程环境，子进程继承私有桌面标记与隔离根路径。
        unsafe {
            std::env::set_var("RUNBA_P22_ON_PRIVATE_DESKTOP", "1");
            std::env::set_var("RUNBA_P22_DESKTOP_NAME", &desktop_name);
            std::env::set_var("RUNBA_P22_BENCH_ROOT", &root);
        }
        // SAFETY: CreateDesktopW 创建独立桌面对象，不切换用户桌面。
        let desktop = unsafe {
            CreateDesktopW(
                desktop_wide.as_ptr(),
                ptr::null(),
                ptr::null(),
                0,
                0x1000_0000,
                ptr::null(),
            )
        };
        if desktop.is_null() {
            return Err(format!(
                "CreateDesktopW 失败：{}",
                std::io::Error::last_os_error()
            ));
        }
        let mut command_line = quote_arg(exe.as_os_str());
        for arg in std::env::args_os().skip(1) {
            command_line.push(' ');
            command_line.push_str(&quote_arg(&arg));
        }
        let mut cmdline_wide = wide(&command_line);
        let mut startup: STARTUPINFOW = unsafe { std::mem::zeroed() };
        startup.cb = size_of::<STARTUPINFOW>() as u32;
        startup.lpDesktop = desktop_wide.as_ptr() as *mut u16;
        let mut process: PROCESS_INFORMATION = unsafe { std::mem::zeroed() };
        // SAFETY: 命令行可写且以 NUL 结尾；先挂起创建以便未运行前加入 Job。
        let created = unsafe {
            CreateProcessW(
                ptr::null(),
                cmdline_wide.as_mut_ptr(),
                ptr::null(),
                ptr::null(),
                0,
                CREATE_SUSPENDED,
                ptr::null(),
                ptr::null(),
                &startup,
                &mut process,
            )
        };
        if created == 0 {
            let error = std::io::Error::last_os_error();
            // SAFETY: desktop 由本函数创建，仅关闭一次。
            unsafe { CloseDesktop(desktop) };
            return Err(format!("CreateProcessW 失败：{error}"));
        }
        if let Err(error) = job.assign(process.hProcess) {
            // SAFETY: 挂起进程尚未运行；失败路径终止并关闭其句柄与私有桌面。
            unsafe {
                TerminateProcess(process.hProcess, 1);
                WaitForSingleObject(process.hProcess, 5000);
                CloseHandle(process.hThread);
                CloseHandle(process.hProcess);
                CloseDesktop(desktop);
            }
            return Err(format!("将基准子进程加入 Job 失败：{error}"));
        }
        // SAFETY: 线程句柄只用于恢复运行，恢复后立即关闭；失败按终止路径回收。
        let resumed = unsafe { ResumeThread(process.hThread) };
        if resumed == u32::MAX {
            let error = std::io::Error::last_os_error();
            let _ = job.terminate(1);
            unsafe {
                WaitForSingleObject(process.hProcess, 5000);
                CloseHandle(process.hThread);
                CloseHandle(process.hProcess);
                CloseDesktop(desktop);
            }
            return Err(format!("恢复基准子进程线程失败：{error}"));
        }
        // SAFETY: 线程句柄不再需要，进程句柄继续用于有界等待与回收。
        unsafe { CloseHandle(process.hThread) };
        let wait = wait_process(process.hProcess, PRIVATE_DESKTOP_TIMEOUT);
        let mut error = None;
        let mut code = 0u32;
        if wait == WAIT_OBJECT_0 {
            // SAFETY: 进程已信号化退出，读取其真实退出码。
            let read = unsafe { GetExitCodeProcess(process.hProcess, &mut code) };
            if read == 0 {
                error = Some(format!(
                    "读取私有桌面基准子进程退出码失败：{}",
                    std::io::Error::last_os_error()
                ));
            }
        } else if wait == WAIT_TIMEOUT {
            error = Some(format!(
                "私有桌面基准子进程超过 {} 秒未结束，已终止进程树",
                PRIVATE_DESKTOP_TIMEOUT.as_secs()
            ));
        } else {
            error = Some(format!(
                "等待私有桌面基准子进程失败：{}",
                std::io::Error::last_os_error()
            ));
        }
        // 即使根进程正常退出，也终止 Job 中可能遗留的后代并等待活动进程归零，
        // 再关闭桌面与隔离根，避免异常路径只结束根进程而留下私有桌面孤儿。
        // 正常退出后 Job 已空时跳过 TerminateJobObject，避免把空 Job 的返回码
        // 误判为回收失败而把成功基准改写成错误。
        let tree_exit_code = if wait == WAIT_TIMEOUT { 124 } else { 137 };
        let has_active = !matches!(job.active_processes(), Ok(0));
        if has_active
            && let Err(terminate_error) = job.terminate(tree_exit_code)
            && error.is_none()
        {
            error = Some(format!("回收基准 Job 进程树失败：{terminate_error}"));
        }
        if !wait_job_empty(&job, Duration::from_secs(5)) && error.is_none() {
            error = Some("基准 Job 回收后仍有活动进程".to_owned());
        }
        // SAFETY: 进程句柄与桌面均由本函数创建且仅关闭一次。
        unsafe {
            CloseHandle(process.hProcess);
            CloseDesktop(desktop);
        }
        drop(job);
        if let Some(cleanup_error) = root_guard.cleanup()
            && error.is_none()
        {
            error = Some(cleanup_error);
        }
        match error {
            Some(error) => Err(error),
            None => Ok(code),
        }
    }

    /// 向隐藏宿主窗口投递真实 WM_HOTKEY，路径与 P21 独立快捷键验收一致。
    pub fn post_hotkey(hwnd_raw: isize, id: usize) -> Result<(), String> {
        let hwnd = hwnd_raw as HWND;
        // SAFETY: 只向当前私有桌面上的本进程隐藏宿主窗口投递热键消息。
        let posted = unsafe { PostMessageW(hwnd, WM_HOTKEY, id, 0) };
        if posted == 0 {
            return Err(format!(
                "PostMessageW WM_HOTKEY 失败：{}",
                std::io::Error::last_os_error()
            ));
        }
        Ok(())
    }

    /// 进程快照：私有提交、工作集、句柄、GDI/USER 对象与累计 CPU 时间。
    pub fn snapshot_process(pid: Option<u32>) -> Result<ProcessMetricsReport, String> {
        let mut handle = unsafe { GetCurrentProcess() };
        let mut owned = false;
        if let Some(pid) = pid {
            // SAFETY: 同用户进程查询句柄；失败时返回错误而不读取无效句柄。
            handle = unsafe { OpenProcess(PROCESS_QUERY_INFORMATION | PROCESS_VM_READ, 0, pid) };
            if handle.is_null() {
                return Err(format!(
                    "OpenProcess({pid}) 失败：{}",
                    std::io::Error::last_os_error()
                ));
            }
            owned = true;
        }
        let result = (|| -> Result<ProcessMetricsReport, String> {
            let mut memory: PROCESS_MEMORY_COUNTERS_EX = unsafe { std::mem::zeroed() };
            memory.cb = size_of::<PROCESS_MEMORY_COUNTERS_EX>() as u32;
            // SAFETY: cb 已按 EX 结构大小填写，缓冲区由栈上变量提供。
            let ok = unsafe {
                K32GetProcessMemoryInfo(
                    handle,
                    &mut memory as *mut PROCESS_MEMORY_COUNTERS_EX as *mut PROCESS_MEMORY_COUNTERS,
                    memory.cb,
                )
            };
            if ok == 0 {
                return Err(format!(
                    "GetProcessMemoryInfo 失败：{}",
                    std::io::Error::last_os_error()
                ));
            }
            let mut handles = 0u32;
            // SAFETY: 输出指针指向栈上有效 u32。
            let handles_ok = unsafe { GetProcessHandleCount(handle, &mut handles) };
            if handles_ok == 0 {
                return Err(format!(
                    "GetProcessHandleCount 失败：{}",
                    std::io::Error::last_os_error()
                ));
            }
            let mut creation = FILETIME {
                dwLowDateTime: 0,
                dwHighDateTime: 0,
            };
            let mut exit = FILETIME {
                dwLowDateTime: 0,
                dwHighDateTime: 0,
            };
            let mut kernel = FILETIME {
                dwLowDateTime: 0,
                dwHighDateTime: 0,
            };
            let mut user = FILETIME {
                dwLowDateTime: 0,
                dwHighDateTime: 0,
            };
            // SAFETY: 四个输出结构均为栈上有效对象。
            let times_ok = unsafe {
                GetProcessTimes(handle, &mut creation, &mut exit, &mut kernel, &mut user)
            };
            if times_ok == 0 {
                return Err(format!(
                    "GetProcessTimes 失败：{}",
                    std::io::Error::last_os_error()
                ));
            }
            let ticks = |time: &FILETIME| -> u64 {
                (u64::from(time.dwHighDateTime) << 32) | u64::from(time.dwLowDateTime)
            };
            let cpu_time_ms = (ticks(&kernel) + ticks(&user)) / 10_000;
            // SAFETY: 只读查询当前/目标进程 GUI 资源计数，无副作用。
            let gdi_objects = unsafe { GetGuiResources(handle, GR_GDIOBJECTS) };
            // SAFETY: 同上，查询 USER 对象计数。
            let user_objects = unsafe { GetGuiResources(handle, GR_USEROBJECTS) };
            Ok(ProcessMetricsReport {
                pid: pid.or(Some(std::process::id())),
                private_bytes: memory.PrivateUsage as u64,
                working_set_bytes: memory.WorkingSetSize as u64,
                handles,
                gdi_objects,
                user_objects,
                cpu_time_ms,
            })
        })();
        if owned {
            // SAFETY: owned 为真时句柄由本函数打开，仅关闭一次。
            unsafe { CloseHandle(handle) };
        }
        result
    }

    /// 判断指定 PID 是否仍存活；OpenProcess 失败按已退出处理但区分错误码。
    pub fn process_alive(pid: u32) -> bool {
        // SAFETY: 只查询目标进程状态，随后立即关闭句柄。
        let handle = unsafe {
            OpenProcess(
                windows_sys::Win32::System::Threading::PROCESS_QUERY_LIMITED_INFORMATION
                    | 0x0010_0000,
                0,
                pid,
            )
        };
        if handle.is_null() {
            // 5=拒绝访问（仍可能存活），其余如 87 表示进程不存在。
            return unsafe { GetLastError() } == 5;
        }
        // SAFETY: 句柄有效；0ms 等待判断是否已信号化（退出）。
        let alive = unsafe { WaitForSingleObject(handle, 0) != WAIT_OBJECT_0 };
        // SAFETY: 仅关闭本函数打开的句柄。
        unsafe { CloseHandle(handle) };
        alive
    }

    /// 计算两次快照之间进程平均 CPU 百分比（100% 表示占满一个逻辑核心）。
    pub fn cpu_percent(
        before: &ProcessMetricsReport,
        after: &ProcessMetricsReport,
        elapsed: Duration,
    ) -> f64 {
        let elapsed_ms = elapsed.as_secs_f64() * 1000.0;
        if elapsed_ms <= 0.0 || after.cpu_time_ms <= before.cpu_time_ms {
            return 0.0;
        }
        (after.cpu_time_ms - before.cpu_time_ms) as f64 / elapsed_ms * 100.0
    }

    /// 统计指定进程当前可见的 GPUI 启动器窗口数，用于确认隐藏与回收后无残留窗口。
    ///
    /// 仅统计 `GpuiFast::Window` 类，避免把私有桌面上同进程的 Windows 输入指示
    /// 浮层误计为启动器窗口。
    pub fn visible_window_count(pid: u32) -> usize {
        struct Context {
            pid: u32,
            count: usize,
        }
        unsafe extern "system" fn callback(hwnd: HWND, lparam: isize) -> i32 {
            // SAFETY: 枚举回调的 lparam 指向调用栈上的 Context，仅同步访问。
            let context = unsafe { &mut *(lparam as *mut Context) };
            let mut window_pid = 0u32;
            // SAFETY: hwnd 为系统枚举提供的有效窗口句柄。
            unsafe { GetWindowThreadProcessId(hwnd, &mut window_pid) };
            if window_pid == context.pid && unsafe { IsWindowVisible(hwnd) } != 0 {
                let mut class = [0u16; 128];
                // SAFETY: 只读类名到本地缓冲区。
                let class_len =
                    unsafe { GetClassNameW(hwnd, class.as_mut_ptr(), class.len() as i32) };
                let class = String::from_utf16_lossy(&class[..class_len.max(0) as usize]);
                if class == "GpuiFast::Window" {
                    context.count += 1;
                }
            }
            1
        }
        let mut context = Context { pid, count: 0 };
        // SAFETY: 回调只写栈上 Context，枚举期间同步执行。
        unsafe {
            EnumWindows(Some(callback), &mut context as *mut Context as isize);
        }
        context.count
    }

    /// 列出指定进程可见顶层窗口的类名与标题，供基准诊断残留窗口来源。
    pub fn visible_window_descriptions(pid: u32) -> Vec<String> {
        struct Context {
            pid: u32,
            rows: Vec<String>,
        }
        unsafe extern "system" fn callback(hwnd: HWND, lparam: isize) -> i32 {
            // SAFETY: 枚举回调的 lparam 指向调用栈上的 Context，仅同步访问。
            let context = unsafe { &mut *(lparam as *mut Context) };
            let mut window_pid = 0u32;
            // SAFETY: hwnd 为系统枚举提供的有效窗口句柄。
            unsafe { GetWindowThreadProcessId(hwnd, &mut window_pid) };
            if window_pid == context.pid && unsafe { IsWindowVisible(hwnd) } != 0 {
                let mut title = [0u16; 256];
                let mut class = [0u16; 256];
                // SAFETY: 只读取窗口标题与类名到本地缓冲区。
                let title_len =
                    unsafe { GetWindowTextW(hwnd, title.as_mut_ptr(), title.len() as i32) };
                // SAFETY: 同上。
                let class_len =
                    unsafe { GetClassNameW(hwnd, class.as_mut_ptr(), class.len() as i32) };
                let title = String::from_utf16_lossy(&title[..title_len.max(0) as usize]);
                let class = String::from_utf16_lossy(&class[..class_len.max(0) as usize]);
                context
                    .rows
                    .push(format!("class={class} title={title} hwnd={hwnd:?}"));
            }
            1
        }
        let mut context = Context {
            pid,
            rows: Vec::new(),
        };
        // SAFETY: 回调只写栈上 Context，枚举期间同步执行。
        unsafe {
            EnumWindows(Some(callback), &mut context as *mut Context as isize);
        }
        context.rows
    }

    /// 判断指定 PID 当前是否存在任意可见顶层窗口（进程级冷启动就绪观测）。
    pub fn has_visible_window(pid: u32, title_must_be: Option<&str>) -> bool {
        struct Context {
            pid: u32,
            title: Option<Vec<u16>>,
            found: bool,
        }
        unsafe extern "system" fn callback(hwnd: HWND, lparam: isize) -> i32 {
            // SAFETY: 枚举回调的 lparam 指向调用栈上的 Context，仅同步访问。
            let context = unsafe { &mut *(lparam as *mut Context) };
            let mut window_pid = 0u32;
            // SAFETY: hwnd 为系统枚举提供的有效窗口句柄。
            unsafe { GetWindowThreadProcessId(hwnd, &mut window_pid) };
            if window_pid != context.pid {
                return 1;
            }
            // SAFETY: 只读查询窗口可见状态。
            if unsafe { IsWindowVisible(hwnd) } == 0 {
                return 1;
            }
            if let Some(expected) = &context.title {
                let mut buffer = [0u16; 256];
                // SAFETY: 只读取窗口标题到本地缓冲区。
                let len = unsafe {
                    windows_sys::Win32::UI::WindowsAndMessaging::GetWindowTextW(
                        hwnd,
                        buffer.as_mut_ptr(),
                        buffer.len() as i32,
                    )
                };
                let actual = &buffer[..len.max(0) as usize];
                if actual != expected.as_slice() {
                    return 1;
                }
            }
            context.found = true;
            0
        }
        let title = title_must_be.map(|text| text.encode_utf16().collect::<Vec<_>>());
        let mut context = Context {
            pid,
            title,
            found: false,
        };
        // SAFETY: 回调只写栈上 Context，枚举期间同步执行。
        unsafe {
            EnumWindows(Some(callback), &mut context as *mut Context as isize);
        }
        context.found
    }

    /// 真实 runba 子进程包装；仅用于进程级冷热启动与无插件空闲基线测量。
    ///
    /// 每个宿主进程连同其潜在脚本 worker 后代都绑定到独立 Job；
    /// `Option` 让 Drop 能在删除日志前显式关闭 Job 句柄触发整棵树回收。
    pub struct SpawnedRunba {
        process: HANDLE,
        job: Option<JobGuard>,
        pub pid: u32,
        stdout_path: PathBuf,
        stderr_path: PathBuf,
        exit_code: Option<u32>,
    }

    impl SpawnedRunba {
        /// 在私有桌面启动真实 runba 二进制并重定向输出到隔离临时文件。
        pub fn spawn(
            desktop_name: &str,
            exe: &Path,
            args: &[String],
            log_dir: &Path,
            label: &str,
        ) -> Result<Self, String> {
            fs::create_dir_all(log_dir)
                .map_err(|error| format!("创建子进程日志目录失败：{error}"))?;
            let job = JobGuard::create()?;
            let mut command_line = quote_arg(exe.as_os_str());
            for arg in args {
                command_line.push(' ');
                command_line.push_str(&quote_arg(OsStr::new(arg)));
            }
            let mut cmdline_wide = wide(&command_line);
            let exe_wide = wide(&exe.to_string_lossy());
            let desktop_wide = wide(desktop_name);
            let stdout_path = log_dir.join(format!("{label}.out"));
            let stderr_path = log_dir.join(format!("{label}.err"));
            let stdout_file = fs::File::create(&stdout_path)
                .map_err(|error| format!("创建子进程 stdout 失败：{error}"))?;
            let stderr_file = fs::File::create(&stderr_path)
                .map_err(|error| format!("创建子进程 stderr 失败：{error}"))?;
            let stdin_file =
                fs::File::open("NUL").map_err(|error| format!("打开 NUL 失败：{error}"))?;
            let stdout_handle = stdout_file.as_raw_handle() as HANDLE;
            let stderr_handle = stderr_file.as_raw_handle() as HANDLE;
            let stdin_handle = stdin_file.as_raw_handle() as HANDLE;
            for handle in [stdout_handle, stderr_handle, stdin_handle] {
                // SAFETY: 只允许子进程继承本函数创建的输出/输入句柄。
                unsafe {
                    SetHandleInformation(handle, HANDLE_FLAG_INHERIT, HANDLE_FLAG_INHERIT);
                }
            }
            let mut startup: STARTUPINFOW = unsafe { std::mem::zeroed() };
            startup.cb = size_of::<STARTUPINFOW>() as u32;
            startup.lpDesktop = desktop_wide.as_ptr() as *mut u16;
            startup.dwFlags = STARTF_USESTDHANDLES;
            startup.hStdInput = stdin_handle;
            startup.hStdOutput = stdout_handle;
            startup.hStdError = stderr_handle;
            let mut process: PROCESS_INFORMATION = unsafe { std::mem::zeroed() };
            // SAFETY: 参数均指向函数内有效缓冲区；先挂起创建以便运行前加入 Job。
            let created = unsafe {
                CreateProcessW(
                    exe_wide.as_ptr(),
                    cmdline_wide.as_mut_ptr(),
                    ptr::null(),
                    ptr::null(),
                    1,
                    CREATE_NO_WINDOW | CREATE_SUSPENDED,
                    ptr::null(),
                    ptr::null(),
                    &startup,
                    &mut process,
                )
            };
            drop(stdout_file);
            drop(stderr_file);
            drop(stdin_file);
            if created == 0 {
                let error = std::io::Error::last_os_error();
                let _ = fs::remove_file(&stdout_path);
                let _ = fs::remove_file(&stderr_path);
                return Err(format!("启动真实 runba 失败：{error}"));
            }
            if let Err(error) = job.assign(process.hProcess) {
                // SAFETY: 挂起进程尚未运行；失败路径终止并关闭其句柄与日志。
                unsafe {
                    TerminateProcess(process.hProcess, 1);
                    WaitForSingleObject(process.hProcess, 5000);
                    CloseHandle(process.hThread);
                    CloseHandle(process.hProcess);
                }
                let _ = fs::remove_file(&stdout_path);
                let _ = fs::remove_file(&stderr_path);
                return Err(format!("将真实 runba 加入 Job 失败：{error}"));
            }
            // SAFETY: 线程句柄只用于恢复运行；恢复后立即关闭，失败按 Job 树回收。
            let resumed = unsafe { ResumeThread(process.hThread) };
            if resumed == u32::MAX {
                let error = std::io::Error::last_os_error();
                let _ = job.terminate(1);
                unsafe {
                    WaitForSingleObject(process.hProcess, 5000);
                    CloseHandle(process.hThread);
                    CloseHandle(process.hProcess);
                }
                let _ = fs::remove_file(&stdout_path);
                let _ = fs::remove_file(&stderr_path);
                return Err(format!("恢复真实 runba 线程失败：{error}"));
            }
            // SAFETY: 进程句柄由 SpawnedRunba 独占，线程句柄不再需要。
            unsafe { CloseHandle(process.hThread) };
            Ok(Self {
                process: process.hProcess,
                job: Some(job),
                pid: process.dwProcessId,
                stdout_path,
                stderr_path,
                exit_code: None,
            })
        }

        /// 有界等待退出并返回退出码；超时给出真实输出诊断并先终止整个 Job 树。
        pub fn wait_exit(&mut self, timeout: Duration) -> Result<u32, String> {
            if let Some(code) = self.exit_code {
                return Ok(code);
            }
            let deadline = Instant::now() + timeout;
            loop {
                let remaining = deadline.saturating_duration_since(Instant::now());
                let wait_ms = remaining.as_millis().min(50) as u32;
                // SAFETY: 进程句柄由本结构独占且有效。
                let waited = unsafe { WaitForSingleObject(self.process, wait_ms) };
                if waited == WAIT_OBJECT_0 {
                    let mut code = 0u32;
                    // SAFETY: 进程已退出信号化，读取真实退出码。
                    let ok = unsafe { GetExitCodeProcess(self.process, &mut code) };
                    if ok == 0 {
                        return Err(format!(
                            "读取子进程退出码失败：{}",
                            std::io::Error::last_os_error()
                        ));
                    }
                    self.exit_code = Some(code);
                    return Ok(code);
                }
                if Instant::now() >= deadline {
                    // 超时不能等 Drop 再兜底：先显式终止 Job 树并等待活动进程
                    // 归零，确保 workers/脚本子进程与宿主一起回收，不遗留孤儿。
                    let terminate_error = match &self.job {
                        Some(job) => job.terminate(124).err(),
                        None => Some("基准 Job 已关闭".to_owned()),
                    };
                    let root_exited =
                        wait_process(self.process, Duration::from_secs(5)) == WAIT_OBJECT_0;
                    let job_empty = self
                        .job
                        .as_ref()
                        .is_some_and(|job| wait_job_empty(job, Duration::from_secs(5)));
                    return Err(format!(
                        "等待真实 runba 退出超时；已终止 Job 树（terminate_error={terminate_error:?}, root_exited={root_exited}, job_empty={job_empty}）；stdout:\n{}\nstderr:\n{}",
                        self.stdout_text(),
                        self.stderr_text()
                    ));
                }
            }
        }

        /// 读取重定向的 stdout 文件。
        pub fn stdout_text(&self) -> String {
            fs::read_to_string(&self.stdout_path).unwrap_or_default()
        }

        /// 读取重定向的 stderr 文件。
        pub fn stderr_text(&self) -> String {
            fs::read_to_string(&self.stderr_path).unwrap_or_default()
        }
    }

    impl Drop for SpawnedRunba {
        /// 失败/超时/正常退出路径都回收 Job 进程树、关闭句柄并删除日志文件。
        fn drop(&mut self) {
            let root_pending = self.exit_code.is_none();
            let descendants_pending = self
                .job
                .as_ref()
                .is_some_and(|job| job.active_processes().is_ok_and(|active| active > 0));
            if (root_pending || descendants_pending)
                && let Some(job) = &self.job
            {
                let _ = job.terminate(if root_pending { 137 } else { 0 });
                let _ = wait_job_empty(job, Duration::from_secs(5));
            }
            if root_pending {
                let _ = wait_process(self.process, Duration::from_secs(5));
            }
            // 先关闭 Job 句柄触发 KILL_ON_JOB_CLOSE 兜底再删日志，避免残留
            // worker 或错误路径进程占用文件或继续运行在私有桌面上。
            drop(self.job.take());
            // SAFETY: 进程句柄由本结构创建且在此仅关闭一次。
            unsafe { CloseHandle(self.process) };
            let _ = fs::remove_file(&self.stdout_path);
            let _ = fs::remove_file(&self.stderr_path);
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        /// 验证 Job 关闭句柄会触发 `KILL_ON_JOB_CLOSE`，避免基准异常路径遗留后代进程。
        #[test]
        fn job_guard_close_terminates_suspended_child() {
            let job = JobGuard::create().expect("创建测试 Job");
            let comspec = std::env::var_os("COMSPEC").unwrap_or_else(|| "cmd.exe".into());
            let command = format!(
                "{} /C \"ping -n 30 127.0.0.1 >NUL\"",
                quote_arg(comspec.as_os_str())
            );
            let mut cmdline = wide(&command);
            let mut startup: STARTUPINFOW = unsafe { std::mem::zeroed() };
            startup.cb = size_of::<STARTUPINFOW>() as u32;
            let mut process: PROCESS_INFORMATION = unsafe { std::mem::zeroed() };
            // SAFETY: 只启动本测试创建的挂起子进程，随后加入测试 Job。
            let created = unsafe {
                CreateProcessW(
                    ptr::null(),
                    cmdline.as_mut_ptr(),
                    ptr::null(),
                    ptr::null(),
                    0,
                    CREATE_NO_WINDOW | CREATE_SUSPENDED,
                    ptr::null(),
                    ptr::null(),
                    &startup,
                    &mut process,
                )
            };
            assert!(
                created != 0,
                "创建测试子进程失败：{}",
                std::io::Error::last_os_error()
            );
            if let Err(error) = job.assign(process.hProcess) {
                // SAFETY: 失败路径只清理本测试创建且仍挂起的进程句柄。
                unsafe {
                    TerminateProcess(process.hProcess, 1);
                    WaitForSingleObject(process.hProcess, 5000);
                    CloseHandle(process.hThread);
                    CloseHandle(process.hProcess);
                }
                panic!("将测试子进程加入 Job 失败：{error}");
            }
            // SAFETY: 线程句柄仅用于恢复运行，立即关闭；进程句柄留待测试等待。
            let resumed = unsafe { ResumeThread(process.hThread) };
            unsafe { CloseHandle(process.hThread) };
            assert_ne!(resumed, u32::MAX, "恢复测试子进程线程失败");
            std::thread::sleep(Duration::from_millis(300));
            let active = job.active_processes().expect("查询测试 Job 活动进程失败");
            assert!(active >= 1, "测试子进程未在 Job 中运行");
            drop(job);
            assert_eq!(
                wait_process(process.hProcess, Duration::from_secs(5)),
                WAIT_OBJECT_0,
                "关闭 Job 句柄后子进程未终止"
            );
            // SAFETY: 测试子进程已退出，仅关闭本测试持有的进程句柄。
            unsafe { CloseHandle(process.hProcess) };
        }

        /// 验证临时根守卫在提前返回/drop 路径也会删除目录，覆盖 run_child 失败路径。
        #[test]
        fn temp_root_guard_removes_directory_on_drop() {
            let root = std::env::temp_dir().join(format!(
                "runba-p22-root-guard-{}-{}",
                std::process::id(),
                SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .map(|duration| duration.as_nanos())
                    .unwrap_or(0)
            ));
            let nested = root.join("nested");
            fs::create_dir_all(&nested).expect("创建隔离根子目录");
            fs::write(nested.join("marker"), b"p22").expect("写入隔离根文件");
            {
                let _guard = TempRootGuard::new(root.clone());
            }
            assert!(!root.exists(), "守卫释放后隔离根未删除");
        }
    }
}

#[cfg(windows)]
fn main() {
    if let Some(code) = benchmark::run_internal_startup_child_if_requested() {
        std::process::exit(code);
    }
    let args = match parse_args() {
        Ok(args) => args,
        Err(error) if error == "help" => {
            println!(
                "用法: p22_bench [--report <json>] [--fixture-apps N] [--manifest-count N] [--wake-samples N] [--typing-samples N] [--toggle-samples N] [--idle-seconds N]"
            );
            std::process::exit(0);
        }
        Err(error) => {
            eprintln!("参数错误：{error}");
            std::process::exit(2);
        }
    };
    if std::env::var("RUNBA_P22_ON_PRIVATE_DESKTOP")
        .ok()
        .as_deref()
        != Some("1")
    {
        let code = match win::run_on_private_desktop() {
            Ok(code) => code,
            Err(error) => {
                eprintln!("无法在私有桌面运行 P22 基准：{error}");
                std::process::exit(1);
            }
        };
        std::process::exit(code as i32);
    }
    let report = match benchmark::run_child(&args) {
        Ok(report) => report,
        Err(error) => {
            eprintln!("P22 基准失败：{error}");
            std::process::exit(1);
        }
    };
    if let Some(parent) = args.report.parent()
        && !parent.as_os_str().is_empty()
        && let Err(error) = fs::create_dir_all(parent)
    {
        eprintln!("创建报告目录失败：{error}");
        std::process::exit(1);
    }
    let bytes = match serde_json::to_vec_pretty(&report) {
        Ok(bytes) => bytes,
        Err(error) => {
            eprintln!("报告序列化失败：{error}");
            std::process::exit(1);
        }
    };
    if let Err(error) = fs::write(&args.report, bytes) {
        eprintln!("写入报告失败：{error}");
        std::process::exit(1);
    }
    println!(
        "P22 bench: {} (targets_met={}) typing_p95={:.2}ms wake_p95={:.2}ms warm_p95={:.2}ms idle_cpu={:.3}% private={:.1}MB",
        if report.pass { "PASS" } else { "FAIL" },
        report.targets_met,
        report.typing.p95_ms,
        report.wake.p95_ms,
        report.startup.warm_p95_ms,
        report.idle.host_no_plugins.cpu_percent_avg,
        report.idle.host_no_plugins.host.private_bytes as f64 / (1024.0 * 1024.0)
    );
    for check in &report.checks {
        println!(
            "[{}] {}: {}",
            if check.pass {
                "ok"
            } else if check.required {
                "FAIL"
            } else {
                "warn"
            },
            check.name,
            check.detail
        );
    }
    for warning in &report.warnings {
        println!("警告：{warning}");
    }
    for failure in &report.failures {
        println!("失败：{failure}");
    }
    if !report.pass {
        std::process::exit(1);
    }
}

#[cfg(windows)]
mod benchmark {
    use super::*;

    /// 子进程入口：在私有桌面创建隔离环境并运行完整基准流程。
    pub fn run_child(args: &Args) -> Result<Report, String> {
        let desktop_name =
            win::current_desktop_name().ok_or_else(|| "无法读取当前桌面名称".to_owned())?;
        if !desktop_name.starts_with("RunbaP22-") {
            return Err(format!("未运行在 P22 私有桌面：{desktop_name}"));
        }
        let worker = resolve_script_worker()?;
        // SAFETY: 只设置当前基准子进程的 sidecar 路径，不修改系统配置。
        unsafe {
            std::env::set_var("RUNBA_SCRIPT_WORKER", &worker);
        }
        let runba_exe = resolve_runba_exe();
        // 父进程通过环境传入预生成隔离根，超时终止时由父进程兜底清理；
        // 直接在该私有桌面启动子进程时仍退回基于 PID/时间的本地路径。
        let root = std::env::var_os("RUNBA_P22_BENCH_ROOT")
            .map(PathBuf::from)
            .unwrap_or_else(|| {
                std::env::temp_dir().join(format!(
                    "runba-p22-bench-{}-{}",
                    std::process::id(),
                    SystemTime::now()
                        .duration_since(UNIX_EPOCH)
                        .map(|duration| duration.as_nanos())
                        .unwrap_or(0)
                ))
            });
        fs::create_dir_all(&root).map_err(|error| format!("创建隔离根失败：{error}"))?;
        // RAII 守卫保证 run_all 报错、结果缺失等提前返回路径也会删除隔离根。
        let mut root_guard = TempRootGuard::new(root.clone());
        let outcome: SharedOutcome = std::sync::Arc::new(std::sync::Mutex::new(None));
        let outcome_for_run = std::sync::Arc::clone(&outcome);
        let root_for_run = root.clone();
        let args_for_run = args.clone();
        let worker_for_run = worker.clone();
        let runba_for_run = runba_exe.clone();
        let desktop_for_run = desktop_name.clone();
        gpui_kit::application()
            .with_quit_mode(gpui_kit::QuitMode::Explicit)
            .with_windowing(gpui_kit::WindowingRequest::Headless)
            .run(move |cx: &mut gpui_kit::App| {
                let outcome = std::sync::Arc::clone(&outcome_for_run);
                cx.spawn(async move |cx: &mut gpui_kit::AsyncApp| {
                    let result = run_all(
                        cx,
                        &root_for_run,
                        &args_for_run,
                        &desktop_for_run,
                        &worker_for_run,
                        runba_for_run.as_deref(),
                    )
                    .await;
                    *outcome
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(result);
                    cx.update(|app| app.quit());
                })
                .detach();
            });
        let result = outcome
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .take()
            .ok_or_else(|| "GPUI 基准未产生结果".to_owned())?;
        // 先保留报告再清理隔离根；清理失败仅记录警告，不覆盖真实测量结果。
        let mut report = result?;
        if let Some(error) = root_guard.cleanup() {
            report.warnings.push(error);
        }
        Ok(report)
    }

    type SharedOutcome = std::sync::Arc<std::sync::Mutex<Option<Result<Report, String>>>>;

    use gpui_kit::AppContext as _;
    use runba_app_index::IndexConfig;
    use runba_desktop::launcher::{
        LauncherRuntime, LauncherStartOptions, LivePlugins, PluginIntegration,
    };
    use runba_infrastructure::{StorageEnvironment, StoragePaths};
    use runba_launcher_view::{FrameInfo, FrameObserver, ThemeKind};
    use runba_platform::SessionConfig;

    /// 帧日志：记录绘制阶段完成时间与内容快照，供各阶段按游标匹配首帧。
    struct FrameTracker {
        log: std::sync::Mutex<FrameLog>,
    }

    struct FrameLog {
        next_seq: u64,
        frames: std::collections::VecDeque<(u64, Instant, FrameInfo)>,
    }

    impl FrameTracker {
        /// 创建空帧日志；seq 从 1 开始，游标返回下一帧编号。
        fn new() -> Self {
            Self {
                log: std::sync::Mutex::new(FrameLog {
                    next_seq: 1,
                    frames: std::collections::VecDeque::new(),
                }),
            }
        }

        /// 追加一帧；保留最近 8192 帧，避免长基准无界占用内存。
        fn push(&self, info: FrameInfo) {
            let now = Instant::now();
            let mut log = self
                .log
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let seq = log.next_seq;
            log.next_seq = log.next_seq.wrapping_add(1);
            log.frames.push_back((seq, now, info));
            while log.frames.len() > 8192 {
                log.frames.pop_front();
            }
        }

        /// 返回当前下一帧编号，作为后续查找的起点。
        fn cursor(&self) -> u64 {
            self.log
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .next_seq
        }

        /// 清空已采集的帧快照并释放其缓冲区；保留下一帧序号，避免基准阶段
        /// 累积的帧记录容量污染空闲内存统计。
        fn clear(&self) {
            let mut log = self
                .log
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            log.frames = std::collections::VecDeque::new();
        }

        /// 查找指定游标之后且不早于起始时间、满足内容谓词的第一帧。
        fn find_since(
            &self,
            cursor: u64,
            since: Instant,
            predicate: impl Fn(&FrameInfo) -> bool,
        ) -> Option<(u64, Instant, FrameInfo)> {
            let log = self
                .log
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            log.frames
                .iter()
                .find(|(seq, at, info)| *seq >= cursor && *at >= since && predicate(info))
                .cloned()
        }
    }

    /// 移除真实帧观察器并释放帧日志，避免基准辅助数据污染后续空闲内存统计。
    fn detach_frame_observer(
        cx: &mut gpui_kit::AsyncApp,
        session: &LauncherRuntime,
        tracker: &FrameTracker,
    ) {
        let view = session.view().clone();
        cx.update(|app| {
            view.update(app, |view, cx| {
                view.set_frame_observer(None, cx);
            });
        });
        tracker.clear();
    }

    /// 组装当前会话的帧观察器并安装到真实启动器视图。
    fn attach_frame_observer(
        cx: &mut gpui_kit::AsyncApp,
        session: &LauncherRuntime,
        tracker: &std::sync::Arc<FrameTracker>,
    ) -> Result<(), String> {
        let view = session.view().clone();
        let tracker = std::sync::Arc::clone(tracker);
        let observer: FrameObserver =
            std::sync::Arc::new(move |info: FrameInfo| tracker.push(info));
        cx.update(|app| {
            view.update(app, |view, cx| {
                view.set_frame_observer(Some(observer), cx);
            });
        });
        Ok(())
    }

    /// 在窗口更新闭包中操作窗口；GPUI 更新非重入，避免借用冲突。
    fn with_window<R, T: 'static + gpui_kit::Render>(
        cx: &mut gpui_kit::AsyncApp,
        window: gpui_kit::WindowHandle<T>,
        f: impl FnOnce(&mut gpui_kit::Window, &mut gpui_kit::App) -> R,
    ) -> Result<R, String> {
        cx.update(|app| app.update_window(window.into(), |_, window, cx| f(window, cx)))
            .map_err(|error| format!("窗口更新失败：{error}"))
    }

    /// 驱动主循环并等待真实绘制帧条件满足；节奏与产品 run_gui_session 的 16ms tick 一致。
    async fn drive_until<T>(
        cx: &mut gpui_kit::AsyncApp,
        session: &mut LauncherRuntime,
        timeout: Duration,
        mut check: impl FnMut(
            &mut gpui_kit::AsyncApp,
            &mut LauncherRuntime,
        ) -> Result<Option<T>, String>,
    ) -> Result<T, String> {
        let deadline = Instant::now() + timeout;
        loop {
            let tick = session.tick(cx).await?;
            if tick.quit_requested {
                return Err("基准会话收到意外退出请求".to_owned());
            }
            if let Some(value) = check(cx, session)? {
                return Ok(value);
            }
            if Instant::now() >= deadline {
                return Err(format!(
                    "等待真实启动器状态超时（ready={} window={} visible={} query={:?} search={:?}）",
                    session.ready(),
                    session.window().is_some(),
                    session.status().visible,
                    cx.update(|app| session.view().read(app).controller().query().to_owned()),
                    session.current_search().map(|search| search.query.clone()),
                ));
            }
            // 与产品主循环一致：事件立即唤醒（后台消息/视图事件），仅在等待绘制帧
            // 等旁路信号时用极短兜底；时间戳取自真实绘制回调，不依赖本循环醒点。
            session
                .wait_for_activity(cx, Duration::from_millis(4))
                .await;
        }
    }

    /// 构造隔离基准会话选项；Test 环境显式拒绝系统剪贴板/网络/文件能力。
    fn session_options(
        root: &Path,
        apps: &Path,
        profile: &str,
        shortcut: &str,
        show_when_ready: bool,
        refresh: Duration,
    ) -> Result<LauncherStartOptions, String> {
        let paths = StoragePaths::under_root(StorageEnvironment::Test, root)
            .map_err(|error| format!("构造隔离存储路径失败：{error}"))?;
        let integration: std::sync::Arc<dyn PluginIntegration> =
            std::sync::Arc::new(LivePlugins::for_environment(StorageEnvironment::Test));
        Ok(LauncherStartOptions {
            session: SessionConfig {
                profile: profile.to_owned(),
                shortcut: shortcut.to_owned(),
                show_on_start: show_when_ready,
                logical_width: 800.0,
                logical_height: 560.0,
                product_version: env!("CARGO_PKG_VERSION").to_owned(),
            },
            show_when_ready,
            storage_paths: paths,
            index_config: IndexConfig::only_directories([apps.to_path_buf()]),
            refresh_interval: refresh,
            theme: ThemeKind::Dark,
            integration,
        })
    }

    /// 测量一次完整启动：从调用 LauncherRuntime::start 到窗口首帧真实绘制。
    async fn measure_startup(
        cx: &mut gpui_kit::AsyncApp,
        root: &Path,
        apps: &Path,
        profile: &str,
        expected_entries: usize,
        tracker: &std::sync::Arc<FrameTracker>,
    ) -> Result<(StartupSample, bool), String> {
        let options = session_options(
            root,
            apps,
            profile,
            "Ctrl+Alt+Shift+F7",
            true,
            Duration::from_secs(15),
        )?;
        let started = Instant::now();
        let cursor = tracker.cursor();
        let mut session = cx.update(|app| LauncherRuntime::start(app, options))?;
        attach_frame_observer(cx, &session, tracker)?;
        let ready_observed =
            drive_until(cx, &mut session, Duration::from_secs(20), |_cx, session| {
                Ok(session.ready().then_some(Instant::now()))
            })
            .await?;
        let result = drive_until(cx, &mut session, Duration::from_secs(20), |_cx, session| {
            if session.window().is_none() {
                return Ok(None);
            }
            let frame =
                tracker.find_since(cursor, started, |info| !info.panel && info.query.is_empty());
            Ok(frame)
        })
        .await?;
        let first_frame = result;
        let total_ms = (first_frame.1.duration_since(started)).as_secs_f64() * 1000.0;
        let ready_ms = ready_observed.duration_since(started).as_secs_f64() * 1000.0;
        let report = session.index_report().cloned();
        let sample = StartupSample {
            total_to_first_frame_ms: total_ms,
            ready_observed_ms: ready_ms,
            index_restored_from_snapshot: report
                .as_ref()
                .is_some_and(|report| report.restored_from_snapshot),
            index_rebuilt: report.as_ref().is_some_and(|report| report.rebuilt),
            index_entries: report.as_ref().map_or(0, |report| report.entry_count),
            catalog_entries: session.catalog().len(),
        };
        let expected_ok =
            sample.index_entries == expected_entries && sample.catalog_entries >= expected_entries;
        let shutdown = session.shutdown(cx).await;
        let cleanup_ok = shutdown.host_error.is_none()
            && shutdown.cleanup.ui_closed
            && shutdown.cleanup.hotkey_unregistered
            && shutdown.cleanup.ipc_stopped
            && shutdown.cleanup.mutex_released;
        drop(session);
        cx.background_executor()
            .timer(Duration::from_millis(30))
            .await;
        if !cleanup_ok {
            return Err(format!("启动会话退出清理未完成：{shutdown:?}"));
        }
        Ok((sample, expected_ok))
    }

    /// 等待 session 窗口隐藏完成，保证后一次唤起从真正隐藏态开始。
    async fn hide_via_hotkey(
        cx: &mut gpui_kit::AsyncApp,
        session: &mut LauncherRuntime,
        hwnd: isize,
    ) -> Result<(), String> {
        win::post_hotkey(hwnd, 1)?;
        drive_until(cx, session, Duration::from_secs(5), |_cx, session| {
            Ok((!session.status().visible && session.window().is_none()).then_some(()))
        })
        .await?;
        Ok(())
    }

    /// 通过真实 WM_HOTKEY 显示窗口并等待首帧绘制；返回热键投递至绘制回调的毫秒数。
    async fn wake_and_measure(
        cx: &mut gpui_kit::AsyncApp,
        session: &mut LauncherRuntime,
        tracker: &std::sync::Arc<FrameTracker>,
        hwnd: isize,
        delay_ms: u64,
    ) -> Result<f64, String> {
        let cursor = tracker.cursor();
        let posted = std::sync::Arc::new(std::sync::Mutex::new(None::<Instant>));
        let post_error = std::sync::Arc::new(std::sync::Mutex::new(None::<String>));
        let posted_task = std::sync::Arc::clone(&posted);
        let error_task = std::sync::Arc::clone(&post_error);
        let executor = cx.background_executor().clone();
        let executor_task = executor.clone();
        executor
            .spawn(async move {
                executor_task.timer(Duration::from_millis(delay_ms)).await;
                let at = Instant::now();
                match win::post_hotkey(hwnd, 1) {
                    Ok(()) => {
                        *posted_task
                            .lock()
                            .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(at);
                    }
                    Err(error) => {
                        *error_task
                            .lock()
                            .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(error);
                    }
                }
            })
            .detach();
        let (posted_at, frame) =
            drive_until(cx, session, Duration::from_secs(5), |_cx, session| {
                if let Some(error) = post_error
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner())
                    .clone()
                {
                    return Err(error);
                }
                let posted_at = *posted
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                let Some(posted_at) = posted_at else {
                    return Ok(None);
                };
                if session.window().is_none() {
                    return Ok(None);
                }
                let frame = tracker.find_since(cursor, posted_at, |info| {
                    !info.panel && info.query.is_empty()
                });
                Ok(frame.map(|(_, at, info)| (posted_at, (at, info))))
            })
            .await?;
        let (painted_at, _info) = frame;
        Ok((painted_at - posted_at).as_secs_f64() * 1000.0)
    }

    /// 通过真实 GPUI 键入 `p22` 并等待包含结果的首帧；返回末键派发至绘制完成毫秒数。
    async fn type_and_measure(
        cx: &mut gpui_kit::AsyncApp,
        session: &mut LauncherRuntime,
        tracker: &std::sync::Arc<FrameTracker>,
    ) -> Result<f64, String> {
        let window = session
            .window()
            .ok_or_else(|| "输入基准需要可见窗口".to_owned())?;
        let cursor = tracker.cursor();
        let mut typed_at = Instant::now();
        for (index, ch) in ['p', '2', '2'].into_iter().enumerate() {
            if index == 2 {
                typed_at = Instant::now();
            }
            with_window(cx, window, |window, cx| {
                let keystroke = gpui_kit::Keystroke {
                    modifiers: gpui_kit::Modifiers::default(),
                    key: ch.to_string(),
                    key_char: Some(ch.to_string()),
                };
                window.dispatch_keystroke(keystroke, cx)
            })?;
        }
        let frame = drive_until(cx, session, Duration::from_secs(3), |_cx, _session| {
            Ok(tracker.find_since(cursor, typed_at, |info| {
                info.query == "p22" && info.result_count > 0
            }))
        })
        .await?;
        Ok((frame.1 - typed_at).as_secs_f64() * 1000.0)
    }

    /// 读取当前真实 D3D 场景截图（test-support 读回），只用隔离基准校验像素可见性。
    async fn capture_frame_image(
        cx: &mut gpui_kit::AsyncApp,
        session: &LauncherRuntime,
    ) -> Result<(FramePixelStats, Vec<u8>), String> {
        let window = session
            .window()
            .ok_or_else(|| "窗口未打开，无法读回渲染帧".to_owned())?;
        let image = with_window(cx, window, |window, _| window.render_to_image())?
            .map_err(|error| format!("D3D 渲染帧读回失败：{error}"))?;
        Ok(image_stats(&image))
    }

    /// 通过公开视图方法设置查询并等待包含该查询的真实帧绘制，用于每次测量前复位。
    async fn set_query_and_wait_frame(
        cx: &mut gpui_kit::AsyncApp,
        session: &mut LauncherRuntime,
        tracker: &std::sync::Arc<FrameTracker>,
        query: &str,
    ) -> Result<(), String> {
        let cursor = tracker.cursor();
        let started = Instant::now();
        let view = session.view().clone();
        let query_owned = query.to_owned();
        cx.update(|app| {
            view.update(app, |view, cx| {
                view.set_query_text(&query_owned, cx);
            });
        });
        let expected = query.trim().to_owned();
        drive_until(cx, session, Duration::from_secs(3), |_cx, _session| {
            Ok(tracker
                .find_since(cursor, started, |info| {
                    !info.panel && info.query == expected
                })
                .map(|_| ()))
        })
        .await?;
        Ok(())
    }

    /// 执行单个真实 tick，保持与产品主循环一致的主线程处理顺序。
    async fn tick_once(
        cx: &mut gpui_kit::AsyncApp,
        session: &mut LauncherRuntime,
    ) -> Result<(), String> {
        let tick = session.tick(cx).await?;
        if tick.quit_requested {
            return Err("基准会话收到意外退出请求".to_owned());
        }
        Ok(())
    }

    /// 只有当前逻辑或真实窗口可见时才投递切换热键，避免失败路径反向打开窗口。
    async fn ensure_hidden(
        cx: &mut gpui_kit::AsyncApp,
        session: &mut LauncherRuntime,
        hwnd: isize,
    ) -> Result<(), String> {
        if session.status().visible || session.window().is_some() {
            hide_via_hotkey(cx, session, hwnd).await?;
        }
        Ok(())
    }

    /// 等待异步 DestroyWindow 真正完成，确认启动器无可见窗口残留后才做资源对账。
    async fn wait_launcher_windows_hidden(
        cx: &mut gpui_kit::AsyncApp,
        session: &mut LauncherRuntime,
    ) -> Result<(), String> {
        let deadline = Instant::now() + Duration::from_secs(2);
        loop {
            tick_once(cx, session).await?;
            if win::visible_window_count(std::process::id()) == 0 {
                return Ok(());
            }
            if Instant::now() >= deadline {
                return Err(format!(
                    "等待启动器窗口销毁超时：{:?}",
                    win::visible_window_descriptions(std::process::id())
                ));
            }
            session
                .wait_for_activity(cx, Duration::from_millis(4))
                .await;
        }
    }

    /// 键入阶段：在可见窗口中真实派发 p22 并采集结果首帧与像素变化证据。
    async fn run_typing_phase(
        cx: &mut gpui_kit::AsyncApp,
        session: &mut LauncherRuntime,
        tracker: &std::sync::Arc<FrameTracker>,
        samples: usize,
        failures: &mut Vec<String>,
    ) -> Result<(LatencyReport, FrameReadbackReport), String> {
        set_query_and_wait_frame(cx, session, tracker, "").await?;
        let (home_stats, home_bytes) = capture_frame_image(cx, session).await?;
        let mut latencies = Vec::with_capacity(samples);
        let mut failed = 0usize;
        let mut readback = None;
        for index in 0..samples {
            // 用户从清空/看到首页到开始敲键存在反应间隔；等待 200ms 覆盖窗口
            // 高度收敛产生的尾帧，不在测量前人为制造连续双帧的 VSync 排队。
            cx.background_executor()
                .timer(Duration::from_millis(200))
                .await;
            match type_and_measure(cx, session, tracker).await {
                Ok(ms) => {
                    latencies.push(ms);
                    if readback.is_none() {
                        let (results_stats, results_bytes) =
                            capture_frame_image(cx, session).await?;
                        let changed = changed_pixel_ratio(&home_bytes, &results_bytes);
                        readback = Some(FrameReadbackReport {
                            available: true,
                            home: Some(home_stats.clone()),
                            results: Some(results_stats.clone()),
                            changed_pixel_ratio: changed,
                            screenshot_dimensions: format!(
                                "{}x{}",
                                results_stats.width, results_stats.height
                            ),
                        });
                    }
                }
                Err(error) => {
                    failed += 1;
                    failures.push(format!("键入到可见 #{index} 失败：{error}"));
                    if failed >= 3 {
                        break;
                    }
                }
            }
            if let Err(error) = set_query_and_wait_frame(cx, session, tracker, "").await {
                failed += 1;
                failures.push(format!("键入阶段复位查询失败：{error}"));
                break;
            }
        }
        let readback = readback.unwrap_or(FrameReadbackReport {
            available: false,
            home: None,
            results: None,
            changed_pixel_ratio: 0.0,
            screenshot_dimensions: String::new(),
        });
        Ok((summarize_latency(latencies, failed), readback))
    }

    /// 连续唤起阶段：从隐藏态经真实 WM_HOTKEY 唤起至首帧，再隐藏进入下一轮。
    async fn run_wake_phase(
        cx: &mut gpui_kit::AsyncApp,
        session: &mut LauncherRuntime,
        tracker: &std::sync::Arc<FrameTracker>,
        samples: usize,
        failures: &mut Vec<String>,
    ) -> Result<WakeReport, String> {
        let hwnd = session
            .host_window_raw()
            .ok_or_else(|| "缺少平台隐藏宿主窗口句柄".to_owned())?;
        ensure_hidden(cx, session, hwnd).await?;
        let mut latencies = Vec::with_capacity(samples);
        let mut failed = 0usize;
        let mut rng = 0x9e3779b97f4a7c15u64;
        for index in 0..samples {
            rng = rng
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            let delay_ms = (rng >> 33) % 16;
            match wake_and_measure(cx, session, tracker, hwnd, delay_ms).await {
                Ok(ms) => latencies.push(ms),
                Err(error) => {
                    failed += 1;
                    failures.push(format!("唤起 #{index} 失败：{error}"));
                    if failed >= 3 {
                        break;
                    }
                }
            }
            if let Err(error) = ensure_hidden(cx, session, hwnd).await {
                failed += 1;
                failures.push(format!("唤起 #{index} 后隐藏失败：{error}"));
                break;
            }
        }
        let latency = summarize_latency(latencies, failed);
        Ok(WakeReport {
            samples: latency.samples,
            min_ms: latency.min_ms,
            p50_ms: latency.p50_ms,
            p95_ms: latency.p95_ms,
            max_ms: latency.max_ms,
            mean_ms: latency.mean_ms,
            failed: latency.failed,
            raw_ms: latency.raw_ms,
            first_frame_visible: latency.failed == 0 && latency.samples == samples,
            lazy_first_show_ms: None,
            hidden_interval: None,
            hidden_interval_gap_ms: 0,
            hidden_interval_min_gap_ms: 0.0,
        })
    }

    /// 真实隐藏间隔唤起：从真正隐藏态等待超过 2 秒（期间按产品主循环等待，
    /// 任何产品定时/后台唤醒都照常 tick），再经真实 WM_HOTKEY 显示并等待首帧。
    ///
    /// 固定执行多次采样并区分隐藏后首帧，验证默认常驻保持图形会话后，无论
    /// 间隔多久的唤起仍满足 P95≤50ms，且不使用参考警告或仅测一次替代门禁。
    async fn run_hidden_interval_wake_phase(
        cx: &mut gpui_kit::AsyncApp,
        session: &mut LauncherRuntime,
        tracker: &std::sync::Arc<FrameTracker>,
        hwnd: isize,
        samples: usize,
        gap: Duration,
        failures: &mut Vec<String>,
    ) -> Result<(LatencyReport, f64), String> {
        attach_frame_observer(cx, session, tracker)?;
        let mut latencies = Vec::with_capacity(samples);
        let mut failed = 0usize;
        let mut min_gap_ms = f64::MAX;
        for index in 0..samples {
            let hidden_since = Instant::now();
            loop {
                let remaining = gap.saturating_sub(hidden_since.elapsed());
                if remaining.is_zero() {
                    break;
                }
                let wait = remaining.min(
                    session
                        .next_wait_timeout()
                        .min(LauncherRuntime::ACTIVITY_FALLBACK_TIMEOUT),
                );
                let notified = session.wait_for_activity(cx, wait).await;
                // 测量截止定时器只结束隐藏间隔，不为截止本身注入人工 tick；
                // 产品自身若有短定时（例如旧的 1.5s 释放）则会以 wait<remaining
                // 提前唤醒并 tick，让回归测试能真实暴露拆除重建导致的慢唤起。
                if !notified && wait >= remaining {
                    break;
                }
                tick_once(cx, session).await?;
                if hidden_since.elapsed() >= gap {
                    break;
                }
            }
            // 真实隐藏间隔已满足 >2s。接下来让主循环以产品的 300 秒兜底
            // 进入 wait_for_activity，后台定时投递 WM_HOTKEY；若热键/IPC 等
            // Notify 路径未被正确唤醒，由 5 秒看门狗捕获并失败，而不会真的
            // 等到 300 秒兜底或漏报失败。
            let cursor = tracker.cursor();
            let posted = std::sync::Arc::new(std::sync::Mutex::new(None::<Instant>));
            let post_error = std::sync::Arc::new(std::sync::Mutex::new(None::<String>));
            let posted_task = std::sync::Arc::clone(&posted);
            let error_task = std::sync::Arc::clone(&post_error);
            let executor = cx.background_executor().clone();
            let executor_task = executor.clone();
            executor
                .spawn(async move {
                    executor_task.timer(Duration::from_millis(20)).await;
                    let at = Instant::now();
                    match win::post_hotkey(hwnd, 1) {
                        Ok(()) => {
                            *posted_task
                                .lock()
                                .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(at);
                        }
                        Err(error) => {
                            *error_task
                                .lock()
                                .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(error);
                        }
                    }
                })
                .detach();
            let deadline = Instant::now() + Duration::from_secs(5);
            let posted_at = loop {
                if let Some(error) = post_error
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner())
                    .clone()
                {
                    return Err(format!("隐藏间隔唤起 #{index} 投递热键失败：{error}"));
                }
                let remaining_watchdog = deadline.saturating_duration_since(Instant::now());
                if remaining_watchdog.is_zero() {
                    failed += 1;
                    failures.push(format!(
                        "隐藏间隔唤起 #{index} 在 5 秒看门狗内未被热键 Notify 唤醒（300 秒兜底路径失效）"
                    ));
                    break None;
                }
                let woke = {
                    let wait = session.wait_for_activity(cx, session.next_wait_timeout());
                    let watchdog = executor.timer(remaining_watchdog);
                    futures::pin_mut!(wait, watchdog);
                    match futures::future::select(wait, watchdog).await {
                        futures::future::Either::Left((notified, _)) => notified,
                        futures::future::Either::Right(_) => {
                            failed += 1;
                            failures.push(format!(
                                "隐藏间隔唤起 #{index} 在 5 秒看门狗内未退出 300 秒兜底等待"
                            ));
                            break None;
                        }
                    }
                };
                if !woke {
                    // 非 300 秒兜底（产品定时或测量截止）超时：若是产品短定时应 tick 后继续等。
                    tick_once(cx, session).await?;
                    continue;
                }
                if let Some(at) = *posted
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner())
                {
                    break Some(at);
                }
                // 投递前的旧通知或无关事件：消费当前队列后继续等待真正热键通知。
                tick_once(cx, session).await?;
            };
            let Some(posted_at) = posted_at else {
                if let Err(error) = ensure_hidden(cx, session, hwnd).await {
                    failures.push(format!("隐藏间隔唤起 #{index} 失败后隐藏失败：{error}"));
                }
                break;
            };
            let actual_gap_ms = posted_at
                .saturating_duration_since(hidden_since)
                .as_secs_f64()
                * 1000.0;
            min_gap_ms = min_gap_ms.min(actual_gap_ms);
            let measured = drive_until(cx, session, Duration::from_secs(5), |_cx, session| {
                if session.window().is_none() {
                    return Ok(None);
                }
                Ok(tracker.find_since(cursor, posted_at, |info| {
                    !info.panel && info.query.is_empty()
                }))
            })
            .await;
            match measured {
                Ok(frame) => latencies.push((frame.1 - posted_at).as_secs_f64() * 1000.0),
                Err(error) => {
                    failed += 1;
                    failures.push(format!("隐藏间隔唤起 #{index} 首帧超时：{error}"));
                }
            }
            if let Err(error) = ensure_hidden(cx, session, hwnd).await {
                failed += 1;
                failures.push(format!("隐藏间隔唤起 #{index} 后隐藏失败：{error}"));
                break;
            }
            if let Err(error) = wait_launcher_windows_hidden(cx, session).await {
                failed += 1;
                failures.push(format!("隐藏间隔唤起 #{index} 后等待窗口隐藏失败：{error}"));
                break;
            }
        }
        detach_frame_observer(cx, session, tracker);
        Ok((summarize_latency(latencies, failed), min_gap_ms))
    }

    /// Windows 进程 CPU 时间（GetProcessTimes）实际按调度时钟量更新，并非 100ns 精度。
    /// 报告显式携带 15.625ms 量化步长，避免把 20s 窗口内 2 个 tick 误读为连续占用。
    const WINDOWS_CPU_TICK_RESOLUTION_MS: f64 = 15.625;

    /// 用原始 CPU 时间差与进程快照组装统一空闲报告；同时给出主进程与已知子进程合并值。
    fn build_idle_sample(
        host_before: &ProcessMetricsReport,
        host_after: &ProcessMetricsReport,
        worker_before: Option<&ProcessMetricsReport>,
        worker_after: Option<&ProcessMetricsReport>,
        elapsed: Duration,
    ) -> IdleSampleReport {
        let host_cpu = win::cpu_percent(host_before, host_after, elapsed);
        let host_delta = host_after
            .cpu_time_ms
            .saturating_sub(host_before.cpu_time_ms);
        let worker_cpu = match (worker_before, worker_after) {
            (Some(before), Some(after)) => Some(win::cpu_percent(before, after, elapsed)),
            _ => None,
        };
        let worker_delta = match (worker_before, worker_after) {
            (Some(before), Some(after)) => {
                Some(after.cpu_time_ms.saturating_sub(before.cpu_time_ms))
            }
            _ => None,
        };
        let total_delta = host_delta + worker_delta.unwrap_or(0);
        let elapsed_ms = elapsed.as_secs_f64() * 1000.0;
        let combined_cpu = if elapsed_ms > 0.0 {
            total_delta as f64 / elapsed_ms * 100.0
        } else {
            0.0
        };
        let combined_private =
            host_after.private_bytes + worker_after.map_or(0, |metrics| metrics.private_bytes);
        let combined_working_set = host_after.working_set_bytes
            + worker_after.map_or(0, |metrics| metrics.working_set_bytes);
        IdleSampleReport {
            duration_s: elapsed.as_secs_f64(),
            cpu_percent_avg: host_cpu,
            cpu_time_before_ms: host_before.cpu_time_ms,
            cpu_time_after_ms: host_after.cpu_time_ms,
            cpu_time_delta_ms: host_delta,
            worker_cpu_time_delta_ms: worker_delta,
            combined_cpu_percent_avg: combined_cpu,
            combined_private_bytes: combined_private,
            combined_working_set_bytes: combined_working_set,
            process_count: 1 + usize::from(worker_after.is_some()),
            cpu_tick_resolution_ms: WINDOWS_CPU_TICK_RESOLUTION_MS,
            cpu_resolution_percent: if elapsed_ms > 0.0 {
                WINDOWS_CPU_TICK_RESOLUTION_MS / elapsed_ms * 100.0
            } else {
                0.0
            },
            host: host_after.clone(),
            worker: worker_after.cloned(),
            worker_cpu_percent_avg: worker_cpu,
        }
    }

    /// 进入空闲采样前持续驱动主循环一小段时间，排空安装/执行/刷新留下的
    /// 一次性后台任务与诊断写入；每次 tick 后用短等待让出线程，避免把切换
    /// 瞬间的收尾 CPU 计入稳定空闲窗口。
    async fn settle_before_idle(
        cx: &mut gpui_kit::AsyncApp,
        session: &mut LauncherRuntime,
        duration: Duration,
    ) -> Result<(), String> {
        let started = Instant::now();
        while started.elapsed() < duration {
            tick_once(cx, session).await?;
            session
                .wait_for_activity(cx, Duration::from_millis(50))
                .await;
        }
        Ok(())
    }

    /// 采样空闲期间宿主与可选脚本工作进程的 CPU 时间、私有内存与句柄。
    ///
    /// 采样循环继续按产品主循环的同一等待逻辑（5 分钟兜底）推进，避免人为停掉
    /// 主循环或每秒空 tick 美化空闲 CPU；结果同时报告主进程、worker 与合并占用。
    async fn measure_idle(
        cx: &mut gpui_kit::AsyncApp,
        session: &mut LauncherRuntime,
        duration: Duration,
        worker_pid: Option<u32>,
    ) -> Result<IdleSampleReport, String> {
        let host_before = win::snapshot_process(None)?;
        let worker_before = match worker_pid {
            Some(pid) => Some(win::snapshot_process(Some(pid))?),
            None => None,
        };
        let started = Instant::now();
        loop {
            let remaining = duration.saturating_sub(started.elapsed());
            if remaining.is_zero() {
                break;
            }
            let wait = remaining.min(
                session
                    .next_wait_timeout()
                    .min(LauncherRuntime::ACTIVITY_FALLBACK_TIMEOUT),
            );
            let notified = session.wait_for_activity(cx, wait).await;
            // 测量截止定时器只负责结束采样，不代表产品主循环被唤醒；此时不能
            // 人工补一次 tick，否则会向空闲 CPU 注入额外量化刻度。
            if !notified && wait >= remaining {
                break;
            }
            tick_once(cx, session).await?;
            if started.elapsed() >= duration {
                break;
            }
        }
        let elapsed = started.elapsed();
        let host_after = win::snapshot_process(None)?;
        let worker_after = match worker_pid {
            Some(pid) => Some(win::snapshot_process(Some(pid))?),
            None => None,
        };
        Ok(build_idle_sample(
            &host_before,
            &host_after,
            worker_before.as_ref(),
            worker_after.as_ref(),
            elapsed,
        ))
    }

    /// 通过真实 P11 预检与显式确认安装隔离包，返回是否成功；错误带包名。
    fn install_package(
        engine: &runba_plugin_host::PluginHostEngine,
        path: &Path,
    ) -> Result<(), String> {
        let report = engine.preflight(path).map_err(|error| {
            format!(
                "预检 {} 失败：{}（{}）",
                path.display(),
                error.message(),
                error.code()
            )
        })?;
        let receipt = engine
            .confirm(&report.preflight_id, report.required_approval.clone())
            .map_err(|error| {
                format!(
                    "确认安装 {} 失败：{}（{}）",
                    path.display(),
                    error.message(),
                    error.code()
                )
            })?;
        if receipt.state != runba_plugin_manager::PluginState::Active || !receipt.health_checked {
            return Err(format!(
                "安装 {} 后未激活：state={:?} health={}",
                path.display(),
                receipt.state,
                receipt.health_checked
            ));
        }
        Ok(())
    }

    /// 工作进程阶段：安装脚本插件、真实执行一次命令唤起常驻 worker，采样空闲资源后禁用回收。
    async fn run_worker_phase(
        cx: &mut gpui_kit::AsyncApp,
        session: &mut LauncherRuntime,
        package: &Path,
        idle_duration: Duration,
        failures: &mut Vec<String>,
    ) -> Result<(IdleSampleReport, WorkerRecoveryReport), String> {
        const SCRIPT_ID: &str = "dev.runba.p22.script";
        const SCRIPT_COMMAND: &str = "plugin:dev.runba.p22.script:run";
        let live = session
            .live_plugins()
            .ok_or_else(|| "会话未注入 LivePlugins".to_owned())?;
        let engine = live
            .engine()
            .ok_or_else(|| "插件宿主引擎未打开".to_owned())?;
        install_package(&engine, package)?;
        session.refresh_plugin_commands();
        tick_once(cx, session).await?;
        if !session.catalog().contains_key(SCRIPT_COMMAND) {
            return Err("脚本插件命令未进入启动器目录".to_owned());
        }
        let outcome = engine
            .execute_command(
                &runba_plugin_host::CommandRequest::text(SCRIPT_ID, "run", "p22"),
                &runba_script_runtime::DenyHostCalls,
                &runba_application::CancelToken::new(),
            )
            .map_err(|error| format!("执行脚本命令失败：{}", error.message()))?;
        if !outcome.is_success() {
            return Err("脚本命令未成功完成，无法验证常驻工作进程".to_owned());
        }
        let pids = engine.script_runtime().worker_pids(SCRIPT_ID);
        let worker_pid = *pids
            .first()
            .ok_or_else(|| "脚本执行后未找到常驻工作进程 PID".to_owned())?;
        // 插件安装/命令执行后的收尾写入仍在进行；先排空 2 秒再快照
        // （worker 30 秒空闲回收，采样 25 秒仍留 3 秒余量），避免收尾一次性
        // CPU 被计入空闲窗口；默认常驻会话保持 GPU，不在此拆除图形上下文。
        settle_before_idle(cx, session, Duration::from_secs(2)).await?;
        let idle = measure_idle(cx, session, idle_duration, Some(worker_pid)).await?;
        let host_before = win::snapshot_process(None)?;
        let started = Instant::now();
        engine
            .manager()
            .disable_plugin(SCRIPT_ID)
            .map_err(|error| format!("禁用脚本插件失败：{}", error.message()))?;
        let mut reclaimed = false;
        while started.elapsed() < Duration::from_secs(5) {
            if !win::process_alive(worker_pid)
                && engine.script_runtime().worker_pids(SCRIPT_ID).is_empty()
            {
                reclaimed = true;
                break;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        let reclaim_ms = started.elapsed().as_secs_f64() * 1000.0;
        let worker_alive_after = win::process_alive(worker_pid);
        let worker_count_after = engine.script_runtime().worker_count();
        session.refresh_plugin_commands();
        tick_once(cx, session).await?;
        let catalog_removed = !session.catalog().contains_key(SCRIPT_COMMAND);
        let host_after = win::snapshot_process(None)?;
        if !reclaimed {
            failures.push(format!(
                "禁用脚本插件后 {reclaim_ms:.1}ms 内工作进程仍未回收：pid={worker_pid} alive={worker_alive_after}"
            ));
        }
        if let Err(error) = engine.manager().uninstall_plugin(SCRIPT_ID) {
            failures.push(format!("卸载脚本测试插件失败：{}", error.message()));
        }
        session.refresh_plugin_commands();
        tick_once(cx, session).await?;
        Ok((
            idle,
            WorkerRecoveryReport {
                worker_pids_before: pids,
                worker_alive_after,
                reclaim_ms,
                worker_count_after,
                catalog_removed,
                host_private_bytes_before: host_before.private_bytes,
                host_private_bytes_after: host_after.private_bytes,
            },
        ))
    }

    /// 100 个清单阶段：安装全部操作型包后真实重开引擎，分别计时加载、列表与活动命令。
    fn measure_manifests(
        root: &Path,
        packages: &[PathBuf],
        _manifest_count: usize,
    ) -> Result<ManifestsReport, String> {
        let isolate = root.join("manifests-reopen");
        let engine = runba_plugin_host::PluginHostEngine::open_isolated(&isolate)
            .map_err(|error| format!("打开清单规模隔离引擎失败：{}", error.message()))?;
        let install_started = Instant::now();
        for package in packages {
            install_package(&engine, package)?;
        }
        let install_total_ms = install_started.elapsed().as_secs_f64() * 1000.0;
        let listed = engine.manager().list_plugins().len();
        let cleanup_first = engine.shutdown();
        let clean_first = cleanup_first.is_clean();
        drop(engine);
        let open_started = Instant::now();
        let reopened = runba_plugin_host::PluginHostEngine::open_isolated(&isolate)
            .map_err(|error| format!("重开清单规模隔离引擎失败：{}", error.message()))?;
        let reopen_engine_ms = open_started.elapsed().as_secs_f64() * 1000.0;
        let list_started = Instant::now();
        let listed_plugins = reopened.manager().list_plugins().len();
        let list_plugins_ms = list_started.elapsed().as_secs_f64() * 1000.0;
        let commands_started = Instant::now();
        let active = reopened.manager().active_commands();
        let active_commands_ms = commands_started.elapsed().as_secs_f64() * 1000.0;
        let cleanup_second = reopened.shutdown();
        let reload_engine_clean = clean_first && cleanup_second.is_clean();
        Ok(ManifestsReport {
            packages: packages.len(),
            installed: listed,
            install_total_ms,
            reopen_engine_ms,
            list_plugins_ms,
            active_commands_ms,
            listed_plugins,
            active_commands: active.len(),
            reload_engine_clean,
        })
    }

    /// 插件开关压力：在真实桌面会话中交替禁用/启用插件并同步刷新目录与搜索，检查状态与句柄回收。
    async fn run_toggle_phase(
        cx: &mut gpui_kit::AsyncApp,
        session: &mut LauncherRuntime,
        cycles: usize,
        _manifest_count: usize,
        failures: &mut Vec<String>,
    ) -> Result<PluginToggleReport, String> {
        let live = session
            .live_plugins()
            .ok_or_else(|| "会话未注入 LivePlugins".to_owned())?;
        let engine = live
            .engine()
            .ok_or_else(|| "插件宿主引擎未打开".to_owned())?;
        let plugin_id = "dev.runba.p22.action.p000";
        let command_id = "plugin:dev.runba.p22.action.p000:run";
        let before = win::snapshot_process(None)?;
        let commands_before = engine.manager().active_commands().len();
        let mut durations = Vec::with_capacity(cycles);
        let mut completed = 0usize;
        let mut all_states_correct = true;
        let mut commands_disabled = 0usize;
        let mut commands_enabled = 0usize;
        for index in 0..cycles {
            let started = Instant::now();
            let disabled = engine
                .manager()
                .disable_plugin(plugin_id)
                .map_err(|error| format!("第 {index} 次禁用失败：{}", error.message()))?;
            session.refresh_plugin_commands();
            tick_once(cx, session).await?;
            let disabled_commands = engine.manager().active_commands().len();
            let catalog_absent = !session.catalog().contains_key(command_id);
            if index == 0 {
                commands_disabled = disabled_commands;
            }
            let enabled = engine
                .manager()
                .enable_plugin(plugin_id)
                .map_err(|error| format!("第 {index} 次启用失败：{}", error.message()))?;
            session.refresh_plugin_commands();
            tick_once(cx, session).await?;
            let enabled_commands = engine.manager().active_commands().len();
            let catalog_present = session.catalog().contains_key(command_id);
            if index == 0 {
                commands_enabled = enabled_commands;
            }
            let state_ok = disabled.state == runba_plugin_manager::PluginState::Disabled
                && enabled.state == runba_plugin_manager::PluginState::Active
                && disabled_commands + 1 == commands_before
                && enabled_commands == commands_before
                && catalog_absent
                && catalog_present;
            if !state_ok {
                all_states_correct = false;
                if index < 3 {
                    failures.push(format!(
                        "插件开关 #{index} 状态异常：disabled={:?}/{disabled_commands} absent={catalog_absent} enabled={:?}/{enabled_commands} present={catalog_present}",
                        disabled.state, enabled.state
                    ));
                }
            }
            durations.push(started.elapsed().as_secs_f64() * 1000.0);
            completed += 1;
        }
        let after = win::snapshot_process(None)?;
        let latency = summarize_latency(durations, 0);
        let worker_count_end = engine.script_runtime().worker_count();
        if completed != cycles || !all_states_correct || worker_count_end != 0 {
            failures.push(format!(
                "插件开关检查未全部通过：completed={completed}/{cycles} states={all_states_correct} workers={worker_count_end} active={}",
                engine.manager().active_commands().len()
            ));
        }
        Ok(PluginToggleReport {
            cycles,
            completed,
            p50_ms: latency.p50_ms,
            p95_ms: latency.p95_ms,
            max_ms: latency.max_ms,
            mean_ms: latency.mean_ms,
            all_states_correct,
            commands_before,
            commands_disabled,
            commands_enabled,
            worker_count_end,
            private_bytes_before: before.private_bytes,
            private_bytes_after: after.private_bytes,
            handles_before: before.handles,
            handles_after: after.handles,
        })
    }

    /// 运行 GUI 主阶段：冷/热启动之外的键入、唤起、空闲、worker、开关压力与资源回收。
    async fn run_gui_phases(
        cx: &mut gpui_kit::AsyncApp,
        root: &Path,
        args: &Args,
        environment: &mut EnvironmentReport,
        failures: &mut Vec<String>,
    ) -> Result<
        (
            LatencyReport,
            WakeReport,
            FrameReadbackReport,
            IdleReport,
            ResourceRecoveryReport,
            PluginToggleReport,
        ),
        String,
    > {
        // 夹具应用与插件包装生成均在测量外完成；GUI 阶段只保留小规模真实索引，
        // 避免一次查询为数百个结果同时排队图标加载，干扰键入帧与空闲采样。
        let session_root = root.join("gui-session");
        let gui_fixture_count = args.fixture_apps.min(40);
        let fixture_apps = create_fixture_apps(&session_root, gui_fixture_count)?;
        let script_package = create_script_package(&session_root)?;
        let action_packages =
            create_action_packages(&session_root.join("action-fixtures"), args.manifest_count)?;
        let tracker = std::sync::Arc::new(FrameTracker::new());
        let options = session_options(
            &session_root,
            &fixture_apps,
            &format!("p22-gui-{}", std::process::id()),
            "Ctrl+Alt+Shift+F8",
            false,
            Duration::from_secs(15),
        )?;
        let mut session = cx.update(|app| LauncherRuntime::start(app, options))?;
        drive_until(cx, &mut session, Duration::from_secs(20), |_cx, session| {
            Ok(session.ready().then_some(()))
        })
        .await?;

        // 无插件宿主基线必须在创建任何窗口之前采集：此时既未安装插件也未
        // 渲染首帧，GPUI 保持 Headless，不把一次性 D3D/字体缓存或 1000 次唤起
        // 压测留下的资源计入“无插件空闲”。压力后基线仍由 host_post_stress 覆盖。
        settle_before_idle(cx, &mut session, Duration::from_secs(1)).await?;
        let host_idle = measure_idle(
            cx,
            &mut session,
            Duration::from_secs(args.idle_seconds),
            None,
        )
        .await?;

        let hwnd = session
            .host_window_raw()
            .ok_or_else(|| "缺少平台隐藏宿主窗口句柄".to_owned())?;
        attach_frame_observer(cx, &session, &tracker)?;
        let started = Instant::now();
        let cursor = tracker.cursor();
        win::post_hotkey(hwnd, 1)?;
        let first_frame = drive_until(cx, &mut session, Duration::from_secs(20), |_cx, session| {
            if session.window().is_none() {
                return Ok(None);
            }
            Ok(tracker.find_since(cursor, started, |info| !info.panel && info.query.is_empty()))
        })
        .await?;
        let lazy_first_show_ms = (first_frame.1 - started).as_secs_f64() * 1000.0;
        if session.catalog().len() < gui_fixture_count {
            return Err(format!(
                "GUI 会话索引条目不足：{}/{}",
                session.catalog().len(),
                gui_fixture_count
            ));
        }
        let window = session
            .window()
            .ok_or_else(|| "GUI 会话窗口未打开".to_owned())?;
        if let Ok((gpu, refresh)) = with_window(cx, window, |window, cx| {
            let gpu = window
                .gpu_specs()
                .map(|specs| format!("{} ({})", specs.device_name, specs.driver_name));
            let refresh = window
                .refresh_interval(cx)
                .map(|interval| interval.as_secs_f64().recip());
            (gpu, refresh)
        }) {
            environment.gpu = gpu;
            environment.refresh_hz = refresh;
        }
        let (typing, readback) =
            run_typing_phase(cx, &mut session, &tracker, args.typing_samples, failures).await?;

        // 唤起压力前保证窗口隐藏并记录隐藏态基线。
        ensure_hidden(cx, &mut session, hwnd).await?;
        wait_launcher_windows_hidden(cx, &mut session).await?;
        // 先预热 20 次唤起让 D3D/DirectWrite 一次性缓存稳定，再测 1000 次稳态资源；
        // 避免把一次性渲染器缓存增长误判成线性泄漏。
        let mut warmup_failures = Vec::new();
        let warmup = run_wake_phase(cx, &mut session, &tracker, 20, &mut warmup_failures).await?;
        failures.extend(warmup_failures);
        if warmup.failed != 0 {
            return Err(format!("唤起预热未全部完成：{warmup:?}"));
        }
        wait_launcher_windows_hidden(cx, &mut session).await?;
        let before_wake = win::snapshot_process(None)?;
        let visible_windows_before = win::visible_window_count(std::process::id());
        let worker_count_before = session
            .live_plugins()
            .and_then(|live| live.engine())
            .map_or(0, |engine| engine.script_runtime().worker_count());
        let mut wake =
            run_wake_phase(cx, &mut session, &tracker, args.wake_samples, failures).await?;
        wake.lazy_first_show_ms = Some(lazy_first_show_ms);
        // 留出窗口销毁的调度时间，再做资源对账。
        let settle = Instant::now();
        while settle.elapsed() < Duration::from_millis(300) {
            tick_once(cx, &mut session).await?;
            cx.background_executor()
                .timer(Duration::from_millis(16))
                .await;
        }
        wait_launcher_windows_hidden(cx, &mut session).await?;
        let after_wake = win::snapshot_process(None)?;
        let visible_windows_after = win::visible_window_count(std::process::id());
        let worker_count_after_wake = session
            .live_plugins()
            .and_then(|live| live.engine())
            .map_or(0, |engine| engine.script_runtime().worker_count());

        // 帧观察器与 Tracker 只服务启动/键入/唤起测量，先解除并清空，避免基准
        // 辅助数据污染后续压力后内存统计。
        detach_frame_observer(cx, &session, &tracker);

        // 脚本工作进程常驻空闲与禁用回收。
        // 工作进程默认 30 秒空闲回收；采样窗取上限 25 秒，既留出 5 秒防回收余量，
        // 又比 20 秒窗口降低 Windows 15.6ms CPU 量化粒度，宿主与 worker 仍按同一
        // 墙钟窗口合并统计。
        let worker_idle_duration = Duration::from_secs(args.idle_seconds.min(25));
        let (worker_idle, worker_recovery) = run_worker_phase(
            cx,
            &mut session,
            &script_package,
            worker_idle_duration,
            failures,
        )
        .await?;

        // 100 个操作型插件同时激活，随后做 200 次开关压力。
        let live = session
            .live_plugins()
            .ok_or_else(|| "会话未注入 LivePlugins".to_owned())?;
        let engine = live
            .engine()
            .ok_or_else(|| "插件宿主引擎未打开".to_owned())?;
        for package in &action_packages {
            install_package(&engine, package)?;
        }
        session.refresh_plugin_commands();
        tick_once(cx, &mut session).await?;
        let catalog_plugin_commands = session
            .catalog()
            .keys()
            .filter(|id| id.starts_with("plugin:"))
            .count();
        if catalog_plugin_commands != args.manifest_count {
            failures.push(format!(
                "100 个插件命令未完整进入目录：{}/{}",
                catalog_plugin_commands, args.manifest_count
            ));
        }
        let toggles = run_toggle_phase(
            cx,
            &mut session,
            args.toggle_samples,
            args.manifest_count,
            failures,
        )
        .await?;
        let _ = catalog_plugin_commands;

        // 压力后空闲：100 个操作型清单与 200 次开关结束后保持隐藏，
        // 排空异步刷新后按产品相同的兜底循环采样，验证压力后仍无持续 CPU 消耗。
        settle_before_idle(cx, &mut session, Duration::from_secs(1)).await?;
        let host_post_stress = measure_idle(
            cx,
            &mut session,
            Duration::from_secs(args.idle_seconds),
            None,
        )
        .await?;

        // 默认常驻保持图形会话；验证真实隐藏间隔 >2s 的多次热键唤起（包含隐藏
        // 后首帧）全部满足 P95≤50ms，保留原连续唤起检查并新增独立必过门禁。
        let hidden_interval_gap = Duration::from_millis(2200);
        let (hidden_interval, hidden_interval_min_gap_ms) = run_hidden_interval_wake_phase(
            cx,
            &mut session,
            &tracker,
            hwnd,
            5,
            hidden_interval_gap,
            failures,
        )
        .await?;
        wake.hidden_interval = Some(hidden_interval);
        wake.hidden_interval_gap_ms = hidden_interval_gap.as_millis() as u64;
        wake.hidden_interval_min_gap_ms = hidden_interval_min_gap_ms;

        // 退出清理并核对 UI/热键/IPC/互斥量释放。
        let shutdown = session.shutdown(cx).await;
        let cleanup_ok = shutdown.host_error.is_none()
            && shutdown.cleanup.ui_closed
            && shutdown.cleanup.hotkey_unregistered
            && shutdown.cleanup.ipc_stopped
            && shutdown.cleanup.mutex_released;
        if !cleanup_ok {
            failures.push(format!("GUI 会话退出清理未完成：{shutdown:?}"));
        }
        drop(session);
        cx.background_executor()
            .timer(Duration::from_millis(50))
            .await;
        let resources = ResourceRecoveryReport {
            before: before_wake.clone(),
            after: after_wake.clone(),
            visible_windows_before,
            visible_windows_after,
            private_bytes_delta: after_wake.private_bytes as i64 - before_wake.private_bytes as i64,
            handles_delta: i64::from(after_wake.handles) - i64::from(before_wake.handles),
            gdi_delta: i64::from(after_wake.gdi_objects) - i64::from(before_wake.gdi_objects),
            user_delta: i64::from(after_wake.user_objects) - i64::from(before_wake.user_objects),
            worker_count_before,
            worker_count_after: worker_count_after_wake,
            cleanup_ui_closed: shutdown.cleanup.ui_closed,
            cleanup_hotkey_unregistered: shutdown.cleanup.hotkey_unregistered,
            cleanup_ipc_stopped: shutdown.cleanup.ipc_stopped,
            cleanup_mutex_released: shutdown.cleanup.mutex_released,
            host_error: shutdown.host_error.clone(),
        };
        let idle = IdleReport {
            host_no_plugins: host_idle,
            host_post_stress,
            script_worker_idle: worker_idle,
            worker_recovery,
        };
        Ok((typing, wake, readback, idle, resources, toggles))
    }

    /// 索引恢复：同一真实夹具上比较首次扫描重建与已有快照恢复耗时。
    fn measure_index_recovery(root: &Path, count: usize) -> Result<IndexRecoveryReport, String> {
        let index_root = root.join("index-recovery");
        let apps = create_fixture_apps(&index_root, count)?;
        let paths = StoragePaths::under_root(StorageEnvironment::Test, &index_root)
            .map_err(|error| format!("构造索引恢复存储路径失败：{error}"))?;
        let config = IndexConfig::only_directories([apps]);
        let started = Instant::now();
        let (first, first_report) = runba_app_index::AppIndex::open(paths.clone(), config.clone())
            .map_err(|error| {
                format!(
                    "首次索引打开失败：{}（{}）",
                    error.message(),
                    error.kind().as_str()
                )
            })?;
        let scan_rebuild_ms = started.elapsed().as_secs_f64() * 1000.0;
        drop(first);
        let started = Instant::now();
        let (second, second_report) =
            runba_app_index::AppIndex::open(paths, config).map_err(|error| {
                format!(
                    "索引快照恢复失败：{}（{}）",
                    error.message(),
                    error.kind().as_str()
                )
            })?;
        let snapshot_restore_ms = started.elapsed().as_secs_f64() * 1000.0;
        drop(second);
        Ok(IndexRecoveryReport {
            entries: count,
            scan_rebuild_ms,
            snapshot_restore_ms,
            rebuilt: first_report.rebuilt,
            restored_from_snapshot: second_report.restored_from_snapshot,
            scan_entries: first_report.entry_count,
            restore_entries: second_report.entry_count,
        })
    }

    /// 冷热启动：在独立夹具根上测量首次扫描启动与已有快照的多次热启动。
    async fn run_startup_phase(
        cx: &mut gpui_kit::AsyncApp,
        root: &Path,
        args: &Args,
    ) -> Result<StartupReport, String> {
        let startup_root = root.join("startup");
        let apps = create_fixture_apps(&startup_root, args.fixture_apps)?;
        let cold_tracker = std::sync::Arc::new(FrameTracker::new());
        let (cold, cold_ok) = measure_startup(
            cx,
            &startup_root,
            &apps,
            &format!("p22-cold-{}", std::process::id()),
            args.fixture_apps,
            &cold_tracker,
        )
        .await?;
        if !cold_ok || !cold.index_rebuilt || cold.index_restored_from_snapshot {
            return Err(format!("冷启动索引状态异常：{cold:?}"));
        }
        let mut warm = Vec::new();
        let mut warm_ok = true;
        for index in 0..3 {
            let tracker = std::sync::Arc::new(FrameTracker::new());
            let (sample, ok) = measure_startup(
                cx,
                &startup_root,
                &apps,
                &format!("p22-warm-{index}-{}", std::process::id()),
                args.fixture_apps,
                &tracker,
            )
            .await?;
            warm_ok &= ok && sample.index_restored_from_snapshot && !sample.index_rebuilt;
            warm.push(sample);
        }
        if !warm_ok {
            return Err(format!("热启动未从既有索引快照恢复：{warm:?}"));
        }
        let mut warm_values: Vec<f64> = warm
            .iter()
            .map(|sample| sample.total_to_first_frame_ms)
            .collect();
        warm_values.sort_by(|a, b| a.total_cmp(b));
        Ok(StartupReport {
            cold,
            warm,
            warm_p50_ms: percentile(&warm_values, 0.50),
            warm_p95_ms: percentile(&warm_values, 0.95),
            cold_process_visible_ms: None,
            warm_process_visible_ms: Vec::new(),
        })
    }

    /// 内部子进程入口：检测是否为冷/热启动测量子进程，并返回退出码。
    ///
    /// 冷/热启动放在全新进程里测，避免主基准先前的 GUI/堆状态预热代码页，
    /// 同时让主进程内存统计不被多次启动会话的堆残留污染；参数仅供基准自派发。
    pub fn run_internal_startup_child_if_requested() -> Option<i32> {
        let mut raw = std::env::args_os().skip(1);
        if raw.next().as_deref() != Some(std::ffi::OsStr::new("--internal-startup-child")) {
            return None;
        }
        let root = raw.next().map(PathBuf::from);
        let report_path = raw.next().map(PathBuf::from);
        let fixture_apps = raw
            .next()
            .and_then(|value| value.to_string_lossy().parse::<usize>().ok());
        let result = match (root, report_path, fixture_apps) {
            (Some(root), Some(report_path), Some(fixture_apps)) => {
                run_startup_child_process(root, report_path, fixture_apps)
            }
            _ => Err("内部启动子进程参数不完整".to_owned()),
        };
        match result {
            Ok(()) => Some(0),
            Err(error) => {
                eprintln!("P22 内部启动子进程失败：{error}");
                Some(1)
            }
        }
    }

    /// 在独立 GPUI App 与全新进程中执行冷/热启动阶段并写出 JSON 报告。
    fn run_startup_child_process(
        root: PathBuf,
        report_path: PathBuf,
        fixture_apps: usize,
    ) -> Result<(), String> {
        let args = Args {
            fixture_apps,
            ..Args::default()
        };
        let outcome: std::sync::Arc<std::sync::Mutex<Option<Result<StartupReport, String>>>> =
            std::sync::Arc::new(std::sync::Mutex::new(None));
        let outcome_for_run = std::sync::Arc::clone(&outcome);
        let root_for_run = root.clone();
        let args_for_run = args.clone();
        gpui_kit::application()
            .with_quit_mode(gpui_kit::QuitMode::Explicit)
            .with_windowing(gpui_kit::WindowingRequest::Headless)
            .run(move |cx: &mut gpui_kit::App| {
                let outcome = std::sync::Arc::clone(&outcome_for_run);
                cx.spawn(async move |cx: &mut gpui_kit::AsyncApp| {
                    let result = run_startup_phase(cx, &root_for_run, &args_for_run).await;
                    *outcome
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(result);
                    cx.update(|app| app.quit());
                })
                .detach();
            });
        let result = outcome
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .take()
            .ok_or_else(|| "内部启动子进程未产生结果".to_owned())?;
        let report = result?;
        let bytes = serde_json::to_vec_pretty(&report)
            .map_err(|error| format!("序列化启动报告失败：{error}"))?;
        fs::write(&report_path, bytes).map_err(|error| format!("写入启动报告失败：{error}"))?;
        Ok(())
    }

    /// 在全新子进程中执行冷/热启动阶段并读取其 JSON 报告，隔离主基准会话状态。
    fn run_startup_phase_isolated(
        root: &Path,
        desktop: &str,
        args: &Args,
    ) -> Result<StartupReport, String> {
        let exe =
            std::env::current_exe().map_err(|error| format!("获取基准自身路径失败：{error}"))?;
        let child_root = root.join("startup-isolated");
        fs::create_dir_all(&child_root).map_err(|error| format!("创建启动隔离根失败：{error}"))?;
        let report_path = root.join("startup-report.json");
        let child_args = vec![
            "--internal-startup-child".to_owned(),
            child_root.display().to_string(),
            report_path.display().to_string(),
            args.fixture_apps.to_string(),
        ];
        let logs = root.join("startup-child-logs");
        let mut child = win::SpawnedRunba::spawn(desktop, &exe, &child_args, &logs, "startup")?;
        let code = child.wait_exit(Duration::from_secs(180))?;
        if code != 0 {
            return Err(format!(
                "隔离启动子进程失败（退出码 {code}）；stdout:\n{}\nstderr:\n{}",
                child.stdout_text(),
                child.stderr_text()
            ));
        }
        let bytes =
            fs::read(&report_path).map_err(|error| format!("读取启动子进程报告失败：{error}"))?;
        serde_json::from_slice(&bytes).map_err(|error| format!("解析启动子进程报告失败：{error}"))
    }

    /// 等待真实子进程日志出现指定就绪事件，同时检测早期异常退出。
    fn wait_log_event(
        path: &Path,
        needle: &str,
        timeout: Duration,
        child: &mut win::SpawnedRunba,
    ) -> Result<(), String> {
        let deadline = Instant::now() + timeout;
        loop {
            if let Ok(text) = fs::read_to_string(path)
                && text.contains(needle)
            {
                return Ok(());
            }
            if !win::process_alive(child.pid) {
                return Err(format!(
                    "真实 runba 在日志就绪前退出；stdout:\n{}\nstderr:\n{}",
                    child.stdout_text(),
                    child.stderr_text()
                ));
            }
            if Instant::now() >= deadline {
                return Err(format!(
                    "等待日志事件 {needle} 超时；stdout:\n{}\nstderr:\n{}",
                    child.stdout_text(),
                    child.stderr_text()
                ));
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    /// 在私有桌面完成一次真实 runba 进程冷/热启动到主窗口可见，并验证有序退出。
    fn run_visible_process_once(
        desktop: &str,
        exe: &Path,
        root: &Path,
        logs: &Path,
        profile: &str,
        label: &str,
    ) -> Result<(f64, bool), String> {
        let args = vec![
            "start".to_owned(),
            "--profile".to_owned(),
            profile.to_owned(),
            "--shortcut".to_owned(),
            "Ctrl+Alt+Shift+F6".to_owned(),
            "--isolated-root".to_owned(),
            root.display().to_string(),
        ];
        let started = Instant::now();
        let mut child = win::SpawnedRunba::spawn(desktop, exe, &args, logs, label)?;
        let deadline = Instant::now() + Duration::from_secs(20);
        let mut visible = false;
        while Instant::now() < deadline {
            if win::has_visible_window(child.pid, Some("Runba")) {
                visible = true;
                break;
            }
            if !win::process_alive(child.pid) {
                break;
            }
            std::thread::sleep(Duration::from_millis(2));
        }
        if !visible {
            return Err(format!(
                "等待真实 runba 主窗口可见超时或提前退出；stdout:\n{}\nstderr:\n{}",
                child.stdout_text(),
                child.stderr_text()
            ));
        }
        let visible_ms = started.elapsed().as_secs_f64() * 1000.0;
        let quit = runba_platform::windows::quit_instance(profile);
        let code = child.wait_exit(Duration::from_secs(10))?;
        let stdout = child.stdout_text();
        let stderr = child.stderr_text();
        let clean = quit.is_ok()
            && code == 0
            && stdout.contains("有序退出")
            && stdout.contains("清理=true");
        if !clean {
            return Err(format!(
                "真实 runba 退出不干净：code={code} quit={quit:?} stdout={stdout} stderr={stderr}"
            ));
        }
        Ok((visible_ms, clean))
    }

    /// 对已启动的外部 runba 进程按同一墙钟窗口采样 CPU/内存，同时记录量化分辨率。
    fn measure_spawned_idle(
        child: &mut win::SpawnedRunba,
        duration: Duration,
    ) -> Result<IdleSampleReport, String> {
        let before = win::snapshot_process(Some(child.pid))?;
        let started = Instant::now();
        while started.elapsed() < duration {
            let remaining = duration.saturating_sub(started.elapsed());
            std::thread::sleep(remaining.min(Duration::from_millis(50)));
        }
        let elapsed = started.elapsed();
        let after = win::snapshot_process(Some(child.pid))?;
        Ok(build_idle_sample(&before, &after, None, None, elapsed))
    }

    /// 进程级测量：真实 runba 二进制冷热启动、隐藏空闲（未显示与显示后隐藏）与清理。
    fn measure_external_process(
        root: &Path,
        desktop: &str,
        runba_exe: Option<&Path>,
        args: &Args,
        failures: &mut Vec<String>,
        warnings: &mut Vec<String>,
    ) -> ProcessReport {
        let mut report = ProcessReport {
            runba_exe: runba_exe.map(|path| path.display().to_string()),
            cold_start_to_visible_ms: None,
            warm_start_to_visible_ms: Vec::new(),
            warm_p50_ms: 0.0,
            warm_p95_ms: 0.0,
            idle_hidden: None,
            idle_hidden_after_show: None,
            cold_quit_clean: false,
            warm_quit_clean: false,
            skipped_reason: None,
        };
        let Some(exe) = runba_exe else {
            let reason = "未找到 target/release/runba.exe，跳过进程级冷热启动与空闲测量".to_owned();
            warnings.push(reason.clone());
            report.skipped_reason = Some(reason);
            return report;
        };
        let proc_root = root.join("external-process");
        let logs = root.join("external-process-logs");
        let result = (|| -> Result<(), String> {
            create_fixture_apps(&proc_root, args.fixture_apps)?;
            let pid = std::process::id();
            let cold_profile = format!("p22c{pid}");
            let (cold_ms, cold_clean) =
                run_visible_process_once(desktop, exe, &proc_root, &logs, &cold_profile, "cold")?;
            report.cold_start_to_visible_ms = Some(cold_ms);
            report.cold_quit_clean = cold_clean;
            let mut warm_clean = true;
            for index in 0..3 {
                let profile = format!("p22w{pid}{index}");
                let (warm_ms, clean) = run_visible_process_once(
                    desktop,
                    exe,
                    &proc_root,
                    &logs,
                    &profile,
                    &format!("warm{index}"),
                )?;
                report.warm_start_to_visible_ms.push(warm_ms);
                warm_clean &= clean;
            }
            report.warm_quit_clean = warm_clean;
            let mut values = report.warm_start_to_visible_ms.clone();
            values.sort_by(|a, b| a.total_cmp(b));
            report.warm_p50_ms = percentile(&values, 0.50);
            report.warm_p95_ms = percentile(&values, 0.95);

            // 进程级无插件空闲：CLI 隔离根与基准保持同源，空 apps 目录避免
            // 隔离根 500ms 刷新周期反复扫描夹具而污染 CPU 测量。
            let idle_root = root.join("external-idle");
            create_fixture_apps(&idle_root, 0)?;
            let paths = StoragePaths::under_root(StorageEnvironment::Test, &idle_root)
                .map_err(|error| format!("构造进程空闲存储路径失败：{error}"))?;
            let log_path = paths.log_file();
            let profile = format!("p22i{pid}");
            let idle_args = vec![
                "start".to_owned(),
                "--profile".to_owned(),
                profile.clone(),
                "--shortcut".to_owned(),
                "Ctrl+Alt+Shift+F6".to_owned(),
                "--hidden".to_owned(),
                "--isolated-root".to_owned(),
                idle_root.display().to_string(),
            ];
            let mut child = win::SpawnedRunba::spawn(desktop, exe, &idle_args, &logs, "idle")?;
            wait_log_event(
                &log_path,
                "session-ready",
                Duration::from_secs(20),
                &mut child,
            )?;
            std::thread::sleep(Duration::from_millis(800));
            let idle_hidden =
                measure_spawned_idle(&mut child, Duration::from_secs(args.idle_seconds))?;
            let quit = runba_platform::windows::quit_instance(&profile);
            let code = child.wait_exit(Duration::from_secs(10))?;
            let stdout = child.stdout_text();
            let stderr = child.stderr_text();
            let clean = quit.is_ok()
                && code == 0
                && stdout.contains("有序退出")
                && stdout.contains("清理=true");
            if !clean {
                return Err(format!(
                    "进程空闲测量后退出不干净：code={code} quit={quit:?} stdout={stdout} stderr={stderr}"
                ));
            }
            report.idle_hidden = Some(idle_hidden);

            // 真实使用后的空闲内存：先可见显示一次，再通过 IPC 隐藏并采样，
            // 区分“从未创建窗口的隐藏进程”与窗口渲染后释放窗口但仍保留字体/
            // GPU 缓存的真实常驻占用，避免拿 58MB 未渲染基线对比基准进程。
            let visible_root = root.join("external-idle-after-show");
            create_fixture_apps(&visible_root, 0)?;
            let visible_paths = StoragePaths::under_root(StorageEnvironment::Test, &visible_root)
                .map_err(|error| format!("构造显示后隐藏存储路径失败：{error}"))?;
            let visible_log_path = visible_paths.log_file();
            let visible_profile = format!("p22v{pid}");
            let visible_args = vec![
                "start".to_owned(),
                "--profile".to_owned(),
                visible_profile.clone(),
                "--shortcut".to_owned(),
                "Ctrl+Alt+Shift+F6".to_owned(),
                "--isolated-root".to_owned(),
                visible_root.display().to_string(),
            ];
            let mut visible_child =
                win::SpawnedRunba::spawn(desktop, exe, &visible_args, &logs, "idle-after-show")?;
            wait_log_event(
                &visible_log_path,
                "session-ready",
                Duration::from_secs(20),
                &mut visible_child,
            )?;
            let visible_deadline = Instant::now() + Duration::from_secs(10);
            let mut visible = false;
            while Instant::now() < visible_deadline {
                if win::has_visible_window(visible_child.pid, Some("Runba")) {
                    visible = true;
                    break;
                }
                if !win::process_alive(visible_child.pid) {
                    break;
                }
                std::thread::sleep(Duration::from_millis(20));
            }
            if !visible {
                return Err(format!(
                    "等待真实 runba 显示窗口超时；stdout:\n{}\nstderr:\n{}",
                    visible_child.stdout_text(),
                    visible_child.stderr_text()
                ));
            }
            runba_platform::windows::request(
                &visible_profile,
                runba_platform::SessionRequest::Hide,
            )
            .map_err(|error| format!("隐藏已显示的真实 runba 失败：{error:?}"))?;
            let hidden_deadline = Instant::now() + Duration::from_secs(5);
            while Instant::now() < hidden_deadline
                && win::has_visible_window(visible_child.pid, Some("Runba"))
            {
                std::thread::sleep(Duration::from_millis(20));
            }
            std::thread::sleep(Duration::from_millis(800));
            let idle_hidden_after_show =
                measure_spawned_idle(&mut visible_child, Duration::from_secs(args.idle_seconds))?;
            let quit_visible = runba_platform::windows::quit_instance(&visible_profile);
            let visible_code = visible_child.wait_exit(Duration::from_secs(10))?;
            let visible_stdout = visible_child.stdout_text();
            let visible_stderr = visible_child.stderr_text();
            let visible_clean = quit_visible.is_ok()
                && visible_code == 0
                && visible_stdout.contains("有序退出")
                && visible_stdout.contains("清理=true");
            if !visible_clean {
                return Err(format!(
                    "显示后隐藏测量退出不干净：code={visible_code} quit={quit_visible:?} stdout={visible_stdout} stderr={visible_stderr}"
                ));
            }
            report.idle_hidden_after_show = Some(idle_hidden_after_show);
            Ok(())
        })();
        if let Err(error) = result {
            failures.push(format!("真实 runba 进程测量失败：{error}"));
            report.skipped_reason = Some(error);
        }
        report
    }

    /// 顺序执行全部阶段并组装报告、检查项与目标判定。
    async fn run_all(
        cx: &mut gpui_kit::AsyncApp,
        root: &Path,
        args: &Args,
        desktop: &str,
        worker_exe: &Path,
        runba_exe: Option<&Path>,
    ) -> Result<Report, String> {
        let mut failures = Vec::new();
        let mut warnings = Vec::new();
        let mut environment = EnvironmentReport {
            os: std::env::consts::OS.to_owned(),
            arch: std::env::consts::ARCH.to_owned(),
            crate_version: env!("CARGO_PKG_VERSION").to_owned(),
            desktop: desktop.to_owned(),
            cpu_identifier: std::env::var("PROCESSOR_IDENTIFIER").ok(),
            logical_cores: std::env::var("NUMBER_OF_PROCESSORS")
                .ok()
                .and_then(|value| value.parse().ok()),
            gpu: None,
            refresh_hz: None,
            worker_exe: worker_exe.display().to_string(),
            runba_exe: runba_exe.map(|path| path.display().to_string()),
        };

        // 先在当前全新 GPUI 进程中完成 GUI 测量，避免纯索引/启动阶段先分配并留下
        // 堆缓存影响无插件与压力后内存口径；启动阶段改由独立子进程测量冷启动。
        let (typing, wake, readback, idle, resources, toggles) =
            run_gui_phases(cx, root, args, &mut environment, &mut failures).await?;

        let index_recovery = measure_index_recovery(root, args.fixture_apps)?;
        if !index_recovery.rebuilt
            || index_recovery.scan_entries != args.fixture_apps
            || !index_recovery.restored_from_snapshot
            || index_recovery.restore_entries != args.fixture_apps
        {
            failures.push(format!("索引恢复状态异常：{index_recovery:?}"));
        }
        let mut startup = run_startup_phase_isolated(root, desktop, args)?;

        // 独立引擎重开测量 100 个清单的宿主加载能力。
        let packages_root = root.join("manifest-packages");
        let action_packages = create_action_packages(&packages_root, args.manifest_count)?;
        let manifests = measure_manifests(root, &action_packages, args.manifest_count)?;

        // 进程级测量真实 runba 二进制冷热启动与无插件隐藏空闲资源。
        let process =
            measure_external_process(root, desktop, runba_exe, args, &mut failures, &mut warnings);
        startup.cold_process_visible_ms = process.cold_start_to_visible_ms;
        startup.warm_process_visible_ms = process.warm_start_to_visible_ms.clone();

        let mut checks = Vec::new();
        let mut add_check = |name: &str, required: bool, pass: bool, detail: String| {
            checks.push(Check {
                name: name.to_owned(),
                required,
                pass,
                detail,
            });
        };
        add_check(
            "index_recovery_scan_and_snapshot",
            true,
            index_recovery.rebuilt
                && index_recovery.scan_entries == args.fixture_apps
                && index_recovery.restored_from_snapshot
                && index_recovery.restore_entries == args.fixture_apps,
            format!(
                "entries={} scan_ms={:.2} restore_ms={:.2} rebuilt={} restored={}",
                index_recovery.entries,
                index_recovery.scan_rebuild_ms,
                index_recovery.snapshot_restore_ms,
                index_recovery.rebuilt,
                index_recovery.restored_from_snapshot
            ),
        );
        add_check(
            "startup_cold_fresh_index",
            true,
            startup.cold.index_rebuilt
                && !startup.cold.index_restored_from_snapshot
                && startup.cold.index_entries == args.fixture_apps
                && startup.cold.catalog_entries >= args.fixture_apps,
            format!(
                "cold_total_ms={:.2} ready_ms={:.2} entries={} rebuilt={}",
                startup.cold.total_to_first_frame_ms,
                startup.cold.ready_observed_ms,
                startup.cold.index_entries,
                startup.cold.index_rebuilt
            ),
        );
        add_check(
            "startup_warm_restores_snapshot",
            true,
            startup.warm.iter().all(|sample| {
                sample.index_restored_from_snapshot
                    && !sample.index_rebuilt
                    && sample.index_entries == args.fixture_apps
            }) && startup.warm.len() >= 3,
            format!(
                "samples={} warm_ms={:?} restored={:?}",
                startup.warm.len(),
                startup
                    .warm
                    .iter()
                    .map(|sample| sample.total_to_first_frame_ms)
                    .collect::<Vec<_>>(),
                startup
                    .warm
                    .iter()
                    .map(|sample| sample.index_restored_from_snapshot)
                    .collect::<Vec<_>>()
            ),
        );
        add_check(
            "startup_warm_p95_target_1000ms",
            true,
            startup.warm_p95_ms <= 1000.0,
            format!(
                "warm_p50={:.2}ms warm_p95={:.2}ms target<=1000ms",
                startup.warm_p50_ms, startup.warm_p95_ms
            ),
        );
        add_check(
            "typing_results_visible_frames",
            true,
            typing.failed == 0 && typing.samples == args.typing_samples && readback.available,
            format!(
                "samples={}/{} failed={} p50={:.2}ms p95={:.2}ms max={:.2}ms",
                typing.samples,
                args.typing_samples,
                typing.failed,
                typing.p50_ms,
                typing.p95_ms,
                typing.max_ms
            ),
        );
        add_check(
            "typing_p95_target_50ms",
            true,
            typing.p95_ms <= 50.0,
            format!("p95={:.2}ms target<=50ms", typing.p95_ms),
        );
        add_check(
            "frame_readback_pixels_changed",
            true,
            readback.available
                && readback
                    .home
                    .as_ref()
                    .is_some_and(|stats| stats.non_transparent_ratio > 0.05)
                && readback
                    .results
                    .as_ref()
                    .is_some_and(|stats| stats.non_transparent_ratio > 0.05)
                && readback.changed_pixel_ratio > 0.005,
            format!(
                "available={} dimensions={} changed_ratio={:.4} home={:?} results={:?}",
                readback.available,
                readback.screenshot_dimensions,
                readback.changed_pixel_ratio,
                readback
                    .home
                    .as_ref()
                    .map(|stats| (&stats.fnv1a, stats.non_transparent_ratio)),
                readback
                    .results
                    .as_ref()
                    .map(|stats| (&stats.fnv1a, stats.non_transparent_ratio))
            ),
        );
        add_check(
            "wake_sequence_complete",
            true,
            wake.failed == 0 && wake.samples == args.wake_samples && wake.first_frame_visible,
            format!(
                "samples={}/{} failed={} p50={:.2}ms p95={:.2}ms max={:.2}ms",
                wake.samples, args.wake_samples, wake.failed, wake.p50_ms, wake.p95_ms, wake.max_ms
            ),
        );
        add_check(
            "wake_p95_target_50ms",
            true,
            wake.p95_ms <= 50.0,
            format!("p95={:.2}ms target<=50ms", wake.p95_ms),
        );
        add_check(
            "lazy_first_window_target_1000ms",
            true,
            wake.lazy_first_show_ms.is_some_and(|ms| ms <= 1000.0),
            format!(
                "lazy_first_show={:?}ms target<=1000ms（首次用到窗口前懒加载 GPU 会话；之后默认常驻保持图形会话）",
                wake.lazy_first_show_ms
            ),
        );
        add_check(
            "wake_hidden_interval_2s_p95_target_50ms",
            true,
            wake.hidden_interval.as_ref().is_some_and(|latency| {
                latency.failed == 0 && latency.samples >= 5 && latency.p95_ms <= 50.0
            }) && wake.hidden_interval_gap_ms > 2000
                && wake.hidden_interval_min_gap_ms > 2000.0,
            format!(
                "gap_ms={} min_gap={:.2}ms samples={} failed={} p50={:.2}ms p95={:.2}ms max={:.2}ms target<=50ms（真实隐藏间隔 >2s，多次真实 WM_HOTKEY 唤起含隐藏后首帧）",
                wake.hidden_interval_gap_ms,
                wake.hidden_interval_min_gap_ms,
                wake.hidden_interval.as_ref().map_or(0, |l| l.samples),
                wake.hidden_interval.as_ref().map_or(1, |l| l.failed),
                wake.hidden_interval.as_ref().map_or(0.0, |l| l.p50_ms),
                wake.hidden_interval
                    .as_ref()
                    .map_or(f64::INFINITY, |l| l.p95_ms),
                wake.hidden_interval
                    .as_ref()
                    .map_or(f64::INFINITY, |l| l.max_ms),
            ),
        );
        add_check(
            "wake_resources_recovered",
            true,
            resources.visible_windows_after == 0
                && resources.worker_count_after == resources.worker_count_before
                && resources.private_bytes_delta <= 24 * 1024 * 1024
                && resources.handles_delta <= 32
                && resources.gdi_delta <= 16
                && resources.user_delta <= 16,
            format!(
                "windows {}->{} private_delta={} handles_delta={} gdi_delta={} user_delta={} workers {}->{}",
                resources.visible_windows_before,
                resources.visible_windows_after,
                resources.private_bytes_delta,
                resources.handles_delta,
                resources.gdi_delta,
                resources.user_delta,
                resources.worker_count_before,
                resources.worker_count_after
            ),
        );
        add_check(
            "manifests_installed_and_loaded",
            true,
            manifests.installed == args.manifest_count
                && manifests.listed_plugins == args.manifest_count
                && manifests.active_commands == args.manifest_count
                && manifests.reload_engine_clean,
            format!(
                "installed={}/{} listed={} commands={} install_ms={:.2} reopen_ms={:.2} list_ms={:.2} active_ms={:.2} clean={}",
                manifests.installed,
                args.manifest_count,
                manifests.listed_plugins,
                manifests.active_commands,
                manifests.install_total_ms,
                manifests.reopen_engine_ms,
                manifests.list_plugins_ms,
                manifests.active_commands_ms,
                manifests.reload_engine_clean
            ),
        );
        add_check(
            "plugin_toggle_cycles_complete",
            true,
            toggles.completed == args.toggle_samples
                && toggles.all_states_correct
                && toggles.worker_count_end == 0
                && toggles.commands_enabled == args.manifest_count
                && toggles.commands_disabled + 1 == args.manifest_count,
            format!(
                "cycles={}/{} all_ok={} p50={:.2}ms p95={:.2}ms max={:.2}ms commands={}->{}->{} workers={} private_delta={} handles_delta={}",
                toggles.completed,
                args.toggle_samples,
                toggles.all_states_correct,
                toggles.p50_ms,
                toggles.p95_ms,
                toggles.max_ms,
                toggles.commands_before,
                toggles.commands_disabled,
                toggles.commands_enabled,
                toggles.worker_count_end,
                toggles.private_bytes_after as i64 - toggles.private_bytes_before as i64,
                i64::from(toggles.handles_after) - i64::from(toggles.handles_before)
            ),
        );
        add_check(
            "process_warm_p95_target_1000ms",
            process.runba_exe.is_some(),
            process.cold_start_to_visible_ms.is_some()
                && process.warm_p95_ms > 0.0
                && process.warm_p95_ms <= 1000.0
                && process.cold_quit_clean
                && process.warm_quit_clean,
            format!(
                "cold_visible_ms={:?} warm_p50={:.2}ms warm_p95={:.2}ms target<=1000ms",
                process.cold_start_to_visible_ms, process.warm_p50_ms, process.warm_p95_ms
            ),
        );
        add_check(
            "process_startup_visible",
            process.runba_exe.is_some(),
            process.cold_start_to_visible_ms.is_some()
                && process.warm_start_to_visible_ms.len() >= 2
                && process.cold_quit_clean
                && process.warm_quit_clean,
            format!(
                "cold_visible_ms={:?} warm_visible_ms={:?} p50={:.2}ms p95={:.2}ms cold_clean={} warm_clean={} skipped={:?}",
                process.cold_start_to_visible_ms,
                process.warm_start_to_visible_ms,
                process.warm_p50_ms,
                process.warm_p95_ms,
                process.cold_quit_clean,
                process.warm_quit_clean,
                process.skipped_reason
            ),
        );
        add_check(
            "process_idle_cpu_reference_isolated_500ms_refresh",
            false,
            process
                .idle_hidden
                .as_ref()
                .is_some_and(|idle| idle.cpu_percent_avg <= 0.2),
            format!(
                "hidden_idle={:?}s cpu_avg={:?}% raw_delta={:?}ms resolution={:?}%/tick private_MB={:?} handles={:?}（真实 runba 未创建窗口/未连接 GPU 的隔离根按 P10 固定 500ms 刷新，仅作参考；生产 15s 刷新目标由同机基准宿主空闲采样判定）",
                process.idle_hidden.as_ref().map(|idle| idle.duration_s),
                process
                    .idle_hidden
                    .as_ref()
                    .map(|idle| idle.cpu_percent_avg),
                process
                    .idle_hidden
                    .as_ref()
                    .map(|idle| idle.cpu_time_delta_ms),
                process
                    .idle_hidden
                    .as_ref()
                    .map(|idle| idle.cpu_resolution_percent),
                process
                    .idle_hidden
                    .as_ref()
                    .map(|idle| idle.host.private_bytes as f64 / (1024.0 * 1024.0)),
                process.idle_hidden.as_ref().map(|idle| idle.host.handles)
            ),
        );
        add_check(
            "process_idle_after_show_cpu_reference_isolated_500ms_refresh",
            false,
            process
                .idle_hidden_after_show
                .as_ref()
                .is_some_and(|idle| idle.cpu_percent_avg <= 0.2),
            format!(
                "hidden_after_show_idle={:?}s cpu_avg={:?}% raw_delta={:?}ms private_MB={:?}（真实 runba 显示并隐藏窗口后的隔离根参考；含 GPUI/字体缓存与默认常驻图形会话占用）",
                process
                    .idle_hidden_after_show
                    .as_ref()
                    .map(|idle| idle.duration_s),
                process
                    .idle_hidden_after_show
                    .as_ref()
                    .map(|idle| idle.cpu_percent_avg),
                process
                    .idle_hidden_after_show
                    .as_ref()
                    .map(|idle| idle.cpu_time_delta_ms),
                process
                    .idle_hidden_after_show
                    .as_ref()
                    .map(|idle| idle.host.private_bytes as f64 / (1024.0 * 1024.0))
            ),
        );
        add_check(
            "process_idle_private_memory_goal_50mb",
            false,
            process
                .idle_hidden
                .as_ref()
                .is_some_and(|idle| idle.host.private_bytes <= 50 * 1024 * 1024),
            format!(
                "private_MB={:?} working_set_MB={:?} goal<=50MB（争取）",
                process
                    .idle_hidden
                    .as_ref()
                    .map(|idle| idle.host.private_bytes as f64 / (1024.0 * 1024.0)),
                process
                    .idle_hidden
                    .as_ref()
                    .map(|idle| idle.host.working_set_bytes as f64 / (1024.0 * 1024.0))
            ),
        );
        add_check(
            "process_idle_after_show_private_memory_goal_50mb",
            false,
            process
                .idle_hidden_after_show
                .as_ref()
                .is_some_and(|idle| idle.host.private_bytes <= 50 * 1024 * 1024),
            format!(
                "private_MB={:?} working_set_MB={:?} goal<=50MB（争取；显示并隐藏后的真实常驻，默认保留图形会话）",
                process
                    .idle_hidden_after_show
                    .as_ref()
                    .map(|idle| idle.host.private_bytes as f64 / (1024.0 * 1024.0)),
                process
                    .idle_hidden_after_show
                    .as_ref()
                    .map(|idle| idle.host.working_set_bytes as f64 / (1024.0 * 1024.0))
            ),
        );
        add_check(
            "host_idle_cpu_target_0_2_percent",
            true,
            idle.host_no_plugins.combined_cpu_percent_avg <= 0.2,
            format!(
                "fresh_hidden_idle={:.1}s cpu_avg={:.4}% combined={:.4}% delta={}ms tick={:.3}ms res={:.4}%/tick processes={} private={:.1}MB target<=0.2%（无插件、未创建窗口/未连接 GPU）",
                idle.host_no_plugins.duration_s,
                idle.host_no_plugins.cpu_percent_avg,
                idle.host_no_plugins.combined_cpu_percent_avg,
                idle.host_no_plugins.cpu_time_delta_ms,
                idle.host_no_plugins.cpu_tick_resolution_ms,
                idle.host_no_plugins.cpu_resolution_percent,
                idle.host_no_plugins.process_count,
                idle.host_no_plugins.host.private_bytes as f64 / (1024.0 * 1024.0)
            ),
        );
        add_check(
            "host_idle_after_stress_cpu_target_0_2_percent",
            true,
            idle.host_post_stress.combined_cpu_percent_avg <= 0.2,
            format!(
                "hidden_after_stress_idle={:.1}s cpu_avg={:.4}% combined={:.4}% delta={}ms res={:.4}%/tick processes={} private={:.1}MB target<=0.2%（100 清单、200 次开关与 1000 次唤起后；默认常驻保持图形会话）",
                idle.host_post_stress.duration_s,
                idle.host_post_stress.cpu_percent_avg,
                idle.host_post_stress.combined_cpu_percent_avg,
                idle.host_post_stress.cpu_time_delta_ms,
                idle.host_post_stress.cpu_resolution_percent,
                idle.host_post_stress.process_count,
                idle.host_post_stress.host.private_bytes as f64 / (1024.0 * 1024.0)
            ),
        );
        add_check(
            "host_idle_private_memory_goal_50mb",
            false,
            idle.host_no_plugins.host.private_bytes <= 50 * 1024 * 1024,
            format!(
                "private={:.1}MB working_set={:.1}MB goal<=50MB（争取；无插件、全新隐藏未创建窗口）",
                idle.host_no_plugins.host.private_bytes as f64 / (1024.0 * 1024.0),
                idle.host_no_plugins.host.working_set_bytes as f64 / (1024.0 * 1024.0)
            ),
        );
        add_check(
            "host_idle_after_stress_private_memory_goal_50mb",
            false,
            idle.host_post_stress.host.private_bytes <= 50 * 1024 * 1024,
            format!(
                "private={:.1}MB working_set={:.1}MB goal<=50MB（争取；100 清单与 200 次开关压力后，默认常驻保留图形会话）",
                idle.host_post_stress.host.private_bytes as f64 / (1024.0 * 1024.0),
                idle.host_post_stress.host.working_set_bytes as f64 / (1024.0 * 1024.0)
            ),
        );
        add_check(
            "script_worker_idle_and_reclaimed",
            true,
            idle.script_worker_idle.worker.is_some()
                && idle.script_worker_idle.combined_cpu_percent_avg <= 0.2
                && !idle.worker_recovery.worker_alive_after
                && idle.worker_recovery.worker_count_after == 0
                && idle.worker_recovery.catalog_removed
                && !idle.worker_recovery.worker_pids_before.is_empty(),
            format!(
                "worker_pids={:?} host_cpu={:.4}% worker_cpu={:?}% combined_cpu={:.4}% delta={}+{:?}ms res={:.4}%/tick processes={} worker_private_MB={:.1} combined_private_MB={:.1} reclaim_ms={:.2} alive_after={} workers_after={} catalog_removed={}",
                idle.worker_recovery.worker_pids_before,
                idle.script_worker_idle.cpu_percent_avg,
                idle.script_worker_idle.worker_cpu_percent_avg,
                idle.script_worker_idle.combined_cpu_percent_avg,
                idle.script_worker_idle.cpu_time_delta_ms,
                idle.script_worker_idle.worker_cpu_time_delta_ms,
                idle.script_worker_idle.cpu_resolution_percent,
                idle.script_worker_idle.process_count,
                idle.script_worker_idle
                    .worker
                    .as_ref()
                    .map_or(0.0, |metrics| metrics.private_bytes as f64
                        / (1024.0 * 1024.0)),
                idle.script_worker_idle.combined_private_bytes as f64 / (1024.0 * 1024.0),
                idle.worker_recovery.reclaim_ms,
                idle.worker_recovery.worker_alive_after,
                idle.worker_recovery.worker_count_after,
                idle.worker_recovery.catalog_removed
            ),
        );
        add_check(
            "session_shutdown_cleanup",
            true,
            resources.cleanup_ui_closed
                && resources.cleanup_hotkey_unregistered
                && resources.cleanup_ipc_stopped
                && resources.cleanup_mutex_released
                && resources.host_error.is_none(),
            format!(
                "ui_closed={} hotkey={} ipc={} mutex={} host_error={:?}",
                resources.cleanup_ui_closed,
                resources.cleanup_hotkey_unregistered,
                resources.cleanup_ipc_stopped,
                resources.cleanup_mutex_released,
                resources.host_error
            ),
        );

        for check in &checks {
            if !check.pass {
                if check.required {
                    failures.push(format!("检查未通过 {}：{}", check.name, check.detail));
                } else {
                    warnings.push(format!("争取目标未达成 {}：{}", check.name, check.detail));
                }
            }
        }
        let targets_met = checks
            .iter()
            .filter(|check| {
                check.required && (check.name.contains("target") || check.name.contains("warm_p95"))
            })
            .all(|check| check.pass);
        let pass = failures.is_empty() && checks.iter().filter(|c| c.required).all(|c| c.pass);
        let settings = SettingsReport {
            fixture_apps: args.fixture_apps,
            manifest_count: args.manifest_count,
            wake_samples: args.wake_samples,
            typing_samples: args.typing_samples,
            toggle_samples: args.toggle_samples,
            idle_seconds: args.idle_seconds,
            refresh_interval_ms: 15_000,
        };
        Ok(Report {
            mode: "p22-bench-release-private-desktop".to_owned(),
            generated_at_unix_ms: SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|duration| duration.as_millis() as u64)
                .unwrap_or(0),
            settings,
            environment,
            startup,
            index_recovery,
            typing,
            wake,
            frame_readback: readback,
            manifests,
            plugin_toggles: toggles,
            idle,
            resources,
            process,
            checks,
            warnings,
            failures,
            targets_met,
            pass,
        })
    }
}
