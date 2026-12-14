// @author kongweiguang

//! P14 宿主引擎真实集成回归：隔离根与排他锁、P11 预检确认、首次健康/失败回滚、
//! P12/P13 组合生命周期与 action/script/nsh/instantEntry 授权代次路由。

mod common;

use std::fs;
use std::path::Path;

use common::{
    TempRoot, action_package, nsh_package, script_package, worker_available, write_package,
};
use runba_application::CancelToken;
use runba_contracts::{ResponseStatus, Runtime};
use runba_infrastructure::{StorageEnvironment, StoragePaths};
use runba_nsh_runtime::NshLaunch;
use runba_plugin_host::{
    CommandRequest, PluginHostConfig, PluginHostEngine, RoutedCommand, build_v1_request,
    validate_isolated_root,
};
use runba_plugin_manager::{PluginState, SourceKind, StopReason};
use runba_script_runtime::DenyHostCalls;
use serde_json::{Value, json};

/// 隔离根只接受系统临时目录内的子目录，并拒绝第二个并发打开的引擎。
#[test]
fn isolated_root_rejects_non_temp_and_concurrent_open() {
    let relative = Path::new("relative-root");
    assert_eq!(
        validate_isolated_root(relative)
            .expect_err("相对路径必须拒绝")
            .code(),
        "invalid-isolated-root"
    );

    let parent = std::env::temp_dir()
        .parent()
        .expect("系统临时目录应有父目录")
        .to_path_buf();
    let outside = parent.join("runba-p14h-non-temp-outside");
    assert_eq!(
        validate_isolated_root(&outside)
            .expect_err("非临时路径必须拒绝")
            .code(),
        "invalid-isolated-root"
    );
    assert!(!outside.exists(), "拒绝路径时不得创建目录");

    let temp_itself = std::env::temp_dir();
    assert_eq!(
        validate_isolated_root(&temp_itself)
            .expect_err("临时目录根本身必须拒绝")
            .code(),
        "invalid-isolated-root"
    );

    let temp = TempRoot::new("root-lock");
    let file = temp.join("occupied.txt");
    fs::write(&file, b"occupied").expect("创建普通文件");
    assert_eq!(
        validate_isolated_root(&file)
            .expect_err("普通文件路径必须拒绝")
            .code(),
        "invalid-isolated-root"
    );
    let dotted = temp.path().join("sub").join("..").join("sub");
    assert_eq!(
        validate_isolated_root(&dotted)
            .expect_err("含 .. 的路径必须拒绝")
            .code(),
        "invalid-isolated-root"
    );

    let root = temp.join("isolated");
    let engine = PluginHostEngine::open_isolated(&root).expect("打开隔离根");
    assert_eq!(engine.root(), root.as_path());
    assert!(engine.lock_path().starts_with(&root));
    assert!(engine.lock_path().is_file());

    let busy = PluginHostEngine::open_isolated(&root)
        .err()
        .expect("同一隔离根第二个引擎必须被拒绝");
    assert_eq!(busy.code(), "isolated-root-busy");
    drop(engine);

    let reopened = PluginHostEngine::open_isolated(&root).expect("前一个引擎释放后可重新打开");
    assert_eq!(reopened.storage_paths().environment().as_str(), "test");
    let cleanup = reopened.shutdown();
    assert!(cleanup.is_clean(), "清理不应有失败：{cleanup:?}");
}

/// 桌面组合根可用显式 P06 存储路径复用同一引擎，同样拒绝并发写入并正常关闭。
#[test]
fn desktop_engine_accepts_explicit_storage_paths() {
    let temp = TempRoot::new("desktop-paths");
    let paths = StoragePaths::under_root(StorageEnvironment::Test, temp.path())
        .expect("构造 P06 测试存储路径");
    let engine =
        PluginHostEngine::open_with_storage_paths(paths.clone(), PluginHostConfig::default())
            .expect("桌面存储路径打开引擎");
    assert_eq!(engine.storage_paths(), &paths);
    assert_eq!(engine.root(), paths.data_dir());
    assert!(engine.lock_path().starts_with(paths.data_dir()));
    let busy =
        PluginHostEngine::open_with_storage_paths(paths.clone(), PluginHostConfig::default())
            .err()
            .expect("同一存储数据目录第二个引擎必须被拒绝");
    assert_eq!(busy.code(), "isolated-root-busy");
    let cleanup = engine.shutdown();
    assert!(cleanup.is_clean(), "退出清理失败：{cleanup:?}");
    drop(engine);
    let reopened = PluginHostEngine::open_with_storage_paths(paths, PluginHostConfig::default())
        .expect("释放锁后可重新打开");
    reopened.shutdown();
}

/// 真实 P11 预检与显式确认：权限必须完整一致，回执与安装位置位于隔离根并跨重开持久化。
#[test]
fn preflight_confirm_requires_exact_permissions_and_persists() {
    let temp = TempRoot::new("preflight-confirm");
    let root = temp.join("isolated");
    let engine = PluginHostEngine::open_isolated(&root).expect("打开隔离引擎");
    let plugin_id = "dev.runba.p14.confirm";
    let package_path = write_package(
        &temp,
        "confirm.runba",
        &nsh_package(plugin_id, "1.0.0", &["storage", "clipboard.write"], false),
    );

    let report = engine.preflight(&package_path).expect("预检通过");
    assert_eq!(report.manifest.id.as_str(), plugin_id);
    assert_eq!(report.source.kind, SourceKind::Local);
    assert!(!report.source.official);
    let mut required = report.required_approval.clone();
    required.sort();
    assert_eq!(
        required,
        vec!["clipboard.write".to_owned(), "storage".to_owned()]
    );
    assert_eq!(report.permissions.len(), 2);

    for bad in [
        Vec::new(),
        vec!["storage".to_owned()],
        vec![
            "storage".to_owned(),
            "clipboard.write".to_owned(),
            "window".to_owned(),
        ],
        vec!["storage".to_owned(), "storage".to_owned()],
    ] {
        let error = engine
            .confirm(&report.preflight_id, bad)
            .expect_err("权限集合不完全一致必须拒绝");
        assert_eq!(error.code(), "permissions-not-approved");
    }

    let receipt = engine
        .confirm(&report.preflight_id, report.required_approval.clone())
        .expect("完整权限确认安装成功");
    assert_eq!(receipt.plugin_id, plugin_id);
    assert_eq!(receipt.version, "1.0.0");
    assert_eq!(receipt.state, PluginState::Active);
    assert!(receipt.health_checked);
    assert!(receipt.install_dir.starts_with(&root));
    assert!(receipt.data_dir.starts_with(&root));
    assert!(receipt.install_dir.join("plugin.json").is_file());

    let repeated = engine
        .confirm(&report.preflight_id, report.required_approval.clone())
        .expect_err("预检令牌一次性使用");
    assert_eq!(repeated.code(), "preflight-not-found");

    // 预检后替换包文件必须返回 preflight-stale，不能复用旧令牌确认。
    let stale_path = write_package(
        &temp,
        "stale.runba",
        &nsh_package("dev.runba.p14.stale", "1.0.0", &[], false),
    );
    let stale_report = engine.preflight(&stale_path).expect("预检待替换包");
    fs::write(&stale_path, b"tampered package bytes").expect("篡改测试包");
    let stale_error = engine
        .confirm(&stale_report.preflight_id, stale_report.required_approval)
        .expect_err("包变化后确认必须拒绝");
    assert_eq!(stale_error.code(), "preflight-stale");

    let cleanup = engine.shutdown();
    assert!(cleanup.is_clean(), "关闭清理失败：{cleanup:?}");
    drop(engine);

    let reopened = PluginHostEngine::open_isolated(&root).expect("重新打开隔离引擎");
    let details = reopened
        .manager()
        .get_plugin(plugin_id)
        .expect("读取持久化插件记录");
    assert_eq!(details.summary.version, "1.0.0");
    assert_eq!(details.summary.state, PluginState::Active);
    reopened.shutdown();
}

/// 脚本首次健康失败回滚旧版本与旧数据入口，旧描述符代次被撤销，新代次可继续执行。
#[test]
fn script_health_failure_rolls_back_and_revokes_old_epoch() {
    if !worker_available("script_health_failure_rolls_back_and_revokes_old_epoch") {
        return;
    }
    let temp = TempRoot::new("script-rollback");
    let root = temp.join("isolated");
    let engine = PluginHostEngine::open_isolated(&root).expect("打开隔离引擎");
    let plugin_id = "dev.runba.p14.script";
    let v1_source = r#"globalThis.runbaMain = function (request) {
  return { kind: "text", text: "v1:" + request.context.text };
};"#;
    let v1_path = write_package(
        &temp,
        "script-v1.runba",
        &script_package(plugin_id, "1.0.0", v1_source),
    );
    let report = engine.preflight(&v1_path).expect("预检 v1");
    let receipt = engine
        .confirm(&report.preflight_id, report.required_approval)
        .expect("安装 v1");
    assert!(receipt.health_checked);
    assert_eq!(
        engine.script_runtime().worker_count(),
        0,
        "健康探测进程必须已回收"
    );

    let host = DenyHostCalls;
    let cancel = CancelToken::new();
    let outcome = match engine
        .route_command(
            &CommandRequest::text(plugin_id, "run", "hi"),
            &host,
            &cancel,
        )
        .expect("执行 v1")
    {
        RoutedCommand::Script { outcome, .. } => outcome,
        other => panic!("script 命令不应路由到 NSH：{other:?}"),
    };
    assert_eq!(outcome.response.status, ResponseStatus::Ok);
    assert_eq!(
        outcome
            .response
            .output
            .as_ref()
            .and_then(|output| output.text.as_deref()),
        Some("v1:hi")
    );

    let old_descriptor = engine.resolve_descriptor(plugin_id).expect("旧描述符");
    let old_epoch = old_descriptor.authorization.epoch;
    let v2_path = write_package(
        &temp,
        "script-v2-bad.runba",
        &script_package(plugin_id, "2.0.0", "globalThis.runbaMain = function ( {"),
    );
    let bad_report = engine.preflight(&v2_path).expect("预检坏 v2");
    let error = engine
        .confirm(&bad_report.preflight_id, bad_report.required_approval)
        .expect_err("坏 v2 健康失败必须回滚");
    assert_eq!(error.code(), "activation-failed");
    assert_eq!(error.plugin_id(), Some(plugin_id));
    assert_eq!(error.restored_version(), Some("1.0.0"));
    assert_eq!(
        engine.script_runtime().worker_count(),
        0,
        "失败实例必须停止且无残留工作进程"
    );

    let details = engine
        .manager()
        .get_plugin(plugin_id)
        .expect("读取回滚后插件");
    assert_eq!(details.summary.version, "1.0.0");
    assert_eq!(details.summary.state, PluginState::Active);

    let old_request = build_v1_request(
        &old_descriptor,
        &CommandRequest::text(plugin_id, "run", "old"),
    )
    .expect("构造旧代次请求");
    let stale = engine
        .script_runtime()
        .execute(&old_descriptor, &old_request, &host, &cancel)
        .expect_err("旧描述符必须永久失效");
    assert_eq!(stale.code(), "stale-generation");

    let outcome = match engine
        .route_command(
            &CommandRequest::text(plugin_id, "run", "again"),
            &host,
            &cancel,
        )
        .expect("回滚后新代次继续执行")
    {
        RoutedCommand::Script { outcome, .. } => outcome,
        other => panic!("script 命令不应路由到 NSH：{other:?}"),
    };
    assert_eq!(
        outcome
            .response
            .output
            .as_ref()
            .and_then(|output| output.text.as_deref()),
        Some("v1:again")
    );
    let new_epoch = engine
        .resolve_descriptor(plugin_id)
        .expect("新描述符")
        .authorization
        .epoch;
    assert!(new_epoch > old_epoch, "回滚后授权代次必须严格递增");

    // 全新安装坏包保留 Failed 修复入口且不返回 restored_version。
    let fresh_id = "dev.runba.p14.badfresh";
    let fresh_path = write_package(
        &temp,
        "fresh-bad.runba",
        &script_package(fresh_id, "1.0.0", "globalThis.runbaMain = function ( {"),
    );
    let fresh_report = engine.preflight(&fresh_path).expect("预检全新坏包");
    let fresh_error = engine
        .confirm(&fresh_report.preflight_id, fresh_report.required_approval)
        .expect_err("全新坏包必须失败");
    assert_eq!(fresh_error.code(), "activation-failed");
    assert_eq!(fresh_error.restored_version(), None);
    let failed = engine
        .manager()
        .get_plugin(fresh_id)
        .expect("Failed 记录保留");
    assert_eq!(failed.summary.state, PluginState::Failed);
    assert!(
        engine.script_runtime().worker_pids(fresh_id).is_empty(),
        "全新失败插件不得残留工作进程"
    );

    let cleanup = engine.shutdown();
    assert!(cleanup.is_clean(), "退出清理失败：{cleanup:?}");
    assert_eq!(engine.script_runtime().worker_count(), 0);
}

/// action 走 P12 声明式结果，nsh view 走 P13 实例；手动停止推进代次并拒绝旧会话回调。
#[test]
fn action_and_nsh_view_route_stop_and_epoch() {
    let temp = TempRoot::new("action-nsh");
    let root = temp.join("isolated");
    let engine = PluginHostEngine::open_isolated(&root).expect("打开隔离引擎");
    let host = DenyHostCalls;
    let cancel = CancelToken::new();

    let action_id = "dev.runba.p14.action";
    let action_path = write_package(&temp, "action.runba", &action_package(action_id, "1.0.0"));
    let action_report = engine.preflight(&action_path).expect("预检 action");
    let action_receipt = engine
        .confirm(&action_report.preflight_id, action_report.required_approval)
        .expect("安装 action");
    assert!(action_receipt.health_checked);
    let routed = engine
        .route_command(&CommandRequest::empty(action_id, "copy"), &host, &cancel)
        .expect("路由 action");
    let RoutedCommand::Script {
        descriptor,
        outcome,
    } = routed
    else {
        panic!("action 命令不应路由到 NSH");
    };
    assert_eq!(descriptor.runtime, Runtime::Action);
    assert_eq!(outcome.response.status, ResponseStatus::Ok);
    assert_eq!(outcome.declared_actions.len(), 1);
    assert_eq!(
        outcome.declared_actions[0].kind,
        runba_contracts::ActionKind::CopyText
    );
    assert_eq!(engine.script_runtime().worker_count(), 0);

    let nsh_id = "dev.runba.p14.nshview";
    let nsh_path = write_package(
        &temp,
        "nsh-view.runba",
        &nsh_package(nsh_id, "1.0.0", &["storage"], false),
    );
    let nsh_report = engine.preflight(&nsh_path).expect("预检 nsh view");
    let nsh_receipt = engine
        .confirm(&nsh_report.preflight_id, nsh_report.required_approval)
        .expect("安装 nsh view");
    assert!(nsh_receipt.health_checked);
    let descriptor = engine.resolve_descriptor(nsh_id).expect("nsh 描述符");
    let old_epoch = descriptor.authorization.epoch;

    let routed = engine
        .route_command(&CommandRequest::empty(nsh_id, "panel"), &host, &cancel)
        .expect("路由 nsh view");
    let RoutedCommand::NshView {
        descriptor: routed_descriptor,
        session,
    } = routed
    else {
        panic!("nsh view 必须路由到 P13");
    };
    assert_eq!(routed_descriptor.runtime, Runtime::Nsh);
    assert_eq!(session.request.generation, old_epoch);
    assert_eq!(session.token.epoch, old_epoch);
    assert!(session.source.contains("runbaMain"));

    let set_payload = json!({
        "schemaVersion": 1,
        "type": "host-call",
        "callId": "4c000000-0000-4000-8000-000000000001",
        "requestId": session.request.request_id.as_str(),
        "instanceId": session.request.instance_id.as_str(),
        "generation": session.request.generation,
        "method": "storage.set",
        "args": { "key": "draft", "value": "hello" }
    });
    let set_result = engine
        .nsh_runtime()
        .dispatch_host_call(session.token.instance_id.as_str(), set_payload.clone());
    let set_value = serde_json::to_value(&set_result).expect("编码 HostCallResult");
    assert_eq!(set_value["status"], json!("ok"));
    let stored = descriptor
        .data_dir
        .join("runtime-host")
        .join("storage.json");
    assert!(stored.is_file(), "NSH 本地存储必须落在隔离插件数据目录");
    let stored_json: Value =
        serde_json::from_slice(&fs::read(&stored).expect("读取隔离存储")).expect("存储为 JSON");
    assert_eq!(stored_json["draft"], json!("hello"));

    assert!(
        engine
            .stop_plugin(nsh_id, StopReason::Manual)
            .expect("手动停止插件")
    );
    let rejected = engine
        .nsh_runtime()
        .dispatch_host_call(session.token.instance_id.as_str(), set_payload);
    let rejected_value = serde_json::to_value(&rejected).expect("编码拒绝回执");
    assert_eq!(rejected_value["status"], json!("error"));
    assert_eq!(rejected_value["error"]["code"], json!("unavailable"));
    let stale_open = engine
        .nsh_runtime()
        .open_instance(&descriptor, &NshLaunch::empty("panel"));
    assert!(stale_open.is_err(), "旧 epoch 描述符不能再打开 NSH 实例");

    let new_descriptor = engine.resolve_descriptor(nsh_id).expect("停止后新描述符");
    assert!(new_descriptor.authorization.epoch > old_epoch);
    let routed = engine
        .route_command(&CommandRequest::empty(nsh_id, "panel"), &host, &cancel)
        .expect("新 epoch 重新打开 nsh view");
    let RoutedCommand::NshView { session, .. } = routed else {
        panic!("nsh view 必须路由到 P13");
    };
    assert_eq!(
        session.request.generation,
        new_descriptor.authorization.epoch
    );

    let cleanup = engine.shutdown();
    assert!(cleanup.is_clean(), "退出清理失败：{cleanup:?}");
}

/// nsh instant 命令走 instantEntry 与 P12；view 走 P13，停止后旧会话/旧代次均被拒绝。
#[test]
fn nsh_instant_entry_routes_script_and_view_routes_nsh() {
    if !worker_available("nsh_instant_entry_routes_script_and_view_routes_nsh") {
        return;
    }
    let temp = TempRoot::new("nsh-mixed");
    let root = temp.join("isolated");
    let engine = PluginHostEngine::open_isolated(&root).expect("打开隔离引擎");
    let host = DenyHostCalls;
    let cancel = CancelToken::new();
    let plugin_id = "dev.runba.p14.nshmix";
    let package_path = write_package(
        &temp,
        "nsh-mixed.runba",
        &nsh_package(plugin_id, "1.0.0", &["storage"], true),
    );
    let report = engine.preflight(&package_path).expect("预检 nsh 混合包");
    let receipt = engine
        .confirm(&report.preflight_id, report.required_approval)
        .expect("安装 nsh 混合包");
    assert!(receipt.health_checked);
    assert_eq!(engine.script_runtime().worker_count(), 0);

    let routed = engine
        .route_command(
            &CommandRequest::text(plugin_id, "quick", "x"),
            &host,
            &cancel,
        )
        .expect("路由 nsh instant");
    let RoutedCommand::Script { outcome, .. } = routed else {
        panic!("nsh instant 必须走 P12");
    };
    assert_eq!(
        outcome
            .response
            .output
            .as_ref()
            .and_then(|output| output.text.as_deref()),
        Some("instant:x")
    );

    let descriptor = engine.resolve_descriptor(plugin_id).expect("混合描述符");
    assert!(descriptor.entry_path.is_some());
    assert!(descriptor.instant_entry_path.is_some());
    let old_epoch = descriptor.authorization.epoch;
    let routed = engine
        .route_command(&CommandRequest::empty(plugin_id, "panel"), &host, &cancel)
        .expect("路由 nsh view");
    let RoutedCommand::NshView { session, .. } = routed else {
        panic!("nsh view 必须走 P13");
    };
    assert_eq!(session.request.generation, old_epoch);

    let unsupported = engine
        .open_nsh_view(&CommandRequest::text(plugin_id, "quick", "x"))
        .expect_err("instant 命令不能打开 NSH 面板");
    assert_eq!(unsupported.code(), "unsupported-command-mode");

    assert!(
        engine
            .stop_plugin(plugin_id, StopReason::Manual)
            .expect("停止混合插件")
    );
    let old_request = build_v1_request(
        &descriptor,
        &CommandRequest::text(plugin_id, "quick", "old"),
    )
    .expect("构造旧代次请求");
    let stale = engine
        .script_runtime()
        .execute(&descriptor, &old_request, &host, &cancel)
        .expect_err("旧描述符即时入口必须失效");
    assert_eq!(stale.code(), "stale-generation");
    assert!(
        engine
            .nsh_runtime()
            .dispatch_host_call(
                session.token.instance_id.as_str(),
                json!({
                    "schemaVersion": 1,
                    "type": "host-call",
                    "callId": "4c000000-0000-4000-8000-000000000002",
                    "requestId": session.request.request_id.as_str(),
                    "instanceId": session.request.instance_id.as_str(),
                    "generation": session.request.generation,
                    "method": "storage.get",
                    "args": { "key": "k" }
                }),
            )
            .status
            == runba_contracts::HostCallResultStatus::Error,
        "旧 NSH 会话回调必须被拒绝"
    );

    let new_epoch = engine
        .resolve_descriptor(plugin_id)
        .expect("新描述符")
        .authorization
        .epoch;
    assert!(new_epoch > old_epoch);
    let routed = engine
        .route_command(
            &CommandRequest::text(plugin_id, "quick", "new"),
            &host,
            &cancel,
        )
        .expect("新代次即时入口继续执行");
    let RoutedCommand::Script { outcome, .. } = routed else {
        panic!("nsh instant 必须走 P12");
    };
    assert_eq!(
        outcome
            .response
            .output
            .as_ref()
            .and_then(|output| output.text.as_deref()),
        Some("instant:new")
    );

    let cleanup = engine.shutdown();
    assert!(cleanup.is_clean(), "退出清理失败：{cleanup:?}");
    assert_eq!(engine.script_runtime().worker_count(), 0);
}
