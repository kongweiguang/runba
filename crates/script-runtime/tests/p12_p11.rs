// @author kongweiguang

//! P11 真实插件事务与 P12 脚本运行时的接线回归：健康检查失败返回 ActivationFailed，
//! 禁用触发 stop_instance 杀死工作进程，旧代次被拒绝，重新启用后新代次重建并执行。

mod common;

use std::fs;
use std::io::{Cursor, Write};
use std::path::PathBuf;
use std::sync::Arc;

use common::{
    FakeHost, Sandbox, assert_ok_output, make_request, output_text, test_runtime, text_context,
};
use runba_application::CancelToken;
use runba_infrastructure::{StorageEnvironment, StoragePaths};
use runba_plugin_manager::PluginState;
use runba_plugin_manager::{
    InstallApproval, ManagerConfig, ManagerErrorKind, PackageSource, PluginLifecycle, PluginManager,
};
use serde_json::json;
use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, ZipWriter};

/// 生成最小合法 script `.runba` ZIP 包，包含清单与真实 external JS 入口。
fn build_script_package(id: &str, version: &str, source: &str) -> Vec<u8> {
    let manifest = json!({
        "schemaVersion": 1,
        "id": id,
        "name": "P12 接线脚本",
        "version": version,
        "description": "用于 P11 健康检查与停止回调接线验证",
        "author": "Runba Test",
        "license": "MIT",
        "apiVersion": 1,
        "minHostVersion": "1.0.0",
        "platforms": ["windows", "macos", "linux"],
        "runtime": "script",
        "entry": "dist/main.js",
        "commands": [
            {
                "id": "run",
                "title": "运行",
                "accepts": ["text"],
                "mode": "instant"
            }
        ],
        "permissions": []
    });
    let manifest_bytes = serde_json::to_vec(&manifest).expect("序列化清单");
    let mut writer = ZipWriter::new(Cursor::new(Vec::new()));
    let options = SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);
    writer.start_file("plugin.json", options).expect("写入清单");
    writer.write_all(&manifest_bytes).expect("写入清单内容");
    writer
        .start_file("dist/main.js", options)
        .expect("写入入口");
    writer.write_all(source.as_bytes()).expect("写入入口内容");
    writer.start_file("README.md", options).expect("写入说明");
    writer.write_all(b"# P12 integration\n").expect("写入说明");
    writer.finish().expect("完成 ZIP").into_inner()
}

/// 写入测试包文件并返回绝对路径。
fn write_package(sandbox: &Sandbox, name: &str, bytes: &[u8]) -> PathBuf {
    let path = sandbox.root().join(name);
    fs::write(&path, bytes).expect("写入测试包");
    path
}

/// 验证完整 P11 安装→执行→禁用停止→stale 拒绝→启用换代重建，以及健康失败回滚接线。
#[test]
fn p11_install_health_stop_and_reenable_use_script_runtime() {
    let sandbox = Sandbox::new("p12-p11");
    let paths = StoragePaths::under_root(StorageEnvironment::Test, sandbox.root())
        .expect("构造隔离存储路径");
    let runtime = test_runtime(5000);
    let lifecycle: Arc<dyn PluginLifecycle> = Arc::new(runtime.clone());
    let manager =
        PluginManager::open(paths, ManagerConfig::default(), lifecycle).expect("打开插件管理器");

    let package = build_script_package(
        "com.example.p12",
        "1.0.0",
        r#"
let count = 0;
globalThis.runbaMain = function (request) {
  count += 1;
  return { kind: "text", text: "hello:" + request.context.text + ":" + count };
};
"#,
    );
    let package_path = write_package(&sandbox, "p12-1.0.0.runba", &package);
    let report = manager
        .preflight(PackageSource::local(&package_path))
        .expect("预检通过");
    let receipt = manager
        .confirm_install(
            &report.preflight_id,
            &InstallApproval::all(&report.manifest),
        )
        .expect("健康检查通过后安装成功");
    assert_eq!(receipt.plugin_id, "com.example.p12");
    assert_eq!(receipt.version, "1.0.0");
    assert_eq!(receipt.state, PluginState::Active);
    assert!(receipt.health_checked);
    assert_eq!(
        runtime.worker_pid("com.example.p12"),
        None,
        "健康探测器不应泄漏常驻进程"
    );

    let descriptor = manager
        .resolve_plugin_runtime("com.example.p12")
        .expect("获取运行时描述符");
    let epoch = descriptor.authorization.epoch;
    assert!(epoch >= 1);
    let host = FakeHost::default();
    let first_request = make_request(
        &descriptor.manifest,
        "run",
        text_context("world"),
        epoch,
        None,
    );
    let first = runtime
        .execute(&descriptor, &first_request, &host, &CancelToken::new())
        .expect("安装后执行成功");
    assert_eq!(
        output_text(&assert_ok_output(&first_request, &first.response)),
        "hello:world:1"
    );
    let pid_before = runtime.worker_pid("com.example.p12").expect("工作进程常驻");

    let disabled = manager
        .disable_plugin("com.example.p12")
        .expect("禁用触发 stop_instance");
    assert_eq!(disabled.state, PluginState::Disabled);
    assert_eq!(
        runtime.worker_pid("com.example.p12"),
        None,
        "禁用必须杀死工作进程"
    );
    let stale = runtime
        .execute(&descriptor, &first_request, &host, &CancelToken::new())
        .expect_err("禁用后的旧描述符必须被拒绝");
    assert_eq!(stale.code(), "stale-generation");

    let enabled = manager
        .enable_plugin("com.example.p12")
        .expect("启用触发新代次健康检查");
    assert_eq!(enabled.state, PluginState::Active);
    let new_descriptor = manager
        .resolve_plugin_runtime("com.example.p12")
        .expect("新描述符");
    assert!(
        new_descriptor.authorization.epoch > epoch,
        "启用必须推进授权代次"
    );
    let new_request = make_request(
        &new_descriptor.manifest,
        "run",
        text_context("again"),
        new_descriptor.authorization.epoch,
        None,
    );
    let second = runtime
        .execute(&new_descriptor, &new_request, &host, &CancelToken::new())
        .expect("启用后新代次执行成功");
    assert_eq!(
        output_text(&assert_ok_output(&new_request, &second.response)),
        "hello:again:1",
        "新代次使用新进程，全局计数重置"
    );
    let pid_after = runtime.worker_pid("com.example.p12").expect("新工作进程");
    assert_ne!(pid_before, pid_after);
    manager.stop_all(runba_plugin_manager::StopReason::HostShutdown);
    assert_eq!(runtime.worker_pid("com.example.p12"), None);

    // 健康检查失败必须走 P11 ActivationFailed：全新安装保留 Failed 修复入口，且无残留进程。
    let broken = build_script_package(
        "com.example.p12broken",
        "1.0.0",
        "globalThis.runbaMain = function ( {",
    );
    let broken_path = write_package(&sandbox, "p12-broken-1.0.0.runba", &broken);
    let report = manager
        .preflight(PackageSource::local(&broken_path))
        .expect("坏脚本包结构预检仍通过");
    let error = manager
        .confirm_install(
            &report.preflight_id,
            &InstallApproval::all(&report.manifest),
        )
        .expect_err("健康检查失败必须拒绝激活");
    assert_eq!(error.kind(), ManagerErrorKind::ActivationFailed);
    let details = manager
        .get_plugin("com.example.p12broken")
        .expect("失败安装保留修复入口");
    assert_eq!(details.summary.state, PluginState::Failed);
    assert!(details.summary.last_failure.is_some());
    assert_eq!(runtime.worker_pid("com.example.p12broken"), None);
}

/// 验证真实 P11 手动 stop_plugin 后仍有 Active 状态，但 P11 分配新单调代次，
/// 运行时可重新执行新描述符，同时旧描述符永久被撤销表拒绝。
#[test]
fn p11_manual_stop_plugin_allows_new_epoch_and_rejects_old_descriptor() {
    let sandbox = Sandbox::new("p12-p11-stop-plugin");
    let paths = StoragePaths::under_root(StorageEnvironment::Test, sandbox.root())
        .expect("构造隔离存储路径");
    let runtime = test_runtime(5000);
    let lifecycle: Arc<dyn PluginLifecycle> = Arc::new(runtime.clone());
    let manager =
        PluginManager::open(paths, ManagerConfig::default(), lifecycle).expect("打开插件管理器");
    let package = build_script_package(
        "com.example.p12stop",
        "1.0.0",
        r#"
globalThis.runbaMain = function (request) {
  return { kind: "text", text: "stop:" + request.context.text };
};
"#,
    );
    let package_path = write_package(&sandbox, "p12-stop-1.0.0.runba", &package);
    let report = manager
        .preflight(PackageSource::local(&package_path))
        .expect("预检通过");
    manager
        .confirm_install(
            &report.preflight_id,
            &InstallApproval::all(&report.manifest),
        )
        .expect("安装通过");
    let descriptor_old = manager
        .resolve_plugin_runtime("com.example.p12stop")
        .expect("旧描述符");
    let old_epoch = descriptor_old.authorization.epoch;
    let host = FakeHost::default();
    let old_request = make_request(
        &descriptor_old.manifest,
        "run",
        text_context("first"),
        old_epoch,
        None,
    );
    let first = runtime
        .execute(&descriptor_old, &old_request, &host, &CancelToken::new())
        .expect("安装后执行");
    assert_eq!(
        output_text(&assert_ok_output(&old_request, &first.response)),
        "stop:first"
    );
    let pid_before = runtime
        .worker_pid("com.example.p12stop")
        .expect("存在工作进程");

    assert!(
        manager
            .stop_plugin(
                "com.example.p12stop",
                runba_plugin_manager::StopReason::Manual
            )
            .expect("手动停止成功")
    );
    assert_eq!(runtime.worker_pid("com.example.p12stop"), None);
    let descriptor_new = manager
        .resolve_plugin_runtime("com.example.p12stop")
        .expect("手动停止不改变 Active 状态");
    assert!(
        descriptor_new.authorization.epoch > old_epoch,
        "P11 手动停止必须分配更高的单调 epoch"
    );

    let stale = runtime
        .execute(&descriptor_old, &old_request, &host, &CancelToken::new())
        .expect_err("旧描述符必须被永久拒绝");
    assert_eq!(stale.code(), "stale-generation");

    let new_request = make_request(
        &descriptor_new.manifest,
        "run",
        text_context("second"),
        descriptor_new.authorization.epoch,
        None,
    );
    let second = runtime
        .execute(&descriptor_new, &new_request, &host, &CancelToken::new())
        .expect("新描述符可重新执行");
    assert_eq!(
        output_text(&assert_ok_output(&new_request, &second.response)),
        "stop:second"
    );
    let pid_after = runtime
        .worker_pid("com.example.p12stop")
        .expect("新工作进程");
    assert_ne!(pid_before, pid_after);
    // 新代次执行后旧描述符仍然被拒绝，不能因后续激活而复活。
    let stale_again = runtime
        .execute(&descriptor_old, &old_request, &host, &CancelToken::new())
        .expect_err("旧描述符永久拒绝");
    assert_eq!(stale_again.code(), "stale-generation");
}

/// 验证真实 P11 卸载同 ID 重装：新描述符使用严格更高代次可执行，旧描述符永久拒绝。
#[test]
fn p11_uninstall_reinstall_new_descriptor_works_and_old_forever_rejected() {
    let sandbox = Sandbox::new("p12-p11-reinstall");
    let paths = StoragePaths::under_root(StorageEnvironment::Test, sandbox.root())
        .expect("构造隔离存储路径");
    let runtime = test_runtime(5000);
    let lifecycle: Arc<dyn PluginLifecycle> = Arc::new(runtime.clone());
    let manager =
        PluginManager::open(paths, ManagerConfig::default(), lifecycle).expect("打开插件管理器");
    let package = build_script_package(
        "com.example.p12reinstall",
        "1.0.0",
        r#"
globalThis.runbaMain = function (request) {
  return { kind: "text", text: "reinstall:" + request.context.text };
};
"#,
    );
    let package_path = write_package(&sandbox, "p12-reinstall-1.0.0.runba", &package);
    let report = manager
        .preflight(PackageSource::local(&package_path))
        .expect("首次预检");
    manager
        .confirm_install(
            &report.preflight_id,
            &InstallApproval::all(&report.manifest),
        )
        .expect("首次安装");
    let descriptor_first = manager
        .resolve_plugin_runtime("com.example.p12reinstall")
        .expect("首次描述符");
    let epoch_first = descriptor_first.authorization.epoch;
    let host = FakeHost::default();
    let first_request = make_request(
        &descriptor_first.manifest,
        "run",
        text_context("one"),
        epoch_first,
        None,
    );
    let first = runtime
        .execute(
            &descriptor_first,
            &first_request,
            &host,
            &CancelToken::new(),
        )
        .expect("首次执行");
    assert_eq!(
        output_text(&assert_ok_output(&first_request, &first.response)),
        "reinstall:one"
    );
    let pid_first = runtime
        .worker_pid("com.example.p12reinstall")
        .expect("首次工作进程");
    let data_dir = manager
        .ensure_plugin_data_dir("com.example.p12reinstall")
        .expect("准备隔离数据目录");
    fs::write(data_dir.join("state.txt"), b"keep").expect("写入隔离占位数据");

    let uninstall = manager
        .uninstall_plugin("com.example.p12reinstall")
        .expect("卸载成功");
    assert!(uninstall.data_retained);
    assert_eq!(runtime.worker_pid("com.example.p12reinstall"), None);
    let stale_after_uninstall = runtime
        .execute(
            &descriptor_first,
            &first_request,
            &host,
            &CancelToken::new(),
        )
        .expect_err("卸载后旧描述符失效");
    assert_eq!(stale_after_uninstall.code(), "stale-generation");

    let report_reinstall = manager
        .preflight(PackageSource::local(&package_path))
        .expect("重装预检");
    let receipt_reinstall = manager
        .confirm_install(
            &report_reinstall.preflight_id,
            &InstallApproval::all(&report_reinstall.manifest),
        )
        .expect("同 ID 重装健康检查通过");
    assert_eq!(receipt_reinstall.state, PluginState::Active);
    assert_eq!(
        fs::read(data_dir.join("state.txt")).expect("重装保留隔离数据"),
        b"keep"
    );
    let descriptor_second = manager
        .resolve_plugin_runtime("com.example.p12reinstall")
        .expect("重装描述符");
    assert!(
        descriptor_second.authorization.epoch > epoch_first,
        "重装必须继续使用更高单调 epoch"
    );
    let second_request = make_request(
        &descriptor_second.manifest,
        "run",
        text_context("two"),
        descriptor_second.authorization.epoch,
        None,
    );
    let second = runtime
        .execute(
            &descriptor_second,
            &second_request,
            &host,
            &CancelToken::new(),
        )
        .expect("重装后新描述符可执行");
    assert_eq!(
        output_text(&assert_ok_output(&second_request, &second.response)),
        "reinstall:two"
    );
    let pid_second = runtime
        .worker_pid("com.example.p12reinstall")
        .expect("重装工作进程");
    assert_ne!(pid_first, pid_second);
    let old_still_stale = runtime
        .execute(
            &descriptor_first,
            &first_request,
            &host,
            &CancelToken::new(),
        )
        .expect_err("重装后旧描述符仍永久拒绝");
    assert_eq!(old_still_stale.code(), "stale-generation");

    // 再次卸载重装仍递增代次，且上一轮新描述符也不得复活。
    manager
        .uninstall_plugin("com.example.p12reinstall")
        .expect("再次卸载");
    let report_third = manager
        .preflight(PackageSource::local(&package_path))
        .expect("再次重装预检");
    manager
        .confirm_install(
            &report_third.preflight_id,
            &InstallApproval::all(&report_third.manifest),
        )
        .expect("再次安装");
    let descriptor_third = manager
        .resolve_plugin_runtime("com.example.p12reinstall")
        .expect("第三描述符");
    assert!(descriptor_third.authorization.epoch > descriptor_second.authorization.epoch);
    let third_request = make_request(
        &descriptor_third.manifest,
        "run",
        text_context("three"),
        descriptor_third.authorization.epoch,
        None,
    );
    let third = runtime
        .execute(
            &descriptor_third,
            &third_request,
            &host,
            &CancelToken::new(),
        )
        .expect("第三描述符可执行");
    assert_eq!(
        output_text(&assert_ok_output(&third_request, &third.response)),
        "reinstall:three"
    );
    for (descriptor, request) in [
        (&descriptor_first, &first_request),
        (&descriptor_second, &second_request),
    ] {
        let error = runtime
            .execute(descriptor, request, &host, &CancelToken::new())
            .expect_err("历史描述符永久拒绝");
        assert_eq!(error.code(), "stale-generation");
    }
}

/// 验证健康检查失败的描述符代次即使 P11 后续 stop_instance 也保持撤销，不能绕过执行。
#[test]
fn health_failure_stop_activation_failed_keeps_generation_revoked() {
    let sandbox = Sandbox::new("p12-activation-failed");
    let runtime = test_runtime(1000);
    // 手工构造描述符：语法错误入口 + epoch=7，先由健康检查失败，再显式发送 ActivationFailed 停止。
    let manifest_bytes = serde_json::to_vec(&json!({
        "schemaVersion": 1,
        "id": "com.example.failed",
        "name": "失败激活测试",
        "version": "1.0.0",
        "description": "验证 ActivationFailed 停止路径",
        "author": "Runba Test",
        "license": "MIT",
        "apiVersion": 1,
        "minHostVersion": "1.0.0",
        "platforms": ["windows", "macos", "linux"],
        "runtime": "script",
        "entry": "dist/main.js",
        "commands": [
            { "id": "run", "title": "运行", "accepts": ["text"], "mode": "instant" }
        ],
        "permissions": []
    }))
    .expect("序列化清单");
    let manifest = runba_contracts::decode_manifest(&manifest_bytes).expect("清单合法");
    sandbox.write_script("main.js", "this is not valid js !!!");
    let descriptor = common::make_descriptor(sandbox.root(), manifest.clone(), &[], 7);
    let health = runtime
        .check_health(&descriptor)
        .expect_err("语法错误导致健康失败");
    assert!(!health.message().is_empty());
    runtime
        .stop_instance(
            "com.example.failed",
            runba_plugin_manager::StopReason::ActivationFailed,
        )
        .expect("ActivationFailed 停止幂等成功");
    assert_eq!(runtime.worker_pid("com.example.failed"), None);
    let host = FakeHost::default();
    let request = make_request(&manifest, "run", text_context("x"), 7, None);
    let error = runtime
        .execute(&descriptor, &request, &host, &CancelToken::new())
        .expect_err("健康失败代次必须保持撤销");
    assert_eq!(error.code(), "stale-generation");
}
