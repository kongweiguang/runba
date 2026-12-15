// @author kongweiguang

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicU64, Ordering};

use serde_json::Value;

static NEXT_TEMP_ID: AtomicU64 = AtomicU64::new(1);

/// 测试临时目录包装：位于系统临时目录，测试结束或 panic 时尽力删除。
///
/// 测试只触碰自建临时目录；不读取或写入用户正式配置、剪贴板、注册表或桌面对象。
struct TestDir {
    path: PathBuf,
}

impl TestDir {
    /// 创建带进程号和原子序号的唯一临时目录，避免并发测试互相覆盖。
    fn new(label: &str) -> Self {
        for _ in 0..32 {
            let id = NEXT_TEMP_ID.fetch_add(1, Ordering::Relaxed);
            let path =
                std::env::temp_dir().join(format!("runba-{label}-{}-{id}", std::process::id()));
            match fs::create_dir(&path) {
                Ok(()) => return Self { path },
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(error) => panic!("创建测试临时目录失败：{error}"),
            }
        }
        panic!("多次尝试后仍无法创建唯一测试临时目录");
    }

    /// 返回当前测试隔离根目录。
    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TestDir {
    /// 清理测试临时目录，忽略清理失败以免掩盖真正的断言结果。
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

/// 以可选工作目录和环境变量启动真实产品二进制并返回输出。
///
/// 集成测试只通过该入口验证 CLI 解析、便携标记与隔离测试市场前置校验，不启动
/// GPU/桌面平台会话，也不改动父进程环境。
fn run_runba_with(exe: &Path, args: &[&str], envs: &[(&str, &Path)]) -> std::process::Output {
    let mut command = Command::new(exe);
    command.args(args);
    for (key, value) in envs {
        command.env(key, value);
    }
    command.output().expect("应能启动 runba 二进制")
}

/// 启动当前测试构建出的 runba 二进制并返回输出；测试不依赖当前工作目录中的其他文件。
fn run_runba(args: &[&str]) -> Output {
    run_runba_with(Path::new(env!("CARGO_BIN_EXE_runba")), args, &[])
}

/// 在模拟便携目录放置当前构建的二进制副本；优先硬链接以节省临时空间。
///
/// 复制体只拥有独立目录入口，测试通过同级 Runba.portable 验证便携探测，不修改或
/// 删除原构建产物。
#[cfg(windows)]
fn place_runba_binary(app_dir: &Path) -> PathBuf {
    let source = Path::new(env!("CARGO_BIN_EXE_runba"));
    let file_name = source.file_name().expect("二进制应有文件名");
    let destination = app_dir.join(file_name);
    match fs::hard_link(source, &destination) {
        Ok(()) => {}
        Err(_) => {
            fs::copy(source, &destination).expect("应能复制 runba 二进制到临时便携目录");
        }
    }
    destination
}

/// 在测试隔离临时目录内创建 Windows 目录联接，用于验证便携目录树拒绝重解析点。
#[cfg(windows)]
fn create_test_junction(link: &Path, target: &Path) {
    let status = Command::new("cmd")
        .args(["/C", "mklink", "/J"])
        .arg(link)
        .arg(target)
        .status()
        .expect("应能启动 cmd 创建临时目录联接");
    assert!(
        status.success(),
        "创建临时目录联接失败：{} -> {}",
        link.display(),
        target.display()
    );
}

/// `--version` 不进入运行时，直接输出版本并成功退出。
#[test]
fn version_prints_product_version() {
    let output = run_runba(&["--version"]);
    assert!(output.status.success());
    assert!(output.stderr.is_empty());
    let stdout = String::from_utf8(output.stdout).expect("版本输出应为 UTF-8");
    assert_eq!(
        stdout.trim(),
        format!("runba {}", env!("CARGO_PKG_VERSION"))
    );
}

/// `--help` 列出 P04 入口、P05 平台命令、便携标记与隔离测试市场参数，避免误用无法发现能力。
#[test]
fn help_lists_commands() {
    let output = run_runba(&["--help"]);
    assert!(output.status.success());
    let stdout = String::from_utf8(output.stdout).expect("帮助输出应为 UTF-8");
    for needle in [
        "--version",
        "--smoke",
        "--help",
        "start",
        "toggle",
        "quit",
        "status",
        "rebind",
        "--test-market",
        "--include-system-apps",
        "Runba.portable",
        "--profile isolated",
        "<插件包路径>",
    ] {
        assert!(stdout.contains(needle), "帮助缺少 {needle}");
    }
}

/// `runba <path>` 在平台初始化前拒绝相对路径、错误后缀、失效文件、过长和多路径参数。
#[test]
fn open_package_cli_rejects_invalid_paths_before_platform() {
    let dir = TestDir::new("cli-open-invalid");
    let isolated_root = dir.path().join("isolated-root");
    let wrong = dir.path().join("错误后缀.zip");
    fs::write(&wrong, b"zip").expect("写入错误后缀文件");
    let missing = dir.path().join("不存在的包.runba");
    let valid_shape = dir.path().join("占位.runba");
    fs::write(&valid_shape, b"zip").expect("写入占位包");
    let too_long = format!("{}{}", valid_shape.to_string_lossy(), "a".repeat(4200));
    let iso = isolated_root.to_string_lossy().into_owned();
    let wrong_text = wrong.to_string_lossy().into_owned();
    let missing_text = missing.to_string_lossy().into_owned();
    let valid_text = valid_shape.to_string_lossy().into_owned();
    let cases: Vec<(Vec<&str>, u32, &str)> = vec![
        (vec!["relative.runba"], 2, "绝对路径"),
        (
            vec![wrong_text.as_str(), "--isolated-root", iso.as_str()],
            2,
            ".runba",
        ),
        (
            vec![
                missing_text.as_str(),
                "--isolated-root",
                iso.as_str(),
                "--profile",
                "open-missing",
            ],
            1,
            "失效",
        ),
        (
            vec![
                valid_text.as_str(),
                valid_text.as_str(),
                "--isolated-root",
                iso.as_str(),
            ],
            2,
            "未知参数",
        ),
        (
            vec![too_long.as_str(), "--isolated-root", iso.as_str()],
            2,
            "过长",
        ),
    ];
    for (args, expected_code, needle) in cases {
        let output = run_runba(&args);
        assert_eq!(
            output.status.code(),
            Some(expected_code as i32),
            "参数 {args:?} 退出码不符：stderr={}",
            String::from_utf8_lossy(&output.stderr)
        );
        let stderr = String::from_utf8(output.stderr).expect("错误输出应为 UTF-8");
        assert!(stderr.contains(needle), "缺少 {needle}: {stderr}");
    }
    assert!(
        !isolated_root.exists(),
        "非法打开路径不得在平台初始化前创建隔离目录"
    );
}

/// 未知参数必须返回用法错误码 2，不能落入默认启动路径假装成功。
#[test]
fn unknown_argument_fails_with_usage_code() {
    let output = run_runba(&["--definitely-unknown"]);
    assert_eq!(output.status.code(), Some(2));
    let stderr = String::from_utf8(output.stderr).expect("错误输出应为 UTF-8");
    assert!(stderr.contains("未知参数"));
    assert!(stderr.contains("--smoke"));
}

/// 非法 profile/快捷键必须在启动桌面宿主和登记任何平台资源之前失败，避免半初始化。
#[test]
fn invalid_start_arguments_fail_before_platform_init() {
    let output = run_runba(&["start", "--profile", "bad profile"]);
    assert_eq!(output.status.code(), Some(1));
    let stderr = String::from_utf8(output.stderr).expect("错误输出应为 UTF-8");
    assert!(stderr.contains("profile"), "{stderr}");
    assert!(stderr.contains("恢复操作"), "{stderr}");

    let output = run_runba(&[
        "start",
        "--shortcut",
        "Win+L",
        "--profile",
        "cli-invalid-shortcut",
    ]);
    assert_eq!(output.status.code(), Some(1));
    let stderr = String::from_utf8(output.stderr).expect("错误输出应为 UTF-8");
    assert!(stderr.contains("保留"), "{stderr}");
}

/// 没有运行实例时 toggle 必须明确失败并给出启动恢复操作，不能假装切换成功。
#[test]
fn toggle_without_instance_reports_recovery() {
    let profile = format!("cli-no-instance-{}", std::process::id());
    let output = run_runba(&["toggle", "--profile", &profile]);
    assert_eq!(output.status.code(), Some(1));
    let stderr = String::from_utf8(output.stderr).expect("错误输出应为 UTF-8");
    // Windows 走命名管道 IPC，Unix 走会话套接字；两端拒绝文案不同，但都必须
    // 明确说明当前没有运行实例并给出 `runba start` 恢复操作。
    let missing_marker = if cfg!(windows) {
        "没有找到运行中的 Runba 实例"
    } else {
        "没有运行中的 Runba 会话"
    };
    assert!(stderr.contains(missing_marker), "{stderr}");
    assert!(stderr.contains("runba start"), "{stderr}");
}

/// `--test-market` 缺少隔离根、独立 profile 或绝对路径时必须以用法错误 2 拒绝，且不创建目录。
#[test]
fn test_market_cli_requires_absolute_isolated_root_and_independent_profile() {
    let dir = TestDir::new("cli-test-market-args");
    let isolated_root = dir.path().join("isolated-root");
    let market = dir.path().join("market");
    let iso = isolated_root.to_string_lossy().into_owned();
    let market_text = market.to_string_lossy().into_owned();
    let market_arg = market_text.as_str();

    let cases: Vec<(Vec<&str>, &str)> = vec![
        (
            vec![
                "start",
                "--profile",
                "p24h-test",
                "--test-market",
                market_arg,
            ],
            "--isolated-root",
        ),
        (
            vec![
                "start",
                "--isolated-root",
                iso.as_str(),
                "--test-market",
                market_arg,
            ],
            "--profile",
        ),
        (
            vec![
                "start",
                "--profile",
                "default",
                "--isolated-root",
                iso.as_str(),
                "--test-market",
                market_arg,
            ],
            "独立 profile",
        ),
        (
            vec![
                "start",
                "--profile",
                "portable",
                "--isolated-root",
                iso.as_str(),
                "--test-market",
                market_arg,
            ],
            "独立 profile",
        ),
        (
            vec![
                "start",
                "--profile",
                "isolated",
                "--isolated-root",
                iso.as_str(),
                "--test-market",
                market_arg,
            ],
            "独立 profile",
        ),
        (
            vec![
                "start",
                "--profile",
                "p24h-test",
                "--isolated-root",
                iso.as_str(),
                "--test-market",
                "relative-market",
            ],
            "绝对路径",
        ),
        (vec!["toggle", "--test-market", market_arg], "未知参数"),
    ];
    for (args, needle) in cases {
        let output = run_runba(&args);
        assert_eq!(
            output.status.code(),
            Some(2),
            "参数 {args:?} 应以用法错误退出"
        );
        let stderr = String::from_utf8(output.stderr).expect("错误输出应为 UTF-8");
        assert!(stderr.contains(needle), "错误缺少 {needle}: {stderr}");
        assert!(stderr.contains("用法"), "错误应附用法: {stderr}");
    }
    assert!(!isolated_root.exists(), "参数错误不得创建隔离根");
    assert!(!market.exists(), "参数错误不得创建测试市场目录");
}

/// `--include-system-apps` 只能显式配合隔离根使用：缺少隔离根在参数解析期拒绝，
/// 配合隔离根时仍走隔离测试市场预检，失败也不创建隔离根或触碰正式目录。
#[test]
fn include_system_apps_cli_requires_isolated_root_and_keeps_test_validation() {
    let output = run_runba(&["start", "--include-system-apps"]);
    assert_eq!(output.status.code(), Some(2));
    let stderr = String::from_utf8(output.stderr).expect("错误输出应为 UTF-8");
    assert!(stderr.contains("--isolated-root"), "{stderr}");
    assert!(stderr.contains("用法"), "{stderr}");

    let dir = TestDir::new("cli-local-apps-isolated");
    let isolated_root = dir.path().join("isolated-root");
    let missing_market = dir.path().join("missing-market");
    let iso = isolated_root.to_string_lossy().into_owned();
    let market = missing_market.to_string_lossy().into_owned();
    let output = run_runba(&[
        "start",
        "--hidden",
        "--profile",
        "p25search-local-apps",
        "--shortcut",
        "Ctrl+Alt+Shift+F8",
        "--isolated-root",
        iso.as_str(),
        "--test-market",
        market.as_str(),
        "--include-system-apps",
    ]);
    assert_eq!(output.status.code(), Some(1));
    let stderr = String::from_utf8(output.stderr).expect("错误输出应为 UTF-8");
    assert!(stderr.contains("隔离测试市场"), "{stderr}");
    assert!(stderr.contains("snapshot-invalid"), "{stderr}");
    assert!(!isolated_root.exists(), "无效快照不得创建隔离根");
}

/// 非法快照布局或隔离根与快照重叠时，CLI 在启动平台与创建隔离目录前失败并保留正式环境。
#[test]
fn test_market_invalid_snapshot_and_overlap_fail_before_platform_init() {
    let dir = TestDir::new("cli-test-market-invalid");
    let isolated_root = dir.path().join("isolated-root");
    let invalid_market = dir.path().join("invalid-market");
    fs::create_dir_all(&invalid_market).expect("创建缺少布局的测试市场目录");
    let sentinel_roaming = dir.path().join("sentinel-roaming");
    let sentinel_local = dir.path().join("sentinel-local");
    let envs = [
        ("APPDATA", sentinel_roaming.as_path()),
        ("LOCALAPPDATA", sentinel_local.as_path()),
    ];
    let iso = isolated_root.to_string_lossy().into_owned();
    let invalid_market_text = invalid_market.to_string_lossy().into_owned();
    let output = run_runba_with(
        Path::new(env!("CARGO_BIN_EXE_runba")),
        &[
            "start",
            "--hidden",
            "--profile",
            "p24h-test-market-invalid",
            "--shortcut",
            "Ctrl+Alt+Shift+F8",
            "--isolated-root",
            iso.as_str(),
            "--test-market",
            invalid_market_text.as_str(),
        ],
        &envs,
    );
    assert_eq!(output.status.code(), Some(1));
    let stderr = String::from_utf8(output.stderr).expect("错误输出应为 UTF-8");
    assert!(stderr.contains("隔离测试市场"), "{stderr}");
    assert!(stderr.contains("snapshot-invalid"), "{stderr}");
    assert!(stderr.contains("恢复操作"), "{stderr}");
    assert!(!isolated_root.exists(), "无效快照不得创建隔离根");
    assert!(!sentinel_roaming.exists(), "不得落到用户 APPDATA 目录");
    assert!(!sentinel_local.exists(), "不得落到用户 LOCALAPPDATA 目录");

    let overlap_root = dir.path().join("overlap-root");
    let nested_snapshot = overlap_root.join("snapshot");
    fs::create_dir_all(nested_snapshot.join("artifacts")).expect("创建嵌套快照目录");
    let overlap_text = overlap_root.to_string_lossy().into_owned();
    let snapshot_text = nested_snapshot.to_string_lossy().into_owned();
    let output = run_runba_with(
        Path::new(env!("CARGO_BIN_EXE_runba")),
        &[
            "start",
            "--hidden",
            "--profile",
            "p24h-test-market-overlap",
            "--shortcut",
            "Ctrl+Alt+Shift+F8",
            "--isolated-root",
            overlap_text.as_str(),
            "--test-market",
            snapshot_text.as_str(),
        ],
        &envs,
    );
    assert_eq!(output.status.code(), Some(1));
    let stderr = String::from_utf8(output.stderr).expect("错误输出应为 UTF-8");
    assert!(stderr.contains("不得相同或互相嵌套"), "{stderr}");
    assert!(!overlap_root.join("runba-test").exists());
    assert!(!sentinel_roaming.exists());
    assert!(!sentinel_local.exists());
}

/// Windows 便携标记确定独立默认 profile 与手动 profile 保留；命令控制不触达用户数据目录。
#[cfg(windows)]
#[test]
fn portable_marker_profile_and_environment_isolation() {
    let dir = TestDir::new("cli-portable");
    let app_dir = dir.path().join("app");
    fs::create_dir_all(&app_dir).expect("创建模拟便携目录");
    let exe = place_runba_binary(&app_dir);
    let marker = app_dir.join("Runba.portable");
    let sentinel_roaming = dir.path().join("sentinel-roaming");
    let sentinel_local = dir.path().join("sentinel-local");
    let envs = [
        ("APPDATA", sentinel_roaming.as_path()),
        ("LOCALAPPDATA", sentinel_local.as_path()),
    ];

    fs::write(&marker, b"").expect("写入空便携标记");
    let output = run_runba_with(&exe, &["toggle"], &envs);
    assert_eq!(output.status.code(), Some(1));
    let stderr = String::from_utf8(output.stderr).expect("错误输出应为 UTF-8");
    assert!(stderr.contains("profile=portable"), "{stderr}");
    assert!(stderr.contains("没有找到运行中的 Runba 实例"), "{stderr}");
    assert!(!sentinel_roaming.exists(), "不得创建或使用 APPDATA 目录");
    assert!(!sentinel_local.exists(), "不得创建或使用 LOCALAPPDATA 目录");
    assert!(
        !app_dir.join("data").exists(),
        "控制命令不应创建便携数据目录"
    );

    let output = run_runba_with(&exe, &["toggle", "--profile", "manual-p24h"], &envs);
    assert_eq!(output.status.code(), Some(1));
    let stderr = String::from_utf8(output.stderr).expect("错误输出应为 UTF-8");
    assert!(stderr.contains("profile=manual-p24h"), "{stderr}");
    assert!(!sentinel_roaming.exists());
    assert!(!sentinel_local.exists());

    fs::write(&marker, b"not-empty").expect("写入非空便携标记");
    let output = run_runba_with(&exe, &["toggle"], &envs);
    assert_eq!(output.status.code(), Some(1));
    let stderr = String::from_utf8(output.stderr).expect("错误输出应为 UTF-8");
    assert!(stderr.contains("Runba.portable"), "{stderr}");
    assert!(stderr.contains("普通空文件"), "{stderr}");
    assert!(stderr.contains("恢复操作"), "{stderr}");
    assert!(!app_dir.join("data").exists());

    fs::remove_file(&marker).expect("移除标记文件");
    fs::create_dir(&marker).expect("用目录占用标记路径");
    let output = run_runba_with(&exe, &["toggle"], &envs);
    assert_eq!(output.status.code(), Some(1));
    let stderr = String::from_utf8(output.stderr).expect("错误输出应为 UTF-8");
    assert!(stderr.contains("普通空文件"), "{stderr}");
}

/// Windows 便携目录数据根被占用或不可写时，启动在平台初始化前失败并明确报告路径与恢复操作。
#[cfg(windows)]
#[test]
fn portable_start_reports_blocked_data_root_before_platform() {
    let dir = TestDir::new("cli-portable-start");
    let app_dir = dir.path().join("app");
    fs::create_dir_all(&app_dir).expect("创建模拟便携目录");
    let exe = place_runba_binary(&app_dir);
    fs::write(app_dir.join("Runba.portable"), b"").expect("写入空便携标记");
    fs::write(app_dir.join("data"), b"blocked").expect("用普通文件阻塞 portable data 目录");
    let sentinel_roaming = dir.path().join("sentinel-roaming");
    let sentinel_local = dir.path().join("sentinel-local");
    let envs = [
        ("APPDATA", sentinel_roaming.as_path()),
        ("LOCALAPPDATA", sentinel_local.as_path()),
    ];
    let output = run_runba_with(
        &exe,
        &[
            "start",
            "--hidden",
            "--profile",
            "p24h-portable-block",
            "--shortcut",
            "Ctrl+Alt+Shift+F8",
        ],
        &envs,
    );
    assert_eq!(output.status.code(), Some(1));
    let stderr = String::from_utf8(output.stderr).expect("错误输出应为 UTF-8");
    assert!(stderr.contains("便携数据目录"), "{stderr}");
    assert!(stderr.contains("恢复操作"), "{stderr}");
    assert!(stderr.contains("data"), "{stderr}");
    assert!(!sentinel_roaming.exists());
    assert!(!sentinel_local.exists());
}

/// 显式隔离根完全优先于便携标记与缺失标记提示：可达测试市场校验且绝不读取/创建便携数据。
#[cfg(windows)]
#[test]
fn isolated_root_ignores_portable_marker_and_missing_marker_data() {
    let dir = TestDir::new("cli-isolated-priority");
    let app_dir = dir.path().join("app");
    fs::create_dir_all(&app_dir).expect("创建模拟便携目录");
    let exe = place_runba_binary(&app_dir);
    let marker = app_dir.join("Runba.portable");
    fs::write(&marker, b"not-empty").expect("写入损坏便携标记");
    let isolated_root = dir.path().join("isolated-root");
    let invalid_market = dir.path().join("invalid-market");
    fs::create_dir_all(&invalid_market).expect("创建缺少布局的测试市场目录");
    let sentinel_roaming = dir.path().join("sentinel-roaming");
    let sentinel_local = dir.path().join("sentinel-local");
    let envs = [
        ("APPDATA", sentinel_roaming.as_path()),
        ("LOCALAPPDATA", sentinel_local.as_path()),
    ];
    let iso = isolated_root.to_string_lossy().into_owned();
    let market = invalid_market.to_string_lossy().into_owned();
    let args = [
        "start",
        "--hidden",
        "--profile",
        "p24h-isolated-priority",
        "--shortcut",
        "Ctrl+Alt+Shift+F8",
        "--isolated-root",
        iso.as_str(),
        "--test-market",
        market.as_str(),
    ];

    let output = run_runba_with(&exe, &args, &envs);
    assert_eq!(output.status.code(), Some(1));
    let stderr = String::from_utf8(output.stderr).expect("错误输出应为 UTF-8");
    assert!(stderr.contains("隔离测试市场"), "{stderr}");
    assert!(stderr.contains("snapshot-invalid"), "{stderr}");
    assert!(
        !stderr.contains("Runba.portable") && !stderr.contains("普通空文件"),
        "隔离根不应被损坏便携标记阻塞: {stderr}"
    );
    assert!(!sentinel_roaming.exists());
    assert!(!sentinel_local.exists());
    assert!(!isolated_root.exists(), "无效快照不得创建隔离根");
    assert!(!app_dir.join("data").exists(), "隔离启动不得触碰便携数据");

    fs::remove_file(&marker).expect("移除便携标记模拟误删");
    let existing_data = app_dir.join("data").join("runba-production").join("data");
    fs::create_dir_all(&existing_data).expect("创建已有便携数据目录");
    let data_sentinel = existing_data.join("runba.sqlite3");
    fs::write(&data_sentinel, b"keep-portable-data").expect("写入便携数据哨兵");
    let output = run_runba_with(&exe, &args, &envs);
    assert_eq!(output.status.code(), Some(1));
    let stderr = String::from_utf8(output.stderr).expect("错误输出应为 UTF-8");
    assert!(stderr.contains("隔离测试市场"), "{stderr}");
    assert!(stderr.contains("snapshot-invalid"), "{stderr}");
    assert!(
        !stderr.contains("Runba.portable") && !stderr.contains("缺少便携标记"),
        "隔离根应忽略缺标记的便携数据提示: {stderr}"
    );
    assert_eq!(fs::read(&data_sentinel).unwrap(), b"keep-portable-data");
    assert!(!sentinel_roaming.exists());
    assert!(!sentinel_local.exists());
    assert!(!isolated_root.exists());
}

/// 误删 Runba.portable 但同级已有便携数据时，启动与控制命令都必须失败关闭并提示恢复。
#[cfg(windows)]
#[test]
fn portable_missing_marker_with_existing_data_fails_closed() {
    let dir = TestDir::new("cli-missing-portable-marker");
    let app_dir = dir.path().join("app");
    fs::create_dir_all(&app_dir).expect("创建模拟便携目录");
    let exe = place_runba_binary(&app_dir);
    let existing_data = app_dir.join("data").join("runba-production").join("data");
    fs::create_dir_all(&existing_data).expect("创建已有便携数据目录");
    let data_sentinel = existing_data.join("runba.sqlite3");
    fs::write(&data_sentinel, b"keep-portable-data").expect("写入便携数据哨兵");
    let sentinel_roaming = dir.path().join("sentinel-roaming");
    let sentinel_local = dir.path().join("sentinel-local");
    let envs = [
        ("APPDATA", sentinel_roaming.as_path()),
        ("LOCALAPPDATA", sentinel_local.as_path()),
    ];

    let output = run_runba_with(
        &exe,
        &[
            "start",
            "--hidden",
            "--profile",
            "p24h-missing-marker",
            "--shortcut",
            "Ctrl+Alt+Shift+F8",
        ],
        &envs,
    );
    assert_eq!(output.status.code(), Some(1));
    let stderr = String::from_utf8(output.stderr).expect("错误输出应为 UTF-8");
    assert!(stderr.contains("Runba.portable"), "{stderr}");
    assert!(stderr.contains("便携数据"), "{stderr}");
    assert!(stderr.contains("恢复"), "{stderr}");
    assert!(!sentinel_roaming.exists(), "不得静默写入用户 APPDATA");
    assert!(!sentinel_local.exists(), "不得静默写入用户 LOCALAPPDATA");
    assert_eq!(fs::read(&data_sentinel).unwrap(), b"keep-portable-data");

    let output = run_runba_with(&exe, &["toggle"], &envs);
    assert_eq!(output.status.code(), Some(1));
    let stderr = String::from_utf8(output.stderr).expect("错误输出应为 UTF-8");
    assert!(stderr.contains("Runba.portable"), "{stderr}");
    assert!(stderr.contains("恢复"), "{stderr}");
    assert!(!sentinel_roaming.exists());
    assert!(!sentinel_local.exists());

    fs::write(app_dir.join("Runba.portable"), b"").expect("恢复空普通标记");
    let output = run_runba_with(&exe, &["toggle"], &envs);
    assert_eq!(output.status.code(), Some(1));
    let stderr = String::from_utf8(output.stderr).expect("错误输出应为 UTF-8");
    assert!(stderr.contains("profile=portable"), "{stderr}");
    assert!(!stderr.contains("缺少便携标记"), "{stderr}");
    assert!(!sentinel_roaming.exists());
    assert!(!sentinel_local.exists());
    assert_eq!(fs::read(&data_sentinel).unwrap(), b"keep-portable-data");
}

/// 便携数据根是目录联接时必须在启动平台前拒绝，且不能向联接目标或用户目录写入。
#[cfg(windows)]
#[test]
fn portable_rejects_reparse_junction_before_platform() {
    let dir = TestDir::new("cli-portable-junction");
    let app_dir = dir.path().join("app");
    fs::create_dir_all(&app_dir).expect("创建模拟便携目录");
    let exe = place_runba_binary(&app_dir);
    fs::write(app_dir.join("Runba.portable"), b"").expect("写入空便携标记");
    let outside = dir.path().join("outside-target");
    fs::create_dir_all(&outside).expect("创建联接目标哨兵目录");
    let outside_sentinel = outside.join("sentinel.txt");
    fs::write(&outside_sentinel, b"keep-outside").expect("写入联接目标哨兵");
    let data_parent = app_dir.join("data").join("runba-production");
    fs::create_dir_all(&data_parent).expect("创建便携数据父目录");
    let data_link = data_parent.join("data");
    create_test_junction(&data_link, &outside);
    let sentinel_roaming = dir.path().join("sentinel-roaming");
    let sentinel_local = dir.path().join("sentinel-local");
    let envs = [
        ("APPDATA", sentinel_roaming.as_path()),
        ("LOCALAPPDATA", sentinel_local.as_path()),
    ];
    let output = run_runba_with(
        &exe,
        &[
            "start",
            "--hidden",
            "--profile",
            "p24h-portable-junction",
            "--shortcut",
            "Ctrl+Alt+Shift+F8",
        ],
        &envs,
    );
    assert_eq!(output.status.code(), Some(1));
    let stderr = String::from_utf8(output.stderr).expect("错误输出应为 UTF-8");
    assert!(
        stderr.contains("重解析点") || stderr.contains("符号链接"),
        "{stderr}"
    );
    assert!(stderr.contains("便携"), "{stderr}");
    assert!(stderr.contains("恢复操作"), "{stderr}");
    assert_eq!(fs::read(&outside_sentinel).unwrap(), b"keep-outside");
    assert_eq!(
        fs::read_dir(&outside).expect("读取联接目标目录").count(),
        1,
        "拒绝联接前不得向目标写入"
    );
    assert!(!data_parent.join("config").exists());
    assert!(!sentinel_roaming.exists());
    assert!(!sentinel_local.exists());
    fs::remove_dir(&data_link).expect("清理测试目录联接");
}

/// `--smoke` 以退出码 0 输出结构化 JSON，所有检查均来自真实运行且重复退出幂等。
#[test]
fn smoke_emits_successful_structured_report() {
    let output = run_runba(&["--smoke"]);
    assert!(
        output.status.success(),
        "冒烟失败: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(output.stderr.is_empty());
    let report: Value = serde_json::from_slice(&output.stdout).expect("冒烟输出应为合法 JSON");
    assert_eq!(report["status"], "ok");
    assert_eq!(report["product"], "runba");
    assert_eq!(report["mode"], "headless-smoke");
    assert_eq!(report["dataScope"], "isolated-temp");
    assert_eq!(report["shutdown"]["alreadyStoppedOnRepeat"], true);
    assert_eq!(report["shutdown"]["workspaceRemoved"], true);
    assert_eq!(report["shutdown"]["callbackRejectedAfterShutdown"], true);
    assert_eq!(report["shutdown"]["submitRejectedAfterShutdown"], true);
    assert_eq!(
        report["shutdown"]["repeatCleanup"],
        Value::Array(Vec::new())
    );
    let checks = report["checks"].as_array().expect("checks 应为数组");
    assert!(!checks.is_empty());
    for check in checks {
        assert_eq!(check["passed"], true, "检查未通过: {check}");
    }
}
