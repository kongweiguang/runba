// @author kongweiguang

//! 宿主桥二进制 NDJSON 协议回归：真实子进程预检/确认/错误/关闭、非法根拒绝与并发写互斥。

mod common;

use std::ffi::OsStr;

use common::{BridgeChild, TempRoot, nsh_package, run_bridge_expect_failure, write_package};
use runba_plugin_host::PluginHostEngine;
use serde_json::json;

/// 真实二进制经 NDJSON 完成预检、权限拒绝、正确回执与 shutdown，stdout 只含协议行。
#[test]
fn bridge_ndjson_roundtrip_errors_and_shutdown() {
    let temp = TempRoot::new("bridge-roundtrip");
    let root = temp.join("isolated");
    let plugin_id = "dev.runba.p14.bridge";
    let package_path = write_package(
        &temp,
        "bridge.runba",
        &nsh_package(plugin_id, "1.0.0", &["storage"], false),
    );
    let root_text = root.to_string_lossy().into_owned();
    let package_text = package_path.to_string_lossy().into_owned();

    let mut child = BridgeChild::spawn(&root);
    child.send_raw("{not valid json");
    let malformed = child.read_response();
    assert_eq!(malformed.id, "0");
    assert!(!malformed.ok);
    assert_eq!(
        malformed.error.as_ref().map(|error| error.code.as_str()),
        Some("invalid-json")
    );

    let preflight = child.request(&json!({
        "id": "p1",
        "action": "preflight",
        "packagePath": package_text
    }));
    assert_eq!(preflight.id, "p1");
    assert!(preflight.ok, "预检失败：{preflight:?}");
    let report = preflight.result.expect("预检结果");
    assert_eq!(report["manifest"]["id"], json!(plugin_id));
    let preflight_id = report["preflight_id"]
        .as_str()
        .expect("预检报告含 preflight_id")
        .to_owned();
    let required = report["required_approval"]
        .as_array()
        .expect("预检报告含 required_approval")
        .clone();

    let missing = child.request(&json!({
        "id": "c-missing",
        "action": "confirm",
        "preflightId": preflight_id
    }));
    assert!(!missing.ok);
    assert_eq!(
        missing.error.as_ref().map(|error| error.code.as_str()),
        Some("invalid-argument")
    );

    let denied = child.request(&json!({
        "id": "c-wrong",
        "action": "confirm",
        "preflightId": preflight_id,
        "approvedPermissions": ["storage", "window"]
    }));
    assert!(!denied.ok);
    assert_eq!(
        denied.error.as_ref().map(|error| error.code.as_str()),
        Some("permissions-not-approved")
    );

    let confirmed = child.request(&json!({
        "id": "c-ok",
        "action": "confirm",
        "preflightId": preflight_id,
        "approvedPermissions": required
    }));
    assert_eq!(confirmed.id, "c-ok");
    assert!(confirmed.ok, "确认失败：{confirmed:?}");
    let receipt = confirmed.result.expect("安装回执");
    assert_eq!(receipt["plugin_id"], json!(plugin_id));
    assert_eq!(receipt["version"], json!("1.0.0"));
    assert_eq!(receipt["state"], json!("active"));
    assert_eq!(receipt["health_checked"], json!(true));
    for key in ["install_dir", "data_dir"] {
        let path = receipt[key].as_str().expect("回执路径为字符串");
        assert!(
            path.starts_with(&root_text),
            "回执 {key} 必须位于隔离根内：{path}"
        );
    }

    let unknown = child.request(&json!({ "id": "x1", "action": "unknown" }));
    assert_eq!(unknown.id, "x1");
    assert!(!unknown.ok);
    assert_eq!(
        unknown.error.as_ref().map(|error| error.code.as_str()),
        Some("invalid-action")
    );

    let shutdown = child.request(&json!({ "id": "s1", "action": "shutdown" }));
    assert_eq!(shutdown.id, "s1");
    assert!(shutdown.ok);
    assert_eq!(
        shutdown
            .result
            .as_ref()
            .and_then(|value| value.get("stopped"))
            .and_then(|value| value.as_bool()),
        Some(true)
    );
    let (code, stderr) = child.finish();
    assert_eq!(code, 0, "正常 shutdown 应退出 0：{stderr}");
    assert!(!stderr.contains("cleanup:"), "清理不应报告失败：{stderr}");

    let reopened = PluginHostEngine::open_isolated(&root).expect("关闭后隔离根可重新打开");
    assert_eq!(
        reopened
            .manager()
            .get_plugin(plugin_id)
            .expect("读取已安装插件")
            .summary
            .version,
        "1.0.0"
    );
    reopened.shutdown();
}

/// 非临时根/缺失参数退出 2，并发第二个桥立即失败，EOF 关闭也会释放锁并清理。
#[test]
fn bridge_rejects_invalid_root_and_concurrent_writer() {
    let outside = std::env::temp_dir()
        .parent()
        .expect("系统临时目录应有父目录")
        .join("runba-p14h-bridge-outside");
    let (code, stderr) = run_bridge_expect_failure(&[
        OsStr::new("plugin-bridge"),
        OsStr::new("--isolated-root"),
        outside.as_os_str(),
    ]);
    assert_eq!(code, 2);
    assert!(stderr.contains("invalid-isolated-root"), "stderr={stderr}");
    assert!(!outside.exists(), "被拒绝的根不得被创建");

    let (code, stderr) = run_bridge_expect_failure(&[OsStr::new("plugin-bridge")]);
    assert_eq!(code, 2);
    assert!(stderr.contains("invalid-isolated-root"), "stderr={stderr}");

    let temp = TempRoot::new("bridge-lock");
    let root = temp.join("isolated");
    let package_path = write_package(
        &temp,
        "lock.runba",
        &nsh_package("dev.runba.p14.lock", "1.0.0", &[], false),
    );
    let mut first = BridgeChild::spawn(&root);
    let preflight = first.request(&json!({
        "id": "1",
        "action": "preflight",
        "packagePath": package_path.to_string_lossy()
    }));
    assert!(preflight.ok, "首个桥预检失败：{preflight:?}");

    let (second_code, second_stderr) = run_bridge_expect_failure(&[
        OsStr::new("plugin-bridge"),
        OsStr::new("--isolated-root"),
        root.as_os_str(),
    ]);
    assert_eq!(second_code, 2, "并发桥必须启动失败");
    assert!(
        second_stderr.contains("isolated-root-busy"),
        "并发桥 stderr={second_stderr}"
    );

    let shutdown = first.request(&json!({ "id": "2", "action": "shutdown" }));
    assert!(shutdown.ok);
    let (first_code, first_stderr) = first.finish();
    assert_eq!(first_code, 0, "首个桥退出失败：{first_stderr}");

    // 第一个桥退出释放排他锁后，同一根可以重新打开；EOF 也走同样清理路径。
    let eof_root = temp.join("eof-isolated");
    let mut eof_child = BridgeChild::spawn(&eof_root);
    let status = eof_child.close_and_wait();
    assert!(status.success(), "EOF 关闭应正常退出：{status}");
    let reopened = PluginHostEngine::open_isolated(&eof_root).expect("EOF 后锁已释放");
    let cleanup = reopened.shutdown();
    assert!(cleanup.is_clean(), "退出清理失败：{cleanup:?}");
}
