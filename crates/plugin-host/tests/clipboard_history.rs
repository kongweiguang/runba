// @author kongweiguang

//! P20h 剪贴板历史服务真实宿主集成测试：真实 P11 安装/授权、真实 P13 NSH 会话与
//! v1 HostCall 校验，系统事件源/密钥/自动粘贴/时钟全部使用隔离测试替身；不读取
//! 真实剪贴板、系统密钥库或正式数据目录，不启动系统应用或修改桌面。

mod common;

use std::collections::BTreeMap;
use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use common::{TempRoot, build_package, write_package};
use runba_contracts::{ErrorCode, HostCallResult, HostCallResultStatus};
use runba_nsh_runtime::{HostServiceError, HostServiceResult};
use runba_plugin_host::{
    ClipboardAutoPasteBackend, ClipboardBackend, ClipboardFile, ClipboardHistoryClock,
    ClipboardHistoryContent, ClipboardHistoryEvent, ClipboardHistoryEventSink,
    ClipboardHistoryEventSource, ClipboardHistoryHostConfig, ClipboardHistoryImage,
    ClipboardHistoryKeyService, ClipboardHistoryKeyStatus, ClipboardImage, ClipboardSystemEvent,
    CommandRequest, HostAccessContext, HostServiceBindings, PluginHostConfig, PluginHostEngine,
    RoutedCommand, UnsupportedClipboardBackend,
};
use serde_json::{Value, json};

/// 测试用系统事件源：只保存回调并在测试中手动注入事件，绝不读取真实剪贴板。
#[derive(Default)]
struct FakeSource {
    inner: Mutex<FakeSourceInner>,
}

#[derive(Default)]
struct FakeSourceInner {
    started: bool,
    starts: usize,
    stops: usize,
    sink: Option<Arc<dyn ClipboardHistoryEventSink>>,
    fail_stop: bool,
}

impl FakeSource {
    /// 创建未启动的隔离事件源；只有服务显式 start 后才允许注入事件。
    fn new() -> Arc<Self> {
        Arc::new(Self::default())
    }

    /// 注入一次剪贴板变化；未启动时丢弃，模拟系统源停止后不再回调。
    fn emit(&self, event: ClipboardHistoryEvent) {
        let sink = self
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .sink
            .clone();
        if let Some(sink) = sink {
            sink.on_clipboard_event(event);
        }
    }

    /// 注入一次睡眠/唤醒系统事件；仅在源启动期间有效。
    fn system(&self, event: ClipboardSystemEvent) {
        let sink = self
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .sink
            .clone();
        if let Some(sink) = sink {
            sink.on_system_event(event);
        }
    }

    /// 读取当前是否处于监听状态，用于验证启用/暂停/撤权/卸载后的停止行为。
    fn started(&self) -> bool {
        self.inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .started
    }

    /// 返回 start 调用次数，验证状态读取不会无界重复启动。
    fn starts(&self) -> usize {
        self.inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .starts
    }

    /// 返回 stop 调用次数，配合 started 断言资源已回收。
    fn stops(&self) -> usize {
        self.inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .stops
    }

    /// 切换 stop 是否失败；失败时保留监听状态与回调用入口，模拟系统监听残留。
    fn set_fail_stop(&self, fail: bool) {
        self.inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .fail_stop = fail;
    }
}

impl ClipboardHistoryEventSource for FakeSource {
    /// 记录监听状态和回调用入口；真实 Windows 源应在此注册系统监听。
    fn start(&self, sink: Arc<dyn ClipboardHistoryEventSink>) -> HostServiceResult<()> {
        let mut inner = self
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        inner.started = true;
        inner.starts += 1;
        inner.sink = Some(sink);
        Ok(())
    }

    /// 同步移除回调入口并计数，模拟停止后不再投递事件；失败模式保留监听与
    /// 回调入口，用于验证宿主待重试、拒绝残留事件与未确认的新授权。
    fn stop(&self) -> HostServiceResult<()> {
        let mut inner = self
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        inner.stops += 1;
        if inner.fail_stop {
            return Err(HostServiceError::new(
                ErrorCode::Unavailable,
                "测试事件源停止失败",
            ));
        }
        inner.started = false;
        inner.sink = None;
        Ok(())
    }
}

/// 测试用密钥服务替身：只做可逆异或以保证密文不含明文；生产不得使用，
/// 真实桌面实现必须接入系统密钥库与成熟 AEAD。
struct FakeKeys {
    available: AtomicBool,
}

impl FakeKeys {
    /// 构造指定可用性的测试密钥端口。
    fn new(available: bool) -> Arc<Self> {
        Arc::new(Self {
            available: AtomicBool::new(available),
        })
    }

    /// 切换密钥可用性，模拟同一会话内密钥服务暂时不可用后恢复。
    fn set_available(&self, available: bool) {
        self.available.store(available, Ordering::SeqCst);
    }

    /// 读取当前测试密钥可用性。
    fn is_available(&self) -> bool {
        self.available.load(Ordering::SeqCst)
    }

    /// 仅测试用的可逆变换；固定测试密钥与前缀不构成生产加密方案。
    fn transform(&self, input: &[u8], encode: bool) -> HostServiceResult<Vec<u8>> {
        const PREFIX: &[u8] = b"RUNBA-TEST-SEAL-ONLY";
        const KEY: &[u8] = b"p20-test-only-key";
        if !self.is_available() {
            return Err(HostServiceError::new(
                ErrorCode::Unsupported,
                "测试密钥服务不可用",
            ));
        }
        if encode {
            let mut out = PREFIX.to_vec();
            out.extend(
                input
                    .iter()
                    .enumerate()
                    .map(|(index, byte)| byte ^ KEY[index % KEY.len()]),
            );
            Ok(out)
        } else {
            if !input.starts_with(PREFIX) {
                return Err(HostServiceError::new(
                    ErrorCode::Internal,
                    "测试密文格式不正确",
                ));
            }
            Ok(input[PREFIX.len()..]
                .iter()
                .enumerate()
                .map(|(index, byte)| byte ^ KEY[index % KEY.len()])
                .collect())
        }
    }
}

impl ClipboardHistoryKeyService for FakeKeys {
    /// 返回测试可用性与明确会话提示；不可用时不写任何历史文件。
    fn status(&self) -> ClipboardHistoryKeyStatus {
        let available = self.is_available();
        ClipboardHistoryKeyStatus {
            available,
            notice: if available {
                None
            } else {
                Some("系统密钥服务不可用，剪贴板历史仅保留在本次会话".to_owned())
            },
        }
    }

    /// 测试封装明文字节，供持久化测试验证密文不含正文。
    fn seal(&self, plaintext: &[u8], _aad: &[u8]) -> HostServiceResult<Vec<u8>> {
        self.transform(plaintext, true)
    }

    /// 测试解封密文字节，供同密钥重载与损坏文件测试。
    fn open(&self, ciphertext: &[u8], _aad: &[u8]) -> HostServiceResult<Vec<u8>> {
        self.transform(ciphertext, false)
    }
}

/// 测试用自动粘贴端口：可切换可用性/失败状态并记录调用次数。
#[derive(Default)]
struct FakePaste {
    available: AtomicBool,
    fail: AtomicBool,
    calls: AtomicUsize,
    cancelled: AtomicUsize,
}

impl FakePaste {
    /// 创建默认不可用的粘贴端口。
    fn new() -> Arc<Self> {
        Arc::new(Self::default())
    }

    /// 切换是否声称支持自动粘贴；真实实现应只在平台能力确认时返回 true。
    fn set_available(&self, available: bool) {
        self.available.store(available, Ordering::SeqCst);
    }

    /// 切换粘贴调用是否失败，用于验证失败时退回复制。
    fn set_fail(&self, fail: bool) {
        self.fail.store(fail, Ordering::SeqCst);
    }

    /// 返回粘贴尝试次数。
    fn calls(&self) -> usize {
        self.calls.load(Ordering::SeqCst)
    }

    /// 返回撤权/退出触发取消未完成交接的次数。
    fn cancelled(&self) -> usize {
        self.cancelled.load(Ordering::SeqCst)
    }
}

impl ClipboardAutoPasteBackend for FakePaste {
    /// 报告测试设定的可用性；构造/查询不触发系统输入。
    fn available(&self) -> bool {
        self.available.load(Ordering::SeqCst)
    }

    /// 记录一次粘贴尝试并按设定成功或返回不支持，不触碰真实输入设备。
    fn paste(&self, _context: &HostAccessContext) -> HostServiceResult<()> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        if self.fail.load(Ordering::SeqCst) {
            Err(HostServiceError::unsupported("clipboard.history.paste"))
        } else {
            Ok(())
        }
    }

    /// 记录取消调用，验证撤权/退出会收尾等待中的主线程交接。
    fn cancel_pending(&self) {
        self.cancelled.fetch_add(1, Ordering::SeqCst);
    }
}

/// 测试用时钟：由测试显式推进，验证保留期与限额清理不依赖真实等待。
struct FakeClock {
    now: AtomicU64,
}

impl FakeClock {
    /// 创建固定起点时钟，避免条目时间戳落到 0。
    fn new(now: u64) -> Arc<Self> {
        Arc::new(Self {
            now: AtomicU64::new(now),
        })
    }

    /// 前移测试时钟毫秒数。
    fn advance(&self, delta_ms: u64) {
        self.now.fetch_add(delta_ms, Ordering::SeqCst);
    }
}

impl ClipboardHistoryClock for FakeClock {
    /// 返回测试当前时间，不读取真实系统时钟。
    fn now_unix_ms(&self) -> u64 {
        self.now.load(Ordering::SeqCst)
    }
}

/// 测试剪贴板写入后端：记录文本/图片/文件写入，绝不访问真实剪贴板。
#[derive(Default)]
struct TestClipboard {
    state: Mutex<ClipboardWriteState>,
}

/// 测试记录的一次文件写入：(展示名, 宿主内部路径, 声明大小)。
type WrittenFile = (String, Option<PathBuf>, u64);
/// 测试记录的一次文件列表写入及敏感标记。
type WrittenFiles = (Vec<WrittenFile>, bool);

#[derive(Default)]
struct ClipboardWriteState {
    texts: Vec<(String, bool)>,
    images: Vec<(String, String, Vec<u8>, bool)>,
    files: Vec<WrittenFiles>,
}

impl ClipboardBackend for TestClipboard {
    /// 读取文本固定返回 None；历史服务自身不依赖此方法。
    fn read_text(&self, _context: &HostAccessContext) -> HostServiceResult<Option<String>> {
        Ok(None)
    }

    /// 记录文本写入及敏感标记，供复制/合并/粘贴回退断言。
    fn write_text(
        &self,
        _context: &HostAccessContext,
        text: &str,
        sensitive: bool,
    ) -> HostServiceResult<()> {
        self.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .texts
            .push((text.to_owned(), sensitive));
        Ok(())
    }

    /// 记录图片写入内容与敏感标记，供图片条目复制断言。
    fn write_image(
        &self,
        _context: &HostAccessContext,
        image: &ClipboardImage,
        sensitive: bool,
    ) -> HostServiceResult<()> {
        self.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .images
            .push((
                image.name.clone(),
                image.mime.clone(),
                image.bytes.clone(),
                sensitive,
            ));
        Ok(())
    }

    /// 记录文件列表写入，路径只在测试内部核对不进入列表响应。
    fn write_files(
        &self,
        _context: &HostAccessContext,
        files: &[ClipboardFile],
        sensitive: bool,
    ) -> HostServiceResult<()> {
        self.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .files
            .push((
                files
                    .iter()
                    .map(|file| (file.name.clone(), file.path.clone(), file.size_bytes))
                    .collect(),
                sensitive,
            ));
        Ok(())
    }
}

/// 测试组合：所有系统端口都使用隔离替身并允许测试检查记录。
struct TestRig {
    source: Arc<FakeSource>,
    keys: Arc<FakeKeys>,
    paste: Arc<FakePaste>,
    clock: Arc<FakeClock>,
    clipboard: Arc<TestClipboard>,
}

impl TestRig {
    /// 创建默认可用密钥与可用事件源的隔离端口组合。
    fn new(keys_available: bool) -> Self {
        Self {
            source: FakeSource::new(),
            keys: FakeKeys::new(keys_available),
            paste: FakePaste::new(),
            clock: FakeClock::new(1_790_000_000_000),
            clipboard: Arc::new(TestClipboard::default()),
        }
    }

    /// 构造注入全部隔离端口的宿主配置。
    fn config(&self) -> PluginHostConfig {
        PluginHostConfig {
            clipboard_history: ClipboardHistoryHostConfig {
                event_source: self.source.clone(),
                key_service: self.keys.clone(),
                auto_paste: self.paste.clone(),
                clock: self.clock.clone(),
            },
            ..PluginHostConfig::default()
        }
    }

    /// 构造带测试剪贴板写入后端的绑定，避免默认拒绝导致复制测试失败。
    fn bindings(&self) -> HostServiceBindings {
        HostServiceBindings::default().with_clipboard(self.clipboard.clone())
    }
}

/// 安装带完整/收窄命令的真实 NSH 测试插件；只写隔离根内的测试包。
fn install_nsh_plugin(engine: &PluginHostEngine, temp: &TempRoot, plugin_id: &str) -> PathBuf {
    let manifest = json!({
        "schemaVersion": 1,
        "id": plugin_id,
        "name": "P20 clipboard host fixture",
        "version": "1.0.0",
        "description": "P20 clipboard history fixture",
        "author": "Runba Test",
        "license": "MIT",
        "apiVersion": 1,
        "minHostVersion": "0.1.0",
        "platforms": ["windows", "macos", "linux"],
        "runtime": "nsh",
        "entry": "dist/main.js",
        "commands": [
            {
                "id": "panel",
                "title": "完整权限",
                "accepts": ["empty"],
                "mode": "view",
                "permissions": ["clipboard.read", "clipboard.watch", "clipboard.write", "storage"]
            },
            {
                "id": "narrow",
                "title": "收窄权限",
                "accepts": ["empty"],
                "mode": "view",
                "permissions": ["storage"]
            }
        ],
        "permissions": ["clipboard.read", "clipboard.watch", "clipboard.write", "storage"]
    });
    let package = build_package(
        &manifest,
        &[
            (
                "dist/main.js",
                b"globalThis.runbaMain = async function () { return { kind: \"none\" }; };\n",
            ),
            ("README.md", b"# P20 clipboard history fixture\n"),
        ],
    );
    let path = write_package(temp, &format!("{plugin_id}.runba"), &package);
    let report = engine.preflight(&path).expect("预检 P20 NSH 测试包");
    engine
        .confirm(&report.preflight_id, report.required_approval)
        .expect("确认安装 P20 NSH 测试包");
    engine
        .manager()
        .grant_permission(plugin_id, "clipboard.read")
        .expect("授予 clipboard.read");
    engine
        .manager()
        .grant_permission(plugin_id, "clipboard.watch")
        .expect("授予 clipboard.watch");
    path
}

/// 打开指定插件/命令的真实 NSH 会话；失败直接 panic 以便定位夹具配置问题。
fn open_panel(
    engine: &PluginHostEngine,
    plugin_id: &str,
    command_id: &str,
) -> runba_nsh_runtime::NshSession {
    let cancel = runba_application::CancelToken::new();
    match engine
        .route_command_with_services(&CommandRequest::empty(plugin_id, command_id), &cancel)
        .expect("打开 NSH 面板")
    {
        RoutedCommand::NshView { session, .. } => *session,
        _ => panic!("view 命令必须路由到 NSH"),
    }
}

/// 经真实 P13 运行时派发一次 host-call；关联字段全部来自当前活会话。
fn dispatch_nsh(
    engine: &PluginHostEngine,
    session: &runba_nsh_runtime::NshSession,
    seq: &mut u32,
    method: &str,
    args: Value,
) -> HostCallResult {
    *seq += 1;
    let payload = json!({
        "schemaVersion": 1,
        "type": "host-call",
        "callId": format!("4c000000-0000-4000-8000-{:012}", *seq),
        "requestId": session.request.request_id.as_str(),
        "instanceId": session.request.instance_id.as_str(),
        "generation": session.request.generation,
        "method": method,
        "args": args
    });
    engine
        .nsh_runtime()
        .dispatch_host_call(session.token.instance_id.as_str(), payload)
}

/// 调用 `clipboard.history` 并按插件形状把 payload 序列化成有界 JSON 字符串。
fn call_history(
    engine: &PluginHostEngine,
    session: &runba_nsh_runtime::NshSession,
    seq: &mut u32,
    op: &str,
    payload: Value,
) -> HostCallResult {
    let encoded = serde_json::to_string(&payload).expect("序列化测试 payload");
    dispatch_nsh(
        engine,
        session,
        seq,
        "clipboard.history",
        json!({ "op": op, "payload": encoded }),
    )
}

/// 断言历史调用成功并解析返回 JSON 对象。
fn history_ok(
    engine: &PluginHostEngine,
    session: &runba_nsh_runtime::NshSession,
    seq: &mut u32,
    op: &str,
    payload: Value,
) -> Value {
    let result = call_history(engine, session, seq, op, payload);
    assert_eq!(
        result.status,
        HostCallResultStatus::Ok,
        "预期剪贴板历史调用成功：{result:?}"
    );
    let map: &BTreeMap<String, Value> = result.result.as_ref().expect("成功回执包含 result");
    let encoded = map
        .get("result")
        .and_then(Value::as_str)
        .expect("clipboard.history 回执包含 JSON 字符串 result");
    assert!(encoded.chars().count() <= 1_048_576, "回执超过 v1 文本上限");
    serde_json::from_str(encoded).expect("解析剪贴板历史结果对象")
}

/// 断言历史调用失败且返回稳定错误码。
fn history_err(
    engine: &PluginHostEngine,
    session: &runba_nsh_runtime::NshSession,
    seq: &mut u32,
    op: &str,
    payload: Value,
) -> String {
    let result = call_history(engine, session, seq, op, payload);
    assert_eq!(
        result.status,
        HostCallResultStatus::Error,
        "预期剪贴板历史调用失败：{result:?}"
    );
    let error = result.error.as_ref().expect("错误回执包含 error");
    error.code.as_str().to_owned()
}

/// 构造一条文本测试事件；默认不敏感，来源可选。
fn text_event(text: &str, source_app: Option<&str>) -> ClipboardHistoryEvent {
    ClipboardHistoryEvent {
        content: ClipboardHistoryContent::Text(text.to_owned()),
        source_app: source_app.map(str::to_owned),
        sensitive: false,
        timestamp_ms: None,
    }
}

/// 从 list 结果提取条目数组并按条件查找单条。
fn find_item(list: &Value, predicate: impl Fn(&Value) -> bool) -> &Value {
    list["items"]
        .as_array()
        .expect("list items 数组")
        .iter()
        .find(|item| predicate(item))
        .expect("列表中应存在匹配条目")
}

/// 读取 list 结果中所有条目的 ID 列表。
fn item_ids(list: &Value) -> Vec<String> {
    list["items"]
        .as_array()
        .expect("list items 数组")
        .iter()
        .filter_map(|item| item["id"].as_str().map(str::to_owned))
        .collect()
}

/// 测试默认关闭、独立授权、权限/命令收窄与受控订阅主体；不触碰真实系统能力。
#[test]
fn clipboard_history_defaults_permissions_and_separate_authorization() {
    let temp = TempRoot::new("p20h-perms");
    let root = temp.join("isolated");
    let rig = TestRig::new(false);
    let engine = PluginHostEngine::open_isolated_with_bindings(&root, rig.config(), rig.bindings())
        .expect("打开隔离引擎");

    let plugin_a = "dev.runba.p20.a";
    let plugin_b = "dev.runba.p20.b";
    install_nsh_plugin(&engine, &temp, plugin_a);
    install_nsh_plugin(&engine, &temp, plugin_b);

    // 未声明 clipboard.watch 的插件在 v1 权限校验阶段即被拒绝。
    let plugin_c = "dev.runba.p20.c";
    let manifest = json!({
        "schemaVersion": 1,
        "id": plugin_c,
        "name": "P20 no watch",
        "version": "1.0.0",
        "description": "P20 no watch fixture",
        "author": "Runba Test",
        "license": "MIT",
        "apiVersion": 1,
        "minHostVersion": "0.1.0",
        "platforms": ["windows", "macos", "linux"],
        "runtime": "nsh",
        "entry": "dist/main.js",
        "commands": [{"id": "panel", "title": "面板", "accepts": ["empty"], "mode": "view"}],
        "permissions": ["storage"]
    });
    let package = build_package(
        &manifest,
        &[
            (
                "dist/main.js",
                b"globalThis.runbaMain = async function () { return { kind: \"none\" }; };\n",
            ),
            ("README.md", b"# no watch\n"),
        ],
    );
    let path = write_package(&temp, "no-watch.runba", &package);
    let report = engine.preflight(&path).expect("预检无 watch 包");
    engine
        .confirm(&report.preflight_id, report.required_approval)
        .expect("安装无 watch 包");
    let session_c = open_panel(&engine, plugin_c, "panel");
    let mut seq_c = 0;
    assert_eq!(
        history_err(&engine, &session_c, &mut seq_c, "status", json!({}),),
        "permission-denied"
    );

    let session_a = open_panel(&engine, plugin_a, "panel");
    let mut seq = 0;
    let status = history_ok(&engine, &session_a, &mut seq, "status", json!({}));
    assert_eq!(status["available"], json!(true));
    assert_eq!(status["enabled"], json!(false));
    assert_eq!(status["authorized"], json!(false));
    assert_eq!(status["paused"], json!(false));
    assert_eq!(status["skipSensitive"], json!(true));
    assert_eq!(status["sessionOnly"], json!(true));
    assert_eq!(status["persistent"], json!(false));
    assert_eq!(status["encryptionAvailable"], json!(false));
    assert_eq!(status["keyServiceAvailable"], json!(false));
    assert_eq!(status["persistence"], json!("session"));
    assert_eq!(status["autoPasteAvailable"], json!(false));
    assert_eq!(status["maxItems"], json!(500));
    assert_eq!(status["maxBytes"], json!(50 * 1024 * 1024));
    assert_eq!(status["retentionDays"], json!(7));
    assert!(
        status["lastError"]
            .as_str()
            .is_some_and(|message| message.contains("仅保留"))
    );
    assert_eq!(rig.source.starts(), 0);
    assert_eq!(
        history_err(&engine, &session_a, &mut seq, "list", json!({}),),
        "permission-denied"
    );
    assert_eq!(
        history_err(
            &engine,
            &session_a,
            &mut seq,
            "configure",
            json!({"enabled": true, "maxItems": 3}),
        ),
        "invalid-request"
    );
    assert_eq!(
        history_err(
            &engine,
            &session_a,
            &mut seq,
            "configure",
            json!({"enabled": true, "maxBytes": 1024}),
        ),
        "invalid-request"
    );
    assert_eq!(
        history_err(
            &engine,
            &session_a,
            &mut seq,
            "configure",
            json!({"enabled": true, "unknown": 1}),
        ),
        "invalid-request"
    );
    let status = history_ok(
        &engine,
        &session_a,
        &mut seq,
        "configure",
        json!({"enabled": true}),
    );
    assert_eq!(status["enabled"], json!(true));
    assert_eq!(status["authorized"], json!(true));
    assert_eq!(status["sessionOnly"], json!(true));
    assert_eq!(rig.source.starts(), 1);
    assert!(rig.source.started());

    // 受控订阅仍走既有 clipboard.subscribe/unsubscribe 与 watch 权限。
    let subscribed = dispatch_nsh(
        &engine,
        &session_a,
        &mut seq,
        "clipboard.subscribe",
        json!({}),
    );
    assert_eq!(subscribed.status, HostCallResultStatus::Ok);
    let sub_id = subscribed
        .result
        .as_ref()
        .and_then(|map| map.get("subscriptionId"))
        .and_then(Value::as_str)
        .expect("订阅 ID")
        .to_owned();
    let unsubscribed = dispatch_nsh(
        &engine,
        &session_a,
        &mut seq,
        "clipboard.unsubscribe",
        json!({"subscriptionId": sub_id}),
    );
    assert_eq!(unsubscribed.status, HostCallResultStatus::Ok);

    // 同一插件内被命令级 permissions 收窄掉 watch 时也拒绝历史调用。
    let narrow = open_panel(&engine, plugin_a, "narrow");
    let mut narrow_seq = 0;
    assert_eq!(
        history_err(&engine, &narrow, &mut narrow_seq, "status", json!({}),),
        "permission-denied"
    );

    // 另一插件即使持有 watch 也不能读取/抢占已由 A 单独授权的历史。
    let session_b = open_panel(&engine, plugin_b, "panel");
    let mut seq_b = 0;
    let status_b = history_ok(&engine, &session_b, &mut seq_b, "status", json!({}));
    assert_eq!(status_b["authorized"], json!(false));
    assert_eq!(
        history_err(&engine, &session_b, &mut seq_b, "list", json!({})),
        "permission-denied"
    );
    assert_eq!(
        history_err(
            &engine,
            &session_b,
            &mut seq_b,
            "configure",
            json!({"enabled": true}),
        ),
        "permission-denied"
    );
    // 非授权插件的策略修改也被拒绝，不泄露历史配置。
    assert_eq!(
        history_err(
            &engine,
            &session_b,
            &mut seq_b,
            "configure",
            json!({"maxItems": 20}),
        ),
        "permission-denied"
    );

    // 关闭历史撤销单独授权并停源，已有会话仍可读取关闭后的状态。
    let status = history_ok(
        &engine,
        &session_a,
        &mut seq,
        "configure",
        json!({"enabled": false}),
    );
    assert_eq!(status["enabled"], json!(false));
    assert_eq!(status["authorized"], json!(false));
    assert!(!rig.source.started());

    let cleanup = engine.shutdown();
    assert!(cleanup.is_clean(), "引擎退出清理失败：{cleanup:?}");
    assert!(!rig.source.started());
}

/// 测试采集过滤、去重、搜索、收藏置顶、复制粘贴、合并、暂停与睡眠唤醒及限额。
#[test]
fn clipboard_history_capture_ops_limits_and_system_events() {
    let temp = TempRoot::new("p20h-ops");
    let root = temp.join("isolated");
    let rig = TestRig::new(true);
    let engine = PluginHostEngine::open_isolated_with_bindings(&root, rig.config(), rig.bindings())
        .expect("打开隔离引擎");
    let plugin_id = "dev.runba.p20.ops";
    install_nsh_plugin(&engine, &temp, plugin_id);
    let session = open_panel(&engine, plugin_id, "panel");
    let mut seq = 0;
    let status = history_ok(
        &engine,
        &session,
        &mut seq,
        "configure",
        json!({
            "enabled": true,
            "excludedApps": ["KeePassXC"],
            "retentionDays": 1,
            "maxItems": 100,
            "maxBytes": 1_048_576
        }),
    );
    assert_eq!(status["persistent"], json!(true));
    assert_eq!(status["sessionOnly"], json!(false));
    assert_eq!(status["persistence"], json!("encrypted"));
    assert_eq!(status["encryptionAvailable"], json!(true));
    assert_eq!(rig.source.starts(), 1);

    // 正常文本与重复文本去重；重复保留同一条并递增 duplicateCount。
    rig.source.emit(text_event("Hello World", Some("Notepad")));
    rig.clock.advance(10);
    rig.source.emit(text_event("Hello World", Some("Notepad")));
    let list = history_ok(&engine, &session, &mut seq, "list", json!({}));
    assert_eq!(list["total"], json!(1));
    let hello = find_item(&list, |item| item["text"] == json!("Hello World"));
    let hello_id = hello["id"].as_str().expect("hello id").to_owned();
    assert_eq!(hello["kind"], json!("text"));
    assert_eq!(hello["duplicateCount"], json!(2));
    assert_eq!(hello["sourceApp"], json!("Notepad"));
    assert_eq!(hello["favorite"], json!(false));
    assert_eq!(hello["pinned"], json!(false));

    // 来源排除、平台敏感标记与常见敏感模式都不入库。
    rig.source
        .emit(text_event("excluded app text", Some("KeePassXC.exe")));
    rig.source.emit(ClipboardHistoryEvent {
        content: ClipboardHistoryContent::Text("platform marked secret".to_owned()),
        source_app: Some("Editor".to_owned()),
        sensitive: true,
        timestamp_ms: None,
    });
    for sensitive in [
        "password=hunter2",
        "Authorization: Bearer abcdefghijklmnop",
        "-----BEGIN PRIVATE KEY-----\nMIIBVQ\n-----END PRIVATE KEY-----",
        "eyJhbGciOiJIUzI1NiIsInR5cCI6IkpXVCJ9.eyJzdWIiOiIxMjM0NTY3ODkwIn0.signaturevalue",
        "4111 1111 1111 1111",
        "ghp_1234567890abcdefghij",
    ] {
        rig.source.emit(text_event(sensitive, Some("Editor")));
    }
    let list = history_ok(&engine, &session, &mut seq, "list", json!({}));
    assert_eq!(list["total"], json!(1));

    // 图片与文件条目：列表返回元信息/文件名但不暴露路径或图片字节。
    let image_bytes = vec![137u8, 80, 78, 71, 1, 2, 3, 4];
    rig.source.emit(ClipboardHistoryEvent {
        content: ClipboardHistoryContent::Image(ClipboardHistoryImage {
            name: "shot.png".to_owned(),
            mime: "image/png".to_owned(),
            bytes: image_bytes.clone(),
            width: Some(640),
            height: Some(480),
        }),
        source_app: Some("Screenshot".to_owned()),
        sensitive: false,
        timestamp_ms: None,
    });
    rig.clock.advance(10);
    let temp_file = temp.join("report.txt");
    fs::write(&temp_file, b"report-body").expect("写测试文件");
    rig.source.emit(ClipboardHistoryEvent {
        content: ClipboardHistoryContent::Files(vec![
            ClipboardFile {
                name: "report.txt".to_owned(),
                path: Some(temp_file.clone()),
                size_bytes: 11,
            },
            ClipboardFile {
                name: "summary.md".to_owned(),
                path: None,
                size_bytes: 9,
            },
        ]),
        source_app: Some("Files".to_owned()),
        sensitive: false,
        timestamp_ms: None,
    });
    let list = history_ok(&engine, &session, &mut seq, "list", json!({}));
    assert_eq!(list["total"], json!(3));
    let image = find_item(&list, |item| item["kind"] == json!("image"));
    let image_id = image["id"].as_str().expect("image id").to_owned();
    assert_eq!(image["width"], json!(640));
    assert_eq!(image["height"], json!(480));
    assert_eq!(image["mime"], json!("image/png"));
    assert_eq!(image["fileNames"], json!(["shot.png"]));
    assert_eq!(image["text"], json!(""));
    assert!(!image.to_string().contains("137,80"));
    let files = find_item(&list, |item| item["kind"] == json!("files"));
    let files_id = files["id"].as_str().expect("files id").to_owned();
    assert_eq!(files["fileNames"], json!(["report.txt", "summary.md"]));
    assert_eq!(files["fileCount"], json!(2));
    assert_eq!(files["sizeBytes"], json!(20));

    // 图片字节与文件列表重复出现时同样按指纹去重合并。
    rig.clock.advance(5);
    rig.source.emit(ClipboardHistoryEvent {
        content: ClipboardHistoryContent::Image(ClipboardHistoryImage {
            name: "shot.png".to_owned(),
            mime: "image/png".to_owned(),
            bytes: image_bytes.clone(),
            width: Some(640),
            height: Some(480),
        }),
        source_app: Some("Screenshot".to_owned()),
        sensitive: false,
        timestamp_ms: None,
    });
    rig.clock.advance(5);
    rig.source.emit(ClipboardHistoryEvent {
        content: ClipboardHistoryContent::Files(vec![
            ClipboardFile {
                name: "report.txt".to_owned(),
                path: Some(temp_file.clone()),
                size_bytes: 11,
            },
            ClipboardFile {
                name: "summary.md".to_owned(),
                path: None,
                size_bytes: 9,
            },
        ]),
        source_app: Some("Files".to_owned()),
        sensitive: false,
        timestamp_ms: None,
    });
    let list = history_ok(&engine, &session, &mut seq, "list", json!({}));
    assert_eq!(list["total"], json!(3));
    assert_eq!(
        find_item(&list, |item| item["id"] == json!(image_id))["duplicateCount"],
        json!(2)
    );
    assert_eq!(
        find_item(&list, |item| item["id"] == json!(files_id))["duplicateCount"],
        json!(2)
    );
    let root_text = temp_file.to_string_lossy().to_string();
    assert!(
        !list.to_string().contains(&root_text),
        "列表不得泄露文件真实路径"
    );

    // 搜索按 token 且不区分大小写，支持种类/收藏/置顶过滤与分页游标。
    let search = history_ok(
        &engine,
        &session,
        &mut seq,
        "list",
        json!({"query": "HELLO world"}),
    );
    assert_eq!(search["total"], json!(1));
    assert_eq!(search["items"][0]["id"], json!(hello_id));
    let kind_image = history_ok(
        &engine,
        &session,
        &mut seq,
        "list",
        json!({"kind": "image"}),
    );
    assert_eq!(kind_image["total"], json!(1));
    assert_eq!(kind_image["items"][0]["id"], json!(image_id));
    let page = history_ok(&engine, &session, &mut seq, "list", json!({"limit": 1}));
    assert_eq!(page["items"].as_array().map(Vec::len), Some(1));
    assert_eq!(page["total"], json!(3));
    assert_eq!(page["hasMore"], json!(true));
    let cursor = page["nextCursor"].as_str().expect("nextCursor").to_owned();
    let page2 = history_ok(
        &engine,
        &session,
        &mut seq,
        "list",
        json!({"limit": 1, "cursor": cursor}),
    );
    assert_eq!(page2["items"].as_array().map(Vec::len), Some(1));
    assert_ne!(page2["items"][0]["id"], page["items"][0]["id"]);
    assert_eq!(
        history_err(&engine, &session, &mut seq, "list", json!({"cursor": "-1"}),),
        "invalid-request"
    );

    // 收藏/置顶与筛选排序。
    let favored = history_ok(
        &engine,
        &session,
        &mut seq,
        "favorite",
        json!({"id": hello_id, "favorite": true}),
    );
    assert_eq!(favored["favorite"], json!(true));
    let pinned = history_ok(
        &engine,
        &session,
        &mut seq,
        "pin",
        json!({"id": image_id, "pinned": true}),
    );
    assert_eq!(pinned["pinned"], json!(true));
    let fav_only = history_ok(
        &engine,
        &session,
        &mut seq,
        "list",
        json!({"favoriteOnly": true}),
    );
    assert_eq!(fav_only["total"], json!(1));
    assert_eq!(fav_only["items"][0]["id"], json!(hello_id));
    let pin_only = history_ok(
        &engine,
        &session,
        &mut seq,
        "list",
        json!({"pinnedOnly": true}),
    );
    assert_eq!(pin_only["items"][0]["id"], json!(image_id));
    let all = history_ok(&engine, &session, &mut seq, "list", json!({}));
    assert_eq!(all["items"][0]["id"], json!(image_id));
    assert_eq!(
        history_err(
            &engine,
            &session,
            &mut seq,
            "favorite",
            json!({"id": "missing", "favorite": true}),
        ),
        "not-found"
    );
    assert_eq!(
        history_err(
            &engine,
            &session,
            &mut seq,
            "favorite",
            json!({"id": hello_id, "favorite": "yes"}),
        ),
        "invalid-request"
    );

    // 复制文本/图片/文件；内部写入回声不得新增或重复计数。
    let copied = history_ok(&engine, &session, &mut seq, "copy", json!({"id": hello_id}));
    assert_eq!(copied["copied"], json!(true));
    assert_eq!(copied["kind"], json!("text"));
    {
        let writes = rig.clipboard.state.lock().unwrap();
        assert_eq!(
            writes.texts.last().cloned(),
            Some(("Hello World".to_owned(), false))
        );
    }
    rig.source.emit(text_event("Hello World", Some("Notepad")));
    let after_echo = history_ok(&engine, &session, &mut seq, "list", json!({}));
    let hello = find_item(&after_echo, |item| item["id"] == json!(hello_id));
    assert_eq!(hello["duplicateCount"], json!(2));
    assert_eq!(hello["useCount"], json!(1));
    assert_eq!(after_echo["total"], json!(3));

    let copied_image = history_ok(&engine, &session, &mut seq, "copy", json!({"id": image_id}));
    assert_eq!(copied_image["kind"], json!("image"));
    {
        let writes = rig.clipboard.state.lock().unwrap();
        let (name, mime, bytes, sensitive) = writes.images.last().expect("图片写入");
        assert_eq!(name, "shot.png");
        assert_eq!(mime, "image/png");
        assert_eq!(bytes, &image_bytes);
        assert!(!sensitive);
    }
    let copied_files = history_ok(&engine, &session, &mut seq, "copy", json!({"id": files_id}));
    assert_eq!(copied_files["kind"], json!("files"));
    {
        let writes = rig.clipboard.state.lock().unwrap();
        let (files, sensitive) = writes.files.last().expect("文件写入");
        assert_eq!(files.len(), 2);
        assert_eq!(files[0].0, "report.txt");
        assert_eq!(files[0].1.as_deref(), Some(temp_file.as_path()));
        assert!(!sensitive);
    }

    // 合并复制只允许文本条目；合并结果作为新文本条目记录。
    rig.clock.advance(10);
    rig.source.emit(text_event("alpha", Some("Editor")));
    rig.clock.advance(10);
    rig.source.emit(text_event("beta", Some("Editor")));
    let list = history_ok(&engine, &session, &mut seq, "list", json!({}));
    let alpha_id = find_item(&list, |item| item["text"] == json!("alpha"))["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let beta_id = find_item(&list, |item| item["text"] == json!("beta"))["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let merged = history_ok(
        &engine,
        &session,
        &mut seq,
        "merge",
        json!({"ids": [alpha_id, beta_id]}),
    );
    assert_eq!(merged["count"], json!(2));
    assert_eq!(merged["copied"], json!(true));
    assert_eq!(merged["fallback"], json!(false));
    {
        let writes = rig.clipboard.state.lock().unwrap();
        assert_eq!(
            writes.texts.last().map(|entry| entry.0.as_str()),
            Some("alpha\nbeta")
        );
    }
    let list = history_ok(
        &engine,
        &session,
        &mut seq,
        "list",
        json!({"query": "alpha beta"}),
    );
    let merged_item = find_item(&list, |item| item["text"] == json!("alpha\nbeta"));
    assert_eq!(merged_item["sourceApp"], json!("Runba"));
    assert_eq!(
        history_err(
            &engine,
            &session,
            &mut seq,
            "merge",
            json!({"ids": [image_id]}),
        ),
        "invalid-request"
    );
    assert_eq!(
        history_err(&engine, &session, &mut seq, "merge", json!({"ids": []}),),
        "invalid-request"
    );
    assert_eq!(
        history_err(
            &engine,
            &session,
            &mut seq,
            "merge",
            json!({"ids": [alpha_id, alpha_id]}),
        ),
        "invalid-request"
    );
    assert_eq!(
        history_err(
            &engine,
            &session,
            &mut seq,
            "merge",
            json!({"ids": ["missing"]}),
        ),
        "not-found"
    );

    // 自动粘贴不可用/失败时退回复制；可用时返回 pasted。
    let pasted_fallback = history_ok(
        &engine,
        &session,
        &mut seq,
        "paste",
        json!({"id": hello_id}),
    );
    assert_eq!(pasted_fallback["mode"], json!("copied"));
    assert_eq!(pasted_fallback["fallback"], json!(true));
    assert_eq!(pasted_fallback["pasted"], json!(false));
    assert_eq!(pasted_fallback["copied"], json!(true));
    assert!(pasted_fallback["message"].as_str().is_some());
    assert_eq!(rig.paste.calls(), 0);
    rig.paste.set_available(true);
    let pasted = history_ok(
        &engine,
        &session,
        &mut seq,
        "paste",
        json!({"id": hello_id}),
    );
    assert_eq!(pasted["mode"], json!("pasted"));
    assert_eq!(pasted["fallback"], json!(false));
    assert_eq!(pasted["pasted"], json!(true));
    assert_eq!(rig.paste.calls(), 1);
    rig.paste.set_fail(true);
    let paste_failed = history_ok(
        &engine,
        &session,
        &mut seq,
        "paste",
        json!({"id": hello_id}),
    );
    assert_eq!(paste_failed["mode"], json!("copied"));
    assert_eq!(paste_failed["fallback"], json!(true));
    assert!(
        paste_failed["message"]
            .as_str()
            .is_some_and(|message| message.contains("已复制到剪贴板")),
        "自动粘贴失败必须给出复制回退反馈"
    );
    assert_eq!(rig.paste.calls(), 2);
    let status = history_ok(&engine, &session, &mut seq, "status", json!({}));
    assert_eq!(status["autoPasteAvailable"], json!(true));

    // 暂停停止监听但保留历史；恢复重新启动监听。
    let paused = history_ok(&engine, &session, &mut seq, "pause", json!({}));
    assert_eq!(paused["paused"], json!(true));
    assert!(!rig.source.started());
    rig.source.emit(text_event("while paused", Some("Editor")));
    let list = history_ok(
        &engine,
        &session,
        &mut seq,
        "list",
        json!({"query": "while paused"}),
    );
    assert_eq!(list["total"], json!(0));
    let before_count = history_ok(&engine, &session, &mut seq, "status", json!({}))["itemCount"]
        .as_u64()
        .unwrap();
    let resumed = history_ok(&engine, &session, &mut seq, "resume", json!({}));
    assert_eq!(resumed["paused"], json!(false));
    assert!(rig.source.started());

    // 睡眠期间忽略新变化，历史保留；唤醒后恢复采集。
    rig.source.system(ClipboardSystemEvent::Suspend);
    rig.source.emit(text_event("during sleep", Some("Editor")));
    let list = history_ok(
        &engine,
        &session,
        &mut seq,
        "list",
        json!({"query": "during sleep"}),
    );
    assert_eq!(list["total"], json!(0));
    rig.source.system(ClipboardSystemEvent::Resume);
    assert!(rig.source.started());
    rig.source.emit(text_event("after wake", Some("Editor")));
    let list = history_ok(
        &engine,
        &session,
        &mut seq,
        "list",
        json!({"query": "after wake"}),
    );
    assert_eq!(list["total"], json!(1));

    // 数量上限按最近时间淘汰旧条目，收藏项在保留期/限额压力下优先保留。
    history_ok(&engine, &session, &mut seq, "clear", json!({}));
    let status = history_ok(
        &engine,
        &session,
        &mut seq,
        "configure",
        json!({"maxItems": 10, "retentionDays": 1, "maxBytes": 1_048_576}),
    );
    assert_eq!(status["maxItems"], json!(10));
    for index in 0..12 {
        rig.clock.advance(1);
        rig.source
            .emit(text_event(&format!("item-{index}"), Some("Editor")));
    }
    let status = history_ok(&engine, &session, &mut seq, "status", json!({}));
    assert_eq!(status["itemCount"], json!(10));
    let list = history_ok(&engine, &session, &mut seq, "list", json!({"limit": 200}));
    assert_eq!(list["total"], json!(10));
    assert!(item_ids(&list).iter().all(|id| !id.is_empty()));
    let list_old = history_ok(
        &engine,
        &session,
        &mut seq,
        "list",
        json!({"query": "item-0"}),
    );
    assert_eq!(list_old["total"], json!(0));
    let list_new = history_ok(
        &engine,
        &session,
        &mut seq,
        "list",
        json!({"query": "item-11"}),
    );
    assert_eq!(list_new["total"], json!(1));
    let keep_id = item_ids(&list_new)[0].clone();
    history_ok(
        &engine,
        &session,
        &mut seq,
        "favorite",
        json!({"id": keep_id, "favorite": true}),
    );
    rig.clock.advance(2 * 24 * 60 * 60 * 1_000);
    rig.source
        .emit(text_event("fresh-after-retention", Some("Editor")));
    let list = history_ok(&engine, &session, &mut seq, "list", json!({"limit": 200}));
    assert_eq!(list["total"], json!(2));
    assert!(item_ids(&list).contains(&keep_id));
    assert_eq!(
        find_item(&list, |item| item["text"] == json!("fresh-after-retention"))["duplicateCount"],
        json!(1)
    );

    // 容量上限：两个大文件条目超 1 MiB 时淘汰最旧项；单条超限跳过并提示。
    history_ok(&engine, &session, &mut seq, "clear", json!({}));
    let status = history_ok(
        &engine,
        &session,
        &mut seq,
        "configure",
        json!({"maxItems": 100, "maxBytes": 1_048_576}),
    );
    assert_eq!(status["maxItems"], json!(100));
    rig.clock.advance(10);
    rig.source.emit(ClipboardHistoryEvent {
        content: ClipboardHistoryContent::Files(vec![ClipboardFile {
            name: "big-one.bin".to_owned(),
            path: None,
            size_bytes: 600_000,
        }]),
        source_app: Some("Files".to_owned()),
        sensitive: false,
        timestamp_ms: None,
    });
    rig.clock.advance(10);
    rig.source.emit(ClipboardHistoryEvent {
        content: ClipboardHistoryContent::Files(vec![ClipboardFile {
            name: "big-two.bin".to_owned(),
            path: None,
            size_bytes: 600_000,
        }]),
        source_app: Some("Files".to_owned()),
        sensitive: false,
        timestamp_ms: None,
    });
    let status = history_ok(&engine, &session, &mut seq, "status", json!({}));
    assert_eq!(status["itemCount"], json!(1));
    assert!(status["totalBytes"].as_u64().unwrap() <= 1_048_576);
    rig.source.emit(ClipboardHistoryEvent {
        content: ClipboardHistoryContent::Files(vec![ClipboardFile {
            name: "too-large.bin".to_owned(),
            path: None,
            size_bytes: 2_000_000,
        }]),
        source_app: Some("Files".to_owned()),
        sensitive: false,
        timestamp_ms: None,
    });
    let status = history_ok(&engine, &session, &mut seq, "status", json!({}));
    assert_eq!(status["itemCount"], json!(1));
    assert!(
        status["lastError"]
            .as_str()
            .is_some_and(|message| message.contains("容量上限"))
    );

    // remove / clear 边界。
    let remaining = item_ids(&history_ok(&engine, &session, &mut seq, "list", json!({})));
    let removed = history_ok(
        &engine,
        &session,
        &mut seq,
        "remove",
        json!({"id": remaining[0]}),
    );
    assert_eq!(removed["removed"], json!(true));
    assert_eq!(
        history_err(
            &engine,
            &session,
            &mut seq,
            "remove",
            json!({"id": remaining[0]}),
        ),
        "not-found"
    );
    let cleared = history_ok(&engine, &session, &mut seq, "clear", json!({}));
    assert_eq!(cleared["cleared"], json!(0));
    assert_ne!(before_count, 0);
    let cleanup = engine.shutdown();
    assert!(cleanup.is_clean());
    assert!(!rig.source.started());
}

/// 显式用户粘贴端口默认拒绝，未注入平台实现时不会误触真实系统剪贴板。
#[test]
fn clipboard_explicit_paste_port_defaults_to_unsupported() {
    let backend = UnsupportedClipboardBackend;
    let context = HostAccessContext {
        plugin_id: "dev.runba.p25c.port".to_owned(),
        plugin_version: "1.0.0".to_owned(),
        command_id: "paste-text".to_owned(),
        request_id: "request-port".to_owned(),
        instance_id: "instance-port".to_owned(),
        generation: 1,
        data_dir: PathBuf::from("runba-test-placeholder"),
        dark: false,
    };
    let error = backend
        .read_for_paste(&context)
        .expect_err("默认端口必须拒绝显式粘贴读取");
    assert_eq!(error.code, ErrorCode::Unsupported);
    assert!(
        error.message.contains("clipboard.paste"),
        "默认拒绝必须指出 clipboard.paste：{}",
        error.message
    );
}

/// 测试系统密钥可用时密文持久化与重载、无密钥仅会话提示、既有密文不被覆盖及损坏保护。
#[test]
fn clipboard_history_encrypted_persistence_and_session_fallback() {
    let temp = TempRoot::new("p20h-persist");
    let root = temp.join("isolated");
    let plugin_id = "dev.runba.p20.persist";
    let rig = TestRig::new(true);
    let engine = PluginHostEngine::open_isolated_with_bindings(&root, rig.config(), rig.bindings())
        .expect("打开隔离引擎");
    install_nsh_plugin(&engine, &temp, plugin_id);
    let session = open_panel(&engine, plugin_id, "panel");
    let mut seq = 0;
    history_ok(
        &engine,
        &session,
        &mut seq,
        "configure",
        json!({"enabled": true, "retentionDays": 7, "maxItems": 50, "maxBytes": 5_242_880}),
    );
    rig.source
        .emit(text_event("persist-me-secret-text", Some("Editor")));
    rig.source.emit(ClipboardHistoryEvent {
        content: ClipboardHistoryContent::Image(ClipboardHistoryImage {
            name: "persist.png".to_owned(),
            mime: "image/png".to_owned(),
            bytes: vec![9, 8, 7, 6],
            width: Some(1),
            height: Some(1),
        }),
        source_app: Some("Screenshot".to_owned()),
        sensitive: false,
        timestamp_ms: None,
    });
    let list = history_ok(&engine, &session, &mut seq, "list", json!({}));
    assert_eq!(list["total"], json!(2));
    let text_id = find_item(&list, |item| item["kind"] == json!("text"))["id"]
        .as_str()
        .unwrap()
        .to_owned();
    history_ok(
        &engine,
        &session,
        &mut seq,
        "favorite",
        json!({"id": text_id, "favorite": true}),
    );
    history_ok(
        &engine,
        &session,
        &mut seq,
        "pin",
        json!({"id": text_id, "pinned": true}),
    );
    let history_file = engine
        .storage_paths()
        .data_dir()
        .join("clipboard-history")
        .join("history.v1.enc");
    assert!(history_file.is_file(), "密钥可用时应写入加密历史文件");
    let encrypted = fs::read(&history_file).expect("读取加密历史");
    assert!(encrypted.starts_with(b"RUNBA-CLIPBOARD-HISTORY-V1\n"));
    assert!(
        !encrypted
            .windows(b"persist-me-secret-text".len())
            .any(|window| window == b"persist-me-secret-text"),
        "加密历史文件不得包含明文正文"
    );
    let cleanup = engine.shutdown();
    assert!(cleanup.is_clean());
    assert!(!rig.source.started());
    drop(engine);

    // 同一密钥重载：加密条目/收藏/置顶与授权配置恢复，首次 status 懒启动事件源。
    let rig2 = TestRig::new(true);
    let engine2 =
        PluginHostEngine::open_isolated_with_bindings(&root, rig2.config(), rig2.bindings())
            .expect("重开隔离引擎");
    let session2 = open_panel(&engine2, plugin_id, "panel");
    let mut seq2 = 0;
    let status = history_ok(&engine2, &session2, &mut seq2, "status", json!({}));
    assert_eq!(status["enabled"], json!(true));
    assert_eq!(status["authorized"], json!(true));
    assert_eq!(status["itemCount"], json!(2));
    assert_eq!(status["persistent"], json!(true));
    assert!(rig2.source.started(), "重载后活请求 status 应启动事件源");
    let list = history_ok(&engine2, &session2, &mut seq2, "list", json!({}));
    let text = find_item(&list, |item| {
        item["text"] == json!("persist-me-secret-text")
    });
    assert_eq!(text["favorite"], json!(true));
    assert_eq!(text["pinned"], json!(true));
    let image = find_item(&list, |item| item["kind"] == json!("image"));
    let image_id = image["id"].as_str().unwrap().to_owned();
    history_ok(
        &engine2,
        &session2,
        &mut seq2,
        "copy",
        json!({"id": image_id}),
    );
    {
        let writes = rig2.clipboard.state.lock().unwrap();
        assert_eq!(
            writes.images.last().map(|entry| entry.2.as_slice()),
            Some(&[9u8, 8, 7, 6][..])
        );
    }
    let cleanup = engine2.shutdown();
    assert!(cleanup.is_clean());
    drop(engine2);
    let encrypted_before = fs::read(&history_file).expect("重载后读取最终密文");

    // 无密钥重载已有密文：只会话模式并明确提示，不读取、不覆盖原密文。
    let rig3 = TestRig::new(false);
    let engine3 =
        PluginHostEngine::open_isolated_with_bindings(&root, rig3.config(), rig3.bindings())
            .expect("无密钥重开引擎");
    let session3 = open_panel(&engine3, plugin_id, "panel");
    let mut seq3 = 0;
    let status = history_ok(&engine3, &session3, &mut seq3, "status", json!({}));
    assert_eq!(status["sessionOnly"], json!(true));
    assert_eq!(status["persistent"], json!(false));
    assert_eq!(status["encryptionAvailable"], json!(false));
    assert_eq!(status["keyServiceAvailable"], json!(false));
    assert_eq!(status["persistence"], json!("session"));
    assert_eq!(status["itemCount"], json!(0));
    assert!(
        status["lastError"]
            .as_str()
            .is_some_and(|message| message.contains("密钥") && message.contains("历史"))
    );
    history_ok(
        &engine3,
        &session3,
        &mut seq3,
        "configure",
        json!({"enabled": true}),
    );
    rig3.source
        .emit(text_event("session-only-value", Some("Editor")));
    let list = history_ok(&engine3, &session3, &mut seq3, "list", json!({}));
    assert_eq!(list["total"], json!(1));
    assert_eq!(
        fs::read(&history_file).expect("密文仍存在"),
        encrypted_before,
        "无密钥会话操作不得覆盖既有加密历史"
    );
    let cleanup = engine3.shutdown();
    assert!(cleanup.is_clean());

    // 全新无密钥目录：启用工作但绝不创建明文历史文件，退出后会话数据消失。
    let temp2 = TempRoot::new("p20h-session");
    let root2 = temp2.join("isolated");
    let rig4 = TestRig::new(false);
    let engine4 =
        PluginHostEngine::open_isolated_with_bindings(&root2, rig4.config(), rig4.bindings())
            .expect("打开会话模式引擎");
    install_nsh_plugin(&engine4, &temp2, plugin_id);
    let session4 = open_panel(&engine4, plugin_id, "panel");
    let mut seq4 = 0;
    history_ok(
        &engine4,
        &session4,
        &mut seq4,
        "configure",
        json!({"enabled": true}),
    );
    rig4.source
        .emit(text_event("ephemeral-value", Some("Editor")));
    let status = history_ok(&engine4, &session4, &mut seq4, "status", json!({}));
    assert_eq!(status["itemCount"], json!(1));
    assert_eq!(status["sessionOnly"], json!(true));
    let session_file = engine4
        .storage_paths()
        .data_dir()
        .join("clipboard-history")
        .join("history.v1.enc");
    assert!(!session_file.exists(), "无密钥时不得写历史文件");
    let data_dir4 = engine4.storage_paths().data_dir().to_path_buf();
    let cleanup = engine4.shutdown();
    assert!(cleanup.is_clean());
    drop(engine4);

    // 损坏密文：保留原文件并回退会话模式，不覆盖待恢复原件。
    let corrupt_dir = data_dir4.join("clipboard-history");
    fs::create_dir_all(&corrupt_dir).expect("创建损坏文件目录");
    let corrupt_file = corrupt_dir.join("history.v1.enc");
    fs::write(&corrupt_file, b"not-an-encrypted-history").expect("写损坏文件");
    let rig5 = TestRig::new(true);
    let engine5 =
        PluginHostEngine::open_isolated_with_bindings(&root2, rig5.config(), rig5.bindings())
            .expect("损坏文件仍可打开引擎");
    let session5 = open_panel(&engine5, plugin_id, "panel");
    let mut seq5 = 0;
    let status = history_ok(&engine5, &session5, &mut seq5, "status", json!({}));
    assert_eq!(status["sessionOnly"], json!(true));
    assert!(
        status["lastError"]
            .as_str()
            .is_some_and(|message| message.contains("保留原文件"))
    );
    assert_eq!(
        fs::read(&corrupt_file).expect("损坏原件保留"),
        b"not-an-encrypted-history"
    );
    let cleanup = engine5.shutdown();
    assert!(cleanup.is_clean());
}

/// 测试撤权、禁用与卸载触发事件源停止、授权撤销和旧会话失效。
#[test]
fn clipboard_history_revoke_disable_uninstall_stop_source() {
    let temp = TempRoot::new("p20h-lifecycle");
    let root = temp.join("isolated");
    let rig = TestRig::new(true);
    let engine = PluginHostEngine::open_isolated_with_bindings(&root, rig.config(), rig.bindings())
        .expect("打开隔离引擎");
    let plugin_id = "dev.runba.p20.life";
    install_nsh_plugin(&engine, &temp, plugin_id);
    let session = open_panel(&engine, plugin_id, "panel");
    let mut seq = 0;
    history_ok(
        &engine,
        &session,
        &mut seq,
        "configure",
        json!({"enabled": true}),
    );
    assert!(rig.source.started());
    assert_eq!(rig.source.starts(), 1);

    // 撤销 clipboard.watch：P11 同步停止实例、历史停源并清除单独授权。
    engine
        .manager()
        .revoke_permission(plugin_id, "clipboard.watch")
        .expect("撤销 clipboard.watch");
    assert!(!rig.source.started());
    assert!(rig.source.stops() >= 1);
    assert!(
        rig.paste.cancelled() >= 1,
        "撤销 clipboard.watch 必须取消未完成的自动粘贴交接"
    );
    let stale = call_history(&engine, &session, &mut seq, "status", json!({}));
    assert_eq!(stale.status, HostCallResultStatus::Error);
    assert_eq!(
        stale
            .error
            .as_ref()
            .map(|error| error.code.as_str().to_owned()),
        Some("unavailable".to_owned())
    );

    // 重新授权后新会话显示未授权，显式 configure 才可重新启用。
    engine
        .manager()
        .grant_permission(plugin_id, "clipboard.watch")
        .expect("重新授予 clipboard.watch");
    let session = open_panel(&engine, plugin_id, "panel");
    let mut seq = 0;
    let status = history_ok(&engine, &session, &mut seq, "status", json!({}));
    assert_eq!(status["authorized"], json!(false));
    assert_eq!(status["enabled"], json!(false));
    history_ok(
        &engine,
        &session,
        &mut seq,
        "configure",
        json!({"enabled": true}),
    );
    assert!(rig.source.started());
    assert_eq!(rig.source.starts(), 2);

    // 禁用插件：停止监听、撤销授权；重新启用需重新授予运行时权限并再次单独授权。
    engine
        .manager()
        .disable_plugin(plugin_id)
        .expect("禁用插件");
    assert!(!rig.source.started());
    let stale = call_history(&engine, &session, &mut seq, "list", json!({}));
    assert_eq!(stale.status, HostCallResultStatus::Error);
    engine
        .manager()
        .enable_plugin(plugin_id)
        .expect("重新启用插件");
    engine
        .manager()
        .grant_permission(plugin_id, "clipboard.read")
        .expect("重新授予 clipboard.read");
    engine
        .manager()
        .grant_permission(plugin_id, "clipboard.watch")
        .expect("重新授予 clipboard.watch");
    let session = open_panel(&engine, plugin_id, "panel");
    let mut seq = 0;
    let status = history_ok(&engine, &session, &mut seq, "status", json!({}));
    assert_eq!(status["enabled"], json!(false));
    assert_eq!(status["authorized"], json!(false));
    history_ok(
        &engine,
        &session,
        &mut seq,
        "configure",
        json!({"enabled": true}),
    );
    assert!(rig.source.started());
    assert_eq!(rig.source.starts(), 3);

    // 卸载插件：同步停止事件源并拒绝旧会话。
    engine
        .manager()
        .uninstall_plugin(plugin_id)
        .expect("卸载插件");
    assert!(!rig.source.started());
    let stale = call_history(&engine, &session, &mut seq, "status", json!({}));
    assert_eq!(stale.status, HostCallResultStatus::Error);
    let cancelled_before_shutdown = rig.paste.cancelled();
    let cleanup = engine.shutdown();
    assert!(
        rig.paste.cancelled() > cancelled_before_shutdown,
        "引擎退出清理必须取消未完成的自动粘贴交接"
    );
    assert!(cleanup.is_clean());
}

/// P20i 回归（问题 1）：密钥暂时不可用后恢复，必须先成功重载未读密文再允许覆盖，
/// 会话期间的新条目和策略不能冲掉原历史条目与原始排除配置。
#[test]
fn clipboard_history_key_recovery_preserves_unread_store() {
    let temp = TempRoot::new("p20i-key-recovery");
    let root = temp.join("isolated");
    let plugin_id = "dev.runba.p20.recovery";
    let rig = TestRig::new(true);
    let engine = PluginHostEngine::open_isolated_with_bindings(&root, rig.config(), rig.bindings())
        .expect("打开隔离引擎");
    install_nsh_plugin(&engine, &temp, plugin_id);
    let session = open_panel(&engine, plugin_id, "panel");
    let mut seq = 0;
    history_ok(
        &engine,
        &session,
        &mut seq,
        "configure",
        json!({
            "enabled": true,
            "excludedApps": ["KeePassXC"],
            "retentionDays": 5,
            "maxItems": 40,
            "maxBytes": 1_048_576
        }),
    );
    rig.source
        .emit(text_event("old-before-key-loss", Some("Editor")));
    let list = history_ok(&engine, &session, &mut seq, "list", json!({}));
    assert_eq!(list["total"], json!(1));
    let old_id = list["items"][0]["id"].as_str().unwrap().to_owned();
    history_ok(
        &engine,
        &session,
        &mut seq,
        "favorite",
        json!({"id": old_id, "favorite": true}),
    );
    let history_file = engine
        .storage_paths()
        .data_dir()
        .join("clipboard-history")
        .join("history.v1.enc");
    let original_bytes = fs::read(&history_file).expect("读取初始加密历史");
    let cleanup = engine.shutdown();
    assert!(cleanup.is_clean());
    drop(engine);

    // 无密钥会话：可启用并采集会话条目，但绝不能覆盖尚未读取的磁盘密文。
    let rig2 = TestRig::new(false);
    let engine2 =
        PluginHostEngine::open_isolated_with_bindings(&root, rig2.config(), rig2.bindings())
            .expect("无密钥重开引擎");
    let session2 = open_panel(&engine2, plugin_id, "panel");
    let mut seq2 = 0;
    let status = history_ok(&engine2, &session2, &mut seq2, "status", json!({}));
    assert_eq!(status["sessionOnly"], json!(true));
    assert_eq!(status["storeUnread"], json!(true));
    assert!(status["lastError"].as_str().is_some());
    history_ok(
        &engine2,
        &session2,
        &mut seq2,
        "configure",
        json!({
            "enabled": true,
            "excludedApps": ["SessionOnly"],
            "maxItems": 10
        }),
    );
    rig2.source
        .emit(text_event("session-entry-not-persisted", Some("Editor")));
    let list = history_ok(&engine2, &session2, &mut seq2, "list", json!({}));
    assert_eq!(list["total"], json!(1));
    assert_eq!(
        fs::read(&history_file).expect("密文仍存在"),
        original_bytes,
        "密钥不可用时的会话操作不得覆盖未读密文"
    );

    // 密钥恢复后首次读状态先重载原加密历史，恢复原条目与原配置再允许后续写入。
    rig2.keys.set_available(true);
    let status = history_ok(&engine2, &session2, &mut seq2, "status", json!({}));
    assert_eq!(status["persistent"], json!(true));
    assert_eq!(status["sessionOnly"], json!(false));
    assert_eq!(status["storeUnread"], json!(false));
    assert_eq!(status["itemCount"], json!(1));
    assert_eq!(status["maxItems"], json!(40));
    assert_eq!(status["excludedApps"], json!(["KeePassXC"]));
    assert!(status.get("lastError").is_none());
    assert_eq!(
        fs::read(&history_file).expect("状态读取不改写密文"),
        original_bytes
    );
    rig2.source.emit(text_event(
        "excluded-by-original-policy",
        Some("KeePassXC.exe"),
    ));
    let list = history_ok(&engine2, &session2, &mut seq2, "list", json!({}));
    assert_eq!(list["total"], json!(1));
    assert_eq!(
        fs::read(&history_file).expect("被排除事件不写盘"),
        original_bytes
    );
    rig2.source
        .emit(text_event("new-after-recovery", Some("Editor")));
    let list = history_ok(&engine2, &session2, &mut seq2, "list", json!({}));
    assert_eq!(list["total"], json!(2));
    let old = find_item(&list, |item| item["text"] == json!("old-before-key-loss"));
    assert_eq!(old["favorite"], json!(true));
    assert!(
        list["items"]
            .as_array()
            .unwrap()
            .iter()
            .all(|item| item["text"] != json!("session-entry-not-persisted"))
    );
    let cleanup = engine2.shutdown();
    assert!(cleanup.is_clean());
    drop(engine2);

    // 第三个服务仅用密钥验证文件含旧条目/旧配置与恢复后的新条目。
    let rig3 = TestRig::new(true);
    let engine3 =
        PluginHostEngine::open_isolated_with_bindings(&root, rig3.config(), rig3.bindings())
            .expect("第三引擎读取");
    let session3 = open_panel(&engine3, plugin_id, "panel");
    let mut seq3 = 0;
    let status = history_ok(&engine3, &session3, &mut seq3, "status", json!({}));
    assert_eq!(status["enabled"], json!(true));
    assert_eq!(status["authorized"], json!(true));
    assert_eq!(status["itemCount"], json!(2));
    assert_eq!(status["maxItems"], json!(40));
    assert_eq!(status["excludedApps"], json!(["KeePassXC"]));
    let list = history_ok(&engine3, &session3, &mut seq3, "list", json!({}));
    assert_eq!(list["total"], json!(2));
    find_item(&list, |item| item["text"] == json!("old-before-key-loss"));
    find_item(&list, |item| item["text"] == json!("new-after-recovery"));
    assert!(
        list["items"]
            .as_array()
            .unwrap()
            .iter()
            .all(|item| item["text"] != json!("session-entry-not-persisted")
                && item["text"] != json!("excluded-by-original-policy"))
    );
    let cleanup = engine3.shutdown();
    assert!(cleanup.is_clean());
}

/// P20i 回归（问题 2）：事件源 stop 失败必须可见、可重试；确认停止前拒绝残留事件，
/// 也不得向新插件报告授权启用成功。
#[test]
fn clipboard_history_stop_failure_blocks_residual_events_and_new_authorization() {
    let temp = TempRoot::new("p20i-stop-failure");
    let root = temp.join("isolated");
    let rig = TestRig::new(true);
    let engine = PluginHostEngine::open_isolated_with_bindings(&root, rig.config(), rig.bindings())
        .expect("打开隔离引擎");
    let plugin_a = "dev.runba.p20.stop.a";
    let plugin_b = "dev.runba.p20.stop.b";
    install_nsh_plugin(&engine, &temp, plugin_a);
    let session_a = open_panel(&engine, plugin_a, "panel");
    let mut seq = 0;
    history_ok(
        &engine,
        &session_a,
        &mut seq,
        "configure",
        json!({"enabled": true}),
    );
    assert!(rig.source.started());
    assert_eq!(rig.source.starts(), 1);

    // 撤销 A 的 watch 时让 stop 失败：监听仍存活、待重试可见，残留事件被拒绝。
    rig.source.set_fail_stop(true);
    engine
        .manager()
        .revoke_permission(plugin_a, "clipboard.watch")
        .expect("撤销 clipboard.watch");
    assert!(rig.source.started(), "stop 失败时监听可能仍残留");
    assert!(rig.source.stops() >= 1);
    install_nsh_plugin(&engine, &temp, plugin_b);
    let session_b = open_panel(&engine, plugin_b, "panel");
    let mut seq_b = 0;
    let status = history_ok(&engine, &session_b, &mut seq_b, "status", json!({}));
    assert_eq!(status["enabled"], json!(false));
    assert_eq!(status["authorized"], json!(false));
    assert_eq!(status["sourceRunning"], json!(true));
    assert_eq!(status["sourceStopPending"], json!(true));
    assert!(
        status["lastError"]
            .as_str()
            .is_some_and(|message| message.contains("停止剪贴板监听失败"))
    );
    assert!(rig.source.stops() >= 2, "status 应重试失败的 stop");
    rig.source
        .emit(text_event("residual-after-revoke", Some("Editor")));

    // B 在旧监听未确认停止前不能获得新授权或启动新监听。
    assert_eq!(
        history_err(
            &engine,
            &session_b,
            &mut seq_b,
            "configure",
            json!({"enabled": true}),
        ),
        "unavailable"
    );
    assert_eq!(rig.source.starts(), 1, "未确认停止前不得调用 start");
    assert!(rig.source.started());
    rig.source
        .emit(text_event("residual-during-new-auth", Some("Editor")));
    let status = history_ok(&engine, &session_b, &mut seq_b, "status", json!({}));
    assert_eq!(status["enabled"], json!(false));
    assert_eq!(status["authorized"], json!(false));
    assert_eq!(status["sourceStopPending"], json!(true));
    assert_eq!(status["itemCount"], json!(0));

    // 停源恢复后重试 configure：先确认停止旧源，再为新授权启动并核对无残留事件。
    rig.source.set_fail_stop(false);
    let status = history_ok(
        &engine,
        &session_b,
        &mut seq_b,
        "configure",
        json!({"enabled": true}),
    );
    assert_eq!(status["enabled"], json!(true));
    assert_eq!(status["authorized"], json!(true));
    assert_eq!(status["sourceRunning"], json!(true));
    assert_eq!(status["sourceStopPending"], json!(false));
    assert!(status.get("lastError").is_none());
    assert_eq!(rig.source.starts(), 2);
    assert!(rig.source.started());
    let list = history_ok(&engine, &session_b, &mut seq_b, "list", json!({}));
    assert_eq!(list["total"], json!(0), "残留事件不得进入历史");
    rig.source
        .emit(text_event("after-confirmed-restart", Some("Editor")));
    let list = history_ok(&engine, &session_b, &mut seq_b, "list", json!({}));
    assert_eq!(list["total"], json!(1));
    assert_eq!(list["items"][0]["text"], json!("after-confirmed-restart"));
    let cleanup = engine.shutdown();
    assert!(cleanup.is_clean());
}

/// P20i 回归（问题 2 延伸）：禁用与卸载路径同样在 stop 失败后保留可见待重试，
/// 阻止残源继续采集并延后新授权，重试成功后才允许新监听。
#[test]
fn clipboard_history_disable_and_uninstall_stop_failure_are_retryable() {
    let temp = TempRoot::new("p20i-disable-uninstall");
    let root = temp.join("isolated");
    let rig = TestRig::new(true);
    let engine = PluginHostEngine::open_isolated_with_bindings(&root, rig.config(), rig.bindings())
        .expect("打开隔离引擎");
    let plugin_a = "dev.runba.p20.disable.a";
    install_nsh_plugin(&engine, &temp, plugin_a);
    let session = open_panel(&engine, plugin_a, "panel");
    let mut seq = 0;
    history_ok(
        &engine,
        &session,
        &mut seq,
        "configure",
        json!({"enabled": true}),
    );
    assert_eq!(rig.source.starts(), 1);

    // 禁用时 stop 失败：插件已禁用但监听残留，重新打开的新会话可看到待重试。
    rig.source.set_fail_stop(true);
    engine.manager().disable_plugin(plugin_a).expect("禁用插件");
    assert!(rig.source.started());
    engine
        .manager()
        .enable_plugin(plugin_a)
        .expect("重新启用插件");
    engine
        .manager()
        .grant_permission(plugin_a, "clipboard.read")
        .expect("重新授予 clipboard.read");
    engine
        .manager()
        .grant_permission(plugin_a, "clipboard.watch")
        .expect("重新授予 clipboard.watch");
    let session = open_panel(&engine, plugin_a, "panel");
    let mut seq = 0;
    let status = history_ok(&engine, &session, &mut seq, "status", json!({}));
    assert_eq!(status["enabled"], json!(false));
    assert_eq!(status["authorized"], json!(false));
    assert_eq!(status["sourceStopPending"], json!(true));
    assert!(
        status["lastError"]
            .as_str()
            .is_some_and(|message| message.contains("停止剪贴板监听失败"))
    );
    rig.source
        .emit(text_event("residual-after-disable", Some("Editor")));
    assert_eq!(
        history_err(
            &engine,
            &session,
            &mut seq,
            "configure",
            json!({"enabled": true}),
        ),
        "unavailable"
    );
    assert_eq!(rig.source.starts(), 1);
    rig.source.set_fail_stop(false);
    let status = history_ok(
        &engine,
        &session,
        &mut seq,
        "configure",
        json!({"enabled": true}),
    );
    assert_eq!(status["enabled"], json!(true));
    assert_eq!(status["authorized"], json!(true));
    assert_eq!(status["sourceStopPending"], json!(false));
    assert_eq!(rig.source.starts(), 2);
    let list = history_ok(&engine, &session, &mut seq, "list", json!({}));
    assert_eq!(list["total"], json!(0));

    // 卸载时 stop 失败同样保留待重试；新插件授权必须等旧监听确认停止。
    rig.source.set_fail_stop(true);
    engine
        .manager()
        .uninstall_plugin(plugin_a)
        .expect("卸载插件");
    assert!(rig.source.started());
    let plugin_b = "dev.runba.p20.disable.b";
    install_nsh_plugin(&engine, &temp, plugin_b);
    let session_b = open_panel(&engine, plugin_b, "panel");
    let mut seq_b = 0;
    let status = history_ok(&engine, &session_b, &mut seq_b, "status", json!({}));
    assert_eq!(status["authorized"], json!(false));
    assert_eq!(status["sourceStopPending"], json!(true));
    assert!(
        status["lastError"]
            .as_str()
            .is_some_and(|message| message.contains("停止剪贴板监听失败"))
    );
    rig.source
        .emit(text_event("residual-after-uninstall", Some("Editor")));
    assert_eq!(
        history_err(
            &engine,
            &session_b,
            &mut seq_b,
            "configure",
            json!({"enabled": true}),
        ),
        "unavailable"
    );
    assert_eq!(rig.source.starts(), 2);
    rig.source.set_fail_stop(false);
    let status = history_ok(
        &engine,
        &session_b,
        &mut seq_b,
        "configure",
        json!({"enabled": true}),
    );
    assert_eq!(status["authorized"], json!(true));
    assert_eq!(status["sourceStopPending"], json!(false));
    assert_eq!(rig.source.starts(), 3);
    let list = history_ok(&engine, &session_b, &mut seq_b, "list", json!({}));
    assert_eq!(list["total"], json!(0));
    let cleanup = engine.shutdown();
    assert!(cleanup.is_clean());
}

/// P20i 回归（问题 3）：排除项与来源双侧统一去掉可选 `.exe` 后缀，两个方向
/// 以及大小写/路径前缀都应命中，避免按进程名填写的隐私排除失效。
#[test]
fn clipboard_history_excluded_app_matching_is_symmetric_for_exe_suffix() {
    let temp = TempRoot::new("p20i-exclude-exe");
    let root = temp.join("isolated");
    let rig = TestRig::new(true);
    let engine = PluginHostEngine::open_isolated_with_bindings(&root, rig.config(), rig.bindings())
        .expect("打开隔离引擎");
    let plugin_id = "dev.runba.p20.exclude";
    install_nsh_plugin(&engine, &temp, plugin_id);
    let session = open_panel(&engine, plugin_id, "panel");
    let mut seq = 0;
    history_ok(
        &engine,
        &session,
        &mut seq,
        "configure",
        json!({"enabled": true, "excludedApps": ["KeePassXC.exe"]}),
    );
    rig.source
        .emit(text_event("blocked-short-1", Some("KeePassXC")));
    rig.source
        .emit(text_event("blocked-long-1", Some("KeePassXC.exe")));
    rig.source.emit(text_event(
        "blocked-path-1",
        Some("C:\\Tools\\KeePassXC.exe"),
    ));
    let list = history_ok(&engine, &session, &mut seq, "list", json!({}));
    assert_eq!(list["total"], json!(0));

    history_ok(
        &engine,
        &session,
        &mut seq,
        "configure",
        json!({"excludedApps": ["KeePassXC"]}),
    );
    rig.source
        .emit(text_event("blocked-short-2", Some("KeePassXC")));
    rig.source
        .emit(text_event("blocked-long-2", Some("KeePassXC.exe")));
    rig.source
        .emit(text_event("blocked-upper-2", Some("KeePassXC.EXE")));
    let list = history_ok(&engine, &session, &mut seq, "list", json!({}));
    assert_eq!(list["total"], json!(0));

    rig.source
        .emit(text_event("visible-value", Some("Notepad.exe")));
    let list = history_ok(&engine, &session, &mut seq, "list", json!({}));
    assert_eq!(list["total"], json!(1));
    assert_eq!(list["items"][0]["text"], json!("visible-value"));
    let cleanup = engine.shutdown();
    assert!(cleanup.is_clean());
}
