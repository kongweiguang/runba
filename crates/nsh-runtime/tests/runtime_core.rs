// @author kongweiguang

//! P13 运行时核心回归：P11 描述符消费、v1 HostCall、逐次权限、撤权停止、
//! 迟到回调拒绝、隐藏保留/回收、命令级收窄与能力策略边界。

mod common;

use std::fs;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use common::{
    CallGate, PLUGIN_ID, RecordingServices, TestWorkspace, assert_result_error, assert_result_ok,
    build_package_with_manifest_bytes, call_payload, fixture_plugin_json, install_fixture,
    manual_descriptor,
};
use runba_contracts::{
    Context, ContextKind, ErrorCode, HostCallResult, HostCallResultStatus, Permission,
    validate_request,
};
use runba_nsh_runtime::{
    AuthorizationOracle, InstanceStatus, NshErrorKind, NshLaunch, NshLifecycle, NshRuntime,
    NshRuntimeConfig, NshStopReason, StaticOracle, build_policy, validate_activation_static,
};
use runba_plugin_manager::{
    AuthorizationSnapshot, InstallApproval, ManagerConfig, NoopLifecycle, PackageSource,
    PluginLifecycle, PluginManager, PluginState, RuntimeDescriptor, StopReason,
};
use serde_json::{Value, json};

/// 策略只开放唯一 `runba.host` 名称，原生剪贴板/文件/网络/进程能力全部拒绝。
#[test]
fn policy_has_no_native_system_access() {
    let policy = build_policy();
    assert!(policy.harden, "必须开启 JS 硬化");
    let declared = policy.declared.as_ref().expect("declared 显式设置");
    let granted = policy.granted.as_ref().expect("granted 显式设置");
    for caps in [declared, granted] {
        assert_eq!(caps.host, vec!["runba.host".to_owned()]);
        assert!(!caps.host.iter().any(|name| name.contains('*')));
        assert!(!caps.clipboard);
        assert!(!caps.picker);
        assert!(!caps.application);
        assert!(!caps.home_dir);
        assert!(!caps.notifications);
        assert!(!caps.audio);
        assert!(caps.network.hosts.is_empty());
        assert!(caps.fs.read.is_empty() && caps.fs.write.is_empty());
        assert!(caps.process.execute.is_empty() && caps.process.env.is_empty());
        assert!(!caps.process.exit);
        assert!(caps.webview.is_none());
        assert!(caps.windows.is_none());
        assert!(caps.open_url.is_none());
    }
    assert_eq!(declared, granted, "声明与授予都不含额外原生能力");
}

/// P11 安装真实夹具包并解析描述符：运行时从安装目录读盘 JS，存储隔离，权限逐次放行。
#[test]
fn p11_descriptor_drives_disk_bundle_and_isolated_storage() {
    let workspace = TestWorkspace::new("p13-core-p11");
    let services = RecordingServices::new();
    let (manager, runtime, descriptor, _lifecycle) =
        install_fixture(&workspace, services.clone(), NshRuntimeConfig::default());
    assert_eq!(descriptor.plugin_id, PLUGIN_ID);
    assert_eq!(descriptor.runtime, runba_contracts::Runtime::Nsh);
    validate_activation_static(&descriptor).expect("静态健康检查通过");

    let session = runtime
        .open_instance(&descriptor, &NshLaunch::empty("panel"))
        .expect("打开 NSH 实例");
    validate_request(&session.request).expect("生成的 v1 请求合法");
    assert_eq!(session.request.plugin_id.as_str(), PLUGIN_ID);
    assert_eq!(session.request.command_id.as_str(), "panel");
    assert_eq!(session.request.context.kind, ContextKind::Empty);
    assert!(
        session
            .entry_path
            .starts_with(fs::canonicalize(&descriptor.root_dir).expect("规范化根目录"))
    );
    assert!(session.source.contains("runba.host"));
    assert!(session.nsh_data_dir.starts_with(&descriptor.data_dir));

    let set = runtime.dispatch_host_call(
        &session.token.instance_id,
        call_payload(
            &session.request,
            1,
            "storage.set",
            json!({"key": "draft", "value": "你好"}),
        ),
    );
    let _ = assert_result_ok(&set);

    let get = runtime.dispatch_host_call(
        &session.token.instance_id,
        call_payload(&session.request, 2, "storage.get", json!({"key": "draft"})),
    );
    let result = assert_result_ok(&get);
    assert_eq!(result.get("value"), Some(&json!("你好")));

    let list = runtime.dispatch_host_call(
        &session.token.instance_id,
        call_payload(&session.request, 3, "storage.list", json!({})),
    );
    let result = assert_result_ok(&list);
    assert_eq!(result.get("keys"), Some(&json!(["draft"])));

    let stored_file = descriptor
        .data_dir
        .join("runtime-host")
        .join("storage.json");
    assert!(stored_file.is_file(), "隔离存储文件应位于插件数据目录");
    let contents: Value = serde_json::from_slice(&fs::read(&stored_file).expect("读取隔离存储"))
        .expect("隔离存储为 JSON");
    assert_eq!(contents.get("draft"), Some(&json!("你好")));
    assert!(stored_file.starts_with(workspace.root()));

    // 受控剪贴板经注入服务处理，不触碰系统剪贴板。
    let write = runtime.dispatch_host_call(
        &session.token.instance_id,
        call_payload(
            &session.request,
            4,
            "clipboard.writeText",
            json!({"text": "controlled", "sensitive": true}),
        ),
    );
    assert_result_ok(&write);
    assert_eq!(
        services.writes(),
        vec![("controlled".to_owned(), true)],
        "敏感标记与文本必须原样交给受控宿主服务"
    );
    assert_eq!(
        manager
            .authorization(PLUGIN_ID)
            .expect("授权快照")
            .effective_granted,
        vec!["clipboard.write".to_owned(), "storage".to_owned()]
    );
}

/// 每次调用冻结活请求上下文并绑定关联；命令级收窄与缺失权限都拒绝在到达服务之前。
#[test]
fn per_call_context_and_command_narrowing() {
    let workspace = TestWorkspace::new("p13-core-context");
    let root = workspace.root().join("plugin");
    let descriptor = manual_descriptor(
        &root,
        &["storage", "clipboard.write"],
        &["storage", "clipboard.write"],
        Some(&["storage"]),
    );
    let oracle = Arc::new(StaticOracle::from_snapshot(
        descriptor.authorization.clone(),
    ));
    let services = RecordingServices::new();
    let runtime =
        NshRuntime::new(oracle, services.clone(), NshRuntimeConfig::default()).expect("构造运行时");
    let session = runtime
        .open_instance(&descriptor, &NshLaunch::text("panel", "{\"a\":1}"))
        .expect("打开实例");
    assert_eq!(session.request.context.kind, ContextKind::Text);

    let context = runtime.dispatch_host_call(
        &session.token.instance_id,
        call_payload(&session.request, 10, "context.current", json!({})),
    );
    let result = assert_result_ok(&context);
    assert_eq!(
        result.get("context"),
        Some(&serde_json::to_value(&session.request.context).unwrap())
    );

    // 调用关联必须匹配活请求；旧 requestId 即使格式合法也拒绝。
    let mut wrong = call_payload(&session.request, 11, "storage.get", json!({"key": "draft"}));
    wrong["requestId"] = json!("018f0c1e-7a2b-7c3d-8e4f-1234567890ab");
    let rejected = runtime.dispatch_host_call(&session.token.instance_id, wrong);
    assert_result_error(&rejected, ErrorCode::InvalidRequest);

    // storage 在命令收窄内，可到达隔离服务。
    let set = runtime.dispatch_host_call(
        &session.token.instance_id,
        call_payload(
            &session.request,
            12,
            "storage.set",
            json!({"key": "k", "value": "v"}),
        ),
    );
    assert_result_ok(&set);

    // 清单与授权均有 clipboard.write，但命令收窄不含它，必须 permission-denied 且不调服务。
    let denied = runtime.dispatch_host_call(
        &session.token.instance_id,
        call_payload(
            &session.request,
            13,
            "clipboard.writeText",
            json!({"text": "blocked", "sensitive": false}),
        ),
    );
    assert_result_error(&denied, ErrorCode::PermissionDenied);
    assert_eq!(services.write_count(), 0);

    // 非声明方法由合同校验直接拒绝未知方法。
    let unknown = runtime.dispatch_host_call(
        &session.token.instance_id,
        call_payload(&session.request, 14, "shell.exec", json!({})),
    );
    assert_result_error(&unknown, ErrorCode::Unsupported);
    assert_v1_error_result(&unknown);
}

/// P11 撤权经生命周期端口立即停止实例，旧令牌的后续回调不再触发宿主服务。
#[test]
fn p11_revoke_stops_instance_and_rejects_old_callbacks() {
    let workspace = TestWorkspace::new("p13-core-revoke");
    let services = RecordingServices::new();
    let (manager, runtime, descriptor, _lifecycle) =
        install_fixture(&workspace, services.clone(), NshRuntimeConfig::default());
    let session = runtime
        .open_instance(&descriptor, &NshLaunch::empty("panel"))
        .expect("打开实例");
    let instance_id = session.token.instance_id.clone();

    let first = runtime.dispatch_host_call(
        &instance_id,
        call_payload(
            &session.request,
            20,
            "clipboard.writeText",
            json!({"text": "before", "sensitive": false}),
        ),
    );
    assert_result_ok(&first);
    assert_eq!(services.write_count(), 1);

    manager
        .revoke_permission(PLUGIN_ID, "clipboard.write")
        .expect("P11 撤权成功");
    assert!(!manager.has_permission(PLUGIN_ID, "clipboard.write"));
    let (status, reason) = runtime
        .instance_status(&instance_id)
        .expect("实例仍可查询状态");
    assert_eq!(status, InstanceStatus::Stopped);
    assert_eq!(reason, Some(NshStopReason::PermissionRevoked));

    let stale_before = runtime.stale_rejections();
    let stale = runtime.dispatch_host_call(
        &instance_id,
        call_payload(
            &session.request,
            21,
            "clipboard.writeText",
            json!({"text": "after-revoke", "sensitive": false}),
        ),
    );
    assert_eq!(stale.status, HostCallResultStatus::Error);
    assert_eq!(
        stale.error.as_ref().map(|e| e.code),
        Some(ErrorCode::Unavailable)
    );
    assert_eq!(services.write_count(), 1, "旧回调不得再进入宿主服务");
    assert!(runtime.stale_rejections() > stale_before);

    // 撤销后的旧描述符 epoch 过期；重新授权后的新描述符才可打开新一代实例。
    let regranted = manager
        .grant_permission(PLUGIN_ID, "clipboard.write")
        .expect("重新授权成功");
    assert!(regranted.epoch > descriptor.authorization.epoch);
    let stale_descriptor = runtime.open_instance(&descriptor, &NshLaunch::empty("panel"));
    assert!(stale_descriptor.is_err(), "旧 epoch 描述符必须被拒绝");

    let fresh = manager
        .resolve_plugin_runtime(PLUGIN_ID)
        .expect("解析新描述符");
    let session2 = runtime
        .open_instance(&fresh, &NshLaunch::empty("panel"))
        .expect("打开新实例");
    assert!(session2.request.generation > session.request.generation);
    assert_ne!(session2.token.instance_id, session.token.instance_id);
    let second = runtime.dispatch_host_call(
        &session2.token.instance_id,
        call_payload(
            &session2.request,
            22,
            "clipboard.writeText",
            json!({"text": "after-regrant", "sensitive": false}),
        ),
    );
    assert_result_ok(&second);
    assert_eq!(services.write_count(), 2);
}

/// 后端挂起期间实例被撤权/停止，放行后的迟到结果必须丢弃且不报告成功。
#[test]
fn in_flight_backend_result_is_discarded_after_stop() {
    let workspace = TestWorkspace::new("p13-core-inflight");
    let root = workspace.root().join("plugin");
    let descriptor = manual_descriptor(&root, &["clipboard.write"], &["clipboard.write"], None);
    let oracle = Arc::new(StaticOracle::from_snapshot(
        descriptor.authorization.clone(),
    ));
    let services = RecordingServices::new();
    let gate = CallGate::new();
    *services.gate.lock().unwrap() = Some(gate.clone());
    let runtime = NshRuntime::new(
        oracle.clone(),
        services.clone(),
        NshRuntimeConfig::default(),
    )
    .expect("构造运行时");
    let session = runtime
        .open_instance(&descriptor, &NshLaunch::empty("panel"))
        .expect("打开实例");
    let instance_id = session.token.instance_id.clone();
    let request = session.request.clone();
    let payload = call_payload(
        &request,
        30,
        "clipboard.writeText",
        json!({"text": "late", "sensitive": false}),
    );
    let runtime_thread = runtime.clone();
    let handle =
        std::thread::spawn(move || runtime_thread.dispatch_host_call(&instance_id, payload));
    assert!(gate.wait_entered(Duration::from_secs(4)), "后端未进入挂起");
    assert!(
        runtime
            .stop_instance(&session.token.instance_id, NshStopReason::PermissionRevoked)
            .is_some()
    );
    gate.release();
    let late = handle.join().expect("等待分派线程");
    assert_eq!(late.status, HostCallResultStatus::Error);
    assert_eq!(
        late.error.as_ref().map(|e| e.code),
        Some(ErrorCode::Unavailable)
    );
    assert!(runtime.stale_rejections() >= 1);
}

/// 隐藏超时与内存压力分别回收旧实例；回收后的旧令牌被拒绝，保留实例仍可用。
#[test]
fn hidden_retention_and_pressure_reclaim() {
    let workspace = TestWorkspace::new("p13-core-hidden");
    let root = workspace.root().join("plugin");
    let descriptor = manual_descriptor(&root, &["storage"], &["storage"], None);
    let oracle = Arc::new(StaticOracle::from_snapshot(
        descriptor.authorization.clone(),
    ));
    let services = RecordingServices::new();
    let config = NshRuntimeConfig {
        hidden_retention: Duration::from_secs(10),
        max_hidden_instances: 1,
        ..Default::default()
    };
    let runtime = NshRuntime::new(oracle, services, config).expect("构造运行时");
    let first = runtime
        .open_instance(&descriptor, &NshLaunch::empty("panel"))
        .expect("打开实例 1");
    let second = runtime
        .open_instance(&descriptor, &NshLaunch::empty("panel"))
        .expect("打开实例 2");
    runtime.mark_hidden(&first.token.instance_id);
    std::thread::sleep(Duration::from_millis(5));
    runtime.mark_hidden(&second.token.instance_id);

    // 压力回收保留最近使用的第二个隐藏实例，回收第一个。
    let reclaimed = runtime.sweep_hidden(Instant::now(), true);
    assert_eq!(reclaimed.len(), 1);
    assert_eq!(reclaimed[0].token.instance_id, first.token.instance_id);
    assert_eq!(
        runtime.instance_status(&first.token.instance_id),
        Some((
            InstanceStatus::Reclaimed,
            Some(NshStopReason::HiddenReclaimed)
        ))
    );
    assert_eq!(
        runtime
            .instance_status(&second.token.instance_id)
            .map(|s| s.0),
        Some(InstanceStatus::Hidden)
    );
    let old = runtime.dispatch_host_call(
        &first.token.instance_id,
        call_payload(&first.request, 40, "storage.list", json!({})),
    );
    assert_result_error(&old, ErrorCode::Unavailable);

    // 保留实例显示后恢复 Active；超时扫描只回收仍隐藏且过期的实例。
    runtime.mark_shown(&second.token.instance_id);
    assert_eq!(
        runtime
            .instance_status(&second.token.instance_id)
            .map(|s| s.0),
        Some(InstanceStatus::Active)
    );
    assert!(
        runtime
            .sweep_hidden(Instant::now() + Duration::from_secs(11), false)
            .is_empty()
    );
    runtime.mark_hidden(&second.token.instance_id);
    let expired = runtime.sweep_hidden(Instant::now() + Duration::from_secs(11), false);
    assert_eq!(expired.len(), 1);
    assert_eq!(expired[0].token.instance_id, second.token.instance_id);
}

/// 描述符与启动参数边界：非 view 命令、不可接受上下文、缺失入口与 epoch 错配都被拒绝。
#[test]
fn descriptor_and_launch_validation_rejects_bad_inputs() {
    let workspace = TestWorkspace::new("p13-core-validate");
    let root = workspace.root().join("plugin");
    let descriptor = manual_descriptor(&root, &["storage"], &["storage"], None);
    let oracle = Arc::new(StaticOracle::from_snapshot(
        descriptor.authorization.clone(),
    ));
    let runtime = NshRuntime::new(
        oracle,
        RecordingServices::new(),
        NshRuntimeConfig::default(),
    )
    .expect("构造运行时");

    let mut wrong_command = NshLaunch::empty("missing");
    wrong_command.command_id = "missing".to_owned();
    assert!(runtime.open_instance(&descriptor, &wrong_command).is_err());

    let mut non_nsh = descriptor.clone();
    non_nsh.runtime = runba_contracts::Runtime::Script;
    assert!(
        runtime
            .open_instance(&non_nsh, &NshLaunch::empty("panel"))
            .is_err()
    );

    let mut bad_entry = descriptor.clone();
    bad_entry.entry_path = Some(root.join("dist/escape.js"));
    assert!(
        runtime
            .open_instance(&bad_entry, &NshLaunch::empty("panel"))
            .is_err()
    );

    let mut bad_epoch = descriptor.clone();
    bad_epoch.authorization.epoch += 1;
    assert!(
        runtime
            .open_instance(&bad_epoch, &NshLaunch::empty("panel"))
            .is_err()
    );

    let mut wrong_accepts = NshLaunch::empty("panel");
    wrong_accepts.context = Context {
        kind: ContextKind::Image,
        handle: None,
        handles: None,
        text: None,
        url: None,
    };
    assert!(runtime.open_instance(&descriptor, &wrong_accepts).is_err());

    let mut missing_entry = descriptor.clone();
    missing_entry.entry_path = Some(root.join("dist/missing.js"));
    assert!(
        runtime
            .open_instance(&missing_entry, &NshLaunch::empty("panel"))
            .is_err()
    );
}

/// 确保测试夹具清单确实声明了 clipboard.write 与 storage，避免测试建立在空权限上。
#[test]
fn fixture_manifest_permissions_are_real() {
    let manifest =
        runba_contracts::decode_manifest(&common::fixture_plugin_json()).expect("夹具清单合法");
    let declared: Vec<String> = manifest
        .permissions
        .iter()
        .map(|permission| permission.as_str().to_owned())
        .collect();
    assert_eq!(
        declared,
        vec!["storage".to_owned(), "clipboard.write".to_owned()]
    );
    let mut descriptor = manual_descriptor(
        &TestWorkspace::new("p13-core-manifest")
            .root()
            .join("plugin"),
        &["storage"],
        &["storage"],
        None,
    );
    descriptor.authorization.effective_granted = vec!["storage".to_owned()];
    assert!(descriptor.authorization.has_permission("storage"));
    let _ = Permission("storage".to_owned());
}

/// 断言错误回执能通过 v1 合同反序列化/校验，防止回显非法 UUID 或越界 generation。
fn assert_v1_error_result(result: &HostCallResult) {
    let bytes = serde_json::to_vec(result).expect("编码 HostCallResult");
    runba_contracts::decode_host_call_result(&bytes)
        .unwrap_or_else(|error| panic!("错误回执不符合 v1：{error} / {result:?}"));
}

/// 包装授权口，让权限检查在外部回调中阻塞，验证停止与进入宿主服务的线性化。
struct BlockingOracle {
    inner: Arc<StaticOracle>,
    gate: Arc<CallGate>,
    blocked_permission: String,
}

impl AuthorizationOracle for BlockingOracle {
    /// 快照仍委托真实静态授权，只用于让调用通过前置关联与权限集合校验。
    fn snapshot(&self, plugin_id: &str) -> Option<AuthorizationSnapshot> {
        self.inner.snapshot(plugin_id)
    }

    /// 在目标权限检查处阻塞；主线程 stop/撤权返回后放行时，调用不得再进入服务。
    fn has_permission(&self, plugin_id: &str, permission: &str) -> bool {
        if permission == self.blocked_permission {
            assert!(
                self.gate.enter_and_wait(Duration::from_secs(8)),
                "阻塞授权口等待释放超时"
            );
        }
        self.inner.has_permission(plugin_id, permission)
    }

    /// 委托域名授权，测试方法不涉及网络权限。
    fn has_network_permission(&self, plugin_id: &str, host: &str) -> bool {
        self.inner.has_network_permission(plugin_id, host)
    }
}

/// 停止发生在 oracle 权限检查返回前：停止返回后放行必须拒绝进入 HostServices 且无副作用。
#[test]
fn stop_blocks_service_entry_after_permission_check() {
    let workspace = TestWorkspace::new("p13-core-stop-race");
    let root = workspace.root().join("plugin");
    let descriptor = manual_descriptor(&root, &["clipboard.write"], &["clipboard.write"], None);
    let inner = Arc::new(StaticOracle::from_snapshot(
        descriptor.authorization.clone(),
    ));
    let gate = CallGate::new();
    let oracle = Arc::new(BlockingOracle {
        inner,
        gate: gate.clone(),
        blocked_permission: "clipboard.write".to_owned(),
    });
    let services = RecordingServices::new();
    let runtime =
        NshRuntime::new(oracle, services.clone(), NshRuntimeConfig::default()).expect("构造运行时");
    let session = runtime
        .open_instance(&descriptor, &NshLaunch::empty("panel"))
        .expect("打开实例");
    let instance_id = session.token.instance_id.clone();
    let payload = call_payload(
        &session.request,
        60,
        "clipboard.writeText",
        json!({"text": "must-not-write", "sensitive": false}),
    );
    let runtime_thread = runtime.clone();
    let handle =
        std::thread::spawn(move || runtime_thread.dispatch_host_call(&instance_id, payload));
    assert!(
        gate.wait_entered(Duration::from_secs(4)),
        "权限检查未进入阻塞"
    );

    // 停止在调用阻塞于 oracle 时同步返回；随后放行必须被实例闸门拒绝。
    assert!(
        runtime
            .stop_instance(&session.token.instance_id, NshStopReason::PermissionRevoked)
            .is_some()
    );
    gate.release();
    let late = handle.join().expect("等待分派线程");
    assert_result_error(&late, ErrorCode::Unavailable);
    assert_v1_error_result(&late);
    assert_eq!(services.write_count(), 0, "停止返回后不得进入 HostServices");
    assert!(runtime.stale_rejections() >= 1);
}

/// 只接受 text 的合法 view 命令必须通过 P11 静态健康检查、重载读取与按文本上下文打开。
#[test]
fn non_empty_view_command_passes_health_and_reload_source() {
    let workspace = TestWorkspace::new("p13-core-text-view");
    let services = RecordingServices::new();
    let lifecycle = Arc::new(NshLifecycle::new());
    let manager = PluginManager::open(
        workspace.paths().clone(),
        ManagerConfig::default(),
        lifecycle.clone() as Arc<dyn PluginLifecycle>,
    )
    .expect("打开 P11 管理器");
    let runtime = NshRuntime::new(
        Arc::new(manager.clone()),
        services,
        NshRuntimeConfig::default(),
    )
    .expect("构造 NSH 运行时");
    lifecycle.attach(runtime.clone());

    let mut manifest: Value = serde_json::from_slice(&fixture_plugin_json()).expect("解析夹具清单");
    manifest["commands"] = json!([{
        "id": "panel",
        "title": "仅文本面板",
        "keywords": ["p13text"],
        "accepts": ["text"],
        "mode": "view"
    }]);
    let manifest_bytes = serde_json::to_vec(&manifest).expect("编码变体清单");
    let package = build_package_with_manifest_bytes(manifest_bytes);
    let package_path = workspace.root().join("text-only.runba");
    fs::write(&package_path, package).expect("写入变体包");
    let report = manager
        .preflight(PackageSource::local(&package_path))
        .expect("预检变体包");
    let receipt = manager
        .confirm_install(
            &report.preflight_id,
            &InstallApproval::all(&report.manifest),
        )
        .expect("非空 view 命令必须通过 P11 健康检查");
    assert_eq!(receipt.state, PluginState::Active);

    let descriptor = manager
        .resolve_plugin_runtime(PLUGIN_ID)
        .expect("解析变体描述符");
    validate_activation_static(&descriptor).expect("静态健康检查不强制 empty 上下文");
    let source = runtime
        .read_entry_source(&descriptor)
        .expect("reload 源码读取不强制 empty 上下文");
    assert!(source.contains("runba.host"));
    assert!(
        runtime
            .open_instance(&descriptor, &NshLaunch::empty("panel"))
            .is_err(),
        "实际打开仍应校验命令不接受 empty"
    );
    let session = runtime
        .open_instance(&descriptor, &NshLaunch::text("panel", "非空输入"))
        .expect("文本上下文打开成功");
    assert_eq!(session.request.context.kind, ContextKind::Text);
    let current = runtime.dispatch_host_call(
        &session.token.instance_id,
        call_payload(&session.request, 61, "context.current", json!({})),
    );
    let result = assert_result_ok(&current);
    assert_eq!(
        result.get("context"),
        Some(&serde_json::to_value(&session.request.context).unwrap())
    );
}

/// 非法原始载荷的早期错误回执也必须回退合法关联并通过 v1 HostCallResult 校验。
#[test]
fn malformed_payload_error_results_are_schema_valid_v1() {
    let workspace = TestWorkspace::new("p13-core-error-v1");
    let root = workspace.root().join("plugin");
    let descriptor = manual_descriptor(&root, &["storage"], &["storage"], None);
    let oracle = Arc::new(StaticOracle::from_snapshot(
        descriptor.authorization.clone(),
    ));
    let runtime = NshRuntime::new(
        oracle,
        RecordingServices::new(),
        NshRuntimeConfig::default(),
    )
    .expect("构造运行时");
    let session = runtime
        .open_instance(&descriptor, &NshLaunch::text("panel", "输入"))
        .expect("打开实例");

    let mut invalid = call_payload(&session.request, 70, "app.info", json!({}));
    invalid["callId"] = json!("invalid");
    invalid["requestId"] = json!("NOT-A-UUID");
    invalid["instanceId"] = json!("bad");
    invalid["generation"] = json!(0);
    let result = runtime.dispatch_host_call(&session.token.instance_id, invalid);
    assert_result_error(&result, ErrorCode::InvalidRequest);
    assert_v1_error_result(&result);
    assert_eq!(
        result.call_id.as_str(),
        "00000000-0000-4000-8000-000000000000"
    );
    assert_eq!(result.request_id, session.request.request_id);
    assert_eq!(result.instance_id, session.request.instance_id);
    assert_eq!(result.generation, session.request.generation);

    let mut overflow = call_payload(&session.request, 71, "app.info", json!({}));
    overflow["generation"] = json!(9_007_199_254_740_992u64);
    let result = runtime.dispatch_host_call(&session.token.instance_id, overflow);
    assert_result_error(&result, ErrorCode::InvalidRequest);
    assert_v1_error_result(&result);
    assert_eq!(result.generation, session.request.generation);

    let mut orphan = call_payload(&session.request, 72, "app.info", json!({}));
    orphan["callId"] = json!("invalid");
    orphan["requestId"] = json!("invalid");
    orphan["instanceId"] = json!("invalid");
    orphan["generation"] = json!(9_007_199_254_740_992u64);
    let result = runtime.dispatch_host_call("missing-instance", orphan);
    assert_result_error(&result, ErrorCode::Unavailable);
    assert_v1_error_result(&result);
    assert_eq!(
        result.call_id.as_str(),
        "00000000-0000-4000-8000-000000000000"
    );
    assert_eq!(
        result.request_id.as_str(),
        "00000000-0000-4000-8000-000000000001"
    );
    assert_eq!(
        result.instance_id.as_str(),
        "00000000-0000-4000-8000-000000000002"
    );
    assert_eq!(result.generation, 1);
}

/// 兼容 P11 新版 stop_plugin 与卸载/重装水位换代：旧描述符失效、新 epoch 可打开且旧令牌拒绝。
#[test]
fn p11_manual_stop_and_reinstall_epochs_work_with_runtime() {
    let workspace = TestWorkspace::new("p13-core-p11-stop-reinstall");
    let services = RecordingServices::new();
    let (manager, runtime, descriptor, _lifecycle) =
        install_fixture(&workspace, services, NshRuntimeConfig::default());
    let package_path = workspace.root().join("p13-fixture.runba");
    assert!(package_path.is_file());

    let first = runtime
        .open_instance(&descriptor, &NshLaunch::empty("panel"))
        .expect("打开首实例");
    assert!(
        manager
            .stop_plugin(PLUGIN_ID, StopReason::Manual)
            .expect("P11 手动停止成功")
    );
    assert_eq!(
        runtime
            .instance_status(&first.token.instance_id)
            .map(|state| state.0),
        Some(InstanceStatus::Stopped)
    );
    let stale = runtime.dispatch_host_call(
        &first.token.instance_id,
        call_payload(&first.request, 80, "storage.list", json!({})),
    );
    assert_result_error(&stale, ErrorCode::Unavailable);
    assert_v1_error_result(&stale);

    let descriptor2 = manager
        .resolve_plugin_runtime(PLUGIN_ID)
        .expect("停止后解析新代次描述符");
    assert!(descriptor2.authorization.epoch > descriptor.authorization.epoch);
    assert!(
        runtime
            .open_instance(&descriptor, &NshLaunch::empty("panel"))
            .is_err(),
        "停止推进 epoch 后旧描述符必须拒绝"
    );
    let second = runtime
        .open_instance(&descriptor2, &NshLaunch::empty("panel"))
        .expect("用新代次描述符打开实例");
    assert!(second.request.generation > first.request.generation);

    let uninstall = manager
        .uninstall_plugin(PLUGIN_ID)
        .expect("卸载插件并停止实例");
    assert!(uninstall.data_retained);
    assert_eq!(
        runtime
            .instance_status(&second.token.instance_id)
            .map(|state| state.0),
        Some(InstanceStatus::Stopped)
    );
    let stale2 = runtime.dispatch_host_call(
        &second.token.instance_id,
        call_payload(&second.request, 81, "storage.list", json!({})),
    );
    assert_result_error(&stale2, ErrorCode::Unavailable);

    let report = manager
        .preflight(PackageSource::local(&package_path))
        .expect("卸载后重新预检同包");
    let receipt = manager
        .confirm_install(
            &report.preflight_id,
            &InstallApproval::all(&report.manifest),
        )
        .expect("同 ID 重装成功");
    assert_eq!(receipt.state, PluginState::Active);
    let descriptor3 = manager
        .resolve_plugin_runtime(PLUGIN_ID)
        .expect("重装后解析描述符");
    assert!(
        descriptor3.authorization.epoch > descriptor2.authorization.epoch,
        "卸载水位保证重装 epoch 严格递增"
    );
    let third = runtime
        .open_instance(&descriptor3, &NshLaunch::empty("panel"))
        .expect("重装后打开新实例");
    assert_ne!(third.token.instance_id, second.token.instance_id);
    assert!(third.request.generation > second.request.generation);
    let ok = runtime.dispatch_host_call(
        &third.token.instance_id,
        call_payload(&third.request, 82, "storage.get", json!({"key": "draft"})),
    );
    assert_result_ok(&ok);
    let old_after_reinstall = runtime.dispatch_host_call(
        &second.token.instance_id,
        call_payload(&second.request, 83, "storage.list", json!({})),
    );
    assert_result_error(&old_after_reinstall, ErrorCode::Unavailable);
}

/// 写入指定版本/权限组合的真实 NSH 夹具包；只落在测试隔离根。
fn write_variant_package(
    workspace: &TestWorkspace,
    version: &str,
    permissions: &[&str],
    command_permissions: Option<&[&str]>,
) -> std::path::PathBuf {
    let mut manifest: Value =
        serde_json::from_slice(&fixture_plugin_json()).expect("解析夹具清单 JSON");
    manifest["version"] = json!(version);
    manifest["permissions"] = json!(permissions);
    if let Some(command_permissions) = command_permissions {
        manifest["commands"][0]["permissions"] = json!(command_permissions);
    }
    let bytes =
        build_package_with_manifest_bytes(serde_json::to_vec(&manifest).expect("编码变体清单"));
    let path = workspace.root().join(format!("p25p4-{version}.runba"));
    fs::write(&path, bytes).expect("写入变体测试包");
    path
}

/// 打开不带生命周期停止钩子的真实管理器并安装变体包；用于验证 NSH 运行时
/// 自身也会依据绑定代次拒绝失效实例，而不是只依赖 P11 同步停止。
fn install_variant_without_lifecycle(
    workspace: &TestWorkspace,
    services: Arc<RecordingServices>,
    version: &str,
    permissions: &[&str],
    command_permissions: Option<&[&str]>,
) -> (PluginManager, NshRuntime, RuntimeDescriptor) {
    let path = write_variant_package(workspace, version, permissions, command_permissions);
    let manager = PluginManager::open(
        workspace.paths().clone(),
        ManagerConfig::default(),
        Arc::new(NoopLifecycle),
    )
    .expect("打开无停止钩子管理器");
    let runtime = NshRuntime::new(
        Arc::new(manager.clone()),
        services,
        NshRuntimeConfig::default(),
    )
    .expect("构造 NSH 运行时");
    let report = manager
        .preflight(PackageSource::local(&path))
        .expect("预检变体包");
    manager
        .confirm_install(
            &report.preflight_id,
            &InstallApproval::all(&report.manifest),
        )
        .expect("安装变体包");
    let descriptor = manager
        .resolve_plugin_runtime(PLUGIN_ID)
        .expect("解析变体描述符");
    (manager, runtime, descriptor)
}

/// 真正新增运行时权限后，存活 NSH 实例下一次实际 host.call 必须继续成功，
/// 授权 epoch 仍递增且新权限生效；命令级权限收窄仍保持上限。
#[test]
fn grant_permission_keeps_live_nsh_instance_calling_with_incremented_epoch() {
    let workspace = TestWorkspace::new("p25p4-grant-live");
    let services = RecordingServices::new();
    let (manager, runtime, descriptor) = install_variant_without_lifecycle(
        &workspace,
        services.clone(),
        "1.0.0",
        &["storage", "clipboard.read", "clipboard.write"],
        None,
    );
    let (before_snapshot, binding_before) = manager
        .authorization_with_binding(PLUGIN_ID)
        .expect("授权前快照与绑定");
    assert!(!before_snapshot.has_permission("clipboard.read"));
    let session = runtime
        .open_instance(&descriptor, &NshLaunch::empty("panel"))
        .expect("打开实例");
    assert_eq!(session.token.epoch, before_snapshot.epoch);
    assert_eq!(session.token.binding_epoch, binding_before);
    let instance_id = session.token.instance_id.clone();

    let denied = runtime.dispatch_host_call(
        &instance_id,
        call_payload(&session.request, 90, "clipboard.readText", json!({})),
    );
    assert_result_error(&denied, ErrorCode::PermissionDenied);
    assert_eq!(services.clipboard_reads.load(Ordering::SeqCst), 0);

    let granted = manager
        .grant_permission(PLUGIN_ID, "clipboard.read")
        .expect("真正新增运行时权限");
    let (after_snapshot, binding_after) = manager
        .authorization_with_binding(PLUGIN_ID)
        .expect("授权后快照与绑定");
    assert!(granted.epoch > before_snapshot.epoch);
    assert!(after_snapshot.has_permission("clipboard.read"));
    assert_eq!(binding_after, binding_before, "纯授权不改变绑定代次");
    assert_eq!(
        runtime
            .instance_status(&instance_id)
            .map(|(status, _)| status),
        Some(InstanceStatus::Active)
    );

    let after_grant = runtime.dispatch_host_call(
        &instance_id,
        call_payload(&session.request, 91, "clipboard.readText", json!({})),
    );
    let result = assert_result_ok(&after_grant);
    assert_eq!(
        result.get("text"),
        Some(&json!("fake-clipboard")),
        "授权后同一实例应实际到达宿主服务"
    );
    assert_eq!(services.clipboard_reads.load(Ordering::SeqCst), 1);
    let stored = runtime.dispatch_host_call(
        &instance_id,
        call_payload(
            &session.request,
            92,
            "storage.set",
            json!({"key": "after-grant", "value": "alive"}),
        ),
    );
    assert_result_ok(&stored);
    assert_eq!(
        runtime
            .instance_status(&instance_id)
            .map(|(status, _)| status),
        Some(InstanceStatus::Active)
    );
    assert_eq!(runtime.stale_rejections(), 0);
}

/// 命令级 permissions 上限在纯授权后仍生效：即使运行时授予新权限，命令未声明的
/// 宿主方法继续被拒绝且不会触达服务，实例本身保持存活。
#[test]
fn grant_permission_still_respects_command_permission_ceiling() {
    let workspace = TestWorkspace::new("p25p4-grant-command-cap");
    let services = RecordingServices::new();
    let (manager, runtime, descriptor) = install_variant_without_lifecycle(
        &workspace,
        services.clone(),
        "1.0.0",
        &["storage", "clipboard.read"],
        Some(&["storage"]),
    );
    let session = runtime
        .open_instance(&descriptor, &NshLaunch::empty("panel"))
        .expect("打开实例");
    manager
        .grant_permission(PLUGIN_ID, "clipboard.read")
        .expect("运行时授予 clipboard.read");
    assert!(manager.has_permission(PLUGIN_ID, "clipboard.read"));
    let denied = runtime.dispatch_host_call(
        &session.token.instance_id,
        call_payload(&session.request, 93, "clipboard.readText", json!({})),
    );
    assert_result_error(&denied, ErrorCode::PermissionDenied);
    assert_eq!(services.clipboard_reads.load(Ordering::SeqCst), 0);
    assert_eq!(
        runtime
            .instance_status(&session.token.instance_id)
            .map(|(status, _)| status),
        Some(InstanceStatus::Active)
    );
    let stored = runtime.dispatch_host_call(
        &session.token.instance_id,
        call_payload(
            &session.request,
            94,
            "storage.set",
            json!({"key": "cap", "value": "ok"}),
        ),
    );
    assert_result_ok(&stored);
}

/// 撤销后重新授予即使权限集合恢复为原超集，也不得复活旧实例令牌；
/// 禁用重启同样提升绑定代次，旧令牌在新实例打开后仍保持失效。
#[test]
fn revoke_regrant_and_disable_restart_never_revive_old_nsh_tokens() {
    let workspace = TestWorkspace::new("p25p4-revoke-regrant");
    let services = RecordingServices::new();
    let (manager, runtime, _initial_descriptor) = install_variant_without_lifecycle(
        &workspace,
        services.clone(),
        "1.0.0",
        &["storage", "clipboard.read"],
        None,
    );
    manager
        .grant_permission(PLUGIN_ID, "clipboard.read")
        .expect("首次授权");
    let descriptor = manager
        .resolve_plugin_runtime(PLUGIN_ID)
        .expect("首次授权后解析当前描述符");
    let old = runtime
        .open_instance(&descriptor, &NshLaunch::empty("panel"))
        .expect("打开旧实例");
    let ok = runtime.dispatch_host_call(
        &old.token.instance_id,
        call_payload(&old.request, 95, "clipboard.readText", json!({})),
    );
    assert_result_ok(&ok);
    assert_eq!(services.clipboard_reads.load(Ordering::SeqCst), 1);

    // 无生命周期停止钩子时旧记录仍被标记 live；绑定代次仍必须在下一次调用拒绝它。
    let revoked = manager
        .revoke_permission(PLUGIN_ID, "clipboard.read")
        .expect("撤销");
    let stale_before = runtime.stale_rejections();
    let rejected = runtime.dispatch_host_call(
        &old.token.instance_id,
        call_payload(&old.request, 96, "clipboard.readText", json!({})),
    );
    assert_result_error(&rejected, ErrorCode::PermissionDenied);
    assert_eq!(
        runtime
            .instance_status(&old.token.instance_id)
            .map(|(status, _)| status),
        Some(InstanceStatus::Stopped)
    );
    assert!(runtime.stale_rejections() > stale_before);
    assert_eq!(services.clipboard_reads.load(Ordering::SeqCst), 1);

    // 撤销窗口内新打开的实例也会在“撤销后重新授予”时失效；重授本身是失效边界。
    let descriptor_revoked = manager
        .resolve_plugin_runtime(PLUGIN_ID)
        .expect("撤销后描述符");
    let revoked_window = runtime
        .open_instance(&descriptor_revoked, &NshLaunch::empty("panel"))
        .expect("撤销窗口打开实例");
    let (_, binding_revoked_window) = manager
        .authorization_with_binding(PLUGIN_ID)
        .expect("撤销窗口绑定");
    let revoked_ok = runtime.dispatch_host_call(
        &revoked_window.token.instance_id,
        call_payload(
            &revoked_window.request,
            970,
            "storage.set",
            json!({"key": "revoked-window", "value": "ok"}),
        ),
    );
    assert_result_ok(&revoked_ok);

    let regranted = manager
        .grant_permission(PLUGIN_ID, "clipboard.read")
        .expect("重新授予");
    let (after_regrant, binding_after_regrant) = manager
        .authorization_with_binding(PLUGIN_ID)
        .expect("重授后绑定");
    assert!(regranted.epoch > revoked.epoch);
    assert!(binding_after_regrant > binding_revoked_window);
    assert_eq!(
        after_regrant.effective_granted,
        manager
            .authorization(PLUGIN_ID)
            .expect("当前授权")
            .effective_granted
    );
    let revoked_window_after_regrant = runtime.dispatch_host_call(
        &revoked_window.token.instance_id,
        call_payload(
            &revoked_window.request,
            971,
            "storage.set",
            json!({"key": "revoked-window", "value": "stale"}),
        ),
    );
    assert_result_error(&revoked_window_after_regrant, ErrorCode::PermissionDenied);
    let old_after_regrant = runtime.dispatch_host_call(
        &old.token.instance_id,
        call_payload(&old.request, 97, "clipboard.readText", json!({})),
    );
    assert_result_error(&old_after_regrant, ErrorCode::Unavailable);
    assert_eq!(
        services.clipboard_reads.load(Ordering::SeqCst),
        1,
        "撤销后重授不得让旧令牌复活"
    );

    let descriptor2 = manager
        .resolve_plugin_runtime(PLUGIN_ID)
        .expect("重授后描述符");
    let fresh = runtime
        .open_instance(&descriptor2, &NshLaunch::empty("panel"))
        .expect("重授后新实例");
    assert_eq!(fresh.token.binding_epoch, binding_after_regrant);
    assert_ne!(fresh.token.instance_id, old.token.instance_id);
    let fresh_ok = runtime.dispatch_host_call(
        &fresh.token.instance_id,
        call_payload(&fresh.request, 98, "clipboard.readText", json!({})),
    );
    assert_result_ok(&fresh_ok);
    assert_eq!(services.clipboard_reads.load(Ordering::SeqCst), 2);

    // 禁用再启用：绑定代次提升；旧实例下一次调用立即停止且不能因重新启用而复活。
    manager.disable_plugin(PLUGIN_ID).expect("禁用");
    let rejected_disabled = runtime.dispatch_host_call(
        &fresh.token.instance_id,
        call_payload(&fresh.request, 99, "clipboard.readText", json!({})),
    );
    assert_result_error(&rejected_disabled, ErrorCode::PermissionDenied);
    manager.enable_plugin(PLUGIN_ID).expect("重新启用");
    let old_after_enable = runtime.dispatch_host_call(
        &fresh.token.instance_id,
        call_payload(&fresh.request, 100, "clipboard.readText", json!({})),
    );
    assert_result_error(&old_after_enable, ErrorCode::Unavailable);
    assert_eq!(services.clipboard_reads.load(Ordering::SeqCst), 2);
    let descriptor3 = manager
        .resolve_plugin_runtime(PLUGIN_ID)
        .expect("重新启用后描述符");
    let after_enable = runtime
        .open_instance(&descriptor3, &NshLaunch::empty("panel"))
        .expect("重新启用后新实例");
    assert!(after_enable.token.binding_epoch > fresh.token.binding_epoch);
    assert!(after_enable.token.epoch >= descriptor3.authorization.epoch);
    let enabled_ok = runtime.dispatch_host_call(
        &after_enable.token.instance_id,
        call_payload(
            &after_enable.request,
            101,
            "storage.set",
            json!({"key": "enabled", "value": "ok"}),
        ),
    );
    assert_result_ok(&enabled_ok);
}

/// 版本切换与卸载重装即使权限集合相同，旧 NSH 令牌也必须永久失效且不能复活。
#[test]
fn version_switch_and_reinstall_never_revive_old_nsh_tokens() {
    let workspace = TestWorkspace::new("p25p4-version-reinstall");
    let services = RecordingServices::new();
    let (manager, runtime, descriptor) = install_variant_without_lifecycle(
        &workspace,
        services.clone(),
        "1.0.0",
        &["storage", "clipboard.read"],
        None,
    );
    let old = runtime
        .open_instance(&descriptor, &NshLaunch::empty("panel"))
        .expect("打开 v1 实例");
    let old_binding = old.token.binding_epoch;

    let v2_path = write_variant_package(&workspace, "2.0.0", &["storage", "clipboard.read"], None);
    let report = manager
        .preflight(PackageSource::local(&v2_path))
        .expect("预检 v2");
    manager
        .confirm_install(
            &report.preflight_id,
            &InstallApproval::all(&report.manifest),
        )
        .expect("升级 v2");
    let descriptor_v2 = manager
        .resolve_plugin_runtime(PLUGIN_ID)
        .expect("v2 描述符");
    let (_, v2_binding) = manager
        .authorization_with_binding(PLUGIN_ID)
        .expect("v2 绑定");
    assert!(v2_binding > old_binding);
    assert!(descriptor_v2.authorization.epoch > descriptor.authorization.epoch);
    let stale_v1 = runtime.dispatch_host_call(
        &old.token.instance_id,
        call_payload(&old.request, 102, "storage.get", json!({"key": "x"})),
    );
    assert_result_error(&stale_v1, ErrorCode::PermissionDenied);
    assert_eq!(
        runtime
            .instance_status(&old.token.instance_id)
            .map(|(status, _)| status),
        Some(InstanceStatus::Stopped)
    );
    let v2 = runtime
        .open_instance(&descriptor_v2, &NshLaunch::empty("panel"))
        .expect("打开 v2 实例");
    assert_eq!(v2.token.binding_epoch, v2_binding);
    assert_eq!(v2.token.epoch, descriptor_v2.authorization.epoch);
    let v2_ok = runtime.dispatch_host_call(
        &v2.token.instance_id,
        call_payload(&v2.request, 103, "storage.get", json!({"key": "x"})),
    );
    assert_result_ok(&v2_ok);

    // 卸载后重装同版本：旧 v2 实例即使仍被记录为 live，也因绑定代次不同被拒绝。
    manager.uninstall_plugin(PLUGIN_ID).expect("卸载");
    let stale_uninstalled = runtime.dispatch_host_call(
        &v2.token.instance_id,
        call_payload(&v2.request, 104, "storage.get", json!({"key": "x"})),
    );
    assert_result_error(&stale_uninstalled, ErrorCode::PermissionDenied);
    assert_eq!(
        runtime
            .instance_status(&v2.token.instance_id)
            .map(|(status, _)| status),
        Some(InstanceStatus::Stopped)
    );
    let report = manager
        .preflight(PackageSource::local(&v2_path))
        .expect("重装预检");
    manager
        .confirm_install(
            &report.preflight_id,
            &InstallApproval::all(&report.manifest),
        )
        .expect("重装 v2");
    let descriptor_reinstall = manager
        .resolve_plugin_runtime(PLUGIN_ID)
        .expect("重装描述符");
    let (_, reinstall_binding) = manager
        .authorization_with_binding(PLUGIN_ID)
        .expect("重装绑定");
    assert!(reinstall_binding > v2_binding);
    let stale_after_reinstall = runtime.dispatch_host_call(
        &v2.token.instance_id,
        call_payload(&v2.request, 105, "storage.get", json!({"key": "x"})),
    );
    assert_result_error(&stale_after_reinstall, ErrorCode::Unavailable);
    let reinstalled = runtime
        .open_instance(&descriptor_reinstall, &NshLaunch::empty("panel"))
        .expect("重装后实例");
    assert_eq!(reinstalled.token.binding_epoch, reinstall_binding);
    assert_ne!(reinstalled.token.instance_id, v2.token.instance_id);
    let reinstalled_ok = runtime.dispatch_host_call(
        &reinstalled.token.instance_id,
        call_payload(
            &reinstalled.request,
            106,
            "storage.get",
            json!({"key": "x"}),
        ),
    );
    assert_result_ok(&reinstalled_ok);
}

/// NshPanel 重开前刷新描述符：同绑定代次下允许纯新增授权刷新到新 epoch，
/// 撤销重授、禁用重启或版本变化等失效边界必须拒绝且不改写描述符。
#[test]
fn refresh_descriptor_authorization_follows_binding_continuity_only() {
    let workspace = TestWorkspace::new("p25p5-refresh-descriptor");
    let services = RecordingServices::new();
    let (manager, runtime, descriptor) = install_variant_without_lifecycle(
        &workspace,
        services,
        "1.0.0",
        &["storage", "clipboard.read"],
        None,
    );
    let initial = runtime
        .open_instance(&descriptor, &NshLaunch::empty("panel"))
        .expect("打开初始实例");
    let expected_binding = initial.token.binding_epoch;
    let initial_epoch = descriptor.authorization.epoch;
    let granted = manager
        .grant_permission(PLUGIN_ID, "clipboard.read")
        .expect("纯新增授权");
    assert!(granted.epoch > initial_epoch);

    let mut refreshed = descriptor.clone();
    runtime
        .refresh_descriptor_authorization(&mut refreshed, expected_binding)
        .expect("同绑定代次下应刷新描述符");
    assert_eq!(refreshed.authorization.epoch, granted.epoch);
    assert!(refreshed.authorization.has_permission("clipboard.read"));
    let reopened = runtime
        .open_instance(&refreshed, &NshLaunch::empty("panel"))
        .expect("刷新后重开实例");
    assert_eq!(reopened.token.binding_epoch, expected_binding);
    assert_eq!(reopened.token.epoch, granted.epoch);

    // 撤销后绑定代次推进：旧绑定刷新必须拒绝且不改写描述符。
    manager
        .revoke_permission(PLUGIN_ID, "clipboard.read")
        .expect("撤销权限");
    let epoch_before_failed_refresh = refreshed.authorization.epoch;
    let error = runtime
        .refresh_descriptor_authorization(&mut refreshed, expected_binding)
        .expect_err("撤销后旧绑定不得刷新");
    assert_eq!(error.kind(), NshErrorKind::PermissionDenied);
    assert_eq!(refreshed.authorization.epoch, epoch_before_failed_refresh);

    // 撤销后重新授予即使权限集合恢复，旧绑定仍不得刷新或重开。
    manager
        .grant_permission(PLUGIN_ID, "clipboard.read")
        .expect("重新授予");
    assert!(
        runtime
            .refresh_descriptor_authorization(&mut refreshed, expected_binding)
            .is_err()
    );
    let fresh_descriptor = manager
        .resolve_plugin_runtime(PLUGIN_ID)
        .expect("重授后描述符");
    let fresh = runtime
        .open_instance(&fresh_descriptor, &NshLaunch::empty("panel"))
        .expect("重授后新实例");
    assert!(fresh.token.binding_epoch > expected_binding);

    // 禁用再启用同样推进绑定；版本切换更新版本并拒绝旧绑定刷新。
    let fresh_binding = fresh.token.binding_epoch;
    manager.disable_plugin(PLUGIN_ID).expect("禁用");
    manager.enable_plugin(PLUGIN_ID).expect("启用");
    let mut after_enable = manager
        .resolve_plugin_runtime(PLUGIN_ID)
        .expect("启用后描述符");
    assert!(
        runtime
            .refresh_descriptor_authorization(&mut after_enable, fresh_binding)
            .is_err(),
        "禁用重启后旧绑定不得刷新"
    );
    let (_, after_enable_binding) = manager
        .authorization_with_binding(PLUGIN_ID)
        .expect("启用后绑定");
    runtime
        .refresh_descriptor_authorization(&mut after_enable, after_enable_binding)
        .expect("当前绑定可刷新启用后的描述符");
    let before_update = after_enable.authorization.epoch;
    let v2_path = write_variant_package(&workspace, "2.0.0", &["storage", "clipboard.read"], None);
    let report = manager
        .preflight(PackageSource::local(&v2_path))
        .expect("预检 v2");
    manager
        .confirm_install(
            &report.preflight_id,
            &InstallApproval::all(&report.manifest),
        )
        .expect("升级 v2");
    let (updated_snapshot, _) = manager
        .authorization_with_binding(PLUGIN_ID)
        .expect("v2 绑定");
    assert!(updated_snapshot.epoch > before_update);
    let mut stale_version = after_enable;
    assert!(
        runtime
            .refresh_descriptor_authorization(&mut stale_version, after_enable_binding)
            .is_err(),
        "版本切换后旧描述符不得刷新重开"
    );
}
