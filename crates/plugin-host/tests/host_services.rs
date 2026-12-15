// @author kongweiguang

//! P17h 宿主服务真实集成回归：通过真实 P12 QuickJS 工作进程与 P13 NSH 会话执行
//! v1 宿主调用，验证一致授权上下文、隔离存储/设置、权限收窄/撤销、资源句柄读写与
//! 选择、日志隐私、CSPRNG、受控网络与交互回调；测试只注入内存/临时目录隔离后端，
//! 不读取真实剪贴板、文件对话框、通知或外网。

mod common;

use std::collections::VecDeque;
use std::fs;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use common::{
    TempRoot, action_package, build_package, script_manifest, worker_available, write_package,
};
use runba_application::CancelToken;
use runba_contracts::{ErrorCode, HostCallResult, HostCallResultStatus, ResponseStatus};
use runba_infrastructure::{StorageEnvironment, StoragePaths};
use runba_nsh_runtime::{HostServiceContext, HostServiceError, HostServiceResult, HostServices};
use runba_plugin_host::{
    ClipboardBackend, ClipboardImage, ConfirmDialog, HostAccessContext, HostServiceBindings,
    HostServiceStack, InteractionBackend, NetworkFetchRequest, NetworkFetchResponse,
    NetworkTransport, NotificationRequest, PluginHostConfig, PluginHostEngine, ResourceBackend,
    RoutedCommand, SaveTarget, SelectedResource, WindowAction,
};
use runba_plugin_manager::{PluginState, SourceKind, StopReason};
use serde_json::{Value, json};

/// 测试剪贴板后端：只保存内存文本与写入记录，验证敏感标记与读取不触碰系统。
#[derive(Default)]
struct TestClipboard {
    state: Mutex<ClipboardState>,
    contexts: Mutex<Vec<HostAccessContext>>,
}

#[derive(Default)]
struct ClipboardState {
    text: Option<String>,
    text_writes: Vec<(String, bool)>,
    image_writes: Vec<(Vec<u8>, String, bool)>,
}

impl ClipboardBackend for TestClipboard {
    /// 真实测试后端：记录上下文后返回内存文本，模拟系统剪贴板读取。
    fn read_text(&self, context: &HostAccessContext) -> HostServiceResult<Option<String>> {
        self.contexts
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .push(context.clone());
        Ok(self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .text
            .clone())
    }

    /// 写入只更新内存状态并记录文本与敏感标记，不接触真实系统剪贴板。
    fn write_text(
        &self,
        context: &HostAccessContext,
        text: &str,
        sensitive: bool,
    ) -> HostServiceResult<()> {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        self.contexts
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .push(context.clone());
        state.text = Some(text.to_owned());
        state.text_writes.push((text.to_owned(), sensitive));
        Ok(())
    }

    /// 写入图片只记录字节、MIME 与敏感标记，供资源句柄与图片载荷回归断言。
    fn write_image(
        &self,
        context: &HostAccessContext,
        image: &ClipboardImage,
        sensitive: bool,
    ) -> HostServiceResult<()> {
        self.contexts
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .push(context.clone());
        self.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .image_writes
            .push((image.bytes.clone(), image.mime.clone(), sensitive));
        Ok(())
    }
}

/// 测试资源选择后端：按队列返回隔离临时目录内的文件与保存目标。
#[derive(Default)]
struct TestResources {
    picks: Mutex<VecDeque<Vec<SelectedResource>>>,
    saves: Mutex<VecDeque<SaveTarget>>,
    contexts: Mutex<Vec<HostAccessContext>>,
}

impl TestResources {
    /// 加入下一次 files.pick 的隔离资源队列。
    fn push_pick(&self, resources: Vec<SelectedResource>) {
        self.picks
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .push_back(resources);
    }

    /// 加入下一次 files.save 的隔离保存目标队列。
    fn push_save(&self, target: SaveTarget) {
        self.saves
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .push_back(target);
    }
}

impl ResourceBackend for TestResources {
    /// 模拟系统选择器：只返回测试预置的隔离临时文件，不弹出真实对话框。
    fn pick_files(
        &self,
        context: &HostAccessContext,
        _extensions: Option<&[String]>,
    ) -> HostServiceResult<Vec<SelectedResource>> {
        self.contexts
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .push(context.clone());
        self.picks
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .pop_front()
            .ok_or_else(|| HostServiceError::new(ErrorCode::Unavailable, "测试资源选择队列为空"))
    }

    /// 模拟保存对话框：只返回测试预置的隔离临时目标路径。
    fn save_file(
        &self,
        context: &HostAccessContext,
        _suggested_name: &str,
        _mime: Option<&str>,
    ) -> HostServiceResult<SaveTarget> {
        self.contexts
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .push(context.clone());
        self.saves
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .pop_front()
            .ok_or_else(|| HostServiceError::new(ErrorCode::Unavailable, "测试保存队列为空"))
    }
}

/// 测试交互后端：记录确认/通知/窗口/跨插件/打开 URL 调用，不弹出任何真实界面。
#[derive(Default)]
struct TestInteraction {
    state: Mutex<InteractionState>,
}

#[derive(Default)]
struct InteractionState {
    confirm_results: VecDeque<bool>,
    confirms: Vec<ConfirmDialog>,
    notifications: Vec<NotificationRequest>,
    windows: Vec<WindowAction>,
    commands: Vec<(String, String)>,
    urls: Vec<String>,
    contexts: Vec<HostAccessContext>,
}

impl InteractionBackend for TestInteraction {
    /// 返回测试预置确认结果并记录上下文与对话框参数。
    fn confirm(
        &self,
        context: &HostAccessContext,
        request: &ConfirmDialog,
    ) -> HostServiceResult<bool> {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        state.contexts.push(context.clone());
        state.confirms.push(request.clone());
        state
            .confirm_results
            .pop_front()
            .ok_or_else(|| HostServiceError::new(ErrorCode::Unavailable, "测试确认队列为空"))
    }

    /// 记录通知请求而不调用系统通知 API。
    fn notify(
        &self,
        context: &HostAccessContext,
        request: &NotificationRequest,
    ) -> HostServiceResult<()> {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        state.contexts.push(context.clone());
        state.notifications.push(request.clone());
        Ok(())
    }

    /// 记录窗口动作而不实际操作真实窗口。
    fn window_action(
        &self,
        context: &HostAccessContext,
        action: WindowAction,
    ) -> HostServiceResult<()> {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        state.contexts.push(context.clone());
        state.windows.push(action);
        Ok(())
    }

    /// 记录跨插件命令调用回调，由测试断言目标与命令，不实际递归执行插件。
    fn invoke_command(
        &self,
        context: &HostAccessContext,
        target_plugin: &str,
        command_id: &str,
    ) -> HostServiceResult<()> {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        state.contexts.push(context.clone());
        state
            .commands
            .push((target_plugin.to_owned(), command_id.to_owned()));
        Ok(())
    }

    /// 记录声明动作的打开 URL 请求，不启动系统浏览器。
    fn open_url(&self, context: &HostAccessContext, url: &str) -> HostServiceResult<()> {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        state.contexts.push(context.clone());
        state.urls.push(url.to_owned());
        Ok(())
    }
}

/// 测试网络传输：记录请求并返回脚本化响应，不发起任何真实网络连接。
#[derive(Default)]
struct TestNetwork {
    responses: Mutex<VecDeque<NetworkFetchResponse>>,
    requests: Mutex<Vec<NetworkFetchRequest>>,
    calls: AtomicUsize,
}

impl TestNetwork {
    /// 加入一个脚本化网络响应。
    fn push(&self, response: NetworkFetchResponse) {
        self.responses
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .push_back(response);
    }
}

impl NetworkTransport for TestNetwork {
    /// 记录 URL/方法/上限并返回预置响应；队列为空时明确失败，避免测试误判。
    fn fetch(&self, request: &NetworkFetchRequest) -> HostServiceResult<NetworkFetchResponse> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        self.requests
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .push(request.clone());
        self.responses
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .pop_front()
            .ok_or_else(|| HostServiceError::new(ErrorCode::Unavailable, "测试网络响应队列为空"))
    }
}

/// 组合测试后端并保留可检查句柄，所有数据只存在内存或临时目录。
struct Backends {
    clipboard: Arc<TestClipboard>,
    resources: Arc<TestResources>,
    interaction: Arc<TestInteraction>,
    network: Arc<TestNetwork>,
}

impl Backends {
    /// 创建一套隔离测试后端并转换为可注入绑定。
    fn new() -> (Self, HostServiceBindings) {
        let clipboard = Arc::new(TestClipboard::default());
        let resources = Arc::new(TestResources::default());
        let interaction = Arc::new(TestInteraction::default());
        let network = Arc::new(TestNetwork::default());
        let bindings = HostServiceBindings::default()
            .with_clipboard(clipboard.clone())
            .with_resources(resources.clone())
            .with_interaction(interaction.clone())
            .with_network(network.clone());
        (
            Self {
                clipboard,
                resources,
                interaction,
                network,
            },
            bindings,
        )
    }
}

/// 用真实 P11 预检与确认安装测试包，返回安装回执。
fn install_package(
    engine: &PluginHostEngine,
    temp: &TempRoot,
    name: &str,
    bytes: &[u8],
) -> runba_plugin_manager::InstallReceipt {
    let path = write_package(temp, name, bytes);
    let report = engine.preflight(&path).expect("预检测试包");
    engine
        .confirm(&report.preflight_id, report.required_approval)
        .expect("确认安装测试包")
}

/// 对运行时首次授权权限逐项调用 P11 grant_permission，使 effective_granted 生效。
fn grant_runtime(engine: &PluginHostEngine, plugin_id: &str, permissions: &[&str]) {
    for permission in permissions {
        engine
            .manager()
            .grant_permission(plugin_id, permission)
            .unwrap_or_else(|error| panic!("授予 {permission} 失败：{error}"));
    }
}

/// 构造带自定义权限与可选命令收窄的真实 script 包。
fn script_package_with(
    plugin_id: &str,
    version: &str,
    permissions: &[&str],
    command_permissions: Option<&[&str]>,
    source: &str,
) -> Vec<u8> {
    let mut manifest = script_manifest(plugin_id, version, permissions);
    if let Some(command_permissions) = command_permissions {
        manifest["commands"][0]["permissions"] = json!(command_permissions);
    }
    build_package(
        &manifest,
        &[
            ("dist/main.js", source.as_bytes()),
            ("README.md", b"# P17h\n"),
        ],
    )
}

/// 构造带多 view 命令与命令级收窄的真实 NSH 包。
fn nsh_package_with_commands(plugin_id: &str, version: &str, permissions: &[&str]) -> Vec<u8> {
    let manifest = json!({
        "schemaVersion": 1,
        "id": plugin_id,
        "name": "P17h NSH",
        "version": version,
        "description": "P17 services NSH fixture",
        "author": "Runba Test",
        "license": "MIT",
        "apiVersion": 1,
        "minHostVersion": "1.0.0",
        "platforms": ["windows", "macos", "linux"],
        "runtime": "nsh",
        "entry": "dist/main.js",
        "commands": [
            {
                "id": "panel",
                "title": "完整能力",
                "accepts": ["empty"],
                "mode": "view",
                "permissions": permissions
            },
            {
                "id": "narrow",
                "title": "收窄能力",
                "accepts": ["empty"],
                "mode": "view",
                "permissions": ["storage"]
            }
        ],
        "permissions": permissions
    });
    build_package(
        &manifest,
        &[
            (
                "dist/main.js",
                b"globalThis.runbaMain = async function () { return { kind: \"none\" }; };\n",
            ),
            ("README.md", b"# P17h NSH\n"),
        ],
    )
}

/// 构造含 copy-text（敏感）与 open-url 的动作包，供授权代次与输出不可替换回归。
fn action_package_with_text(plugin_id: &str, version: &str, text: &str) -> Vec<u8> {
    let manifest = json!({
        "schemaVersion": 1,
        "id": plugin_id,
        "name": "P17h Actions",
        "version": version,
        "description": "P17 services action fixture",
        "author": "Runba Test",
        "license": "MIT",
        "apiVersion": 1,
        "minHostVersion": "1.0.0",
        "platforms": ["windows", "macos", "linux"],
        "runtime": "action",
        "commands": [{
            "id": "copy",
            "title": "复制并打开",
            "accepts": ["empty"],
            "mode": "action",
            "actions": [
                {"kind": "copy-text", "text": text, "sensitive": true},
                {"kind": "open-url", "url": "https://example.com/page"}
            ]
        }],
        "permissions": []
    });
    build_package(&manifest, &[("README.md", b"# P17h action\n")])
}

/// 取出 action 命令的原始声明式动作列表，供执行与篡改/过期对照。
fn route_action_actions(
    engine: &PluginHostEngine,
    plugin_id: &str,
) -> Vec<runba_contracts::Action> {
    let cancel = CancelToken::new();
    let routed = engine
        .route_command_with_services(
            &runba_plugin_host::CommandRequest::empty(plugin_id, "copy"),
            &cancel,
        )
        .expect("路由 action");
    let RoutedCommand::Script { outcome, .. } = routed else {
        panic!("action 必须走 P12 声明式路由");
    };
    assert_eq!(outcome.response.status, ResponseStatus::Ok);
    outcome.declared_actions
}

/// 从脚本执行结果中取出文本输出，失败时连同响应错误一起暴露以便定位。
fn outcome_text(outcome: &runba_script_runtime::CommandOutcome, label: &str) -> String {
    assert_eq!(
        outcome.response.status,
        ResponseStatus::Ok,
        "{label} 响应非 ok：{:?}",
        outcome.response.error
    );
    outcome
        .response
        .output
        .as_ref()
        .and_then(|output| output.text.as_deref())
        .unwrap_or_else(|| panic!("{label} 缺少文本输出"))
        .to_owned()
}

/// 解析脚本返回的 JSON 文本；脚本内的 JSON.stringify 保证结构断言稳定。
fn outcome_json(outcome: &runba_script_runtime::CommandOutcome, label: &str) -> Value {
    serde_json::from_str(&outcome_text(outcome, label)).expect("解析脚本 JSON 输出")
}

/// 用引擎内服务组合执行 script 命令并解析 JSON；用于隔离资源/网络/随机数等场景。
fn run_script_json(engine: &PluginHostEngine, plugin_id: &str, input: Value) -> Value {
    let cancel = CancelToken::new();
    let outcome = engine
        .execute_command_with_services(
            &runba_plugin_host::CommandRequest::text(
                plugin_id,
                "run",
                serde_json::to_string(&input).expect("编码测试命令"),
            ),
            &cancel,
        )
        .expect("执行真实脚本命令");
    outcome_json(&outcome, "script")
}

/// P13 单次 host-call 的 JSON 载荷构造器；关联字段全部来自真实 NSH 会话请求。
fn nsh_payload(
    session: &runba_nsh_runtime::NshSession,
    seq: u32,
    method: &str,
    args: Value,
) -> Value {
    json!({
        "schemaVersion": 1,
        "type": "host-call",
        "callId": format!("4c000000-0000-4000-8000-{seq:012}"),
        "requestId": session.request.request_id.as_str(),
        "instanceId": session.request.instance_id.as_str(),
        "generation": session.request.generation,
        "method": method,
        "args": args
    })
}

/// 经真实 P13 实例分派一次 host-call，返回结果或错误。
fn dispatch_nsh(
    engine: &PluginHostEngine,
    session: &runba_nsh_runtime::NshSession,
    seq: u32,
    method: &str,
    args: Value,
) -> HostCallResult {
    engine.nsh_runtime().dispatch_host_call(
        session.token.instance_id.as_str(),
        nsh_payload(session, seq, method, args),
    )
}

/// 断言 HostCallResult 成功并返回结果 map。
fn assert_nsh_ok(result: &HostCallResult) -> &std::collections::BTreeMap<String, Value> {
    assert_eq!(
        result.status,
        HostCallResultStatus::Ok,
        "预期宿主调用成功：{result:?}"
    );
    result.result.as_ref().expect("成功回执包含 result")
}

/// 断言 HostCallResult 失败并返回错误码字符串。
fn assert_nsh_error(result: &HostCallResult, expected: &str) {
    assert_eq!(
        result.status,
        HostCallResultStatus::Error,
        "预期宿主调用失败：{result:?}"
    );
    let error = result.error.as_ref().expect("错误回执包含 error");
    assert_eq!(error.code.as_str(), expected);
}

/// 断言 JSON 输出带 error 字段并匹配稳定错误码。
fn assert_script_error(value: &Value, expected: &str) {
    assert_eq!(
        value.get("error").and_then(Value::as_str),
        Some(expected),
        "脚本未返回预期错误码：{value}"
    );
}

/// P12 真实脚本遍历全部 v1 方法：共享授权上下文、存储/设置、剪贴板、资源、
/// 网络、随机数、日志、交互回调与跨插件回调全部命中注入后端且不触碰用户数据。
#[test]
fn script_services_cover_v1_capabilities_and_privacy() {
    if !worker_available("script_services_cover_v1_capabilities_and_privacy") {
        return;
    }
    let temp = TempRoot::new("p17h-script-v1");
    let root = temp.join("isolated");
    let (backends, bindings) = Backends::new();

    // 资源选择/保存全部指向测试临时目录，不触碰真实用户文件。
    let text_file = temp.join("sample.txt");
    fs::write(&text_file, "你好世界").expect("写入测试文本");
    let image_file = temp.join("pixel.png");
    let image_bytes = vec![137u8, 80, 78, 71, 13, 10, 26, 10];
    fs::write(&image_file, &image_bytes).expect("写入测试图片");
    let save_text = temp.join("out.txt");
    let save_bin = temp.join("out.bin");
    backends.resources.push_pick(vec![
        SelectedResource::from_path(&text_file),
        SelectedResource::from_path(&image_file),
    ]);
    backends
        .resources
        .push_save(SaveTarget::from_path(&save_text));
    backends
        .resources
        .push_save(SaveTarget::from_path(&save_bin));
    backends
        .interaction
        .state
        .lock()
        .unwrap()
        .confirm_results
        .push_back(true);
    backends.network.push(NetworkFetchResponse {
        status: 200,
        mime: "application/json; charset=utf-8".to_owned(),
        body: br#"{"ok":true,"secret":"network-body"}"#.to_vec(),
        truncated: false,
    });
    backends.network.push(NetworkFetchResponse {
        status: 204,
        mime: "text/plain".to_owned(),
        body: Vec::new(),
        truncated: false,
    });

    let engine =
        PluginHostEngine::open_isolated_with_bindings(&root, PluginHostConfig::default(), bindings)
            .expect("打开隔离引擎");
    let target_id = "dev.runba.p17.target";
    let target = install_package(
        &engine,
        &temp,
        "target.runba",
        &action_package(target_id, "1.0.0"),
    );
    assert_eq!(target.state, PluginState::Active);

    let plugin_id = "dev.runba.p17.script";
    let source = r#"const textResult = (value) => ({ kind: "text", text: JSON.stringify(value) });
globalThis.runbaMain = async function (request) {
  const out = {};
  out.app = await runbaHost.call("app.info", {});
  out.platform = await runbaHost.call("platform.info", {});
  const ctx = await runbaHost.call("context.current", {});
  out.ctxText = ctx.context.text;
  out.dark = (await runbaHost.call("theme.current", {})).dark;
  await runbaHost.call("storage.set", { key: "draft", value: "storage-secret" });
  out.stored = (await runbaHost.call("storage.get", { key: "draft" })).value;
  out.keys = (await runbaHost.call("storage.list", { prefix: "d" })).keys;
  await runbaHost.call("storage.delete", { key: "draft" });
  out.deleted = (await runbaHost.call("storage.get", { key: "draft" })).value;
  await runbaHost.call("settings.set", { key: "prefs", value: "settings-secret" });
  out.setting = (await runbaHost.call("settings.get", { key: "prefs" })).value;
  const r1 = await runbaHost.call("random.bytes", { length: 32 });
  const r2 = await runbaHost.call("random.bytes", { length: 32 });
  out.r1 = r1.base64;
  out.r2 = r2.base64;
  out.rlen = r1.length;
  await runbaHost.call("logger.log", { level: "info", message: "explicit\nlog" });
  await runbaHost.call("clipboard.writeText", { text: "clipboard-secret", sensitive: true });
  out.clipText = (await runbaHost.call("clipboard.readText", {})).text;
  const sub = await runbaHost.call("clipboard.subscribe", {});
  await runbaHost.call("clipboard.unsubscribe", { subscriptionId: sub.subscriptionId });
  const tsub = await runbaHost.call("theme.subscribe", {});
  await runbaHost.call("theme.unsubscribe", { subscriptionId: tsub.subscriptionId });
  const picked = await runbaHost.call("files.pick", { extensions: ["txt", "png"] });
  out.handles = picked.handles;
  out.read = await runbaHost.call("files.readText", { handleId: picked.handles[0].id, maxBytes: 4 });
  out.bytes = await runbaHost.call("files.readBytes", { handleId: picked.handles[0].id, offset: 3, maxBytes: 3 });
  await runbaHost.call("clipboard.writeImage", { handleId: picked.handles[1].id, sensitive: true });
  const saved = await runbaHost.call("files.save", { suggestedName: "out.txt", mime: "text/plain" });
  out.saved = saved.handle;
  out.w1 = await runbaHost.call("files.writeText", { handleId: saved.handle.id, text: "abc", append: false });
  out.w2 = await runbaHost.call("files.writeText", { handleId: saved.handle.id, text: "def", append: true });
  const savedBin = await runbaHost.call("files.save", { suggestedName: "out.bin" });
  out.savedBin = savedBin.handle;
  out.wb = await runbaHost.call("files.writeBytes", { handleId: savedBin.handle.id, base64: "AQID", append: false });
  out.net = await runbaHost.call("network.fetch", { url: "https://api.example.com/v1?token=network-secret" });
  out.netHead = await runbaHost.call("network.fetch", { url: "https://api.example.com/head", method: "HEAD" });
  out.confirm = (await runbaHost.call("dialog.confirm", { title: "T", message: "M", confirmLabel: "OK", cancelLabel: "No" })).confirmed;
  await runbaHost.call("notification.show", { title: "N", body: "B" });
  await runbaHost.call("window.hide", {});
  await runbaHost.call("window.detach", {});
  await runbaHost.call("command.invoke", { pluginId: "dev.runba.p17.target", commandId: "copy" });
  return textResult(out);
};
"#;
    let permissions = [
        "storage",
        "settings",
        "clipboard.read",
        "clipboard.write",
        "clipboard.watch",
        "files.open",
        "files.save",
        "network:api.example.com",
        "random",
        "dialog",
        "notification",
        "window",
        "command.invoke:dev.runba.p17.target",
    ];
    let package = script_package_with(plugin_id, "1.0.0", &permissions, None, source);
    let receipt = install_package(&engine, &temp, "script.runba", &package);
    assert_eq!(receipt.plugin_id, plugin_id);
    assert!(receipt.health_checked);
    grant_runtime(
        &engine,
        plugin_id,
        &[
            "clipboard.read",
            "clipboard.watch",
            "files.open",
            "files.save",
        ],
    );

    let cancel = CancelToken::new();
    let outcome = engine
        .execute_command_with_services(
            &runba_plugin_host::CommandRequest::text(plugin_id, "run", "frozen-input"),
            &cancel,
        )
        .expect("执行综合脚本");
    let out = outcome_json(&outcome, "综合脚本");

    assert_eq!(out["app"]["version"], json!("1.0.0"));
    assert!(out["app"]["platform"].is_string());
    assert_eq!(out["ctxText"], json!("frozen-input"));
    assert_eq!(out["dark"], json!(false));
    assert_eq!(out["stored"], json!("storage-secret"));
    assert_eq!(out["keys"], json!(["draft"]));
    assert_eq!(out["deleted"], Value::Null);
    assert_eq!(out["setting"], json!("settings-secret"));

    let r1 = out["r1"].as_str().expect("随机数 1");
    let r2 = out["r2"].as_str().expect("随机数 2");
    assert_ne!(r1, r2, "CSPRNG 连续输出不得相同");
    assert_eq!(out["rlen"], json!(32));
    assert_eq!(STANDARD.decode(r1).expect("解码随机数").len(), 32);

    assert_eq!(out["clipText"], json!("clipboard-secret"));
    let clipboard_state = backends.clipboard.state.lock().unwrap();
    assert_eq!(
        clipboard_state.text_writes,
        vec![("clipboard-secret".to_owned(), true)]
    );
    assert_eq!(
        clipboard_state.image_writes,
        vec![(image_bytes.clone(), "image/png".to_owned(), true)]
    );
    drop(clipboard_state);

    let handles = out["handles"].as_array().expect("文件句柄数组");
    assert_eq!(handles.len(), 2);
    let handle_text = serde_json::to_string(&handles[0]).expect("序列化句柄");
    assert!(!handle_text.contains(temp.path().to_string_lossy().as_ref()));
    assert!(!handle_text.contains("sample.txt\\") && !handle_text.contains("sample.txt/"));
    assert_eq!(handles[0]["kind"], json!("file"));
    assert_eq!(handles[1]["kind"], json!("image"));
    let handle_id = handles[0]["id"].as_str().expect("句柄 ID");
    assert_eq!(handle_id.len(), 36);
    assert_eq!(out["read"]["text"], json!("你"));
    assert_eq!(out["read"]["truncated"], json!(true));
    assert_eq!(out["read"]["size"], json!(12));
    assert_eq!(out["bytes"]["base64"], json!("5aW9"));
    assert_eq!(out["bytes"]["truncated"], json!(true));
    assert_eq!(out["bytes"]["size"], json!(12));
    assert_eq!(out["w1"]["written"], json!(3));
    assert_eq!(
        out["w1"]["sha256"],
        json!("ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad")
    );
    assert_eq!(out["w2"]["written"], json!(3));
    assert_eq!(
        out["w2"]["sha256"],
        json!("cb8379ac2098aa165029e3938a51da0bcecfc008fd6795f401178647f96c5b34")
    );
    assert_eq!(
        fs::read_to_string(&save_text).expect("读取保存文本"),
        "abcdef"
    );
    assert_eq!(out["wb"]["written"], json!(3));
    assert_eq!(fs::read(&save_bin).expect("读取保存字节"), vec![1, 2, 3]);

    assert_eq!(out["net"]["status"], json!(200));
    assert_eq!(out["net"]["mime"], json!("application/json"));
    assert_eq!(out["net"]["truncated"], json!(false));
    assert!(
        out["net"]["text"]
            .as_str()
            .unwrap()
            .contains("network-body")
    );
    assert_eq!(out["netHead"]["status"], json!(204));
    assert_eq!(out["netHead"]["text"], json!(""));
    let requests = backends.network.requests.lock().unwrap();
    assert_eq!(requests.len(), 2);
    assert_eq!(requests[0].method, "GET");
    assert_eq!(requests[0].max_bytes, 1_048_576);
    assert_eq!(requests[1].method, "HEAD");
    drop(requests);

    assert_eq!(out["confirm"], json!(true));
    let interaction = backends.interaction.state.lock().unwrap();
    assert_eq!(interaction.confirms.len(), 1);
    assert_eq!(interaction.confirms[0].title, "T");
    assert_eq!(interaction.confirms[0].confirm_label.as_deref(), Some("OK"));
    assert_eq!(interaction.notifications.len(), 1);
    assert_eq!(
        interaction.windows,
        vec![WindowAction::Hide, WindowAction::Detach]
    );
    assert_eq!(
        interaction.commands,
        vec![("dev.runba.p17.target".to_owned(), "copy".to_owned())]
    );
    assert_eq!(interaction.contexts[0].plugin_id, plugin_id);
    assert_eq!(interaction.contexts[0].command_id, "run");
    assert_eq!(
        interaction.contexts[0].instance_id,
        outcome.response.instance_id.as_str()
    );
    drop(interaction);

    let clipboard_contexts = backends.clipboard.contexts.lock().unwrap();
    assert_eq!(clipboard_contexts[0].plugin_id, plugin_id);
    assert_eq!(clipboard_contexts[0].plugin_version, "1.0.0");
    assert_eq!(clipboard_contexts[0].command_id, "run");
    assert_eq!(clipboard_contexts[0].data_dir, receipt.data_dir);
    assert!(clipboard_contexts[0].generation >= 1);
    drop(clipboard_contexts);

    let storage_file = receipt.data_dir.join("runtime-host").join("storage.json");
    let settings_file = receipt.data_dir.join("runtime-host").join("settings.json");
    assert!(storage_file.is_file());
    assert!(settings_file.is_file());
    let storage_json: Value = serde_json::from_slice(&fs::read(&storage_file).unwrap()).unwrap();
    assert_eq!(
        storage_json.get("draft"),
        None,
        "删除后的键不应留在存储文件"
    );
    let settings_json: Value = serde_json::from_slice(&fs::read(&settings_file).unwrap()).unwrap();
    assert_eq!(settings_json["prefs"], json!("settings-secret"));

    let stack = engine.host_service_stack();
    let logs = stack.logs();
    assert_eq!(logs.len(), 1, "只应记录显式 logger.log");
    assert_eq!(logs[0].level, "info");
    assert_eq!(logs[0].message, "explicit log");
    let log_dump = serde_json::to_string(&logs).unwrap();
    for secret in [
        "storage-secret",
        "settings-secret",
        "clipboard-secret",
        "network-secret",
        "network-body",
        r1,
        r2,
    ] {
        assert!(!log_dump.contains(secret), "日志不应包含敏感内容：{secret}");
    }
    assert_eq!(stack.resource_handle_count(), 4);

    let cleanup = engine.shutdown();
    assert!(cleanup.is_clean(), "退出清理失败：{cleanup:?}");
    assert_eq!(stack.resource_handle_count(), 0);
}

/// P13 真实 NSH 会话：同一服务实现按实时授权与命令收窄放行/拒绝，撤权立即停止旧
/// 实例并清理资源，重新授权后新时代次可恢复；注入后端验证无用户数据副作用。
#[test]
fn nsh_services_enforce_command_narrowing_revoke_and_regrant() {
    let temp = TempRoot::new("p17h-nsh-v1");
    let root = temp.join("isolated");
    let (backends, bindings) = Backends::new();
    let file_path = temp.join("nsh.txt");
    fs::write(&file_path, "nsh-file-content").expect("写入 NSH 测试文件");
    backends
        .resources
        .push_pick(vec![SelectedResource::from_path(&file_path)]);
    backends
        .interaction
        .state
        .lock()
        .unwrap()
        .confirm_results
        .push_back(true);
    backends.network.push(NetworkFetchResponse {
        status: 200,
        mime: "text/plain".to_owned(),
        body: b"nsh-network".to_vec(),
        truncated: false,
    });

    let engine =
        PluginHostEngine::open_isolated_with_bindings(&root, PluginHostConfig::default(), bindings)
            .expect("打开隔离引擎");
    let plugin_id = "dev.runba.p17.nsh";
    let permissions = [
        "storage",
        "settings",
        "clipboard.read",
        "clipboard.write",
        "files.open",
        "files.save",
        "network:api.example.com",
        "random",
        "dialog",
        "notification",
        "window",
    ];
    let package = nsh_package_with_commands(plugin_id, "1.0.0", &permissions);
    let receipt = install_package(&engine, &temp, "nsh.runba", &package);
    grant_runtime(
        &engine,
        plugin_id,
        &["clipboard.read", "files.open", "files.save"],
    );

    let cancel = CancelToken::new();
    let routed = engine
        .route_command_with_services(
            &runba_plugin_host::CommandRequest::empty(plugin_id, "panel"),
            &cancel,
        )
        .expect("打开 NSH 面板");
    let RoutedCommand::NshView {
        descriptor,
        session,
    } = routed
    else {
        panic!("view 命令必须路由到 NSH");
    };
    assert_eq!(session.token.epoch, descriptor.authorization.epoch);
    assert!(session.request.generation >= 1);

    let set = dispatch_nsh(
        &engine,
        &session,
        1,
        "storage.set",
        json!({"key": "draft", "value": "nsh-storage-secret"}),
    );
    assert_nsh_ok(&set);
    let get = dispatch_nsh(&engine, &session, 2, "storage.get", json!({"key": "draft"}));
    assert_eq!(
        assert_nsh_ok(&get).get("value"),
        Some(&json!("nsh-storage-secret"))
    );
    let setting = dispatch_nsh(
        &engine,
        &session,
        3,
        "settings.set",
        json!({"key": "prefs", "value": "nsh-settings-secret"}),
    );
    assert_nsh_ok(&setting);
    let setting_get = dispatch_nsh(
        &engine,
        &session,
        4,
        "settings.get",
        json!({"key": "prefs"}),
    );
    assert_eq!(
        assert_nsh_ok(&setting_get).get("value"),
        Some(&json!("nsh-settings-secret"))
    );
    let write = dispatch_nsh(
        &engine,
        &session,
        5,
        "clipboard.writeText",
        json!({"text": "nsh-clipboard-secret", "sensitive": true}),
    );
    assert_nsh_ok(&write);
    assert_eq!(
        backends
            .clipboard
            .state
            .lock()
            .unwrap()
            .text_writes
            .last()
            .cloned(),
        Some(("nsh-clipboard-secret".to_owned(), true))
    );
    let read = dispatch_nsh(&engine, &session, 6, "clipboard.readText", json!({}));
    assert_eq!(
        assert_nsh_ok(&read).get("text"),
        Some(&json!("nsh-clipboard-secret"))
    );
    let picked = dispatch_nsh(&engine, &session, 7, "files.pick", json!({}));
    let picked_map = assert_nsh_ok(&picked);
    let handles = picked_map
        .get("handles")
        .and_then(Value::as_array)
        .expect("句柄数组");
    let handle_id = handles[0]["id"].as_str().expect("句柄 ID").to_owned();
    let file_text = dispatch_nsh(
        &engine,
        &session,
        8,
        "files.readText",
        json!({"handleId": handle_id}),
    );
    assert_eq!(
        assert_nsh_ok(&file_text).get("text"),
        Some(&json!("nsh-file-content"))
    );
    let net = dispatch_nsh(
        &engine,
        &session,
        9,
        "network.fetch",
        json!({"url": "https://api.example.com/nsh"}),
    );
    assert_eq!(assert_nsh_ok(&net).get("text"), Some(&json!("nsh-network")));
    let random = dispatch_nsh(&engine, &session, 10, "random.bytes", json!({"length": 16}));
    let random_map = assert_nsh_ok(&random);
    let random_bytes = STANDARD
        .decode(random_map.get("base64").and_then(Value::as_str).unwrap())
        .expect("解码随机数");
    assert_eq!(random_bytes.len(), 16);
    let confirm = dispatch_nsh(
        &engine,
        &session,
        11,
        "dialog.confirm",
        json!({"title": "T", "message": "M"}),
    );
    assert_eq!(assert_nsh_ok(&confirm).get("confirmed"), Some(&json!(true)));
    let notify = dispatch_nsh(
        &engine,
        &session,
        12,
        "notification.show",
        json!({"title": "N", "body": "B"}),
    );
    assert_nsh_ok(&notify);
    let ctx = backends.clipboard.contexts.lock().unwrap()[0].clone();
    assert_eq!(ctx.plugin_id, plugin_id);
    assert_eq!(ctx.command_id, "panel");
    assert_eq!(ctx.data_dir, receipt.data_dir);

    // 命令级收窄：同一插件清单与授权包含全部权限，但 narrow 命令只留 storage。
    let routed = engine
        .route_command_with_services(
            &runba_plugin_host::CommandRequest::empty(plugin_id, "narrow"),
            &cancel,
        )
        .expect("打开收窄面板");
    let RoutedCommand::NshView {
        session: narrow, ..
    } = routed
    else {
        panic!("narrow 必须路由到 NSH");
    };
    assert_nsh_ok(&dispatch_nsh(
        &engine,
        &narrow,
        20,
        "storage.set",
        json!({"key": "narrow", "value": "ok"}),
    ));
    let write_count_before = backends.clipboard.state.lock().unwrap().text_writes.len();
    let denied = dispatch_nsh(
        &engine,
        &narrow,
        21,
        "clipboard.writeText",
        json!({"text": "blocked", "sensitive": false}),
    );
    assert_nsh_error(&denied, "permission-denied");
    assert_eq!(
        backends.clipboard.state.lock().unwrap().text_writes.len(),
        write_count_before
    );
    let denied_pick = dispatch_nsh(&engine, &narrow, 22, "files.pick", json!({}));
    assert_nsh_error(&denied_pick, "permission-denied");

    // 撤销 clipboard.write：P11 立即停止实例并清理资源句柄；旧回调不再进入服务。
    let snapshot = engine
        .manager()
        .revoke_permission(plugin_id, "clipboard.write")
        .expect("撤销 clipboard.write");
    assert!(snapshot.revoked.contains(&"clipboard.write".to_owned()));
    assert!(
        !snapshot
            .effective_granted
            .contains(&"clipboard.write".to_owned())
    );
    let status = engine
        .nsh_runtime()
        .instance_status(session.token.instance_id.as_str());
    assert!(matches!(
        status,
        Some((runba_nsh_runtime::InstanceStatus::Stopped, _))
    ));
    assert_eq!(engine.host_service_stack().resource_handle_count(), 0);
    let writes_after_revoke = backends.clipboard.state.lock().unwrap().text_writes.len();
    let stale = dispatch_nsh(
        &engine,
        &session,
        30,
        "clipboard.writeText",
        json!({"text": "after-revoke", "sensitive": false}),
    );
    assert_nsh_error(&stale, "unavailable");
    assert_eq!(
        backends.clipboard.state.lock().unwrap().text_writes.len(),
        writes_after_revoke
    );

    let old_epoch = descriptor.authorization.epoch;
    let new_descriptor = engine
        .resolve_descriptor(plugin_id)
        .expect("撤销后新描述符");
    assert!(new_descriptor.authorization.epoch > old_epoch);
    let routed = engine
        .route_command_with_services(
            &runba_plugin_host::CommandRequest::empty(plugin_id, "panel"),
            &cancel,
        )
        .expect("新代次打开面板");
    let RoutedCommand::NshView {
        session: new_session,
        ..
    } = routed
    else {
        panic!("新代次必须路由到 NSH");
    };
    let denied_after_revoke = dispatch_nsh(
        &engine,
        &new_session,
        31,
        "clipboard.writeText",
        json!({"text": "still-denied", "sensitive": false}),
    );
    assert_nsh_error(&denied_after_revoke, "permission-denied");
    assert_eq!(
        backends.clipboard.state.lock().unwrap().text_writes.len(),
        writes_after_revoke
    );

    // 显式重新授权推进 epoch；旧会话失效，新会话可继续调用。
    engine
        .manager()
        .grant_permission(plugin_id, "clipboard.write")
        .expect("重新授权 clipboard.write");
    let stale_after_grant = dispatch_nsh(
        &engine,
        &new_session,
        32,
        "clipboard.writeText",
        json!({"text": "stale-session", "sensitive": false}),
    );
    assert_nsh_error(&stale_after_grant, "permission-denied");
    let routed = engine
        .route_command_with_services(
            &runba_plugin_host::CommandRequest::empty(plugin_id, "panel"),
            &cancel,
        )
        .expect("重新授权后打开面板");
    let RoutedCommand::NshView {
        session: regranted, ..
    } = routed
    else {
        panic!("重新授权后必须路由到 NSH");
    };
    let allowed_after_grant = dispatch_nsh(
        &engine,
        &regranted,
        33,
        "clipboard.writeText",
        json!({"text": "regranted", "sensitive": true}),
    );
    assert_nsh_ok(&allowed_after_grant);
    assert_eq!(
        backends
            .clipboard
            .state
            .lock()
            .unwrap()
            .text_writes
            .last()
            .cloned(),
        Some(("regranted".to_owned(), true))
    );
    let cleanup = engine.shutdown();
    assert!(cleanup.is_clean(), "退出清理失败：{cleanup:?}");
}

/// 真实多层宿主与重启回归：NSH 面板打开后纯新增运行时权限，下一次真实
/// HostServiceStack 调用仍成功；重启后绑定代次与运行时授权保持，旧实例令牌拒绝。
#[test]
fn nsh_pure_grant_keeps_live_panel_and_survives_restart() {
    let temp = TempRoot::new("p25p5-real-engine");
    let root = temp.join("isolated");
    let plugin_id = "dev.runba.p25p5.real";
    let permissions = ["storage", "clipboard.read"];
    let (backends, bindings) = Backends::new();
    let engine =
        PluginHostEngine::open_isolated_with_bindings(&root, PluginHostConfig::default(), bindings)
            .expect("打开真实隔离引擎");
    let package = nsh_package_with_commands(plugin_id, "1.0.0", &permissions);
    install_package(&engine, &temp, "p25p5-real.runba", &package);
    let (before_snapshot, binding_before) = engine
        .manager()
        .authorization_with_binding(plugin_id)
        .expect("初始授权与绑定");
    assert!(!before_snapshot.has_permission("clipboard.read"));

    let cancel = CancelToken::new();
    let routed = engine
        .route_command_with_services(
            &runba_plugin_host::CommandRequest::empty(plugin_id, "panel"),
            &cancel,
        )
        .expect("打开 NSH 面板");
    let RoutedCommand::NshView { session, .. } = routed else {
        panic!("view 命令应路由到 NSH");
    };
    let old_instance = session.token.instance_id.clone();
    let denied = dispatch_nsh(&engine, &session, 1, "clipboard.readText", json!({}));
    assert_nsh_error(&denied, "permission-denied");

    backends.clipboard.state.lock().unwrap().text = Some("after-grant".to_owned());
    let granted = engine
        .manager()
        .grant_permission(plugin_id, "clipboard.read")
        .expect("纯新增运行时授权");
    let (after_snapshot, binding_after) = engine
        .manager()
        .authorization_with_binding(plugin_id)
        .expect("授权后绑定");
    assert!(granted.epoch > before_snapshot.epoch);
    assert_eq!(after_snapshot.epoch, granted.epoch);
    assert_eq!(binding_after, binding_before);
    let allowed = dispatch_nsh(&engine, &session, 2, "clipboard.readText", json!({}));
    assert_eq!(
        assert_nsh_ok(&allowed).get("text"),
        Some(&json!("after-grant"))
    );
    assert_eq!(
        engine
            .nsh_runtime()
            .instance_status(old_instance.as_str())
            .map(|state| state.0),
        Some(runba_nsh_runtime::InstanceStatus::Active)
    );
    let cleanup = engine.shutdown();
    assert!(cleanup.is_clean(), "退出清理失败：{cleanup:?}");
    drop(engine);

    // 持久化重启：纯授权带来的 runtime_granted 保留；退出停止会按既有语义推进
    // epoch 与绑定代次，新实例可继续调用，重启前旧令牌不能在新运行时复活。
    let (backends2, bindings2) = Backends::new();
    let reopened = PluginHostEngine::open_isolated_with_bindings(
        &root,
        PluginHostConfig::default(),
        bindings2,
    )
    .expect("重启打开真实隔离引擎");
    let (restarted_snapshot, binding_restart) = reopened
        .manager()
        .authorization_with_binding(plugin_id)
        .expect("重启后授权与绑定");
    assert!(binding_restart > binding_after);
    assert!(restarted_snapshot.epoch >= after_snapshot.epoch);
    assert!(restarted_snapshot.has_permission("clipboard.read"));
    let routed = reopened
        .route_command_with_services(
            &runba_plugin_host::CommandRequest::empty(plugin_id, "panel"),
            &cancel,
        )
        .expect("重启后打开 NSH 面板");
    let RoutedCommand::NshView {
        session: new_session,
        ..
    } = routed
    else {
        panic!("重启后 view 命令应路由到 NSH");
    };
    assert_eq!(new_session.token.binding_epoch, binding_restart);
    backends2.clipboard.state.lock().unwrap().text = Some("after-restart".to_owned());
    let allowed_after_restart =
        dispatch_nsh(&reopened, &new_session, 3, "clipboard.readText", json!({}));
    assert_eq!(
        assert_nsh_ok(&allowed_after_restart).get("text"),
        Some(&json!("after-restart"))
    );
    let stale_after_restart = reopened.nsh_runtime().dispatch_host_call(
        old_instance.as_str(),
        nsh_payload(&session, 4, "clipboard.readText", json!({})),
    );
    assert_eq!(stale_after_restart.status, HostCallResultStatus::Error);
    assert_eq!(
        reopened
            .nsh_runtime()
            .instance_status(old_instance.as_str()),
        None
    );
    let cleanup = reopened.shutdown();
    assert!(cleanup.is_clean());
}

/// 通过 P11 预检报告验证权限差异四字段：新增、移除、不变与曾撤销，仍由 P11 单一来源。
#[test]
fn permission_diff_reports_added_removed_unchanged_and_revoked() {
    let temp = TempRoot::new("p17h-diff");
    let root = temp.join("isolated");
    let engine = PluginHostEngine::open_isolated(&root).expect("打开隔离引擎");
    let plugin_id = "dev.runba.p17.diff";
    let source = "globalThis.runbaMain = function () { return { kind: \"none\" }; };\n";
    let v1 = install_package(
        &engine,
        &temp,
        "diff-v1.runba",
        &script_package_with(
            plugin_id,
            "1.0.0",
            &["storage", "clipboard.write"],
            None,
            source,
        ),
    );
    assert_eq!(v1.version, "1.0.0");
    assert!(
        v1.authorization
            .effective_granted
            .contains(&"clipboard.write".to_owned())
    );
    engine
        .manager()
        .revoke_permission(plugin_id, "clipboard.write")
        .expect("撤销 clipboard.write");
    let details = engine.manager().get_plugin(plugin_id).expect("读取记录");
    assert!(
        details
            .summary
            .authorization
            .revoked
            .contains(&"clipboard.write".to_owned())
    );

    let v2_path = write_package(
        &temp,
        "diff-v2.runba",
        &script_package_with(
            plugin_id,
            "2.0.0",
            &["storage", "clipboard.write", "notification"],
            None,
            source,
        ),
    );
    let report = engine.preflight(&v2_path).expect("预检 v2");
    assert_eq!(
        report.permission_diff.added,
        vec!["notification".to_owned()]
    );
    assert!(report.permission_diff.removed.is_empty());
    assert_eq!(
        report.permission_diff.unchanged,
        vec!["clipboard.write".to_owned(), "storage".to_owned()]
    );
    assert_eq!(
        report.permission_diff.previously_revoked,
        vec!["clipboard.write".to_owned()]
    );
    assert_eq!(
        report.required_approval,
        vec![
            "clipboard.write".to_owned(),
            "notification".to_owned(),
            "storage".to_owned()
        ]
    );
    assert_eq!(report.source.kind, SourceKind::Local);
    assert!(!report.source.official);

    let v3_path = write_package(
        &temp,
        "diff-v3.runba",
        &script_package_with(
            plugin_id,
            "3.0.0",
            &["storage", "notification"],
            None,
            source,
        ),
    );
    let report = engine.preflight(&v3_path).expect("预检 v3");
    assert_eq!(
        report.permission_diff.added,
        vec!["notification".to_owned()]
    );
    assert_eq!(
        report.permission_diff.removed,
        vec!["clipboard.write".to_owned()]
    );
    assert_eq!(report.permission_diff.unchanged, vec!["storage".to_owned()]);
    assert!(report.permission_diff.previously_revoked.is_empty());
    let cleanup = engine.shutdown();
    assert!(cleanup.is_clean());
}

/// 资源句柄归属、读写方向、扩展名筛选、有界读取、写入回执与停止清理的真实回归。
#[test]
fn resource_handles_enforce_ownership_direction_limits_and_revocation() {
    if !worker_available("resource_handles_enforce_ownership_direction_limits_and_revocation") {
        return;
    }
    let temp = TempRoot::new("p17h-resource");
    let root = temp.join("isolated");
    let (backends, bindings) = Backends::new();
    let sample = temp.join("sample.txt");
    fs::write(&sample, "你好世界").expect("写入资源样本");
    let save_text = temp.join("save.txt");
    let save_bin = temp.join("save.bin");
    backends
        .resources
        .push_pick(vec![SelectedResource::from_path(&sample)]);
    backends
        .resources
        .push_pick(vec![SelectedResource::from_path(&sample)]);
    backends
        .resources
        .push_pick(vec![SelectedResource::from_path(&sample)]);
    backends
        .resources
        .push_save(SaveTarget::from_path(&save_text));
    backends
        .resources
        .push_save(SaveTarget::from_path(&save_bin));
    let engine =
        PluginHostEngine::open_isolated_with_bindings(&root, PluginHostConfig::default(), bindings)
            .expect("打开隔离引擎");

    let source = r#"const textResult = (value) => ({ kind: "text", text: JSON.stringify(value) });
globalThis.runbaMain = async function (request) {
  const cmd = JSON.parse(request.context.text);
  try {
    const result = await runbaHost.call(cmd.method, cmd.args || {});
    return textResult({ ok: result });
  } catch (error) {
    return textResult({ error: error.code || String(error) });
  }
};
"#;
    let permissions = ["files.open", "files.save"];
    let a_id = "dev.runba.p17.resourcea";
    let b_id = "dev.runba.p17.resourceb";
    install_package(
        &engine,
        &temp,
        "resource-a.runba",
        &script_package_with(a_id, "1.0.0", &permissions, None, source),
    );
    install_package(
        &engine,
        &temp,
        "resource-b.runba",
        &script_package_with(b_id, "1.0.0", &permissions, None, source),
    );
    grant_runtime(&engine, a_id, &["files.open", "files.save"]);
    grant_runtime(&engine, b_id, &["files.open", "files.save"]);

    let pick = run_script_json(&engine, a_id, json!({"method": "files.pick", "args": {}}));
    let handle = pick["ok"]["handles"][0].clone();
    let handle_id = handle["id"].as_str().expect("句柄 ID").to_owned();
    let pick_dump = serde_json::to_string(&pick).expect("序列化句柄响应");
    assert!(!pick_dump.contains(temp.path().to_string_lossy().as_ref()));
    assert_eq!(handle["name"], json!("sample.txt"));
    assert_eq!(handle["kind"], json!("file"));

    // 其他插件不能复用 A 的句柄。
    let cross = run_script_json(
        &engine,
        b_id,
        json!({"method": "files.readText", "args": {"handleId": handle_id}}),
    );
    assert_script_error(&cross, "permission-denied");

    let read = run_script_json(
        &engine,
        a_id,
        json!({"method": "files.readText", "args": {"handleId": handle_id, "maxBytes": 4}}),
    );
    assert_eq!(read["ok"]["text"], json!("你"));
    assert_eq!(read["ok"]["truncated"], json!(true));
    assert_eq!(read["ok"]["size"], json!(12));
    let bytes = run_script_json(
        &engine,
        a_id,
        json!({"method": "files.readBytes", "args": {"handleId": handle_id, "offset": 3, "maxBytes": 3}}),
    );
    assert_eq!(bytes["ok"]["base64"], json!("5aW9"));
    assert_eq!(bytes["ok"]["truncated"], json!(true));
    assert_eq!(bytes["ok"]["size"], json!(12));

    // 读句柄不可写，写句柄不可读；方向由宿主持有，插件无法篡改。
    let wrong_write = run_script_json(
        &engine,
        a_id,
        json!({"method": "files.writeText", "args": {"handleId": handle_id, "text": "x"}}),
    );
    assert_script_error(&wrong_write, "permission-denied");

    let save_text_resp = run_script_json(
        &engine,
        a_id,
        json!({"method": "files.save", "args": {"suggestedName": "save.txt", "mime": "text/plain"}}),
    );
    let write_handle = save_text_resp["ok"]["handle"]["id"]
        .as_str()
        .expect("保存句柄")
        .to_owned();
    let wrong_read = run_script_json(
        &engine,
        a_id,
        json!({"method": "files.readText", "args": {"handleId": write_handle}}),
    );
    assert_script_error(&wrong_read, "permission-denied");
    let write1 = run_script_json(
        &engine,
        a_id,
        json!({"method": "files.writeText", "args": {"handleId": write_handle, "text": "abc", "append": false}}),
    );
    assert_eq!(write1["ok"]["written"], json!(3));
    let write2 = run_script_json(
        &engine,
        a_id,
        json!({"method": "files.writeText", "args": {"handleId": write_handle, "text": "def", "append": true}}),
    );
    assert_eq!(write2["ok"]["written"], json!(3));
    assert_eq!(
        fs::read_to_string(&save_text).expect("读取写入文本"),
        "abcdef"
    );

    let save_bin_resp = run_script_json(
        &engine,
        a_id,
        json!({"method": "files.save", "args": {"suggestedName": "save.bin"}}),
    );
    let bin_handle = save_bin_resp["ok"]["handle"]["id"]
        .as_str()
        .expect("二进制保存句柄")
        .to_owned();
    let write_bytes = run_script_json(
        &engine,
        a_id,
        json!({"method": "files.writeBytes", "args": {"handleId": bin_handle, "base64": "AQID", "append": false}}),
    );
    assert_eq!(write_bytes["ok"]["written"], json!(3));
    assert_eq!(fs::read(&save_bin).expect("读取写入字节"), vec![1, 2, 3]);

    // 选择后端返回 txt 但插件只允许 png：服务层复核扩展名并拒绝。
    let filtered = run_script_json(
        &engine,
        a_id,
        json!({"method": "files.pick", "args": {"extensions": ["png"]}}),
    );
    assert_script_error(&filtered, "invalid-request");
    assert_eq!(engine.host_service_stack().resource_handle_count(), 3);

    // 停止插件推进 epoch 并清理全部句柄；旧句柄不能在新请求中继续使用。
    assert!(
        engine
            .stop_plugin(a_id, StopReason::Manual)
            .expect("停止插件 A")
    );
    assert_eq!(engine.host_service_stack().resource_handle_count(), 0);
    let stale_read = run_script_json(
        &engine,
        a_id,
        json!({"method": "files.readText", "args": {"handleId": handle_id}}),
    );
    assert_script_error(&stale_read, "not-found");
    let cleanup = engine.shutdown();
    assert!(cleanup.is_clean(), "退出清理失败：{cleanup:?}");
}

/// 受控网络、CSPRNG 与默认拒绝边界：URL/域名/端口/凭据/本地 host 均在传输前拒绝，
/// 响应有界截断；默认绑定不触系统后端、无权限时也不访问真实网络。
#[test]
fn network_csprng_and_default_bindings_enforce_policy() {
    if !worker_available("network_csprng_and_default_bindings_enforce_policy") {
        return;
    }
    let temp = TempRoot::new("p17h-network");
    let root = temp.join("isolated");
    let (backends, bindings) = Backends::new();
    let large_body = vec![b'x'; 1_048_576 + 10];
    backends.network.push(NetworkFetchResponse {
        status: 200,
        mime: "TEXT/PLAIN; charset=utf-8".to_owned(),
        body: large_body,
        truncated: false,
    });
    backends.network.push(NetworkFetchResponse {
        status: 204,
        mime: "text/plain".to_owned(),
        body: Vec::new(),
        truncated: false,
    });

    let engine =
        PluginHostEngine::open_isolated_with_bindings(&root, PluginHostConfig::default(), bindings)
            .expect("打开隔离引擎");
    let source = r#"const textResult = (value) => ({ kind: "text", text: JSON.stringify(value) });
globalThis.runbaMain = async function (request) {
  const cmd = JSON.parse(request.context.text);
  try {
    const result = await runbaHost.call(cmd.method, cmd.args || {});
    if (cmd.method === "network.fetch") {
      return textResult({
        ok: {
          status: result.status,
          mime: result.mime,
          truncated: result.truncated,
          length: result.text.length,
          head: result.text.slice(0, 4)
        }
      });
    }
    return textResult({ ok: result });
  } catch (error) {
    return textResult({ error: error.code || String(error) });
  }
};
"#;
    let plugin_id = "dev.runba.p17.network";
    let permissions = [
        "network:api.example.com",
        "random",
        "clipboard.write",
        "files.open",
        "dialog",
    ];
    install_package(
        &engine,
        &temp,
        "network.runba",
        &script_package_with(plugin_id, "1.0.0", &permissions, None, source),
    );
    grant_runtime(&engine, plugin_id, &["files.open"]);

    let allowed = run_script_json(
        &engine,
        plugin_id,
        json!({
            "method": "network.fetch",
            "args": {"url": "https://api.example.com/data?token=network-secret"}
        }),
    );
    assert_eq!(allowed["ok"]["status"], json!(200));
    assert_eq!(allowed["ok"]["mime"], json!("text/plain"));
    assert_eq!(allowed["ok"]["truncated"], json!(true));
    assert_eq!(allowed["ok"]["length"], json!(1_048_576));
    assert_eq!(allowed["ok"]["head"], json!("xxxx"));
    assert_eq!(backends.network.calls.load(Ordering::SeqCst), 1);
    let first_request = backends.network.requests.lock().unwrap()[0].clone();
    assert_eq!(
        first_request.url,
        "https://api.example.com/data?token=network-secret"
    );
    assert_eq!(first_request.method, "GET");
    assert_eq!(first_request.max_bytes, 1_048_576);

    for (label, url) in [
        ("disallowed-host", "https://evil.example.com/data"),
        ("http", "http://api.example.com/data"),
        ("explicit-port", "https://api.example.com:443/data"),
        ("credentials", "https://user:pass@api.example.com/data"),
        ("localhost", "https://localhost/data"),
        ("ip", "https://127.0.0.1/data"),
    ] {
        let value = run_script_json(
            &engine,
            plugin_id,
            json!({"method": "network.fetch", "args": {"url": url}}),
        );
        let actual = value
            .get("error")
            .and_then(Value::as_str)
            .unwrap_or_else(|| panic!("{label} 缺少错误码：{value}"));
        if label == "disallowed-host" {
            assert_eq!(actual, "permission-denied", "{label}");
        } else {
            // 本地/IP host 在权限匹配阶段即被拒绝，其余非法 URL 由合同或宿主服务拒绝。
            assert!(
                matches!(actual, "invalid-request" | "permission-denied"),
                "{label} 错误码不符：{actual}"
            );
        }
    }
    assert_eq!(
        backends.network.calls.load(Ordering::SeqCst),
        1,
        "非法或未授权 URL 必须在传输前拒绝"
    );
    let head = run_script_json(
        &engine,
        plugin_id,
        json!({"method": "network.fetch", "args": {"url": "https://api.example.com/head", "method": "HEAD"}}),
    );
    assert_eq!(head["ok"]["status"], json!(204));
    assert_eq!(head["ok"]["length"], json!(0));
    assert_eq!(backends.network.requests.lock().unwrap()[1].method, "HEAD");

    let r1 = run_script_json(
        &engine,
        plugin_id,
        json!({"method": "random.bytes", "args": {"length": 32}}),
    );
    let r2 = run_script_json(
        &engine,
        plugin_id,
        json!({"method": "random.bytes", "args": {"length": 32}}),
    );
    let b1 = r1["ok"]["base64"].as_str().expect("随机数 1");
    let b2 = r2["ok"]["base64"].as_str().expect("随机数 2");
    assert_ne!(b1, b2);
    assert_eq!(STANDARD.decode(b1).unwrap().len(), 32);
    assert_eq!(r1["ok"]["length"], json!(32));
    let too_long = run_script_json(
        &engine,
        plugin_id,
        json!({"method": "random.bytes", "args": {"length": 1025}}),
    );
    assert_script_error(&too_long, "invalid-request");
    let zero = run_script_json(
        &engine,
        plugin_id,
        json!({"method": "random.bytes", "args": {"length": 0}}),
    );
    assert_script_error(&zero, "invalid-request");

    // 默认绑定（无注入）：剪贴板/文件选择/对话框均返回 unsupported，且不产生日志；
    // 默认引擎插件不声明 network，network.fetch 在权限层拒绝，避免触碰真实网络。
    let default_root = temp.join("default-isolated");
    let default_engine = PluginHostEngine::open_isolated(&default_root).expect("打开默认隔离引擎");
    let default_id = "dev.runba.p17.defaults";
    let default_permissions = ["clipboard.write", "files.open", "dialog"];
    install_package(
        &default_engine,
        &temp,
        "default.runba",
        &script_package_with(default_id, "1.0.0", &default_permissions, None, source),
    );
    grant_runtime(&default_engine, default_id, &["files.open"]);
    for (method, args) in [
        (
            "clipboard.writeText",
            json!({"text": "never-touch", "sensitive": false}),
        ),
        ("files.pick", json!({})),
        ("dialog.confirm", json!({"title": "T", "message": "M"})),
        (
            "network.fetch",
            json!({"url": "https://api.example.com/blocked"}),
        ),
    ] {
        let value = run_script_json(
            &default_engine,
            default_id,
            json!({"method": method, "args": args}),
        );
        if method == "network.fetch" {
            assert_script_error(&value, "permission-denied");
        } else {
            assert_script_error(&value, "unsupported");
        }
    }
    assert!(default_engine.host_service_stack().logs().is_empty());
    assert_eq!(
        default_engine.host_service_stack().resource_handle_count(),
        0
    );
    default_engine.shutdown();
    let cleanup = engine.shutdown();
    assert!(cleanup.is_clean(), "退出清理失败：{cleanup:?}");
}

/// 声明式动作 copy-text/open-url 只经注入后端执行；默认后端明确拒绝且不触碰系统。
#[test]
fn declared_actions_use_injected_backends_only() {
    let temp = TempRoot::new("p17h-actions");
    let root = temp.join("isolated");
    let (backends, bindings) = Backends::new();
    let engine =
        PluginHostEngine::open_isolated_with_bindings(&root, PluginHostConfig::default(), bindings)
            .expect("打开隔离引擎");
    let plugin_id = "dev.runba.p17.actions";
    let manifest = json!({
        "schemaVersion": 1,
        "id": plugin_id,
        "name": "P17h Actions",
        "version": "1.0.0",
        "description": "P17 services action fixture",
        "author": "Runba Test",
        "license": "MIT",
        "apiVersion": 1,
        "minHostVersion": "1.0.0",
        "platforms": ["windows", "macos", "linux"],
        "runtime": "action",
        "commands": [{
            "id": "copy",
            "title": "复制并打开",
            "accepts": ["empty"],
            "mode": "action",
            "actions": [
                {"kind": "copy-text", "text": "action-secret", "sensitive": true},
                {"kind": "open-url", "url": "https://example.com/page"}
            ]
        }],
        "permissions": []
    });
    let package = build_package(&manifest, &[("README.md", b"# P17h action\n")]);
    let receipt = install_package(&engine, &temp, "actions.runba", &package);
    assert!(receipt.health_checked);
    let cancel = CancelToken::new();
    let routed = engine
        .route_command_with_services(
            &runba_plugin_host::CommandRequest::empty(plugin_id, "copy"),
            &cancel,
        )
        .expect("路由 action");
    let RoutedCommand::Script { outcome, .. } = routed else {
        panic!("action 必须走 P12 声明式路由");
    };
    assert_eq!(outcome.response.status, ResponseStatus::Ok);
    assert_eq!(outcome.declared_actions.len(), 2);
    let executed = engine
        .execute_declared_actions(plugin_id, &outcome.declared_actions)
        .expect("执行声明式动作");
    assert_eq!(executed.len(), 2);
    assert_eq!(
        backends
            .clipboard
            .state
            .lock()
            .unwrap()
            .text_writes
            .last()
            .cloned(),
        Some(("action-secret".to_owned(), true))
    );
    assert_eq!(
        backends.interaction.state.lock().unwrap().urls,
        vec!["https://example.com/page".to_owned()]
    );

    // 默认引擎无交互/剪贴板后端：声明式动作明确失败，不会触碰系统。
    let default_root = temp.join("default-isolated");
    let default_engine = PluginHostEngine::open_isolated(&default_root).expect("打开默认隔离引擎");
    install_package(&default_engine, &temp, "actions-default.runba", &package);
    let routed = default_engine
        .route_command_with_services(
            &runba_plugin_host::CommandRequest::empty(plugin_id, "copy"),
            &cancel,
        )
        .expect("默认引擎路由 action");
    let RoutedCommand::Script { outcome, .. } = routed else {
        panic!("action 必须走 P12 声明式路由");
    };
    let error = default_engine
        .execute_declared_actions(plugin_id, &outcome.declared_actions)
        .expect_err("默认后端必须拒绝声明式动作");
    assert_eq!(error.code(), "unsupported");
    default_engine.shutdown();
    let cleanup = engine.shutdown();
    assert!(cleanup.is_clean(), "退出清理失败：{cleanup:?}");
}

/// P12 命令级权限收窄与运行时首次授权：未 grant 的 files.open 拒绝，授权后放行；
/// 命令未声明的权限即使插件已获授权也在到达后端前拒绝。
#[test]
fn script_command_narrowing_and_runtime_permission_grant() {
    if !worker_available("script_command_narrowing_and_runtime_permission_grant") {
        return;
    }
    let temp = TempRoot::new("p17h-script-narrow");
    let root = temp.join("isolated");
    let (backends, bindings) = Backends::new();
    let sample = temp.join("grant.txt");
    fs::write(&sample, "granted-file").expect("写入授权测试文件");
    backends
        .resources
        .push_pick(vec![SelectedResource::from_path(&sample)]);
    let engine =
        PluginHostEngine::open_isolated_with_bindings(&root, PluginHostConfig::default(), bindings)
            .expect("打开隔离引擎");
    let source = r#"const textResult = (value) => ({ kind: "text", text: JSON.stringify(value) });
globalThis.runbaMain = async function (request) {
  const cmd = JSON.parse(request.context.text);
  try {
    const result = await runbaHost.call(cmd.method, cmd.args || {});
    return textResult({ ok: result });
  } catch (error) {
    return textResult({ error: error.code || String(error) });
  }
};
"#;

    let narrow_id = "dev.runba.p17.narrowscript";
    install_package(
        &engine,
        &temp,
        "narrow.runba",
        &script_package_with(
            narrow_id,
            "1.0.0",
            &["storage", "clipboard.write"],
            Some(&["storage"]),
            source,
        ),
    );
    let set = run_script_json(
        &engine,
        narrow_id,
        json!({"method": "storage.set", "args": {"key": "k", "value": "v"}}),
    );
    assert!(set.get("ok").is_some(), "storage 应在命令收窄内：{set}");
    let blocked = run_script_json(
        &engine,
        narrow_id,
        json!({"method": "clipboard.writeText", "args": {"text": "blocked", "sensitive": false}}),
    );
    assert_script_error(&blocked, "permission-denied");
    assert!(
        backends
            .clipboard
            .state
            .lock()
            .unwrap()
            .text_writes
            .is_empty()
    );

    let grant_id = "dev.runba.p17.grant";
    install_package(
        &engine,
        &temp,
        "grant.runba",
        &script_package_with(grant_id, "1.0.0", &["files.open"], None, source),
    );
    assert!(
        engine
            .manager()
            .authorization(grant_id)
            .expect("读取授权快照")
            .effective_granted
            .is_empty(),
        "files.open 属于运行时首次授权，未 grant 前不应生效"
    );
    let before = run_script_json(
        &engine,
        grant_id,
        json!({"method": "files.pick", "args": {}}),
    );
    assert_script_error(&before, "permission-denied");
    assert!(backends.resources.contexts.lock().unwrap().is_empty());
    grant_runtime(&engine, grant_id, &["files.open"]);
    let snapshot = engine.manager().authorization(grant_id).expect("授权快照");
    assert!(
        snapshot
            .effective_granted
            .contains(&"files.open".to_owned())
    );
    let after = run_script_json(
        &engine,
        grant_id,
        json!({"method": "files.pick", "args": {}}),
    );
    assert_eq!(after["ok"]["handles"].as_array().expect("句柄").len(), 1);
    assert_eq!(backends.resources.contexts.lock().unwrap().len(), 1);
    let cleanup = engine.shutdown();
    assert!(cleanup.is_clean(), "退出清理失败：{cleanup:?}");
}

/// 日志隐私与损坏存储：显式日志被清洗裁剪且不自动记录敏感值；损坏存储返回
/// internal、保留原件，错误消息不回显文件内容或隔离路径。
#[test]
fn log_privacy_and_corrupt_storage_fail_safely() {
    if !worker_available("log_privacy_and_corrupt_storage_fail_safely") {
        return;
    }
    let temp = TempRoot::new("p17h-privacy");
    let root = temp.join("isolated");
    let engine = PluginHostEngine::open_isolated(&root).expect("打开隔离引擎");
    let plugin_id = "dev.runba.p17.privacy";
    let source = r#"const long = "x".repeat(2000);
globalThis.runbaMain = async function () {
  await runbaHost.call("logger.log", { level: "warn", message: "line1\nline2\t" + long });
  return { kind: "none" };
};
"#;
    let receipt = install_package(
        &engine,
        &temp,
        "privacy.runba",
        &script_package_with(plugin_id, "1.0.0", &["storage"], None, source),
    );
    let cancel = CancelToken::new();
    let outcome = engine
        .execute_command_with_services(
            &runba_plugin_host::CommandRequest::text(plugin_id, "run", "privacy"),
            &cancel,
        )
        .expect("执行日志测试脚本");
    assert_eq!(outcome.response.status, ResponseStatus::Ok);
    let logs = engine.host_service_stack().logs();
    assert_eq!(logs.len(), 1);
    assert!(logs[0].message.starts_with("line1 line2 x"));
    assert_eq!(logs[0].message.chars().count(), 1024);
    assert!(!logs[0].message.chars().any(char::is_control));

    let host_dir = receipt.data_dir.join("runtime-host");
    fs::create_dir_all(&host_dir).expect("创建隔离存储目录");
    let storage_path = host_dir.join("storage.json");
    let corrupt = b"{\"key\":\"corrupt-storage-secret\"";
    fs::write(&storage_path, corrupt).expect("写入损坏存储样本");
    let descriptor = engine.resolve_descriptor(plugin_id).expect("运行时描述符");
    let context = HostServiceContext {
        plugin_id: descriptor.plugin_id.clone(),
        plugin_version: descriptor.version.clone(),
        command_id: "run".to_owned(),
        request_id: "018f0c1e-7a2b-7c3d-8e4f-1234567890ab".to_owned(),
        instance_id: "018f0c1e-7a2b-7c3d-8e4f-1234567890ac".to_owned(),
        generation: descriptor.authorization.epoch,
        data_dir: descriptor.data_dir.clone(),
        settings_namespace: descriptor.settings_namespace.clone(),
        storage_namespace: descriptor.storage_namespace.clone(),
        dark: false,
    };
    let error = engine
        .host_service_stack()
        .storage_get(&context, "key")
        .expect_err("损坏存储必须返回错误");
    assert_eq!(error.code, ErrorCode::Internal);
    assert!(!error.message.contains("corrupt-storage-secret"));
    assert!(
        !error
            .message
            .contains(temp.path().to_string_lossy().as_ref())
    );
    assert_eq!(fs::read(&storage_path).expect("读取原件"), corrupt);
    assert_eq!(engine.host_service_stack().logs().len(), 1);
    let cleanup = engine.shutdown();
    assert!(cleanup.is_clean(), "退出清理失败：{cleanup:?}");
}

/// 声明式动作绑定原始命令版本与授权 epoch：停止/更新后的旧结果、被替换的动作
/// 或已消费的旧输出均拒绝，注入后端不增调用；当前原始输出只能成功执行一次。
#[test]
fn declared_actions_require_live_original_outcome_and_single_use() {
    let temp = TempRoot::new("p17i-action-stale");
    let root = temp.join("isolated");
    let (backends, bindings) = Backends::new();
    let engine =
        PluginHostEngine::open_isolated_with_bindings(&root, PluginHostConfig::default(), bindings)
            .expect("打开隔离引擎");
    let plugin_id = "dev.runba.p17.actions.stale";
    install_package(
        &engine,
        &temp,
        "actions-stale-v1.runba",
        &action_package_with_text(plugin_id, "1.0.0", "v1-secret"),
    );

    // 一次性消费：同一份旧输出执行成功后不能再次执行。
    let actions1 = route_action_actions(&engine, plugin_id);
    let executed = engine
        .execute_declared_actions(plugin_id, &actions1)
        .expect("首次执行当前原始动作");
    assert_eq!(executed.len(), 2);
    assert_eq!(
        backends.clipboard.state.lock().unwrap().text_writes.len(),
        1
    );
    assert_eq!(backends.interaction.state.lock().unwrap().urls.len(), 1);
    let replay = engine
        .execute_declared_actions(plugin_id, &actions1)
        .expect_err("重复复用旧输出必须拒绝");
    assert_eq!(replay.code(), "permission-denied");
    assert_eq!(
        backends.clipboard.state.lock().unwrap().text_writes.len(),
        1
    );
    assert_eq!(backends.interaction.state.lock().unwrap().urls.len(), 1);

    // 动作内容被替换后不得执行；未替换的原始输出仍可执行一次。
    let actions2 = route_action_actions(&engine, plugin_id);
    let mut tampered = actions2.clone();
    tampered[0].text = Some("tampered-secret".to_owned());
    let rejected = engine
        .execute_declared_actions(plugin_id, &tampered)
        .expect_err("替换动作内容必须拒绝");
    assert_eq!(rejected.code(), "permission-denied");
    assert_eq!(
        backends.clipboard.state.lock().unwrap().text_writes.len(),
        1
    );
    assert_eq!(backends.interaction.state.lock().unwrap().urls.len(), 1);
    engine
        .execute_declared_actions(plugin_id, &actions2)
        .expect("原始动作仍只允许执行一次");
    assert_eq!(
        backends.clipboard.state.lock().unwrap().text_writes.len(),
        2
    );
    assert_eq!(backends.interaction.state.lock().unwrap().urls.len(), 2);

    // 停止插件推进 epoch 后，停止前取得的旧动作不得再执行。
    let actions3 = route_action_actions(&engine, plugin_id);
    assert!(
        engine
            .stop_plugin(plugin_id, StopReason::Manual)
            .expect("手动停止插件")
    );
    let stale_stop = engine
        .execute_declared_actions(plugin_id, &actions3)
        .expect_err("停止后的旧代次动作必须拒绝");
    assert_eq!(stale_stop.code(), "permission-denied");
    assert_eq!(
        backends.clipboard.state.lock().unwrap().text_writes.len(),
        2
    );
    assert_eq!(backends.interaction.state.lock().unwrap().urls.len(), 2);

    // 更新插件后旧版本结果失效；新版本动作按自身版本与代次执行。
    let actions_before_update = route_action_actions(&engine, plugin_id);
    let update = install_package(
        &engine,
        &temp,
        "actions-stale-v2.runba",
        &action_package_with_text(plugin_id, "2.0.0", "updated-secret"),
    );
    assert_eq!(update.version, "2.0.0");
    assert_eq!(update.previous_version.as_deref(), Some("1.0.0"));
    let stale_update = engine
        .execute_declared_actions(plugin_id, &actions_before_update)
        .expect_err("更新前的旧动作必须拒绝");
    assert_eq!(stale_update.code(), "permission-denied");
    assert_eq!(
        backends.clipboard.state.lock().unwrap().text_writes.len(),
        2
    );
    assert_eq!(backends.interaction.state.lock().unwrap().urls.len(), 2);
    let updated_actions = route_action_actions(&engine, plugin_id);
    engine
        .execute_declared_actions(plugin_id, &updated_actions)
        .expect("更新后的当前原始动作可执行");
    assert_eq!(
        backends
            .clipboard
            .state
            .lock()
            .unwrap()
            .text_writes
            .last()
            .cloned(),
        Some(("updated-secret".to_owned(), true))
    );
    assert_eq!(
        backends.clipboard.state.lock().unwrap().text_writes.len(),
        3
    );
    let cleanup = engine.shutdown();
    assert!(cleanup.is_clean(), "退出清理失败：{cleanup:?}");
}

/// files.pick 批量签发必须具备事务性：任一项目校验失败时不得登记前面已通过的项目；
/// 扩展名拒绝与文件不存在都返回稳定错误且句柄计数保持为零。
#[test]
fn files_pick_batch_failure_rolls_back_all_handles() {
    if !worker_available("files_pick_batch_failure_rolls_back_all_handles") {
        return;
    }
    let temp = TempRoot::new("p17i-pick-batch");
    let root = temp.join("isolated");
    let (backends, bindings) = Backends::new();
    let valid = temp.join("valid.txt");
    let bad_png = temp.join("bad.png");
    let missing = temp.join("missing.txt");
    fs::write(&valid, "batch-valid").expect("写入合法文件");
    fs::write(&bad_png, "not-selected").expect("写入被筛掉文件");
    for _ in 0..2 {
        backends.resources.push_pick(vec![
            SelectedResource::from_path(&valid),
            SelectedResource::from_path(&bad_png),
        ]);
    }
    backends.resources.push_pick(vec![
        SelectedResource::from_path(&valid),
        SelectedResource::from_path(&missing),
    ]);
    backends
        .resources
        .push_pick(vec![SelectedResource::from_path(&valid)]);
    let engine =
        PluginHostEngine::open_isolated_with_bindings(&root, PluginHostConfig::default(), bindings)
            .expect("打开隔离引擎");
    let plugin_id = "dev.runba.p17.pickbatch";
    let source = r#"const textResult = (value) => ({ kind: "text", text: JSON.stringify(value) });
globalThis.runbaMain = async function (request) {
  const cmd = JSON.parse(request.context.text);
  try {
    const result = await runbaHost.call(cmd.method, cmd.args || {});
    return textResult({ ok: result });
  } catch (error) {
    return textResult({ error: error.code || String(error) });
  }
};
"#;
    install_package(
        &engine,
        &temp,
        "pickbatch.runba",
        &script_package_with(plugin_id, "1.0.0", &["files.open"], None, source),
    );
    grant_runtime(&engine, plugin_id, &["files.open"]);

    for attempt in 0..2 {
        let result = run_script_json(
            &engine,
            plugin_id,
            json!({"method": "files.pick", "args": {"extensions": ["txt"]}}),
        );
        assert_script_error(&result, "invalid-request");
        assert_eq!(
            engine.host_service_stack().resource_handle_count(),
            0,
            "第 {attempt} 次扩展名失败不得残留句柄"
        );
    }
    let missing_result = run_script_json(
        &engine,
        plugin_id,
        json!({"method": "files.pick", "args": {}}),
    );
    assert_script_error(&missing_result, "not-found");
    assert_eq!(engine.host_service_stack().resource_handle_count(), 0);

    let success = run_script_json(
        &engine,
        plugin_id,
        json!({"method": "files.pick", "args": {"extensions": ["txt"]}}),
    );
    assert_eq!(success["ok"]["handles"].as_array().expect("句柄").len(), 1);
    assert_eq!(engine.host_service_stack().resource_handle_count(), 1);
    let cleanup = engine.shutdown();
    assert!(cleanup.is_clean(), "退出清理失败：{cleanup:?}");
}

/// files.readText 的 UTF-8 截断只允许回退末尾不完整字符序列；非法字节即使在
/// 截断点前 1–4 字节内也必须拒绝，同时合法多字节字符被截断仍可返回有效前缀。
#[test]
fn files_read_text_utf8_boundary_and_invalid_bytes() {
    if !worker_available("files_read_text_utf8_boundary_and_invalid_bytes") {
        return;
    }
    let temp = TempRoot::new("p17i-utf8");
    let root = temp.join("isolated");
    let (backends, bindings) = Backends::new();
    let valid = temp.join("valid.txt");
    let invalid = temp.join("invalid.txt");
    fs::write(&valid, "你好").expect("写入多字节文本");
    fs::write(&invalid, b"abc\xFFx").expect("写入非法 UTF-8 样本");
    backends
        .resources
        .push_pick(vec![SelectedResource::from_path(&valid)]);
    backends
        .resources
        .push_pick(vec![SelectedResource::from_path(&invalid)]);
    let engine =
        PluginHostEngine::open_isolated_with_bindings(&root, PluginHostConfig::default(), bindings)
            .expect("打开隔离引擎");
    let plugin_id = "dev.runba.p17.utf8";
    let source = r#"const textResult = (value) => ({ kind: "text", text: JSON.stringify(value) });
globalThis.runbaMain = async function (request) {
  const cmd = JSON.parse(request.context.text);
  try {
    const result = await runbaHost.call(cmd.method, cmd.args || {});
    return textResult({ ok: result });
  } catch (error) {
    return textResult({ error: error.code || String(error) });
  }
};
"#;
    install_package(
        &engine,
        &temp,
        "utf8.runba",
        &script_package_with(plugin_id, "1.0.0", &["files.open"], None, source),
    );
    grant_runtime(&engine, plugin_id, &["files.open"]);

    let picked = run_script_json(
        &engine,
        plugin_id,
        json!({"method": "files.pick", "args": {}}),
    );
    let valid_handle = picked["ok"]["handles"][0]["id"]
        .as_str()
        .expect("合法文件句柄")
        .to_owned();
    let boundary = run_script_json(
        &engine,
        plugin_id,
        json!({"method": "files.readText", "args": {"handleId": valid_handle, "maxBytes": 4}}),
    );
    assert_eq!(boundary["ok"]["text"], json!("你"));
    assert_eq!(boundary["ok"]["truncated"], json!(true));
    assert_eq!(boundary["ok"]["size"], json!(6));
    let complete = run_script_json(
        &engine,
        plugin_id,
        json!({"method": "files.readText", "args": {"handleId": valid_handle, "maxBytes": 6}}),
    );
    assert_eq!(complete["ok"]["text"], json!("你好"));
    assert_eq!(complete["ok"]["truncated"], json!(false));

    let picked = run_script_json(
        &engine,
        plugin_id,
        json!({"method": "files.pick", "args": {}}),
    );
    let invalid_handle = picked["ok"]["handles"][0]["id"]
        .as_str()
        .expect("非法文件句柄")
        .to_owned();
    let truncated_invalid = run_script_json(
        &engine,
        plugin_id,
        json!({"method": "files.readText", "args": {"handleId": invalid_handle, "maxBytes": 4}}),
    );
    assert_script_error(&truncated_invalid, "invalid-request");
    let full_invalid = run_script_json(
        &engine,
        plugin_id,
        json!({"method": "files.readText", "args": {"handleId": invalid_handle}}),
    );
    assert_script_error(&full_invalid, "invalid-request");
    let cleanup = engine.shutdown();
    assert!(cleanup.is_clean(), "退出清理失败：{cleanup:?}");
}

/// 验证桌面显式存储路径 + 注入绑定入口与保留的旧 API 同时可用，且默认栈为同一实例。
#[test]
fn desktop_bindings_entry_preserves_existing_engine_api() {
    let temp = TempRoot::new("p17h-desktop");
    let paths =
        StoragePaths::under_root(StorageEnvironment::Test, temp.path()).expect("构造测试存储路径");
    let (_backends, bindings) = Backends::new();
    let engine = PluginHostEngine::open_with_storage_paths_and_bindings(
        paths.clone(),
        PluginHostConfig::default(),
        bindings,
    )
    .expect("桌面存储路径入口打开引擎");
    let stack: Arc<HostServiceStack> = engine.host_service_stack();
    assert_eq!(stack.resource_handle_count(), 0);
    engine.set_theme_dark(true);
    assert!(engine.theme_dark());
    assert!(engine.host_service_stack().theme_dark());
    assert!(engine.nsh_runtime().theme_dark());
    // 保留 P14 HostServices 入口仍返回真实服务组合。
    let services: Arc<dyn HostServices> = engine.host_services();
    assert!(Arc::ptr_eq(&stack, &engine.host_service_stack()));
    drop(services);
    let cleanup = engine.shutdown();
    assert!(cleanup.is_clean());
    drop(engine);
    // 保留自定义 HostServices 覆盖：显式注入旧风格 LocalHostServices 仍能打开引擎。
    let custom = PluginHostConfig {
        host_services: Arc::new(runba_nsh_runtime::LocalHostServices::new()),
        ..PluginHostConfig::default()
    };
    let reopened = PluginHostEngine::open_with_storage_paths(paths, custom)
        .expect("旧风格自定义 HostServices 仍可打开");
    reopened.shutdown();
}
