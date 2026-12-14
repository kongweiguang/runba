// @author kongweiguang

use std::process::Command;

use serde_json::Value;

/// 启动真实产品二进制并返回输出；测试不依赖当前工作目录中的其他文件。
fn run_runba(args: &[&str]) -> std::process::Output {
    Command::new(env!("CARGO_BIN_EXE_runba"))
        .args(args)
        .output()
        .expect("应能启动 runba 二进制")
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

/// `--help` 列出 P04 入口且返回成功，避免无参数或误用无法发现能力。
#[test]
fn help_lists_p04_commands() {
    let output = run_runba(&["--help"]);
    assert!(output.status.success());
    let stdout = String::from_utf8(output.stdout).expect("帮助输出应为 UTF-8");
    for needle in ["--version", "--smoke", "--help"] {
        assert!(stdout.contains(needle), "帮助缺少 {needle}");
    }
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

/// 默认无参数路径执行真实启动和有序退出，不创建窗口也不读写用户数据目录。
#[test]
fn default_boot_exits_cleanly() {
    let output = run_runba(&[]);
    assert!(
        output.status.success(),
        "默认启动失败: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(output.stderr.is_empty());
    let stdout = String::from_utf8(output.stdout).expect("默认输出应为 UTF-8");
    assert!(stdout.contains("有序退出"));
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
