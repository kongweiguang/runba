// @author kongweiguang

//! P25j 交互调度单独回归：队列受理/完成/超时/取消、真实脚本/NSH 插件权限与
//! command.invoke 目标执行。所有测试使用系统临时隔离目录与内存队列，不访问真实
//! 桌面、剪贴板、网络或用户数据。

use std::fs;
use std::io::{Cursor, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

use runba_application::CancelToken;
use runba_contracts::{Context, ContextKind, ErrorCode, HostCallResultStatus};
use runba_infrastructure::{
    LogConfig, SqliteConfig, StorageEnvironment, StoragePaths, StorageService,
};
use runba_nsh_runtime::{HostServiceError, NshLaunch};
use runba_plugin_host::WindowAction;
use serde_json::{Value, json};
use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, ZipWriter};

use crate::launcher::integration::{PluginCallResult, PluginIntegration};
use crate::launcher::plugins::LivePlugins;

use super::{
    InteractionDispatchQueue, InteractionRequestKind, InteractionSourceBinding, InvocationScope,
    ScriptSourceIdentity,
};

static TEST_COUNTER: AtomicU64 = AtomicU64::new(1);

/// 独立临时测试根；只写系统临时目录，Drop 时删除。
struct TempRoot {
    path: PathBuf,
}

impl TempRoot {
    /// 创建带进程/序号/UUID 的唯一隔离根，避免并发测试共享数据。
    fn new(label: &str) -> Self {
        let path = std::env::temp_dir().join(format!(
            "runba-p25j-{label}-{}-{}-{}",
            std::process::id(),
            TEST_COUNTER.fetch_add(1, Ordering::Relaxed),
            runba_plugin_host::new_uuid()
        ));
        fs::create_dir_all(&path).expect("创建隔离测试目录");
        Self { path }
    }

    /// 返回临时根路径。
    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TempRoot {
    /// 清理临时测试目录；清理失败不覆盖断言失败信息。
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

/// 构造字段完整的测试上下文；只用于队列/校验断言，不关联真实插件文件。
fn context(
    plugin_id: &str,
    instance_id: &str,
    generation: u64,
) -> runba_plugin_host::HostAccessContext {
    runba_plugin_host::HostAccessContext {
        plugin_id: plugin_id.to_owned(),
        plugin_version: "1.0.0".to_owned(),
        command_id: "run".to_owned(),
        request_id: "request-p25j".to_owned(),
        instance_id: instance_id.to_owned(),
        generation,
        data_dir: PathBuf::from("runba-test-placeholder"),
        dark: false,
    }
}

/// 轮询等待条件成立；只用于测试等待后台线程投递队列，不使用固定长睡眠。
fn wait_until(timeout: Duration, mut probe: impl FnMut() -> bool) -> bool {
    let deadline = Instant::now() + timeout;
    loop {
        if probe() {
            return true;
        }
        if Instant::now() >= deadline {
            return false;
        }
        thread::sleep(Duration::from_millis(5));
    }
}

/// 在内存中构造真实 `.runba` ZIP 包，清单与入口均由调用方提供。
fn build_package(manifest: &Value, files: &[(&str, &[u8])]) -> Vec<u8> {
    let mut writer = ZipWriter::new(Cursor::new(Vec::new()));
    let options = SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);
    writer.start_file("plugin.json", options).expect("写清单");
    writer
        .write_all(&serde_json::to_vec(manifest).expect("编码清单"))
        .expect("写清单内容");
    for (name, bytes) in files {
        writer.start_file(*name, options).expect("写包内文件");
        writer.write_all(bytes).expect("写文件内容");
    }
    writer.finish().expect("完成 ZIP").into_inner()
}

/// 安装真实测试插件并返回回执；所有文件写入隔离根，不触碰正式插件目录。
fn install_plugin(
    live: &LivePlugins,
    root: &Path,
    name: &str,
    manifest: &Value,
    files: &[(&str, &[u8])],
) -> runba_plugin_manager::InstallReceipt {
    let engine = live.engine().expect("插件引擎已初始化");
    let package_path = root.join(format!("{name}.runba"));
    fs::write(&package_path, build_package(manifest, files)).expect("写测试包");
    let report = engine.preflight(&package_path).expect("预检测试包");
    engine
        .confirm(&report.preflight_id, report.required_approval)
        .expect("确认安装测试包")
}

/// 启动隔离 LivePlugins 与共享 Tokio 句柄；Test 环境仍拒绝所有 OS 系统能力。
fn open_live(root: &Path) -> (Arc<LivePlugins>, tokio::runtime::Runtime, StoragePaths) {
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .expect("创建测试 Tokio 运行时");
    let handle = runtime.handle().clone();
    let paths = StoragePaths::under_root(StorageEnvironment::Test, root).expect("隔离存储路径");
    let storage = StorageService::open_blocking(
        handle.clone(),
        paths.clone(),
        SqliteConfig::default(),
        LogConfig::default(),
    )
    .expect("打开隔离存储");
    let live = Arc::new(LivePlugins::new());
    live.initialize_services(handle, storage, paths.clone())
        .expect("初始化隔离插件组合");
    (live, runtime, paths)
}

/// 启动来源脚本插件命令并返回结果接收端；实际走 `start_execute` 生产路径。
fn start_source_command(
    live: &LivePlugins,
    command_id: &str,
    query: &str,
) -> mpsc::Receiver<PluginCallResult> {
    let command = live
        .commands()
        .into_iter()
        .find(|command| {
            command.plugin_id == "dev.runba.p25j.source" && command.command_id == command_id
        })
        .expect("来源命令存在");
    let (sender, receiver) = mpsc::channel();
    let done = Box::new(move |result| {
        let _ = sender.send(result);
    });
    live.start_execute(&command.item, None, query, done);
    receiver
}

/// 构造最小合法脚本清单；命令统一使用 action 模式以接受空/文本上下文。
fn script_manifest(id: &str, permissions: &[&str]) -> Value {
    json!({
        "schemaVersion": 1,
        "id": id,
        "name": "P25j 测试插件",
        "version": "1.0.0",
        "description": "P25j interaction isolated fixture",
        "author": "Runba Test",
        "license": "MIT",
        "apiVersion": 1,
        "minHostVersion": "0.1.0",
        "platforms": ["windows", "macos", "linux"],
        "runtime": "script",
        "entry": "dist/main.js",
        "commands": [{
            "id": "run",
            "title": "运行",
            "accepts": ["text", "empty"],
            "mode": "action"
        }],
        "permissions": permissions
    })
}

/// 安装来源脚本与目标脚本真实测试插件，返回来源/目标插件 ID。
fn install_source_and_target(live: &LivePlugins, root: &Path) -> (&'static str, &'static str) {
    let target_id = "dev.runba.p25j.target";
    let source_id = "dev.runba.p25j.source";
    let target_manifest = script_manifest(target_id, &[]);
    let target_source = r#"globalThis.runbaMain = async function (request) {
  await runbaHost.call("logger.log", { level: "info", message: "p25j-target-executed" });
  return { kind: "none" };
};"#;
    install_plugin(
        live,
        root,
        "p25j-target",
        &target_manifest,
        &[("dist/main.js", target_source.as_bytes())],
    );
    let mut source_manifest = script_manifest(
        source_id,
        &["window", "command.invoke:dev.runba.p25j.target"],
    );
    source_manifest["commands"][0]["permissions"] =
        json!(["window", "command.invoke:dev.runba.p25j.target"]);
    let source = r#"globalThis.runbaMain = async function (request) {
  const op = String(request.context && request.context.text ? request.context.text : "");
  if (op === "invoke") {
    await runbaHost.call("command.invoke", { pluginId: "dev.runba.p25j.target", commandId: "run" });
    await runbaHost.call("logger.log", { level: "info", message: "p25j-source-invoked" });
    return { kind: "none" };
  }
  if (op === "hide" || op === "detach") {
    try {
      await runbaHost.call(op === "hide" ? "window.hide" : "window.detach", {});
      await runbaHost.call("logger.log", { level: "info", message: "p25j-window-ok" });
    } catch (error) {
      await runbaHost.call("logger.log", { level: "info", message: "p25j-window-error:" + String(error && error.code || error) });
    }
    return { kind: "none" };
  }
  return { kind: "none" };
};"#;
    install_plugin(
        live,
        root,
        "p25j-source",
        &source_manifest,
        &[("dist/main.js", source.as_bytes())],
    );
    (source_id, target_id)
}

/// 错误码匹配辅助：只返回稳定码字符串，便于断言不依赖错误文案。
fn assert_error_code(error: &HostServiceError, expected: ErrorCode) {
    assert_eq!(error.code, expected, "错误码不符：{error:?}");
}

/// 主线程受理到完成之间必须分离：仅 accept 不唤醒后台；complete 才放行。
#[test]
fn acceptance_and_completion_are_distinct_and_main_thread_never_blocks() {
    let queue = InteractionDispatchQueue::with_timeout(Duration::from_secs(2));
    let worker_queue = queue.clone();
    let source = context("dev.runba.p25j.a", "instance-a", 1);
    let worker = thread::spawn(move || worker_queue.window_action(&source, WindowAction::Hide));
    assert!(wait_until(Duration::from_secs(2), || queue.pending_count() == 1));
    let requests = queue.take_requests();
    assert_eq!(requests.len(), 1);
    let request = &requests[0];
    assert_eq!(request.source_context().plugin_id, "dev.runba.p25j.a");
    assert!(matches!(
        request.kind(),
        InteractionRequestKind::WindowAction(WindowAction::Hide)
    ));
    assert_eq!(queue.stats().accepted, 0);
    assert!(
        !worker.is_finished(),
        "主线程取走请求后，未 accept 前不得放行后台调用"
    );
    let request = requests.into_iter().next().expect("请求存在");
    let accepted = request.accept().expect("应可受理");
    assert_eq!(queue.stats().accepted, 1);
    assert_eq!(queue.stats().completed, 0);
    assert!(
        !worker.is_finished(),
        "仅受理不得冒充窗口动作已完成，后台必须继续等待"
    );
    assert!(accepted.complete(Ok(())));
    worker
        .join()
        .expect("等待后台线程")
        .expect("完成后应返回成功");
    let stats = queue.stats();
    assert_eq!(stats.accepted, 1);
    assert_eq!(stats.completed, 1);
    assert_eq!(queue.active_count(), 0);
}

/// 超时应覆盖尚未受理与已受理未完成两种情况，并取消目标令牌、唤醒等待线程。
#[test]
fn timeout_before_or_after_accept_wakes_waiter_and_cancels_token() {
    let pending_queue = InteractionDispatchQueue::with_timeout(Duration::from_millis(80));
    let worker_queue = pending_queue.clone();
    let source = context("dev.runba.p25j.a", "instance-timeout", 1);
    let worker = thread::spawn(move || worker_queue.window_action(&source, WindowAction::Hide));
    let error = worker
        .join()
        .expect("等待后台线程")
        .expect_err("无人受理必须超时");
    assert_error_code(&error, ErrorCode::Timeout);
    assert_eq!(pending_queue.pending_count(), 0);
    assert_eq!(pending_queue.active_count(), 0);
    assert_eq!(pending_queue.stats().timed_out, 1);

    let queue = InteractionDispatchQueue::with_timeout(Duration::from_millis(100));
    let worker_queue = queue.clone();
    let source = context("dev.runba.p25j.a", "instance-accepted-timeout", 1);
    let worker = thread::spawn(move || worker_queue.window_action(&source, WindowAction::Detach));
    assert!(wait_until(Duration::from_secs(2), || queue.pending_count() == 1));
    let request = queue.take_requests().pop().expect("请求存在");
    let accepted = request.accept().expect("应可受理");
    let token = accepted.cancel_token();
    assert!(!token.is_cancelled());
    let error = worker
        .join()
        .expect("等待后台线程")
        .expect_err("受理后未完成也必须超时");
    assert_error_code(&error, ErrorCode::Timeout);
    assert!(token.is_cancelled(), "超时必须取消目标执行令牌");
    assert!(accepted.is_cancelled());
    assert!(!accepted.complete(Ok(())), "超时后的迟到完成不得成功");
    let stats = queue.stats();
    assert_eq!(stats.accepted, 1);
    assert_eq!(stats.timed_out, 1);
    assert_eq!(stats.completed, 0);
    assert_eq!(queue.active_count(), 0);
}

/// 按来源/目标插件取消必须立即唤醒等待者并取消已受理令牌，不影响无关插件。
#[test]
fn cancel_for_plugin_wakes_waiters_and_preserves_unrelated_requests() {
    let queue = InteractionDispatchQueue::with_timeout(Duration::from_secs(2));
    let first_queue = queue.clone();
    let first_source = context("dev.runba.p25j.a", "instance-a", 1);
    let first = thread::spawn(move || first_queue.window_action(&first_source, WindowAction::Hide));
    let second_queue = queue.clone();
    let second_source = context("dev.runba.p25j.b", "instance-b", 1);
    let second =
        thread::spawn(move || second_queue.window_action(&second_source, WindowAction::Hide));
    assert!(wait_until(Duration::from_secs(2), || queue.pending_count() == 2));
    queue.cancel_for_plugin("dev.runba.p25j.a");
    let error = first
        .join()
        .expect("等待 a 线程")
        .expect_err("来源插件取消必须失败");
    assert_error_code(&error, ErrorCode::Unavailable);
    assert_eq!(queue.pending_count(), 1, "无关插件请求不得被取消");
    let requests = queue.take_requests();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].source_context().plugin_id, "dev.runba.p25j.b");
    let accepted = requests
        .into_iter()
        .next()
        .expect("请求存在")
        .accept()
        .expect("受理");
    queue.cancel_for_plugin("dev.runba.p25j.c");
    assert!(
        !accepted.is_cancelled(),
        "其他插件取消不得影响当前已受理请求"
    );
    assert!(accepted.complete(Ok(())));
    second.join().expect("等待 b 线程").expect("b 应完成");
    assert_eq!(queue.stats().completed, 1);
}

/// 来源脚本请求取消令牌在等待主线程期间被取消时，队列立即唤醒等待者并撤销排队项。
#[test]
fn source_script_cancellation_wakes_pending_request_without_main_thread() {
    let queue = InteractionDispatchQueue::with_timeout(Duration::from_secs(2));
    let worker_queue = queue.clone();
    let cancel = CancelToken::new();
    let worker_cancel = cancel.clone();
    let worker = thread::spawn(move || {
        let source = context("dev.runba.p25j.source-cancel", "instance-cancel", 1);
        let identity = ScriptSourceIdentity {
            plugin_id: source.plugin_id.clone(),
            plugin_version: source.plugin_version.clone(),
            command_id: source.command_id.clone(),
            request_id: source.request_id.clone(),
            instance_id: source.instance_id.clone(),
            generation: source.generation,
        };
        let _guard = worker_queue.enter_script_source(identity, Some(worker_cancel));
        worker_queue.invoke_command(&source, "dev.runba.p25j.other", "run")
    });
    assert!(wait_until(Duration::from_secs(2), || queue.pending_count() == 1));
    cancel.cancel();
    let error = worker
        .join()
        .expect("等待后台线程")
        .expect_err("来源取消必须失败");
    assert_error_code(&error, ErrorCode::Unavailable);
    assert_eq!(queue.pending_count(), 0);
    assert_eq!(queue.active_count(), 0);
    assert_eq!(queue.stats().cancelled, 1);
}

/// 自身调用、循环链、深度上限与声明动作自调用策略均在入队前拒绝/放行。
#[test]
fn loop_depth_and_declared_self_invoke_guards_are_enforced() {
    let queue = InteractionDispatchQueue::with_timeout(Duration::from_secs(2));
    let source = context("dev.runba.p25j.a", "instance-a", 1);
    let self_error = queue
        .invoke_command(&source, "dev.runba.p25j.a", "run")
        .expect_err("普通宿主调用不得指向自身");
    assert_error_code(&self_error, ErrorCode::PermissionDenied);

    let _cycle_scope = InvocationScope::enter(vec![
        "dev.runba.p25j.b".to_owned(),
        "dev.runba.p25j.a".to_owned(),
    ]);
    let source_b = context("dev.runba.p25j.b", "instance-b", 1);
    let cycle_error = queue
        .invoke_command(&source_b, "dev.runba.p25j.a", "run")
        .expect_err("链中已存在目标插件必须按循环拒绝");
    assert_error_code(&cycle_error, ErrorCode::Conflict);
    drop(_cycle_scope);

    let _depth_scope = InvocationScope::enter(vec![
        "dev.runba.p25j.a".to_owned(),
        "dev.runba.p25j.b".to_owned(),
        "dev.runba.p25j.c".to_owned(),
        "dev.runba.p25j.d".to_owned(),
    ]);
    let source_d = context("dev.runba.p25j.d", "instance-d", 1);
    let depth_error = queue
        .invoke_command(&source_d, "dev.runba.p25j.e", "run")
        .expect_err("超过最大调用深度必须拒绝");
    assert_error_code(&depth_error, ErrorCode::ResourceLimit);
    drop(_depth_scope);

    let declared_scope = InvocationScope::enter(vec!["dev.runba.p25j.a".to_owned()]);
    let declared_guard =
        InteractionDispatchQueue::enter_declared_action("dev.runba.p25j.a", "1.0.0", "origin", 1);
    let same_error = queue
        .invoke_command(&source, "dev.runba.p25j.a", "origin")
        .expect_err("声明动作调用同命令自递归必须拒绝");
    assert_error_code(&same_error, ErrorCode::PermissionDenied);
    drop(declared_guard);
    drop(declared_scope);
    let worker_queue = queue.clone();
    let source_for_worker = source.clone();
    let worker = thread::spawn(move || {
        let _scope = InvocationScope::enter(vec!["dev.runba.p25j.a".to_owned()]);
        let _guard = InteractionDispatchQueue::enter_declared_action(
            "dev.runba.p25j.a",
            "1.0.0",
            "origin",
            1,
        );
        worker_queue.invoke_command(&source_for_worker, "dev.runba.p25j.a", "other")
    });
    assert!(wait_until(Duration::from_secs(2), || queue.pending_count() == 1));
    let request = queue
        .take_requests()
        .pop()
        .expect("声明动作自调用应进入队列");
    assert!(matches!(
        request.kind(),
        InteractionRequestKind::InvokeCommand { target_plugin, .. }
            if target_plugin == "dev.runba.p25j.a"
    ));
    assert!(request.reject(HostServiceError::new(ErrorCode::Conflict, "测试收尾拒绝",)));
    let error = worker
        .join()
        .expect("等待线程")
        .expect_err("主线程拒绝后应返回错误");
    assert_error_code(&error, ErrorCode::Conflict);
}

/// 声明式动作自调用只跳过“command.invoke:自身”权限字符串要求，真实执行自身另一命令；
/// 跨插件目标、同命令递归、失效代次与深度限制仍严格拒绝。
#[test]
fn declared_action_self_invoke_real_plugin_keeps_permission_and_recursion_guards() {
    let temp = TempRoot::new("declared-self");
    let (live, runtime, _paths) = open_live(temp.path());
    let plugin_id = "dev.runba.p25j.declared";
    let manifest = json!({
        "schemaVersion": 1,
        "id": plugin_id,
        "name": "P25j 声明动作插件",
        "version": "1.0.0",
        "description": "P25j declared self invoke fixture",
        "author": "Runba Test",
        "license": "MIT",
        "apiVersion": 1,
        "minHostVersion": "0.1.0",
        "platforms": ["windows", "macos", "linux"],
        "runtime": "script",
        "entry": "dist/main.js",
        "commands": [
            {
                "id": "origin",
                "title": "来源命令",
                "accepts": ["empty", "text"],
                "mode": "action",
                "permissions": ["storage"]
            },
            {
                "id": "other",
                "title": "目标命令",
                "accepts": ["empty", "text"],
                "mode": "action",
                "permissions": ["storage"]
            }
        ],
        "permissions": ["storage"]
    });
    let source = r#"globalThis.runbaMain = async function () {
  await runbaHost.call("logger.log", { level: "info", message: "p25j-declared-self-executed" });
  return { kind: "none" };
};"#;
    install_plugin(
        &live,
        temp.path(),
        "p25j-declared",
        &manifest,
        &[("dist/main.js", source.as_bytes())],
    );
    let engine = live.engine().expect("引擎");
    let snapshot = engine.manager().authorization(plugin_id).expect("授权快照");
    let descriptor = engine.resolve_descriptor(plugin_id).expect("描述符");
    let data_dir = engine
        .manager()
        .plugin_data_dir(plugin_id)
        .expect("数据目录");
    let context = runba_plugin_host::HostAccessContext {
        plugin_id: plugin_id.to_owned(),
        plugin_version: descriptor.version.clone(),
        command_id: "origin".to_owned(),
        request_id: runba_plugin_host::new_uuid(),
        instance_id: runba_plugin_host::new_uuid(),
        generation: snapshot.epoch,
        data_dir,
        dark: false,
    };
    let queue = live.interaction_queue();
    let worker_queue = queue.clone();
    let worker_context = context.clone();
    let worker_plugin = plugin_id.to_owned();
    let worker_version = descriptor.version.clone();
    let worker_epoch = snapshot.epoch;
    let worker = thread::spawn(move || {
        let _scope = InvocationScope::enter(vec![worker_plugin.clone()]);
        let _guard = InteractionDispatchQueue::enter_declared_action(
            &worker_plugin,
            &worker_version,
            "origin",
            worker_epoch,
        );
        worker_queue.invoke_command(&worker_context, &worker_plugin, "other")
    });
    assert!(wait_until(Duration::from_secs(2), || queue.pending_count() == 1));
    let request = queue.take_requests().pop().expect("声明动作请求应入队");
    assert!(matches!(
        request.source_binding(),
        InteractionSourceBinding::DeclaredAction { .. }
    ));
    assert_eq!(
        request.invocation_chain(),
        &[plugin_id.to_owned(), plugin_id.to_owned()]
    );
    live.validate_interaction_request(&request)
        .expect("声明动作自调用不得被自身 command.invoke 权限要求拒绝");
    let target = live
        .validate_invoked_command(plugin_id, "other")
        .expect("自身目标命令存在");
    let chain = request.invocation_chain().to_vec();
    let accepted = request.accept().expect("应可受理");
    live.dispatch_invoked_command(target, chain, accepted);
    worker.join().expect("等待线程").expect("自调用目标应成功");
    let logs = live.engine().expect("引擎").host_service_stack().logs();
    assert!(
        logs.iter()
            .any(|entry| entry.message == "p25j-declared-self-executed"),
        "声明动作自调用必须执行目标命令：{logs:?}"
    );

    // 跨插件声明动作没有授予目标 command.invoke 权限仍必须拒绝，不得借用自调用策略。
    let cross_context = runba_plugin_host::HostAccessContext {
        plugin_id: plugin_id.to_owned(),
        plugin_version: descriptor.version.clone(),
        command_id: "origin".to_owned(),
        request_id: runba_plugin_host::new_uuid(),
        instance_id: runba_plugin_host::new_uuid(),
        generation: snapshot.epoch,
        data_dir: context.data_dir.clone(),
        dark: false,
    };
    let worker_queue = queue.clone();
    let worker_plugin = plugin_id.to_owned();
    let worker_version = descriptor.version.clone();
    let worker_epoch = snapshot.epoch;
    let cross = thread::spawn(move || {
        let _scope = InvocationScope::enter(vec![worker_plugin.clone()]);
        let _guard = InteractionDispatchQueue::enter_declared_action(
            &worker_plugin,
            &worker_version,
            "origin",
            worker_epoch,
        );
        worker_queue.invoke_command(&cross_context, "dev.runba.p25j.other", "other")
    });
    assert!(wait_until(Duration::from_secs(2), || queue.pending_count() == 1));
    let request = queue.take_requests().pop().expect("跨插件请求应入队");
    let error = live
        .validate_interaction_request(&request)
        .expect_err("声明动作跨插件调用仍须目标权限");
    assert_error_code(&error, ErrorCode::PermissionDenied);
    assert!(request.reject(error));
    let error = cross
        .join()
        .expect("等待跨插件线程")
        .expect_err("跨插件调用必须失败");
    assert_error_code(&error, ErrorCode::PermissionDenied);

    // 声明动作自调用仍受调用链深度上限约束，不允许通过自身插件 ID 重复绕过。
    let deep_scope = InvocationScope::enter(vec![
        plugin_id.to_owned(),
        "dev.runba.p25j.a".to_owned(),
        "dev.runba.p25j.b".to_owned(),
    ]);
    let deep_guard = InteractionDispatchQueue::enter_declared_action(
        plugin_id,
        &descriptor.version,
        "origin",
        snapshot.epoch,
    );
    let deep_error = queue
        .invoke_command(&context, plugin_id, "other")
        .expect_err("声明动作自调用也必须受最大深度限制");
    assert_error_code(&deep_error, ErrorCode::ResourceLimit);
    drop(deep_guard);
    drop(deep_scope);

    // 已排队后插件停止/换代：旧 epoch 的声明动作自调用必须失效，不得执行目标命令。
    let stale_context = runba_plugin_host::HostAccessContext {
        plugin_id: plugin_id.to_owned(),
        plugin_version: descriptor.version.clone(),
        command_id: "origin".to_owned(),
        request_id: runba_plugin_host::new_uuid(),
        instance_id: runba_plugin_host::new_uuid(),
        generation: snapshot.epoch,
        data_dir: context.data_dir.clone(),
        dark: false,
    };
    let worker_queue = queue.clone();
    let worker_plugin = plugin_id.to_owned();
    let worker_version = descriptor.version.clone();
    let worker_epoch = snapshot.epoch;
    let stale = thread::spawn(move || {
        let _scope = InvocationScope::enter(vec![worker_plugin.clone()]);
        let _guard = InteractionDispatchQueue::enter_declared_action(
            &worker_plugin,
            &worker_version,
            "origin",
            worker_epoch,
        );
        worker_queue.invoke_command(&stale_context, &worker_plugin, "other")
    });
    assert!(wait_until(Duration::from_secs(2), || queue.pending_count() == 1));
    let request = queue.take_requests().pop().expect("失效夹具请求应入队");
    live.engine()
        .expect("引擎")
        .manager()
        .stop_plugin(plugin_id, runba_plugin_manager::StopReason::Manual)
        .expect("停止插件推进 epoch");
    let error = live
        .validate_interaction_request(&request)
        .expect_err("换代后的声明动作自调用必须拒绝");
    assert_error_code(&error, ErrorCode::PermissionDenied);
    assert!(request.reject(error));
    let error = stale
        .join()
        .expect("等待失效线程")
        .expect_err("失效代次必须失败");
    assert_error_code(&error, ErrorCode::PermissionDenied);

    live.shutdown();
    runtime.shutdown_timeout(Duration::from_millis(500));
}

/// 实例调用链支持快照读取、取回移除与重新绑定，重建迁移不会留下旧实例键。
#[test]
fn instance_chain_snapshot_take_and_rebind_are_explicit() {
    let queue = InteractionDispatchQueue::new();
    let chain = vec!["dev.runba.p25j.a".to_owned(), "dev.runba.p25j.b".to_owned()];
    queue.bind_instance_chain("old-instance", chain.clone());
    assert_eq!(queue.instance_chain("old-instance"), Some(chain.clone()));
    assert_eq!(queue.instance_chain("old-instance"), Some(chain.clone()));
    let taken = queue.take_instance_chain("old-instance");
    assert_eq!(taken, Some(chain.clone()));
    assert!(queue.instance_chain("old-instance").is_none());
    assert!(queue.take_instance_chain("old-instance").is_none());
    queue.bind_instance_chain("new-instance", chain.clone());
    assert_eq!(queue.instance_chain("new-instance"), Some(chain));
    queue.release_instance_chain("new-instance");
    assert!(queue.instance_chain("new-instance").is_none());
}

/// 关闭单个面板只释放自身末端链，保留其他存活面板的祖先链以维持递归防护；
/// 取消请求能力与显式撤权全量链清理同时保持有效。
#[test]
fn panel_close_preserves_other_live_ancestor_chain_and_revocation_cleans_all() {
    let plugin_a = "dev.runba.p25j.chain.a";
    let plugin_b = "dev.runba.p25j.chain.b";
    let plugin_c = "dev.runba.p25j.chain.c";
    let source = "dev.runba.p25j.chain.source";
    let queue = InteractionDispatchQueue::with_timeout(Duration::from_secs(2));
    queue.bind_instance_chain("panel-a", vec![source.to_owned(), plugin_a.to_owned()]);
    queue.bind_instance_chain(
        "panel-b",
        vec![source.to_owned(), plugin_a.to_owned(), plugin_b.to_owned()],
    );
    queue.bind_instance_chain("panel-c", vec![plugin_a.to_owned(), plugin_c.to_owned()]);

    // 关闭 A 面板：删除 A 自己末尾为 A 的链，但保留 B（A 为祖先）与 C（A 为祖先）。
    queue.cancel_for_plugin(plugin_a);
    assert!(queue.instance_chain("panel-a").is_none());
    assert_eq!(
        queue.instance_chain("panel-b"),
        Some(vec![
            source.to_owned(),
            plugin_a.to_owned(),
            plugin_b.to_owned()
        ])
    );
    assert_eq!(
        queue.instance_chain("panel-c"),
        Some(vec![plugin_a.to_owned(), plugin_c.to_owned()])
    );

    // B 仍存活：反向调用祖先 A 必须在入队前按循环拒绝，不能因 A 面板关闭而放行。
    let source_b = context(plugin_b, "panel-b", 1);
    let conflict = queue
        .invoke_command(&source_b, plugin_a, "run")
        .expect_err("关闭祖先面板后 B 调用 A 仍应 conflict");
    assert_error_code(&conflict, ErrorCode::Conflict);
    assert_eq!(queue.pending_count(), 0);

    // 取消能力不回退：A 作为来源的等待请求仍被取消唤醒，同时不误删其他存活祖先链。
    let worker_queue = queue.clone();
    let worker_source = context(plugin_a, "panel-a", 1);
    let worker = thread::spawn(move || {
        worker_queue.invoke_command(&worker_source, "dev.runba.p25j.chain.other", "run")
    });
    assert!(wait_until(Duration::from_secs(2), || {
        queue.pending_count() == 1
    }));
    queue.cancel_for_plugin(plugin_a);
    let error = worker
        .join()
        .expect("等待取消线程")
        .expect_err("关闭/撤权取消必须唤醒等待请求");
    assert_error_code(&error, ErrorCode::Unavailable);
    assert_eq!(queue.pending_count(), 0);
    assert!(
        queue.instance_chain("panel-b").is_some(),
        "取消 A 的请求不能删除 B 的祖先链"
    );

    // 真正的禁用/卸载/撤权清理入口删除包含 A 的全部链（含 B/C 的祖先引用）。
    queue.revoke_instance_chains_for_plugin(plugin_a);
    assert!(queue.instance_chain("panel-b").is_none());
    assert!(queue.instance_chain("panel-c").is_none());
}

/// LivePlugins 将单面板关闭与真实失效分开接线：普通关闭保留其他活面板祖先链，
/// 禁用/卸载/撤权入口回收包含该插件的链且不误删无关插件链。
#[test]
fn live_plugin_revocation_wires_chain_cleanup_without_affecting_panel_close() {
    let live = LivePlugins::new();
    let queue = live.interaction_queue();
    let plugin_a = "dev.runba.p25j.wire.a";
    let plugin_b = "dev.runba.p25j.wire.b";
    let plugin_c = "dev.runba.p25j.wire.c";
    let source = "dev.runba.p25j.wire.source";
    queue.bind_instance_chain("panel-a", vec![source.to_owned(), plugin_a.to_owned()]);
    queue.bind_instance_chain(
        "panel-b",
        vec![source.to_owned(), plugin_a.to_owned(), plugin_b.to_owned()],
    );
    queue.bind_instance_chain("panel-c", vec![plugin_c.to_owned()]);

    live.cancel_interactions_for_plugin(plugin_a);
    assert!(queue.instance_chain("panel-a").is_none());
    assert!(
        queue.instance_chain("panel-b").is_some(),
        "单面板关闭不能删除 B 的祖先链"
    );
    assert!(queue.instance_chain("panel-c").is_some());

    live.revoke_interactions_for_plugin(plugin_a);
    assert!(
        queue.instance_chain("panel-b").is_none(),
        "真正禁用/卸载/撤权必须回收包含 A 的链"
    );
    assert!(
        queue.instance_chain("panel-c").is_some(),
        "不包含失效插件的链必须保留"
    );

    queue.bind_instance_chain(
        "panel-b2",
        vec![source.to_owned(), plugin_a.to_owned(), plugin_b.to_owned()],
    );
    live.revoke_explicit_resources_for(plugin_a);
    assert!(queue.instance_chain("panel-b2").is_none());
    assert!(queue.instance_chain("panel-c").is_some());
    live.shutdown();
}

/// 真实脚本经生产 start_execute、HostServiceStack 与交互队列调用目标命令：
/// 校验目标前不得完成，目标实际执行并回传后才完成；测试环境无权限仍拒绝。
#[test]
fn real_script_command_invoke_runs_target_and_requires_permission() {
    let temp = TempRoot::new("invoke");
    let (live, runtime, _paths) = open_live(temp.path());
    let (source_id, target_id) = install_source_and_target(&live, temp.path());
    let queue = live.interaction_queue();

    let result_rx = start_source_command(&live, "run", "invoke");
    assert!(wait_until(Duration::from_secs(10), || queue
        .pending_count()
        == 1));
    let request = queue.take_requests().pop().expect("应有命令请求");
    assert!(matches!(
        request.kind(),
        InteractionRequestKind::InvokeCommand { target_plugin, command_id }
            if target_plugin == target_id && command_id == "run"
    ));
    live.validate_interaction_request(&request)
        .expect("来源脚本实例/epoch/权限应有效");
    assert!(matches!(
        request.source_binding(),
        InteractionSourceBinding::Script { .. }
    ));
    let chain = request.invocation_chain().to_vec();
    let accepted = request.accept().expect("应可受理");
    assert_eq!(queue.stats().accepted, 1);
    assert_eq!(queue.stats().completed, 0);
    let target = live
        .validate_invoked_command(target_id, "run")
        .expect("目标命令真实存在");
    live.dispatch_invoked_command(target, chain, accepted);
    let result = result_rx
        .recv_timeout(Duration::from_secs(10))
        .expect("来源命令应完成");
    assert!(
        matches!(result, PluginCallResult::Completed { .. }),
        "{result:?}"
    );
    assert_eq!(queue.stats().completed, 1);
    let logs = live.engine().expect("引擎").host_service_stack().logs();
    assert!(
        logs.iter()
            .any(|entry| entry.message == "p25j-target-executed"),
        "目标命令必须真实执行：{logs:?}"
    );
    assert!(
        logs.iter()
            .any(|entry| entry.message == "p25j-source-invoked"),
        "来源命令应在目标完成后继续：{logs:?}"
    );

    // 无权限插件在 HostServiceStack 前置拒绝，不进入调度队列。
    let denied_id = "dev.runba.p25j.denied";
    let mut denied_manifest = script_manifest(denied_id, &[]);
    denied_manifest["commands"][0]["permissions"] = json!([]);
    let denied_source = r#"globalThis.runbaMain = async function (request) {
  try {
    await runbaHost.call("command.invoke", { pluginId: "dev.runba.p25j.target", commandId: "run" });
    await runbaHost.call("logger.log", { level: "info", message: "p25j-denied-allowed" });
  } catch (error) {
    await runbaHost.call("logger.log", { level: "info", message: "p25j-denied:" + String(error && error.code || error) });
  }
  try {
    await runbaHost.call("window.hide", {});
    await runbaHost.call("logger.log", { level: "info", message: "p25j-denied-window-allowed" });
  } catch (error) {
    await runbaHost.call("logger.log", { level: "info", message: "p25j-denied-window:" + String(error && error.code || error) });
  }
  return { kind: "none" };
};"#;
    install_plugin(
        &live,
        temp.path(),
        "p25j-denied",
        &denied_manifest,
        &[("dist/main.js", denied_source.as_bytes())],
    );
    let denied_command = live
        .commands()
        .into_iter()
        .find(|command| command.plugin_id == denied_id)
        .expect("拒绝夹具命令存在");
    let (sender, receiver) = mpsc::channel();
    live.start_execute(
        &denied_command.item,
        None,
        "",
        Box::new(move |result| {
            let _ = sender.send(result);
        }),
    );
    receiver
        .recv_timeout(Duration::from_secs(10))
        .expect("拒绝夹具应返回");
    assert_eq!(queue.pending_count(), 0, "无权限调用不得进入交互调度队列");
    let denied_logs = live.engine().expect("引擎").host_service_stack().logs();
    assert!(
        denied_logs
            .iter()
            .any(|entry| entry.message == "p25j-denied:permission-denied"),
        "无权限 command.invoke 必须被主服务拒绝：{denied_logs:?}"
    );
    assert!(
        denied_logs
            .iter()
            .any(|entry| entry.message == "p25j-denied-window:permission-denied"),
        "无权限 window.hide 必须被主服务拒绝：{denied_logs:?}"
    );

    let _ = source_id;
    live.shutdown();
    runtime.shutdown_timeout(Duration::from_millis(500));
}

/// 真实脚本 window.hide/detach 经队列由主线程受理后执行并回传；无对应窗口失败可读。
#[test]
fn real_script_window_actions_route_through_queue_and_report_errors() {
    let temp = TempRoot::new("window");
    let (live, runtime, _paths) = open_live(temp.path());
    let (_source_id, _target_id) = install_source_and_target(&live, temp.path());
    let queue = live.interaction_queue();

    for (query, expected_action) in [
        ("hide", WindowAction::Hide),
        ("detach", WindowAction::Detach),
    ] {
        let result_rx = start_source_command(&live, "run", query);
        assert!(wait_until(Duration::from_secs(10), || queue
            .pending_count()
            == 1));
        let request = queue.take_requests().pop().expect("应有窗口请求");
        assert_eq!(
            request.kind(),
            &InteractionRequestKind::WindowAction(expected_action)
        );
        live.validate_interaction_request(&request)
            .expect("窗口权限与脚本来源应有效");
        let accepted = request.accept().expect("应可受理");
        assert!(queue.stats().accepted > 0);
        assert!(accepted.complete(Ok(())));
        let result = result_rx
            .recv_timeout(Duration::from_secs(10))
            .expect("窗口动作脚本应完成");
        assert!(
            matches!(result, PluginCallResult::Completed { .. }),
            "{result:?}"
        );
    }
    let logs = live.engine().expect("引擎").host_service_stack().logs();
    assert!(
        logs.iter()
            .filter(|entry| entry.message == "p25j-window-ok")
            .count()
            >= 2,
        "脚本应感知窗口动作完成：{logs:?}"
    );

    // 脚本请求 window.detach 但来源插件没有对应面板：主线程明确拒绝 not-found。
    let result_rx = start_source_command(&live, "run", "detach");
    assert!(wait_until(Duration::from_secs(10), || queue
        .pending_count()
        == 1));
    let request = queue.take_requests().pop().expect("应有窗口请求");
    live.validate_interaction_request(&request)
        .expect("权限与来源仍有效，失败应发生在真实目标解析");
    assert!(request.reject(HostServiceError::new(
        ErrorCode::NotFound,
        "插件当前没有可分离的窗口",
    )));
    let result = result_rx
        .recv_timeout(Duration::from_secs(10))
        .expect("脚本应收到错误结果");
    assert!(
        matches!(result, PluginCallResult::Completed { .. }),
        "{result:?}"
    );
    let logs = live.engine().expect("引擎").host_service_stack().logs();
    assert!(
        logs.iter()
            .any(|entry| entry.message == "p25j-window-error:not-found"),
        "脚本应收到明确 not-found 而非 unsupported：{logs:?}"
    );

    live.shutdown();
    runtime.shutdown_timeout(Duration::from_millis(500));
}

/// 真实 NSH 实例的 command.invoke 经 HostServices/交互队列运行目标脚本；来源实例
/// 令牌、命令权限与完成回传保持一致。
#[test]
fn real_nsh_command_invoke_validates_instance_and_runs_target() {
    let temp = TempRoot::new("nsh-invoke");
    let (live, runtime, _paths) = open_live(temp.path());
    let (source_id, target_id) = install_source_and_target(&live, temp.path());
    let nsh_id = "dev.runba.p25j.nsh";
    let nsh_manifest = json!({
        "schemaVersion": 1,
        "id": nsh_id,
        "name": "P25j NSH",
        "version": "1.0.0",
        "description": "P25j NSH interaction fixture",
        "author": "Runba Test",
        "license": "MIT",
        "apiVersion": 1,
        "minHostVersion": "0.1.0",
        "platforms": ["windows", "macos", "linux"],
        "runtime": "nsh",
        "entry": "dist/main.js",
        "commands": [{
            "id": "panel",
            "title": "面板",
            "accepts": ["empty"],
            "mode": "view",
            "permissions": ["command.invoke:dev.runba.p25j.target"]
        }],
        "permissions": ["command.invoke:dev.runba.p25j.target"]
    });
    install_plugin(
        &live,
        temp.path(),
        "p25j-nsh",
        &nsh_manifest,
        &[(
            "dist/main.js",
            b"globalThis.runbaMain = async function () { return { kind: \"none\" }; };",
        )],
    );
    let engine = live.engine().expect("引擎");
    let descriptor = engine.resolve_descriptor(nsh_id).expect("NSH 描述符");
    let session = engine
        .nsh_runtime()
        .open_instance(
            &descriptor,
            &NshLaunch {
                command_id: "panel".to_owned(),
                context: Context {
                    kind: ContextKind::Empty,
                    handle: None,
                    handles: None,
                    text: None,
                    url: None,
                },
                locale: None,
                timeout_ms: None,
            },
        )
        .expect("打开 NSH 实例");
    let nsh_runtime = engine.nsh_runtime().clone();
    let instance_id = session.token.instance_id.clone();
    let payload = json!({
        "schemaVersion": 1,
        "type": "host-call",
        "callId": "4c000000-0000-4000-8000-000000000201",
        "requestId": session.request.request_id.as_str(),
        "instanceId": session.request.instance_id.as_str(),
        "generation": session.request.generation,
        "method": "command.invoke",
        "args": { "pluginId": target_id, "commandId": "run" }
    });
    let caller = thread::spawn(move || nsh_runtime.dispatch_host_call(&instance_id, payload));

    let queue = live.interaction_queue();
    assert!(wait_until(Duration::from_secs(10), || queue
        .pending_count()
        == 1));
    let request = queue.take_requests().pop().expect("应有 NSH 命令请求");
    assert!(matches!(
        request.source_binding(),
        InteractionSourceBinding::Nsh
    ));
    live.validate_interaction_request(&request)
        .expect("NSH 实例令牌/epoch/命令权限应有效");
    let chain = request.invocation_chain().to_vec();
    let accepted = request.accept().expect("应可受理");
    let target = live
        .validate_invoked_command(target_id, "run")
        .expect("目标命令存在");
    live.dispatch_invoked_command(target, chain, accepted);
    let result = caller.join().expect("等待 NSH 调用线程");
    assert_eq!(
        result.status,
        HostCallResultStatus::Ok,
        "真实 NSH command.invoke 应返回成功：{result:?}"
    );
    let logs = live.engine().expect("引擎").host_service_stack().logs();
    assert!(
        logs.iter()
            .any(|entry| entry.message == "p25j-target-executed"),
        "NSH 调用的目标命令应真实执行：{logs:?}"
    );
    let _ = source_id;

    // 预取消请求：来源实例停止后校验必须拒绝，不能执行目标命令。
    let descriptor = live
        .engine()
        .expect("引擎")
        .resolve_descriptor(nsh_id)
        .expect("NSH 描述符");
    let session = live
        .engine()
        .expect("引擎")
        .nsh_runtime()
        .open_instance(
            &descriptor,
            &NshLaunch {
                command_id: "panel".to_owned(),
                context: Context {
                    kind: ContextKind::Empty,
                    handle: None,
                    handles: None,
                    text: None,
                    url: None,
                },
                locale: None,
                timeout_ms: None,
            },
        )
        .expect("再次打开 NSH 实例");
    let nsh_runtime = live.engine().expect("引擎").nsh_runtime().clone();
    let instance_id = session.token.instance_id.clone();
    let payload = json!({
        "schemaVersion": 1,
        "type": "host-call",
        "callId": "4c000000-0000-4000-8000-000000000202",
        "requestId": session.request.request_id.as_str(),
        "instanceId": session.request.instance_id.as_str(),
        "generation": session.request.generation,
        "method": "command.invoke",
        "args": { "pluginId": target_id, "commandId": "run" }
    });
    let caller = thread::spawn(move || nsh_runtime.dispatch_host_call(&instance_id, payload));
    assert!(wait_until(Duration::from_secs(10), || queue
        .pending_count()
        == 1));
    let request = queue.take_requests().pop().expect("应有 NSH 命令请求");
    live.engine().expect("引擎").nsh_runtime().stop_instance(
        &session.token.instance_id,
        runba_nsh_runtime::NshStopReason::Manual,
    );
    let error = live
        .validate_interaction_request(&request)
        .expect_err("停止后的 NSH 来源实例必须拒绝");
    assert_error_code(&error, ErrorCode::PermissionDenied);
    assert!(request.reject(error));
    let result = caller.join().expect("等待 NSH 调用线程");
    assert_eq!(
        result.status,
        HostCallResultStatus::Error,
        "旧实例请求应失败：{result:?}"
    );

    live.shutdown();
    runtime.shutdown_timeout(Duration::from_millis(500));
}

/// 真实目标命令运行期间撤权/取消会取消目标令牌并终止脚本工作进程；缺失目标明确拒绝。
#[test]
fn real_invoked_target_cancel_revocation_and_missing_target_are_closed_loops() {
    let temp = TempRoot::new("cancel-target");
    let (live, runtime, _paths) = open_live(temp.path());
    let slow_id = "dev.runba.p25j.slow";
    let source_id = "dev.runba.p25j.slowsource";
    let slow_manifest = script_manifest(slow_id, &[]);
    let slow_source = r#"globalThis.runbaMain = async function () {
  await runbaHost.call("logger.log", { level: "info", message: "p25j-slow-started" });
  while (true) {}
};"#;
    install_plugin(
        &live,
        temp.path(),
        "p25j-slow",
        &slow_manifest,
        &[("dist/main.js", slow_source.as_bytes())],
    );
    let mut source_manifest = script_manifest(source_id, &["command.invoke:dev.runba.p25j.slow"]);
    source_manifest["commands"][0]["permissions"] = json!(["command.invoke:dev.runba.p25j.slow"]);
    let source_script = r#"globalThis.runbaMain = async function () {
  try {
    await runbaHost.call("command.invoke", { pluginId: "dev.runba.p25j.slow", commandId: "run" });
    await runbaHost.call("logger.log", { level: "info", message: "p25j-slow-returned" });
  } catch (error) {
    await runbaHost.call("logger.log", { level: "info", message: "p25j-slow-error:" + String(error && error.code || error) });
  }
  return { kind: "none" };
};"#;
    install_plugin(
        &live,
        temp.path(),
        "p25j-slowsource",
        &source_manifest,
        &[("dist/main.js", source_script.as_bytes())],
    );
    let source_command = live
        .commands()
        .into_iter()
        .find(|command| command.plugin_id == source_id)
        .expect("慢目标来源命令存在");
    let (sender, receiver) = mpsc::channel();
    live.start_execute(
        &source_command.item,
        None,
        "",
        Box::new(move |result| {
            let _ = sender.send(result);
        }),
    );
    let queue = live.interaction_queue();
    assert!(wait_until(Duration::from_secs(10), || queue
        .pending_count()
        == 1));
    let request = queue.take_requests().pop().expect("应有慢目标请求");
    live.validate_interaction_request(&request)
        .expect("来源权限与实例有效");
    let chain = request.invocation_chain().to_vec();
    let accepted = request.accept().expect("应可受理");
    let target = live
        .validate_invoked_command(slow_id, "run")
        .expect("慢目标命令存在");
    live.dispatch_invoked_command(target, chain, accepted);
    let engine = live.engine().expect("引擎");
    assert!(
        wait_until(Duration::from_secs(10), || {
            engine
                .host_service_stack()
                .logs()
                .iter()
                .any(|entry| entry.message == "p25j-slow-started")
        }),
        "慢目标命令应真实开始执行"
    );
    let before = queue.stats();
    live.cancel_interactions_for_plugin(source_id);
    let result = receiver
        .recv_timeout(Duration::from_secs(5))
        .expect("取消后来源脚本应尽快返回");
    assert!(
        matches!(result, PluginCallResult::Completed { .. }),
        "{result:?}"
    );
    assert!(queue.stats().cancelled > before.cancelled);
    assert!(
        wait_until(Duration::from_secs(5), || {
            engine.script_runtime().worker_pids(slow_id).is_empty()
        }),
        "取消目标命令后慢脚本工作进程应被回收"
    );
    let logs = engine.host_service_stack().logs();
    assert!(
        logs.iter()
            .any(|entry| entry.message.starts_with("p25j-slow-error:")),
        "来源应收到取消错误：{logs:?}"
    );

    // 目标缺失或命令缺失明确返回 not-found。
    assert_error_code(
        &live
            .validate_invoked_command("dev.runba.p25j.missing", "run")
            .expect_err("缺失目标必须拒绝"),
        ErrorCode::NotFound,
    );
    assert_error_code(
        &live
            .validate_invoked_command(slow_id, "missing")
            .expect_err("缺失目标命令必须拒绝"),
        ErrorCode::NotFound,
    );

    // 队列等待期间来源命令权限被撤销：主线程校验拒绝，不执行目标命令。
    let before_target_logs = live
        .engine()
        .expect("引擎")
        .host_service_stack()
        .logs()
        .len();
    // 用独立来源插件验证撤销，避免影响前面的慢目标夹具。
    let revoked_id = "dev.runba.p25j.revokedsource";
    let mut revoked_source_manifest =
        script_manifest(revoked_id, &["command.invoke:dev.runba.p25j.slow"]);
    revoked_source_manifest["commands"][0]["permissions"] =
        json!(["command.invoke:dev.runba.p25j.slow"]);
    let revoked_source_script = r#"globalThis.runbaMain = async function () {
  try {
    await runbaHost.call("command.invoke", { pluginId: "dev.runba.p25j.slow", commandId: "run" });
  } catch (error) {
    await runbaHost.call("logger.log", { level: "info", message: "p25j-revoked:" + String(error && error.code || error) });
  }
  return { kind: "none" };
};"#;
    install_plugin(
        &live,
        temp.path(),
        "p25j-revokedsource",
        &revoked_source_manifest,
        &[("dist/main.js", revoked_source_script.as_bytes())],
    );
    let revoked_command = live
        .commands()
        .into_iter()
        .find(|command| command.plugin_id == revoked_id)
        .expect("撤销夹具命令存在");
    let (sender, receiver) = mpsc::channel();
    live.start_execute(
        &revoked_command.item,
        None,
        "",
        Box::new(move |result| {
            let _ = sender.send(result);
        }),
    );
    assert!(wait_until(Duration::from_secs(10), || queue
        .pending_count()
        == 1));
    let request = queue.take_requests().pop().expect("应有待校验请求");
    live.engine()
        .expect("引擎")
        .manager()
        .revoke_permission(revoked_id, "command.invoke:dev.runba.p25j.slow")
        .expect("撤销来源命令权限");
    let error = live
        .validate_interaction_request(&request)
        .expect_err("撤权后排队请求必须拒绝");
    assert_error_code(&error, ErrorCode::PermissionDenied);
    assert!(request.reject(error));
    let _ = receiver.recv_timeout(Duration::from_secs(5));
    assert_eq!(
        live.engine()
            .expect("引擎")
            .host_service_stack()
            .logs()
            .into_iter()
            .filter(|entry| entry.message == "p25j-slow-started")
            .count(),
        1,
        "撤销排队请求不得再执行目标命令"
    );
    let _ = before_target_logs;

    live.shutdown();
    runtime.shutdown_timeout(Duration::from_millis(500));
}

/// 隔离绑定接入队列后仍拒绝系统对话框/通知/网络/剪贴板，只路由进程内交互。
#[test]
fn isolated_bindings_with_dispatch_keep_os_capabilities_denied() {
    let queue = Arc::new(InteractionDispatchQueue::with_timeout(
        Duration::from_millis(20),
    ));
    let bindings = super::bindings_with_dispatch(StorageEnvironment::Test, Arc::clone(&queue));
    let ctx = context("dev.runba.p25j.isolated", "instance-iso", 1);
    let confirm = runba_plugin_host::ConfirmDialog {
        title: "T".to_owned(),
        message: "M".to_owned(),
        confirm_label: None,
        cancel_label: None,
    };
    assert_eq!(
        bindings
            .interaction
            .confirm(&ctx, &confirm)
            .expect_err("隔离确认仍拒绝")
            .code,
        ErrorCode::Unsupported
    );
    assert_eq!(
        bindings
            .interaction
            .notify(
                &ctx,
                &runba_plugin_host::NotificationRequest {
                    title: "T".to_owned(),
                    body: "B".to_owned(),
                }
            )
            .expect_err("隔离通知仍拒绝")
            .code,
        ErrorCode::Unsupported
    );
    assert_eq!(
        bindings
            .interaction
            .open_url(&ctx, "https://example.com/")
            .expect_err("隔离打开链接仍拒绝")
            .code,
        ErrorCode::Unsupported
    );
    assert_eq!(
        bindings
            .network
            .fetch(&runba_plugin_host::NetworkFetchRequest {
                url: "https://example.com/".to_owned(),
                method: "GET".to_owned(),
                max_bytes: 1024,
            })
            .expect_err("隔离网络仍拒绝")
            .code,
        ErrorCode::Unsupported
    );
    // 进程内窗口动作会进入队列；无主线程受理时按队列超时失败，而不是 unsupported。
    let error = bindings
        .interaction
        .window_action(&ctx, WindowAction::Hide)
        .expect_err("无主线程时窗口动作应超时");
    assert_error_code(&error, ErrorCode::Timeout);
    let _ = Arc::clone(&queue);
}
