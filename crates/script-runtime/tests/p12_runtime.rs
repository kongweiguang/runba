// @author kongweiguang

//! P12 真实外部进程回归：QuickJS 源码子进程、Promise/同步入口、受控宿主调用、
//! 能力白名单、超时/取消/异常恢复、nsh instantEntry、action 与源码安全边界。

mod common;

use std::collections::BTreeMap;
use std::fs;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use common::{
    FakeHost, Sandbox, action_manifest, assert_cancelled, assert_error, assert_ok_output,
    expression_context, make_descriptor, make_request, make_request_with_ids, nsh_manifest,
    output_text, revalidate_output, runtime_with_config, script_manifest, script_manifest_with_id,
    test_runtime, text_context,
};
use runba_application::CancelToken;
use runba_contracts::{
    CancelReason, ErrorCode, HostCall, HostMethod, OutputKind, PluginId, validate_manifest,
};
use runba_plugin_manager::{PluginLifecycle, StopReason};
use runba_script_runtime::{
    HostCallContext, HostCallError, HostCallHandler, ScriptRuntime, ScriptRuntimeConfig,
};
use serde_json::Value;

/// 测试用宿主端口：脚本进入 spin 前调用 `logger.log`，处理器记录信号后再进入死循环。
///
/// 这样用例能等待“请求确实正在执行”再触发取消/停止/上限/回收，不依赖固定 sleep，
/// 避免并行跑测试时被杀或淘汰尚未开始的请求。
struct SpinHost {
    started: Arc<AtomicBool>,
}

impl SpinHost {
    /// 创建未触发的 spin 信号宿主。
    fn new() -> Arc<Self> {
        Arc::new(Self {
            started: Arc::new(AtomicBool::new(false)),
        })
    }

    /// 等待脚本请求到达日志调用，证明该请求已进入工作进程并持有活跃租约。
    fn wait_started(&self, label: &str) {
        let deadline = Instant::now() + Duration::from_secs(5);
        while !self.started.load(Ordering::SeqCst) {
            assert!(Instant::now() < deadline, "{label} 活跃请求未在时限内启动");
            thread::sleep(Duration::from_millis(5));
        }
    }
}

impl HostCallHandler for SpinHost {
    /// 只接受无权限的 logger.log 作为启动信号，其余方法拒绝。
    fn call(
        &self,
        _context: HostCallContext<'_>,
        call: &HostCall,
    ) -> Result<BTreeMap<String, Value>, HostCallError> {
        if call.method == HostMethod::LoggerLog {
            self.started.store(true, Ordering::SeqCst);
            Ok(BTreeMap::new())
        } else {
            Err(HostCallError::unavailable("SpinHost 仅支持 logger.log"))
        }
    }
}

/// 验证同步函数（非 Promise）返回 v1 Output，且脚本环境中不存在 Node/文件/网络全局。
#[test]
fn script_sync_return_and_isolated_globals() {
    let sandbox = Sandbox::new("p12-sync-globals");
    sandbox.write_script(
        "main.js",
        r#"
globalThis.runbaMain = function (request) {
  const blocked = ["require", "process", "fetch", "Deno", "Bun", "fs", "XMLHttpRequest"];
  const isolated = blocked.every(function (name) { return typeof globalThis[name] === "undefined"; });
  return { kind: "text", text: (isolated ? "isolated" : "leak") + ":" + request.context.text };
};
"#,
    );
    let manifest = script_manifest(&[], None);
    let descriptor = make_descriptor(sandbox.root(), manifest.clone(), &[], 1);
    let runtime = test_runtime(1000);
    let host = FakeHost::default();
    let request = make_request(&manifest, "run", text_context("hello"), 1, None);
    let outcome = runtime
        .execute(&descriptor, &request, &host, &CancelToken::new())
        .expect("同步返回成功");
    let output = assert_ok_output(&request, &outcome.response);
    revalidate_output(&output);
    assert_eq!(output_text(&output), "isolated:hello");
}

/// 验证上一请求遗留的未等待微任务不会在下一次请求中借用新请求上下文调用宿主。
#[test]
fn script_leftover_microtask_cannot_use_next_request_host_context() {
    let sandbox = Sandbox::new("p12-microtask");
    sandbox.write_script(
        "main.js",
        r#"
let order = 0;
globalThis.runbaMain = async function (request) {
  order += 1;
  if (request.context.text === "first") {
    Promise.resolve().then(function () {
      runbaHost.call("app.info", {});
    });
    return { kind: "text", text: "order=" + order };
  }
  await Promise.resolve();
  return { kind: "text", text: "order=" + order };
};
"#,
    );
    let manifest = script_manifest(&[], None);
    let descriptor = make_descriptor(sandbox.root(), manifest.clone(), &[], 1);
    let runtime = test_runtime(5000);
    let host = FakeHost::default();
    let first = make_request(&manifest, "run", text_context("first"), 1, None);
    let first_outcome = runtime
        .execute(&descriptor, &first, &host, &CancelToken::new())
        .expect("首次返回");
    assert_eq!(
        output_text(&assert_ok_output(&first, &first_outcome.response)),
        "order=1"
    );
    let second = make_request(&manifest, "run", text_context("second"), 1, None);
    let second_outcome = runtime
        .execute(&descriptor, &second, &host, &CancelToken::new())
        .expect("第二次返回");
    assert_eq!(
        output_text(&assert_ok_output(&second, &second_outcome.response)),
        "order=2"
    );
    assert!(
        host.calls().is_empty(),
        "遗留微任务不得在下一次请求中到达宿主端口"
    );
}

/// 验证 action 运行时不启动任何工作进程，只返回清单声明的动作与合法空输出。
#[test]
fn action_runtime_returns_declared_actions_without_worker() {
    let sandbox = Sandbox::new("p12-action");
    let manifest = action_manifest();
    validate_manifest(&manifest).expect("清单合法");
    let descriptor = make_descriptor(sandbox.root(), manifest.clone(), &[], 1);
    let runtime = test_runtime(1000);
    let host = FakeHost::default();
    let request = make_request(&manifest, "open", text_context("hello"), 1, None);
    let outcome = runtime
        .execute(&descriptor, &request, &host, &CancelToken::new())
        .expect("action 执行成功");
    let output = assert_ok_output(&request, &outcome.response);
    assert_eq!(output.kind, OutputKind::None);
    assert_eq!(outcome.declared_actions.len(), 2);
    assert_eq!(outcome.declared_actions[0].kind.as_str(), "open-url");
    assert_eq!(outcome.declared_actions[1].kind.as_str(), "copy-text");
    assert!(host.calls().is_empty(), "action 不应调用宿主能力");
    assert_eq!(runtime.worker_pid(&descriptor.plugin_id), None);

    // 输入上下文不在命令 accepts 中时返回关联完整的 unsupported-context 响应。
    let unsupported = make_request(&manifest, "open", expression_context("1+2"), 1, None);
    let outcome = runtime
        .execute(&descriptor, &unsupported, &host, &CancelToken::new())
        .expect("上下文不匹配仍返回响应");
    let error = assert_error(&unsupported, &outcome.response);
    assert_eq!(error.code, ErrorCode::UnsupportedContext);
    assert!(outcome.declared_actions.is_empty());
}

/// 验证同步入口、常驻进程复用、Promise 入口与受控宿主调用及冻结上下文。
#[test]
fn script_sync_and_async_entry_with_controlled_host_calls() {
    let sandbox = Sandbox::new("p12-sync-async");
    sandbox.write_script(
        "main.js",
        r#"
let count = 0;
globalThis.runbaMain = async function (request) {
  count += 1;
  const mode = request.context.text;
  if (mode === "sync") {
    return { kind: "text", text: "sync:" + count + ":" + request.commandId };
  }
  if (mode === "host") {
    const app = await runbaHost.call("app.info", {});
    const platform = await runbaHost.call("platform.info", {});
    return {
      kind: "text",
      text: app.version + "|" + app.platform + "|" + platform.arch + "|" + platform.locales.join(",")
    };
  }
  if (mode === "frozen") {
    request.context.text = "mutated";
    const current = await runbaHost.call("context.current", {});
    return { kind: "text", text: current.context.text };
  }
  return { kind: "none" };
};
"#,
    );
    let manifest = script_manifest(&[], None);
    let descriptor = make_descriptor(sandbox.root(), manifest.clone(), &[], 1);
    let runtime = test_runtime(5000);
    let host = FakeHost::default();

    let first_request = make_request(&manifest, "run", text_context("sync"), 1, None);
    let first = runtime
        .execute(&descriptor, &first_request, &host, &CancelToken::new())
        .expect("同步请求返回");
    let first_output = assert_ok_output(&first_request, &first.response);
    revalidate_output(&first_output);
    assert_eq!(output_text(&first_output), "sync:1:run");
    let pid_one = runtime
        .worker_pid(&descriptor.plugin_id)
        .expect("常驻进程存在");

    let second_request = make_request(&manifest, "run", text_context("sync"), 1, None);
    let second = runtime
        .execute(&descriptor, &second_request, &host, &CancelToken::new())
        .expect("二次请求返回");
    assert_eq!(
        output_text(&assert_ok_output(&second_request, &second.response)),
        "sync:2:run"
    );
    assert_eq!(
        runtime.worker_pid(&descriptor.plugin_id),
        Some(pid_one),
        "同一实例应复用常驻工作进程"
    );

    let host_request = make_request(&manifest, "run", text_context("host"), 1, None);
    let host_outcome = runtime
        .execute(&descriptor, &host_request, &host, &CancelToken::new())
        .expect("宿主调用请求返回");
    assert_eq!(
        output_text(&assert_ok_output(&host_request, &host_outcome.response)),
        "0.1.0|windows|x86_64|zh-hans,en"
    );
    let calls = host.calls();
    assert_eq!(calls.len(), 2);
    assert_eq!(calls[0].method, HostMethod::AppInfo);
    assert_eq!(calls[1].method, HostMethod::PlatformInfo);
    assert!(calls.iter().all(|call| call.generation == 1));
    assert!(
        calls
            .iter()
            .all(|call| call.instance_id == host_request.instance_id)
    );

    let frozen_request = make_request(&manifest, "run", text_context("frozen"), 1, None);
    let frozen_outcome = runtime
        .execute(&descriptor, &frozen_request, &host, &CancelToken::new())
        .expect("冻结上下文请求返回");
    assert_eq!(
        output_text(&assert_ok_output(&frozen_request, &frozen_outcome.response)),
        "frozen"
    );
    assert_eq!(
        host.calls().len(),
        2,
        "context.current 由运行时内部返回，不进入宿主端口"
    );
    runtime.shutdown().expect("回收工作进程");
}

/// 验证命令级权限收窄、未授予运行时权限和未实现方法都返回稳定 PermissionDenied/Unsupported。
#[test]
fn script_host_call_capability_whitelist_is_enforced() {
    let sandbox = Sandbox::new("p12-permissions");
    sandbox.write_script(
        "main.js",
        r#"
globalThis.runbaMain = async function () {
  const results = [];
  for (const [method, args] of [
    ["storage.get", { key: "k" }],
    ["settings.get", { key: "k" }],
    ["clipboard.readText", {}],
    ["not.a.method", {}],
    ["storage.get", { key: "BAD KEY" }]
  ]) {
    try {
      const value = await runbaHost.call(method, args);
      results.push(method + ":ok:" + (value.value ?? ""));
    } catch (error) {
      results.push(method + ":" + error.code);
    }
  }
  return { kind: "text", text: results.join("|") };
};
"#,
    );
    let manifest = script_manifest(
        &["storage", "settings", "clipboard.read"],
        Some(&["storage", "clipboard.read"]),
    );
    // 有效授权里有 settings 但被命令级 permissions 收窄；clipboard.read 未授予运行时权限。
    let descriptor = make_descriptor(
        sandbox.root(),
        manifest.clone(),
        &["storage", "settings"],
        1,
    );
    let runtime = test_runtime(5000);
    let host = FakeHost::default();
    let request = make_request(&manifest, "run", text_context("check"), 1, None);
    let outcome = runtime
        .execute(&descriptor, &request, &host, &CancelToken::new())
        .expect("能力检查脚本返回");
    let output = assert_ok_output(&request, &outcome.response);
    assert_eq!(
        output_text(&output),
        "storage.get:ok:stored|settings.get:permission-denied|clipboard.readText:permission-denied|not.a.method:unsupported|storage.get:invalid-request"
    );
    let calls = host.calls();
    assert_eq!(calls.len(), 1, "仅 storage.get 合法调用到达宿主处理器");
    assert_eq!(calls[0].method, HostMethod::StorageGet);

    // 未捕获的宿主权限错误应映射为 v1 error 响应，保留 permission-denied 码。
    sandbox.write_script(
        "main.js",
        r#"
globalThis.runbaMain = async function () {
  await globalThis.runbaHost.call("clipboard.readText", {});
  return { kind: "none" };
};
"#,
    );
    let runtime = test_runtime(5000);
    let descriptor = make_descriptor(
        sandbox.root(),
        manifest.clone(),
        &["storage", "settings"],
        1,
    );
    let request = make_request(&manifest, "run", text_context("throw"), 1, None);
    let outcome = runtime
        .execute(&descriptor, &request, &host, &CancelToken::new())
        .expect("权限错误响应");
    let error = assert_error(&request, &outcome.response);
    assert_eq!(error.code, ErrorCode::PermissionDenied);
}

/// 验证伪造描述符的有效授权快照不能扩张清单未声明的宿主能力。
#[test]
fn forged_effective_grant_cannot_escape_manifest() {
    let sandbox = Sandbox::new("p12-forged-grant");
    sandbox.write_script(
        "main.js",
        r#"
globalThis.runbaMain = async function () {
  try {
    await globalThis.runbaHost.call("clipboard.readText", {});
    return { kind: "text", text: "leak" };
  } catch (error) {
    return { kind: "text", text: error.code };
  }
};
"#,
    );
    // 清单只声明 storage，但手工描述符把 clipboard.read 放进 effective_granted。
    let manifest = script_manifest(&["storage"], None);
    let descriptor = make_descriptor(
        sandbox.root(),
        manifest.clone(),
        &["storage", "clipboard.read"],
        1,
    );
    let runtime = test_runtime(5000);
    let host = FakeHost::default();
    let request = make_request(&manifest, "run", text_context("x"), 1, None);
    let outcome = runtime
        .execute(&descriptor, &request, &host, &CancelToken::new())
        .expect("伪造授权返回响应");
    assert_eq!(
        output_text(&assert_ok_output(&request, &outcome.response)),
        "permission-denied"
    );
    assert!(host.calls().is_empty());
}

/// 验证宿主调用次数上限在宿主/工作进程两侧都有界，超出时返回 resource-limit 拒绝。
#[test]
fn script_host_call_count_is_bounded() {
    let sandbox = Sandbox::new("p12-call-limit");
    sandbox.write_script(
        "main.js",
        r#"
globalThis.runbaMain = async function () {
  const results = [];
  for (let index = 0; index < 3; index += 1) {
    try {
      await globalThis.runbaHost.call("context.current", {});
      results.push("ok");
    } catch (error) {
      results.push(error.code);
    }
  }
  return { kind: "text", text: results.join(",") };
};
"#,
    );
    let manifest = script_manifest(&[], None);
    let descriptor = make_descriptor(sandbox.root(), manifest.clone(), &[], 1);
    let worker = PathBuf::from(env!("CARGO_BIN_EXE_runba-script-worker"));
    let runtime = ScriptRuntime::new(ScriptRuntimeConfig {
        worker_program: Some(worker),
        max_host_calls: 2,
        ..Default::default()
    })
    .expect("创建受限调用次数运行时");
    let host = FakeHost::default();
    let request = make_request(&manifest, "run", text_context("limit"), 1, None);
    let outcome = runtime
        .execute(&descriptor, &request, &host, &CancelToken::new())
        .expect("调用次数上限脚本返回");
    assert_eq!(
        output_text(&assert_ok_output(&request, &outcome.response)),
        "ok,ok,resource-limit"
    );
    assert!(host.calls().is_empty());
}

/// 验证无限循环超时会杀死工作进程、返回 timeout 取消响应，并在下次请求重建进程。
#[test]
fn script_timeout_kills_and_rebuilds_worker() {
    let sandbox = Sandbox::new("p12-timeout");
    sandbox.write_script(
        "main.js",
        r#"
let count = 0;
globalThis.runbaMain = function (request) {
  count += 1;
  if (request.context.text === "spin") {
    while (true) {}
  }
  return { kind: "text", text: "count=" + count };
};
"#,
    );
    let manifest = script_manifest(&[], None);
    let descriptor = make_descriptor(sandbox.root(), manifest.clone(), &[], 1);
    let runtime = test_runtime(400);
    let host = FakeHost::default();
    let warm_request = make_request(&manifest, "run", text_context("ok"), 1, None);
    let warm = runtime
        .execute(&descriptor, &warm_request, &host, &CancelToken::new())
        .expect("预热请求返回");
    assert_eq!(
        output_text(&assert_ok_output(&warm_request, &warm.response)),
        "count=1"
    );
    let pid_before = runtime
        .worker_pid(&descriptor.plugin_id)
        .expect("工作进程存在");

    let spin_request = make_request(&manifest, "run", text_context("spin"), 1, None);
    let started = Instant::now();
    let timed_out = runtime
        .execute(&descriptor, &spin_request, &host, &CancelToken::new())
        .expect("超时返回响应");
    let elapsed = started.elapsed();
    assert_eq!(
        assert_cancelled(&spin_request, &timed_out.response),
        CancelReason::Timeout
    );
    assert!(elapsed >= Duration::from_millis(300), "超时前不应提前返回");
    assert!(elapsed < Duration::from_secs(3), "超时应有界并杀死子进程");
    assert_eq!(
        runtime.worker_pid(&descriptor.plugin_id),
        None,
        "超时后必须终止并移除旧工作进程"
    );

    let rebuilt_request = make_request(&manifest, "run", text_context("ok"), 1, None);
    let rebuilt = runtime
        .execute(&descriptor, &rebuilt_request, &host, &CancelToken::new())
        .expect("重建请求返回");
    assert_eq!(
        output_text(&assert_ok_output(&rebuilt_request, &rebuilt.response)),
        "count=1",
        "重建后全局状态应全新，证明不是复用被污染的旧进程"
    );
    let pid_after = runtime
        .worker_pid(&descriptor.plugin_id)
        .expect("重建工作进程");
    assert_ne!(pid_after, pid_before, "重建后必须使用新进程 PID");
}

/// 验证 pending Promise 不会被伪造完成，而是等待宿主超时杀进程处理。
#[test]
fn script_pending_promise_times_out() {
    let sandbox = Sandbox::new("p12-pending-promise");
    sandbox.write_script(
        "main.js",
        "globalThis.runbaMain = function () { return new Promise(function () {}); };",
    );
    let manifest = script_manifest(&[], None);
    let descriptor = make_descriptor(sandbox.root(), manifest.clone(), &[], 1);
    let runtime = test_runtime(300);
    let host = FakeHost::default();
    let request = make_request(&manifest, "run", text_context("wait"), 1, None);
    let outcome = runtime
        .execute(&descriptor, &request, &host, &CancelToken::new())
        .expect("pending Promise 超时返回");
    assert_eq!(
        assert_cancelled(&request, &outcome.response),
        CancelReason::Timeout
    );
    assert_eq!(runtime.worker_pid(&descriptor.plugin_id), None);
}

/// 验证用户取消令牌可快速杀死工作进程并返回 cancelled/user，随后重建新进程。
#[test]
fn script_cancel_kills_and_rebuilds_worker() {
    let sandbox = Sandbox::new("p12-cancel");
    sandbox.write_script(
        "main.js",
        r#"
let count = 0;
globalThis.runbaMain = async function (request) {
  count += 1;
  if (request.context.text === "spin") {
    await globalThis.runbaHost.call("logger.log", { level: "info", message: "spin" });
    while (true) {}
  }
  return { kind: "text", text: "count=" + count };
};
"#,
    );
    let manifest = script_manifest(&[], None);
    let descriptor = make_descriptor(sandbox.root(), manifest.clone(), &[], 1);
    let runtime = test_runtime(5000);
    let host = FakeHost::default();
    let warm_request = make_request(&manifest, "run", text_context("ok"), 1, None);
    runtime
        .execute(&descriptor, &warm_request, &host, &CancelToken::new())
        .expect("预热返回");
    let pid_before = runtime
        .worker_pid(&descriptor.plugin_id)
        .expect("工作进程存在");

    let spin_request = make_request(&manifest, "run", text_context("spin"), 1, None);
    let cancel = CancelToken::new();
    let cancel_thread = cancel.clone();
    let spin_host = SpinHost::new();
    let wait_host = spin_host.clone();
    let worker_thread = {
        let runtime = runtime.clone();
        let descriptor = descriptor.clone();
        let spin_request = spin_request.clone();
        let spin_host = spin_host.clone();
        thread::spawn(move || {
            runtime.execute(&descriptor, &spin_request, &*spin_host, &cancel_thread)
        })
    };
    wait_host.wait_started("cancel");
    cancel.cancel();
    let started = Instant::now();
    let outcome = worker_thread
        .join()
        .expect("取消线程不 panic")
        .expect("取消返回响应");
    assert!(
        started.elapsed() < Duration::from_secs(2),
        "取消后应快速终止进程"
    );
    assert_eq!(
        assert_cancelled(&spin_request, &outcome.response),
        CancelReason::User
    );
    assert_eq!(runtime.worker_pid(&descriptor.plugin_id), None);

    let rebuilt_request = make_request(&manifest, "run", text_context("ok"), 1, None);
    let rebuilt = runtime
        .execute(&descriptor, &rebuilt_request, &host, &CancelToken::new())
        .expect("重建返回");
    assert_eq!(
        output_text(&assert_ok_output(&rebuilt_request, &rebuilt.response)),
        "count=1"
    );
    assert_ne!(runtime.worker_pid(&descriptor.plugin_id), Some(pid_before));
}

/// 验证 P11 停止回调在请求执行中可终止工作进程，返回 shutdown 取消并拒绝旧代次。
#[test]
fn script_stop_instance_cancels_in_flight_and_revokes_generation() {
    let sandbox = Sandbox::new("p12-stop");
    sandbox.write_script(
        "main.js",
        r#"
globalThis.runbaMain = async function (request) {
  if (request.context.text === "spin") {
    await globalThis.runbaHost.call("logger.log", { level: "info", message: "spin" });
    while (true) {}
  }
  return { kind: "none" };
};
"#,
    );
    let manifest = script_manifest(&[], None);
    let descriptor = make_descriptor(sandbox.root(), manifest.clone(), &[], 1);
    let runtime = test_runtime(5000);
    let host = FakeHost::default();
    let warm_request = make_request(&manifest, "run", text_context("ok"), 1, None);
    runtime
        .execute(&descriptor, &warm_request, &host, &CancelToken::new())
        .expect("预热返回");

    let spin_request = make_request(&manifest, "run", text_context("spin"), 1, None);
    let spin_host = SpinHost::new();
    let wait_host = spin_host.clone();
    let worker_thread = {
        let runtime = runtime.clone();
        let descriptor = descriptor.clone();
        let spin_request = spin_request.clone();
        let spin_host = spin_host.clone();
        thread::spawn(move || {
            runtime.execute(&descriptor, &spin_request, &*spin_host, &CancelToken::new())
        })
    };
    wait_host.wait_started("stop");
    runtime
        .stop_instance(&descriptor.plugin_id, StopReason::Disabled)
        .expect("停止成功");
    let outcome = worker_thread
        .join()
        .expect("执行线程不 panic")
        .expect("停止后返回关联响应");
    assert_eq!(
        assert_cancelled(&spin_request, &outcome.response),
        CancelReason::Shutdown
    );
    assert_eq!(runtime.worker_pid(&descriptor.plugin_id), None);
    let stale = runtime
        .execute(&descriptor, &warm_request, &host, &CancelToken::new())
        .expect_err("已停止代次不得再执行");
    assert_eq!(stale.code(), "stale-generation");
}

/// 验证真实工作进程异常退出时返回可重试错误，后续请求自动重建新进程。
#[test]
fn script_worker_crash_is_recovered_by_rebuild() {
    let sandbox = Sandbox::new("p12-crash");
    sandbox.write_script(
        "main.js",
        r#"
let count = 0;
globalThis.runbaMain = async function (request) {
  count += 1;
  if (request.context.text === "spin") {
    await globalThis.runbaHost.call("logger.log", { level: "info", message: "spin" });
    while (true) {}
  }
  return { kind: "text", text: "count=" + count };
};
"#,
    );
    let manifest = script_manifest(&[], None);
    let descriptor = make_descriptor(sandbox.root(), manifest.clone(), &[], 1);
    let runtime = test_runtime(5000);
    let host = FakeHost::default();
    let warm_request = make_request(&manifest, "run", text_context("ok"), 1, None);
    runtime
        .execute(&descriptor, &warm_request, &host, &CancelToken::new())
        .expect("预热返回");
    let pid = runtime
        .worker_pid(&descriptor.plugin_id)
        .expect("工作进程存在");

    let spin_request = make_request(&manifest, "run", text_context("spin"), 1, None);
    let spin_host = SpinHost::new();
    let wait_host = spin_host.clone();
    let worker_thread = {
        let runtime = runtime.clone();
        let descriptor = descriptor.clone();
        let spin_request = spin_request.clone();
        let spin_host = spin_host.clone();
        thread::spawn(move || {
            runtime.execute(&descriptor, &spin_request, &*spin_host, &CancelToken::new())
        })
    };
    wait_host.wait_started("crash");
    terminate_pid(pid);
    let outcome = worker_thread
        .join()
        .expect("崩溃执行线程不 panic")
        .expect("崩溃返回关联错误响应");
    let error = assert_error(&spin_request, &outcome.response);
    assert_eq!(error.code, ErrorCode::Unavailable);
    assert_eq!(error.retryable, Some(true));
    assert_eq!(runtime.worker_pid(&descriptor.plugin_id), None);

    let rebuilt_request = make_request(&manifest, "run", text_context("ok"), 1, None);
    let rebuilt = runtime
        .execute(&descriptor, &rebuilt_request, &host, &CancelToken::new())
        .expect("崩溃后重建返回");
    assert_eq!(
        output_text(&assert_ok_output(&rebuilt_request, &rebuilt.response)),
        "count=1"
    );
    assert_ne!(runtime.worker_pid(&descriptor.plugin_id), Some(pid));
}

/// 验证脚本异常与非法 Output 返回关联响应且工作进程保持可继续处理后续请求。
#[test]
fn script_exception_and_invalid_output_are_sanitized_and_recoverable() {
    let sandbox = Sandbox::new("p12-errors");
    sandbox.write_script(
        "main.js",
        r#"
let count = 0;
globalThis.runbaMain = function (request) {
  count += 1;
  const mode = request.context.text;
  if (mode === "throw") {
    throw new Error("boom\nsecond line");
  }
  if (mode === "bad") {
    return { kind: "text" };
  }
  if (mode === "undefined") {
    return undefined;
  }
  return { kind: "text", text: "ok:" + count };
};
"#,
    );
    let manifest = script_manifest(&[], None);
    let descriptor = make_descriptor(sandbox.root(), manifest.clone(), &[], 1);
    let runtime = test_runtime(5000);
    let host = FakeHost::default();
    let first_request = make_request(&manifest, "run", text_context("throw"), 1, None);
    let first = runtime
        .execute(&descriptor, &first_request, &host, &CancelToken::new())
        .expect("异常返回响应");
    let error = assert_error(&first_request, &first.response);
    assert_eq!(error.code, ErrorCode::Internal);
    assert!(error.message.contains("boom second line"));
    assert!(!error.message.contains('\n'));
    assert!(error.message.chars().count() <= 512);
    let pid = runtime
        .worker_pid(&descriptor.plugin_id)
        .expect("异常后进程仍在");

    let bad_request = make_request(&manifest, "run", text_context("bad"), 1, None);
    let bad = runtime
        .execute(&descriptor, &bad_request, &host, &CancelToken::new())
        .expect("非法输出返回响应");
    let error = assert_error(&bad_request, &bad.response);
    assert_eq!(error.code, ErrorCode::InvalidRequest);

    let undefined_request = make_request(&manifest, "run", text_context("undefined"), 1, None);
    let undefined = runtime
        .execute(&descriptor, &undefined_request, &host, &CancelToken::new())
        .expect("undefined 返回响应");
    let error = assert_error(&undefined_request, &undefined.response);
    assert_eq!(error.code, ErrorCode::InvalidRequest);

    let ok_request = make_request(&manifest, "run", text_context("ok"), 1, None);
    let ok = runtime
        .execute(&descriptor, &ok_request, &host, &CancelToken::new())
        .expect("恢复返回");
    assert_eq!(
        output_text(&assert_ok_output(&ok_request, &ok.response)),
        "ok:4",
        "同一工作进程保持计数，说明上述错误没有强制杀进程"
    );
    assert_eq!(runtime.worker_pid(&descriptor.plugin_id), Some(pid));
}

/// 验证 nsh 即时命令只执行 instantEntry，view 命令明确交 P13，健康检查不加载 view 入口。
#[test]
fn nsh_instant_entry_routes_and_health_ignores_view_source() {
    let sandbox = Sandbox::new("p12-nsh");
    // 故意写入语法错误的 view 入口，证明本运行时健康检查只探测 instantEntry。
    sandbox.write_script("view.js", "this is not valid javascript !!!");
    sandbox.write_script(
        "instant.js",
        r#"
globalThis.runbaMain = function (request) {
  return { kind: "text", text: "instant:" + request.context.text };
};
"#,
    );
    let manifest = nsh_manifest();
    let descriptor = make_descriptor(sandbox.root(), manifest.clone(), &[], 1);
    let runtime = test_runtime(5000);
    runtime
        .check_health(&descriptor)
        .expect("instantEntry 合法则健康检查通过");
    assert_eq!(
        runtime.worker_pid(&descriptor.plugin_id),
        None,
        "健康探测进程应在返回前回收"
    );
    let host = FakeHost::default();
    let instant_request = make_request(&manifest, "instant", expression_context("1+2"), 1, None);
    let outcome = runtime
        .execute(&descriptor, &instant_request, &host, &CancelToken::new())
        .expect("instant 执行成功");
    assert_eq!(
        output_text(&assert_ok_output(&instant_request, &outcome.response)),
        "instant:1+2"
    );

    let view_request = make_request(&manifest, "view", text_context("hello"), 1, None);
    let error = runtime
        .execute(&descriptor, &view_request, &host, &CancelToken::new())
        .expect_err("view 命令不走脚本运行时");
    assert_eq!(error.code(), "unsupported-command-mode");

    let unsupported_context = make_request(&manifest, "instant", text_context("hello"), 1, None);
    let outcome = runtime
        .execute(
            &descriptor,
            &unsupported_context,
            &host,
            &CancelToken::new(),
        )
        .expect("上下文不匹配返回响应");
    assert_eq!(
        assert_error(&unsupported_context, &outcome.response).code,
        ErrorCode::UnsupportedContext
    );
}

/// 验证入口字节码/NUL/非 UTF-8/扩展名与包外路径都在执行前拒绝。
#[test]
fn source_validation_rejects_bytecode_binary_and_path_escape() {
    let sandbox = Sandbox::new("p12-source");
    let manifest = script_manifest(&[], None);
    let runtime = test_runtime(1000);
    let host = FakeHost::default();
    let request = make_request(&manifest, "run", text_context("x"), 1, None);

    // 1. 实际路径扩展名为 .nshc，即使清单字段仍是 .js，运行时也拒绝外部字节码路径。
    sandbox.write_script_bytes("main.nshc", b"bytecode");
    let mut descriptor = make_descriptor(sandbox.root(), manifest.clone(), &[], 1);
    descriptor.entry_path = Some(sandbox.root().join("dist").join("main.nshc"));
    let error = runtime
        .execute(&descriptor, &request, &host, &CancelToken::new())
        .expect_err("拒绝 .nshc 入口");
    assert_eq!(error.code(), "invalid-descriptor");
    assert!(error.to_string().contains(".js"));

    // 2. 含 NUL 的二进制内容。
    sandbox.write_script_bytes("main.js", b"\x00\x01not source");
    let binary = make_descriptor(sandbox.root(), manifest.clone(), &[], 1);
    let error = runtime
        .execute(&binary, &request, &host, &CancelToken::new())
        .expect_err("拒绝 NUL 二进制源码");
    assert_eq!(error.code(), "invalid-descriptor");

    // 3. 非 UTF-8 字节。
    sandbox.write_script_bytes("main.js", &[0xff, 0xfe, 0xfd]);
    let non_utf8 = make_descriptor(sandbox.root(), manifest.clone(), &[], 1);
    let error = runtime
        .execute(&non_utf8, &request, &host, &CancelToken::new())
        .expect_err("拒绝非 UTF-8 入口");
    assert_eq!(error.code(), "invalid-descriptor");

    // 4. QuickJS 字节码控制前缀（0x1c）同样拒绝。
    sandbox.write_script_bytes("main.js", b"\x1cborrowed-bytecode");
    let error = runtime
        .execute(&non_utf8, &request, &host, &CancelToken::new())
        .expect_err("拒绝 QuickJS 字节码前缀");
    assert_eq!(error.code(), "invalid-descriptor");

    // 5. 指向插件根目录之外的合法 JS 文件。
    sandbox.write_script(
        "main.js",
        "globalThis.runbaMain = () => ({ kind: 'none' });",
    );
    let outside = sandbox
        .root()
        .with_file_name(format!("p12-outside-{}.js", std::process::id()));
    fs::write(&outside, "globalThis.runbaMain = () => ({ kind: 'none' });").expect("写入包外脚本");
    let mut escaped = make_descriptor(sandbox.root(), manifest.clone(), &[], 1);
    escaped.entry_path = Some(outside.clone());
    let error = runtime
        .execute(&escaped, &request, &host, &CancelToken::new())
        .expect_err("拒绝包外入口");
    let _ = fs::remove_file(&outside);
    assert_eq!(error.code(), "invalid-descriptor");
    assert!(error.to_string().contains("根目录"));
}

/// 验证请求代次/插件关联/命令模式校验，并确保健康失败后同代次描述符被撤销。
#[test]
fn request_correlation_and_health_failure_revoke_generation() {
    let sandbox = Sandbox::new("p12-correlation");
    sandbox.write_script(
        "main.js",
        "globalThis.runbaMain = function () { return { kind: 'text', text: 'ok' }; };",
    );
    let manifest = script_manifest(&[], None);
    let descriptor = make_descriptor(sandbox.root(), manifest.clone(), &[], 2);
    let runtime = test_runtime(1000);
    let host = FakeHost::default();

    let wrong_generation = make_request(&manifest, "run", text_context("x"), 1, None);
    let error = runtime
        .execute(&descriptor, &wrong_generation, &host, &CancelToken::new())
        .expect_err("代次不一致拒绝");
    assert_eq!(error.code(), "stale-generation");

    let mut wrong_plugin = make_request(&manifest, "run", text_context("x"), 2, None);
    wrong_plugin.plugin_id = PluginId("com.example.other".to_owned());
    let error = runtime
        .execute(&descriptor, &wrong_plugin, &host, &CancelToken::new())
        .expect_err("插件 ID 不一致拒绝");
    assert_eq!(error.code(), "invalid-request");

    // 健康检查失败会撤销该代次，之后旧描述符不能偷偷启动进程。
    sandbox.write_script("main.js", "globalThis.runbaMain = ;");
    let broken = make_descriptor(sandbox.root(), manifest.clone(), &[], 2);
    let health = runtime
        .check_health(&broken)
        .expect_err("语法错误健康检查失败");
    assert!(!health.message().is_empty());
    assert_eq!(runtime.worker_pid(&descriptor.plugin_id), None);
    let request = make_request(&manifest, "run", text_context("x"), 2, None);
    let error = runtime
        .execute(&broken, &request, &host, &CancelToken::new())
        .expect_err("失败代次被撤销");
    assert_eq!(error.code(), "stale-generation");

    // 缺少 runbaMain 同样无法通过健康检查。
    sandbox.write_script("main.js", "var value = 1;");
    let missing_entry = make_descriptor(sandbox.root(), manifest, &[], 3);
    let health = runtime
        .check_health(&missing_entry)
        .expect_err("缺少 runbaMain 应失败");
    assert!(health.message().contains("runbaMain"));
}

/// 验证缺失 runbaMain 的脚本在 execute 时也返回关联错误响应，工作进程不会泄漏。
#[test]
fn execute_with_invalid_entry_returns_error_or_typed_failure() {
    let sandbox = Sandbox::new("p12-missing-entry");
    sandbox.write_script("main.js", "var value = 1;");
    let manifest = script_manifest(&[], None);
    let descriptor = make_descriptor(sandbox.root(), manifest.clone(), &[], 1);
    let runtime = test_runtime(1000);
    let host = FakeHost::default();
    let request = make_request(&manifest, "run", text_context("x"), 1, None);
    let outcome = runtime
        .execute(&descriptor, &request, &host, &CancelToken::new())
        .expect("加载失败返回关联响应");
    let error = assert_error(&request, &outcome.response);
    assert_eq!(error.code, ErrorCode::InvalidRequest);
    assert_eq!(runtime.worker_pid(&descriptor.plugin_id), None);
}

/// 构造带唯一 requestId/instanceId 的同一代次请求，用于多实例与释放回归。
fn instance_request(
    manifest: &runba_contracts::Manifest,
    generation: u64,
    instance_slot: u32,
    text: &str,
) -> runba_contracts::Request {
    let request_id = format!("018f0c1e-7a2b-7c3d-8e4f-{:012x}", 1000 + instance_slot);
    let instance_id = format!("018f0c1e-7a2b-7c3d-9e4f-{:012x}", 2000 + instance_slot);
    make_request_with_ids(
        manifest,
        "run",
        text_context(text),
        generation,
        None,
        &request_id,
        &instance_id,
    )
}

/// 验证主动释放只终止目标空闲实例，随后同名实例重建，且不影响同代次其他实例。
#[test]
fn release_instance_is_scoped_and_does_not_revoke_generation() {
    let sandbox = Sandbox::new("p12-release");
    sandbox.write_script(
        "main.js",
        r#"
globalThis.runbaMain = function (request) {
  globalThis.counter = (globalThis.counter || 0) + 1;
  return { kind: "text", text: request.instanceId + ":" + globalThis.counter };
};
"#,
    );
    let manifest = script_manifest(&[], None);
    let descriptor = make_descriptor(sandbox.root(), manifest.clone(), &[], 1);
    let runtime = runtime_with_config(ScriptRuntimeConfig {
        default_timeout_ms: 5000,
        idle_timeout_ms: 0,
        max_instances_per_plugin: 4,
        max_workers_total: 8,
        ..Default::default()
    });
    let host = FakeHost::default();
    let req_a = instance_request(&manifest, 1, 1, "a");
    let req_b = instance_request(&manifest, 1, 2, "b");
    let outcome_a = runtime
        .execute(&descriptor, &req_a, &host, &CancelToken::new())
        .expect("实例 A 首次执行");
    assert!(output_text(&assert_ok_output(&req_a, &outcome_a.response)).ends_with(":1"));
    let outcome_b = runtime
        .execute(&descriptor, &req_b, &host, &CancelToken::new())
        .expect("实例 B 首次执行");
    assert!(output_text(&assert_ok_output(&req_b, &outcome_b.response)).ends_with(":1"));
    assert_eq!(runtime.worker_pids(&descriptor.plugin_id).len(), 2);

    let second_a = runtime
        .execute(&descriptor, &req_a, &host, &CancelToken::new())
        .expect("实例 A 复用常驻进程");
    assert_eq!(
        output_text(&assert_ok_output(&req_a, &second_a.response)),
        format!("{}:2", req_a.instance_id.as_str())
    );
    let pids_before = runtime.worker_pids(&descriptor.plugin_id);

    assert!(
        runtime
            .release_instance_for_request(&req_a)
            .expect("主动释放实例 A")
    );
    let pids_after = runtime.worker_pids(&descriptor.plugin_id);
    assert_eq!(pids_after.len(), 1, "只释放目标实例 A");
    assert!(pids_after.iter().all(|pid| pids_before.contains(pid)));
    assert!(
        !runtime
            .release_instance_for_request(&req_a)
            .expect("重复释放幂等")
    );

    let outcome_b2 = runtime
        .execute(&descriptor, &req_b, &host, &CancelToken::new())
        .expect("实例 B 不受释放影响");
    assert_eq!(
        output_text(&assert_ok_output(&req_b, &outcome_b2.response)),
        format!("{}:2", req_b.instance_id.as_str())
    );
    let recreated_a = runtime
        .execute(&descriptor, &req_a, &host, &CancelToken::new())
        .expect("释放后同名实例可重建");
    assert_eq!(
        output_text(&assert_ok_output(&req_a, &recreated_a.response)),
        format!("{}:1", req_a.instance_id.as_str()),
        "释放后新进程全局状态重置"
    );
    assert_eq!(runtime.worker_pids(&descriptor.plugin_id).len(), 2);
}

/// 验证同 ID 连续多实例受每插件上限约束，按 LRU 淘汰空闲实例而非误杀活跃请求。
#[test]
fn same_plugin_consecutive_instances_are_bounded_without_killing_active_requests() {
    let sandbox = Sandbox::new("p12-instance-limit");
    sandbox.write_script(
        "main.js",
        r#"
globalThis.runbaMain = async function (request) {
  globalThis.counter = (globalThis.counter || 0) + 1;
  if (request.context.text === "spin") {
    await globalThis.runbaHost.call("logger.log", { level: "info", message: "spin" });
    while (true) {}
  }
  return { kind: "text", text: request.instanceId + ":" + globalThis.counter };
};
"#,
    );
    let manifest = script_manifest(&[], None);
    let descriptor = make_descriptor(sandbox.root(), manifest.clone(), &[], 1);
    let runtime = runtime_with_config(ScriptRuntimeConfig {
        default_timeout_ms: 5000,
        idle_timeout_ms: 0,
        max_instances_per_plugin: 2,
        max_workers_total: 8,
        ..Default::default()
    });
    let host = FakeHost::default();

    // 同 ID 同代次连续 5 个实例全部成功，但常驻进程始终不超过 2 个。
    for slot in 1..=5_u32 {
        let request = instance_request(&manifest, 1, slot, "ok");
        let outcome = runtime
            .execute(&descriptor, &request, &host, &CancelToken::new())
            .expect("连续实例请求成功");
        assert_eq!(
            output_text(&assert_ok_output(&request, &outcome.response)),
            format!("{}:1", request.instance_id.as_str())
        );
        assert!(runtime.worker_pids(&descriptor.plugin_id).len() <= 2);
    }
    assert_eq!(runtime.worker_pids(&descriptor.plugin_id).len(), 2);
    // 第一个实例早已被 LRU 淘汰，重新执行时是新进程且计数从头开始。
    let evicted = instance_request(&manifest, 1, 1, "ok");
    let recreated = runtime
        .execute(&descriptor, &evicted, &host, &CancelToken::new())
        .expect("被淘汰实例可重建");
    assert_eq!(
        output_text(&assert_ok_output(&evicted, &recreated.response)),
        format!("{}:1", evicted.instance_id.as_str())
    );

    // 实例 A 空闲、实例 B 正在 spin；新实例 C 只能淘汰空闲 A，不能杀死活跃 B。
    runtime.reclaim_idle().expect("清空以便识别 A/B PID");
    let req_a = instance_request(&manifest, 1, 10, "ok");
    let req_b = instance_request(&manifest, 1, 11, "ok");
    runtime
        .execute(&descriptor, &req_a, &host, &CancelToken::new())
        .expect("预热 A");
    let pids_a = runtime.worker_pids(&descriptor.plugin_id);
    assert_eq!(pids_a.len(), 1);
    let pid_a = pids_a[0];
    runtime
        .execute(&descriptor, &req_b, &host, &CancelToken::new())
        .expect("预热 B");
    let pids_ab = runtime.worker_pids(&descriptor.plugin_id);
    assert_eq!(pids_ab.len(), 2);
    let pid_b = *pids_ab.iter().find(|pid| **pid != pid_a).expect("B PID");
    let spin_request = instance_request(&manifest, 1, 11, "spin");
    let cancel = CancelToken::new();
    let cancel_thread = cancel.clone();
    let spin_host = SpinHost::new();
    let wait_host = spin_host.clone();
    let spin_thread = {
        let runtime = runtime.clone();
        let descriptor = descriptor.clone();
        let spin_request = spin_request.clone();
        let spin_host = spin_host.clone();
        thread::spawn(move || {
            runtime.execute(&descriptor, &spin_request, &*spin_host, &cancel_thread)
        })
    };
    wait_host.wait_started("limit-active");
    assert!(
        !runtime
            .release_instance_for_request(&spin_request)
            .expect("活跃实例主动释放返回未释放"),
        "显式释放也不得误杀活跃请求"
    );
    assert!(runtime.worker_pids(&descriptor.plugin_id).contains(&pid_b));
    let req_c = instance_request(&manifest, 1, 12, "ok");
    let outcome_c = runtime
        .execute(&descriptor, &req_c, &host, &CancelToken::new())
        .expect("新实例应淘汰空闲 A 而保留活跃 B");
    assert!(output_text(&assert_ok_output(&req_c, &outcome_c.response)).ends_with(":1"));
    let pids_during = runtime.worker_pids(&descriptor.plugin_id);
    assert_eq!(pids_during.len(), 2);
    assert!(
        pids_during.contains(&pid_b),
        "活跃请求 B 的工作进程不能被淘汰"
    );
    assert!(!pids_during.contains(&pid_a), "空闲 A 应被 LRU 淘汰");
    assert!(!spin_thread.is_finished(), "活跃请求 B 必须仍在执行");

    cancel.cancel();
    let spin_outcome = spin_thread
        .join()
        .expect("活跃线程不 panic")
        .expect("取消返回响应");
    assert_eq!(
        assert_cancelled(&spin_request, &spin_outcome.response),
        CancelReason::User
    );
}

/// 验证全局总进程上限跨插件按 LRU 淘汰空闲实例，避免常驻进程无限累积。
#[test]
fn total_worker_limit_evicts_idle_across_plugins() {
    let sandbox = Sandbox::new("p12-total-limit");
    sandbox.write_script(
        "main.js",
        r#"
globalThis.runbaMain = function (request) {
  globalThis.counter = (globalThis.counter || 0) + 1;
  return { kind: "text", text: request.instanceId + ":" + globalThis.counter };
};
"#,
    );
    let manifest_a = script_manifest(&[], None);
    let manifest_b = script_manifest_with_id("com.example.script-b", &[], None);
    let descriptor_a = make_descriptor(sandbox.root(), manifest_a.clone(), &[], 1);
    let descriptor_b = make_descriptor(sandbox.root(), manifest_b.clone(), &[], 1);
    let runtime = runtime_with_config(ScriptRuntimeConfig {
        default_timeout_ms: 5000,
        idle_timeout_ms: 0,
        max_instances_per_plugin: 2,
        max_workers_total: 2,
        ..Default::default()
    });
    let host = FakeHost::default();
    let a1 = make_request_with_ids(
        &manifest_a,
        "run",
        text_context("a1"),
        1,
        None,
        "018f0c1e-7a2b-7c3d-8e4f-000000000a01",
        "018f0c1e-7a2b-7c3d-9e4f-000000000a01",
    );
    let b1 = make_request_with_ids(
        &manifest_b,
        "run",
        text_context("b1"),
        1,
        None,
        "018f0c1e-7a2b-7c3d-8e4f-000000000b01",
        "018f0c1e-7a2b-7c3d-9e4f-000000000b01",
    );
    let a2 = make_request_with_ids(
        &manifest_a,
        "run",
        text_context("a2"),
        1,
        None,
        "018f0c1e-7a2b-7c3d-8e4f-000000000a02",
        "018f0c1e-7a2b-7c3d-9e4f-000000000a02",
    );
    runtime
        .execute(&descriptor_a, &a1, &host, &CancelToken::new())
        .expect("插件 A 实例 1");
    runtime
        .execute(&descriptor_b, &b1, &host, &CancelToken::new())
        .expect("插件 B 实例 1");
    assert_eq!(runtime.worker_count(), 2);
    runtime
        .execute(&descriptor_a, &a2, &host, &CancelToken::new())
        .expect("达到全局上限时淘汰最旧空闲实例");
    assert_eq!(runtime.worker_count(), 2);
    assert_eq!(runtime.worker_pids(&descriptor_a.plugin_id).len(), 1);
    assert_eq!(runtime.worker_pids(&descriptor_b.plugin_id).len(), 1);
}

/// 验证所有配额均被活跃请求占用时新实例返回 worker-limit-reached，不误杀活跃进程。
#[test]
fn instance_limit_rejects_new_instance_when_all_slots_active() {
    let sandbox = Sandbox::new("p12-instance-busy");
    sandbox.write_script(
        "main.js",
        r#"
globalThis.runbaMain = async function (request) {
  if (request.context.text === "spin") {
    await globalThis.runbaHost.call("logger.log", { level: "info", message: "spin" });
    while (true) {}
  }
  return { kind: "text", text: "ok" };
};
"#,
    );
    let manifest = script_manifest(&[], None);
    let descriptor = make_descriptor(sandbox.root(), manifest.clone(), &[], 1);
    let runtime = runtime_with_config(ScriptRuntimeConfig {
        default_timeout_ms: 5000,
        idle_timeout_ms: 0,
        max_instances_per_plugin: 1,
        max_workers_total: 2,
        ..Default::default()
    });
    let host = FakeHost::default();
    let req_a = instance_request(&manifest, 1, 20, "spin");
    let cancel = CancelToken::new();
    let cancel_thread = cancel.clone();
    let spin_host = SpinHost::new();
    let wait_host = spin_host.clone();
    let active_thread = {
        let runtime = runtime.clone();
        let descriptor = descriptor.clone();
        let req_a = req_a.clone();
        let spin_host = spin_host.clone();
        thread::spawn(move || runtime.execute(&descriptor, &req_a, &*spin_host, &cancel_thread))
    };
    wait_host.wait_started("limit-busy");
    let pid_active = runtime
        .worker_pid(&descriptor.plugin_id)
        .expect("活跃进程存在");
    let req_b = instance_request(&manifest, 1, 21, "ok");
    let error = runtime
        .execute(&descriptor, &req_b, &host, &CancelToken::new())
        .expect_err("配额全活跃时拒绝新实例");
    assert_eq!(error.code(), "worker-limit-reached");
    assert_eq!(runtime.worker_pid(&descriptor.plugin_id), Some(pid_active));
    assert!(!active_thread.is_finished());
    cancel.cancel();
    let outcome = active_thread
        .join()
        .expect("活跃线程不 panic")
        .expect("取消返回");
    assert_eq!(
        assert_cancelled(&req_a, &outcome.response),
        CancelReason::User
    );
    // 活跃请求退出后，新实例即可正常创建。
    let outcome_b = runtime
        .execute(&descriptor, &req_b, &host, &CancelToken::new())
        .expect("配额释放后可执行");
    assert_eq!(
        output_text(&assert_ok_output(&req_b, &outcome_b.response)),
        "ok"
    );
}

/// 验证空闲超时后台回收与显式 reclaim_idle 会清理空闲实例但保留活跃请求和撤销表。
#[test]
fn idle_reclaim_preserves_active_requests_and_never_revives_revoked_generation() {
    let sandbox = Sandbox::new("p12-idle");
    sandbox.write_script(
        "main.js",
        r#"
globalThis.runbaMain = async function (request) {
  globalThis.counter = (globalThis.counter || 0) + 1;
  if (request.context.text === "spin") {
    await globalThis.runbaHost.call("logger.log", { level: "info", message: "spin" });
    while (true) {}
  }
  return { kind: "text", text: "c" + globalThis.counter };
};
"#,
    );
    let manifest = script_manifest(&[], None);
    let descriptor = make_descriptor(sandbox.root(), manifest.clone(), &[], 1);
    let runtime = runtime_with_config(ScriptRuntimeConfig {
        default_timeout_ms: 5000,
        idle_timeout_ms: 800,
        max_instances_per_plugin: 4,
        max_workers_total: 8,
        ..Default::default()
    });
    let host = FakeHost::default();
    let req_a = instance_request(&manifest, 1, 30, "ok");
    let req_b = instance_request(&manifest, 1, 31, "ok");
    runtime
        .execute(&descriptor, &req_a, &host, &CancelToken::new())
        .expect("空闲 A 执行");
    runtime
        .execute(&descriptor, &req_b, &host, &CancelToken::new())
        .expect("空闲 B 执行");
    assert_eq!(runtime.worker_pids(&descriptor.plugin_id).len(), 2);

    let req_c = instance_request(&manifest, 1, 32, "spin");
    let cancel = CancelToken::new();
    let cancel_thread = cancel.clone();
    let spin_host = SpinHost::new();
    let wait_host = spin_host.clone();
    let active_thread = {
        let runtime = runtime.clone();
        let descriptor = descriptor.clone();
        let req_c = req_c.clone();
        let spin_host = spin_host.clone();
        thread::spawn(move || runtime.execute(&descriptor, &req_c, &*spin_host, &cancel_thread))
    };
    wait_host.wait_started("idle-active");
    let pids_active = runtime.worker_pids(&descriptor.plugin_id);
    assert!(!pids_active.is_empty());
    // 等待超过空闲阈值，后台回收应移除 A/B，但 C 仍活跃被保留。
    thread::sleep(Duration::from_millis(1100));
    let pids_after_idle = runtime.worker_pids(&descriptor.plugin_id);
    assert_eq!(pids_after_idle.len(), 1, "只应保留正在执行请求的 C");
    assert!(!active_thread.is_finished());
    cancel.cancel();
    let outcome = active_thread
        .join()
        .expect("活跃线程不 panic")
        .expect("取消返回");
    assert_eq!(
        assert_cancelled(&req_c, &outcome.response),
        CancelReason::User
    );

    // 显式 reclaim_idle 回收 D，且停止后的旧代次不能因释放/回收而复活。
    let req_d = instance_request(&manifest, 1, 33, "ok");
    runtime
        .execute(&descriptor, &req_d, &host, &CancelToken::new())
        .expect("D 执行");
    assert_eq!(runtime.reclaim_idle().expect("显式回收空闲"), 1);
    assert_eq!(runtime.worker_pids(&descriptor.plugin_id).len(), 0);
    runtime
        .stop_instance(&descriptor.plugin_id, StopReason::Disabled)
        .expect("停止代次");
    assert!(
        !runtime
            .release_instance_for_request(&req_d)
            .expect("释放已不存在实例")
    );
    let stale = runtime
        .execute(&descriptor, &req_d, &host, &CancelToken::new())
        .expect_err("旧代次不得复活");
    assert_eq!(stale.code(), "stale-generation");
}

/// 终止测试自己启动的子进程 PID；只管理当前测试工作进程，不触碰系统跟踪或其他进程。
fn terminate_pid(pid: u32) {
    #[cfg(windows)]
    {
        let status = std::process::Command::new("taskkill")
            .args(["/PID", &pid.to_string(), "/F"])
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .expect("调用 taskkill 终止测试子进程");
        assert!(status.success(), "taskkill 应成功终止测试子进程");
    }
    #[cfg(unix)]
    {
        let status = std::process::Command::new("kill")
            .args(["-9", &pid.to_string()])
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .expect("调用 kill 终止测试子进程");
        assert!(status.success(), "kill 应成功终止测试子进程");
    }
    #[cfg(not(any(windows, unix)))]
    {
        let _ = pid;
        panic!("当前平台未提供测试用终止子进程方式");
    }
}
