// @author kongweiguang

//! P19h 宿主服务回归：直接复制插件生成的 PNG 与确认后打开 HTTPS 链接。
//!
//! 使用真实 P13 NSH 会话与真实 P12 QuickJS 工作进程，剪贴板与交互后端全部注入
//! 隔离内存替身；PNG 由测试内真实 PNG 编码辅助生成（含 1 位索引调色板），不触碰
//! 真实剪贴板、浏览器、用户文件或网络，也不放宽文件写句柄为读。

mod common;

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use common::{TempRoot, build_package, worker_available, write_package};
use runba_application::CancelToken;
use runba_contracts::{ErrorCode, HostCallResult, HostCallResultStatus, ResponseStatus};
use runba_nsh_runtime::{HostServiceContext, HostServiceResult, HostServices};
use runba_plugin_host::{
    ClipboardBackend, ClipboardImage, ConfirmDialog, HostAccessContext, HostServiceBindings,
    InteractionBackend, PluginHostConfig, PluginHostEngine, ResourceBackend, RoutedCommand,
    SaveTarget,
};
use serde_json::{Value, json};

/// 测试记录的一次图片写入：(名称, MIME, 原始字节, 敏感标记)。
type WrittenImage = (String, String, Vec<u8>, bool);

/// 测试剪贴板后端：只记录图片写入，绝不访问真实系统剪贴板。
#[derive(Default)]
struct RecordingClipboard {
    images: Mutex<Vec<WrittenImage>>,
}

impl ClipboardBackend for RecordingClipboard {
    /// 记录写入的图片名称、MIME、原始字节与敏感标记，供 PNG 直写断言。
    fn write_image(
        &self,
        _context: &HostAccessContext,
        image: &ClipboardImage,
        sensitive: bool,
    ) -> HostServiceResult<()> {
        self.images
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .push((
                image.name.clone(),
                image.mime.clone(),
                image.bytes.clone(),
                sensitive,
            ));
        Ok(())
    }
}

/// 测试交互后端：记录确认/打开调用及顺序，不弹窗、不启动浏览器。
#[derive(Default)]
struct RecordingInteraction {
    state: Mutex<InteractionState>,
}

#[derive(Default)]
struct InteractionState {
    confirm_results: VecDeque<bool>,
    confirms: Vec<(HostAccessContext, ConfirmDialog)>,
    opened_urls: Vec<(HostAccessContext, String)>,
    events: Vec<&'static str>,
}

impl InteractionBackend for RecordingInteraction {
    /// 返回预置确认结果并记录参数与调用顺序；队列为空时明确失败，避免误判成功。
    fn confirm(
        &self,
        context: &HostAccessContext,
        request: &ConfirmDialog,
    ) -> HostServiceResult<bool> {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let Some(result) = state.confirm_results.pop_front() else {
            return Err(runba_nsh_runtime::HostServiceError::new(
                ErrorCode::Unavailable,
                "测试确认结果队列为空",
            ));
        };
        state.events.push("confirm");
        state.confirms.push((context.clone(), request.clone()));
        Ok(result)
    }

    /// 记录打开 URL；只有宿主确认通过后服务才允许调用到这里。
    fn open_url(&self, context: &HostAccessContext, url: &str) -> HostServiceResult<()> {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        state.events.push("open");
        state.opened_urls.push((context.clone(), url.to_owned()));
        Ok(())
    }
}

/// 测试保存选择后端：仅返回测试临时目标，绝不放宽写入句柄为只读。
struct SaveOnlyResources {
    target: std::path::PathBuf,
}

impl ResourceBackend for SaveOnlyResources {
    /// 返回预置临时文件路径作为 files.save 写入句柄目标。
    fn save_file(
        &self,
        _context: &HostAccessContext,
        _suggested_name: &str,
        _mime: Option<&str>,
    ) -> HostServiceResult<SaveTarget> {
        Ok(SaveTarget::from_path(&self.target))
    }
}

/// 测试 PNG 签名；与 PNG 规范固定 8 字节一致。
const PNG_SIGNATURE: [u8; 8] = [0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a];

/// 计算测试 PNG 使用的标准 CRC-32（IEEE）。
fn crc32(data: &[u8]) -> u32 {
    let mut crc = 0xffff_ffff_u32;
    for byte in data {
        crc ^= u32::from(*byte);
        for _ in 0..8 {
            crc = if crc & 1 != 0 {
                (crc >> 1) ^ 0xedb8_8320
            } else {
                crc >> 1
            };
        }
    }
    !crc
}

/// 计算 zlib 尾部 Adler-32，使测试 PNG 的 IDAT 是真实可解压的 zlib 流。
fn adler32(data: &[u8]) -> u32 {
    let mut a = 1_u32;
    let mut b = 0_u32;
    for byte in data {
        a = (a + u32::from(*byte)) % 65_521;
        b = (b + a) % 65_521;
    }
    (b << 16) | a
}

/// 追加一个带长度与 CRC 的 PNG 块，供测试构造真实 PNG 或定向损坏样本。
fn push_chunk(out: &mut Vec<u8>, chunk_type: &[u8; 4], data: &[u8]) {
    out.extend_from_slice(&(data.len() as u32).to_be_bytes());
    let type_start = out.len();
    out.extend_from_slice(chunk_type);
    out.extend_from_slice(data);
    let crc = crc32(&out[type_start..]);
    out.extend_from_slice(&crc.to_be_bytes());
}

/// 生成 zlib 存储块流；足够让测试 PNG 成为真实可解码图片而不引入第三方编码库。
fn zlib_stored(data: &[u8]) -> Vec<u8> {
    let mut out = vec![0x78, 0x01];
    if data.is_empty() {
        out.extend_from_slice(&[1, 0, 0, 0xff, 0xff]);
    } else {
        let mut offset = 0;
        while offset < data.len() {
            let size = (data.len() - offset).min(65_535);
            let final_block = offset + size == data.len();
            out.push(u8::from(final_block));
            out.extend_from_slice(&(size as u16).to_le_bytes());
            out.extend_from_slice(&(!(size as u16)).to_le_bytes());
            out.extend_from_slice(&data[offset..offset + size]);
            offset += size;
        }
    }
    out.extend_from_slice(&adler32(data).to_be_bytes());
    out
}

/// 构造一个结构合法的 PNG；`real_scanlines` 为真时生成真实 1 位索引扫描线，
/// 为假时仅保留小 IDAT 供尺寸上限反例快速构造（宿主在 IHDR 阶段即拒绝）。
fn build_png(
    width: u32,
    height: u32,
    bit_depth: u8,
    color_type: u8,
    real_scanlines: bool,
) -> Vec<u8> {
    let mut out = PNG_SIGNATURE.to_vec();
    let mut ihdr = Vec::with_capacity(13);
    ihdr.extend_from_slice(&width.to_be_bytes());
    ihdr.extend_from_slice(&height.to_be_bytes());
    ihdr.push(bit_depth);
    ihdr.push(color_type);
    ihdr.extend_from_slice(&[0, 0, 0]);
    push_chunk(&mut out, b"IHDR", &ihdr);
    if color_type == 3 {
        push_chunk(&mut out, b"PLTE", &[0, 0, 0, 255, 255, 255]);
    }
    let scanlines = if real_scanlines {
        let row_bytes = (width as usize).div_ceil(8).max(1);
        let mut raw = Vec::with_capacity(height as usize * (1 + row_bytes));
        for row in 0..height as usize {
            raw.push(0);
            for column in 0..row_bytes {
                raw.push(((row + column) as u8).wrapping_mul(37) & 0xaa);
            }
        }
        zlib_stored(&raw)
    } else {
        zlib_stored(&[0, 0])
    };
    push_chunk(&mut out, b"IDAT", &scanlines);
    push_chunk(&mut out, b"IEND", &[]);
    out
}

/// 生成接近二维码生成器的 1 位索引调色板 PNG（真实扫描线与 zlib 存储块）。
fn qr_like_png(width: u32, height: u32) -> Vec<u8> {
    build_png(width, height, 1, 3, true)
}

/// 构造 NSH 测试包：panel 命令可写剪贴板，narrow 命令收窄为空权限列表。
fn nsh_package(plugin_id: &str) -> Vec<u8> {
    let manifest = json!({
        "schemaVersion": 1,
        "id": plugin_id,
        "name": "P19 host fixture",
        "version": "1.0.0",
        "description": "P19 clipboard PNG and openUrl fixture",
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
                "permissions": ["clipboard.write"]
            },
            {
                "id": "narrow",
                "title": "收窄能力",
                "accepts": ["empty"],
                "mode": "view",
                "permissions": []
            }
        ],
        "permissions": ["clipboard.write"]
    });
    build_package(
        &manifest,
        &[
            (
                "dist/main.js",
                b"globalThis.runbaMain = async function () { return { kind: \"none\" }; };\n",
            ),
            ("README.md", b"# P19 host fixture\n"),
        ],
    )
}

/// 用真实 P11 预检/确认安装测试包，返回安装回执。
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

/// 构造 NSH HostCall JSON 载荷；关联字段全部取自真实会话请求。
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

/// 经真实 P13 实例分派一次 host-call，返回原始回执。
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
fn assert_ok(result: &HostCallResult) -> &std::collections::BTreeMap<String, Value> {
    assert_eq!(
        result.status,
        HostCallResultStatus::Ok,
        "预期宿主调用成功：{result:?}"
    );
    result.result.as_ref().expect("成功回执包含 result")
}

/// 断言 HostCallResult 失败并匹配稳定错误码。
fn assert_error_code(result: &HostCallResult, expected: ErrorCode) {
    assert_eq!(
        result.status,
        HostCallResultStatus::Error,
        "预期宿主调用失败：{result:?}"
    );
    let error = result.error.as_ref().expect("错误回执包含 error");
    assert_eq!(error.code, expected, "错误码不符：{result:?}");
}

/// 打开指定 NSH 命令会话；用于 panel 与收窄命令的独立真实实例。
fn open_session(
    engine: &PluginHostEngine,
    plugin_id: &str,
    command_id: &str,
) -> runba_nsh_runtime::NshSession {
    let cancel = CancelToken::new();
    let routed = engine
        .route_command_with_services(
            &runba_plugin_host::CommandRequest::empty(plugin_id, command_id),
            &cancel,
        )
        .expect("打开 NSH 会话");
    let RoutedCommand::NshView { session, .. } = routed else {
        panic!("view 命令必须路由到 NSH");
    };
    *session
}

/// 通过真实 P12 脚本命令调用宿主方法；输入 JSON `{method,args}`，返回解析后的回执。
fn script_call(engine: &PluginHostEngine, plugin_id: &str, input: Value) -> Value {
    let cancel = CancelToken::new();
    let outcome = engine
        .execute_command_with_services(
            &runba_plugin_host::CommandRequest::text(
                plugin_id,
                "run",
                serde_json::to_string(&input).expect("编码脚本测试参数"),
            ),
            &cancel,
        )
        .expect("执行真实脚本命令");
    assert_eq!(
        outcome.response.status,
        ResponseStatus::Ok,
        "脚本响应非 ok：{:?}",
        outcome.response.error
    );
    let text = outcome
        .response
        .output
        .as_ref()
        .and_then(|output| output.text.as_deref())
        .expect("脚本输出文本");
    serde_json::from_str(text).expect("解析脚本 JSON 输出")
}

/// 真实 P13 NSH 路径：PNG 直写只经 clipboard.write + ClipboardBackend，
/// openUrl 必须经宿主确认且用户取消时不打开；收窄命令不能调用 writePng。
#[test]
fn nsh_clipboard_write_png_and_open_url_use_injected_backends() {
    let temp = TempRoot::new("p19h-nsh");
    let root = temp.join("isolated");
    let clipboard = Arc::new(RecordingClipboard::default());
    let interaction = Arc::new(RecordingInteraction::default());
    let bindings = HostServiceBindings::default()
        .with_clipboard(clipboard.clone())
        .with_interaction(interaction.clone());
    let engine =
        PluginHostEngine::open_isolated_with_bindings(&root, PluginHostConfig::default(), bindings)
            .expect("打开隔离引擎");
    let plugin_id = "dev.runba.p19.nsh";
    install_package(&engine, &temp, "p19-nsh.runba", &nsh_package(plugin_id));
    let session = open_session(&engine, plugin_id, "panel");

    let png = qr_like_png(128, 128);
    let png_base64 = STANDARD.encode(&png);
    let write = dispatch_nsh(
        &engine,
        &session,
        1,
        "clipboard.writePng",
        json!({"base64": png_base64, "sensitive": true}),
    );
    assert_ok(&write);
    {
        let images = clipboard.images.lock().unwrap();
        assert_eq!(images.len(), 1);
        assert_eq!(images[0].0, "clipboard.png");
        assert_eq!(images[0].1, "image/png");
        assert_eq!(images[0].2, png);
        assert!(images[0].3);
    }
    assert_eq!(
        engine.host_service_stack().resource_handle_count(),
        0,
        "直接复制 PNG 不签发资源句柄，也不放宽写句柄方向"
    );

    // 用户取消：返回 opened=false 且绝不调用 open_url。
    interaction
        .state
        .lock()
        .unwrap()
        .confirm_results
        .push_back(false);
    let cancelled = dispatch_nsh(
        &engine,
        &session,
        2,
        "app.openUrl",
        json!({"url": "https://example.com/runba?q=1"}),
    );
    assert_eq!(assert_ok(&cancelled).get("opened"), Some(&json!(false)));
    {
        let state = interaction.state.lock().unwrap();
        assert_eq!(state.confirms.len(), 1);
        assert!(
            state.confirms[0]
                .1
                .message
                .contains("https://example.com/runba?q=1")
        );
        assert!(state.confirms[0].1.message.contains(plugin_id));
        assert!(state.opened_urls.is_empty());
        assert_eq!(state.events, vec!["confirm"]);
    }

    // 明确确认后才打开一次，并保持确认先于打开的顺序。
    interaction
        .state
        .lock()
        .unwrap()
        .confirm_results
        .push_back(true);
    let confirmed = dispatch_nsh(
        &engine,
        &session,
        3,
        "app.openUrl",
        json!({"url": "https://example.com/runba?q=1"}),
    );
    assert_eq!(assert_ok(&confirmed).get("opened"), Some(&json!(true)));
    {
        let state = interaction.state.lock().unwrap();
        assert_eq!(state.confirms.len(), 2);
        assert_eq!(state.opened_urls[0].1, "https://example.com/runba?q=1");
        assert_eq!(state.opened_urls[0].0.plugin_id, plugin_id);
        assert_eq!(state.events, vec!["confirm", "confirm", "open"]);
    }

    // 合同与服务都在确认前拒绝非 HTTPS/凭据/本地 host，不弹确认也不打开。
    for bad_url in [
        "http://example.com/runba",
        "https://user:pass@example.com/runba",
        "https://localhost/runba",
    ] {
        let rejected = dispatch_nsh(&engine, &session, 4, "app.openUrl", json!({"url": bad_url}));
        assert_error_code(&rejected, ErrorCode::InvalidRequest);
    }
    {
        let state = interaction.state.lock().unwrap();
        assert_eq!(state.confirms.len(), 2);
        assert_eq!(state.opened_urls.len(), 1);
    }

    // 命令级收窄移除 clipboard.write 后，writePng 在到达后端前拒绝。
    let narrow = open_session(&engine, plugin_id, "narrow");
    let denied = dispatch_nsh(
        &engine,
        &narrow,
        5,
        "clipboard.writePng",
        json!({"base64": STANDARD.encode(qr_like_png(32, 32))}),
    );
    assert_error_code(&denied, ErrorCode::PermissionDenied);
    assert_eq!(clipboard.images.lock().unwrap().len(), 1);
    let cleanup = engine.shutdown();
    assert!(cleanup.is_clean(), "退出清理失败：{cleanup:?}");
}

/// writePng 拒绝坏 Base64、非 PNG、截断、CRC 损坏、非法 IHDR 与超限尺寸/体积；
/// 所有拒绝路径都不调用 ClipboardBackend。
#[test]
fn write_png_rejects_bad_data_and_limits_before_backend() {
    let temp = TempRoot::new("p19h-png-reject");
    let root = temp.join("isolated");
    let clipboard = Arc::new(RecordingClipboard::default());
    let interaction = Arc::new(RecordingInteraction::default());
    let bindings = HostServiceBindings::default()
        .with_clipboard(clipboard.clone())
        .with_interaction(interaction);
    let engine =
        PluginHostEngine::open_isolated_with_bindings(&root, PluginHostConfig::default(), bindings)
            .expect("打开隔离引擎");
    let plugin_id = "dev.runba.p19.reject";
    let receipt = install_package(&engine, &temp, "p19-reject.runba", &nsh_package(plugin_id));
    let session = open_session(&engine, plugin_id, "panel");

    let valid = qr_like_png(32, 32);
    let mut bad_crc = valid.clone();
    let idat_pos = bad_crc
        .windows(4)
        .position(|window| window == b"IDAT")
        .expect("测试 PNG 含 IDAT");
    bad_crc[idat_pos + 8] ^= 0x5a;
    let truncated = valid[..valid.len() - 12].to_vec();
    let bad_header = build_png(16, 16, 1, 2, false);
    let side_limited = build_png(8_193, 1, 1, 3, false);
    let pixel_limited = build_png(4_001, 4_001, 8, 2, false);

    let cases: Vec<(&str, String, ErrorCode)> = vec![
        ("empty", String::new(), ErrorCode::InvalidRequest),
        (
            "non-png",
            STANDARD.encode(b"not-a-png"),
            ErrorCode::InvalidRequest,
        ),
        (
            "truncated",
            STANDARD.encode(&truncated),
            ErrorCode::InvalidRequest,
        ),
        (
            "bad-crc",
            STANDARD.encode(&bad_crc),
            ErrorCode::InvalidRequest,
        ),
        (
            "bad-ihdr",
            STANDARD.encode(&bad_header),
            ErrorCode::InvalidRequest,
        ),
        (
            "side-limit",
            STANDARD.encode(&side_limited),
            ErrorCode::ResourceLimit,
        ),
        (
            "pixel-limit",
            STANDARD.encode(&pixel_limited),
            ErrorCode::ResourceLimit,
        ),
    ];
    for (index, (name, base64, expected)) in cases.into_iter().enumerate() {
        let result = dispatch_nsh(
            &engine,
            &session,
            10 + index as u32,
            "clipboard.writePng",
            json!({"base64": base64}),
        );
        assert_error_code(&result, expected);
        assert!(
            clipboard.images.lock().unwrap().is_empty(),
            "{name} 拒绝后不得调用 ClipboardBackend"
        );
    }

    // 直接调用同一 HostServices 入口验证 Base64 体积上限（避开 P13 合同字段上限前置拒绝）。
    let descriptor = engine.resolve_descriptor(plugin_id).expect("描述符");
    let context = HostServiceContext {
        plugin_id: descriptor.plugin_id.clone(),
        plugin_version: descriptor.version.clone(),
        command_id: "panel".to_owned(),
        request_id: "018f0c1e-7a2b-7c3d-8e4f-1234567890ab".to_owned(),
        instance_id: "018f0c1e-7a2b-7c3d-8e4f-1234567890ac".to_owned(),
        generation: descriptor.authorization.epoch,
        data_dir: descriptor.data_dir.clone(),
        settings_namespace: descriptor.settings_namespace.clone(),
        storage_namespace: descriptor.storage_namespace.clone(),
        dark: false,
    };
    let oversized_base64 = "A".repeat(8 * 1024 * 1024 + 4);
    let error = engine
        .host_service_stack()
        .clipboard_write_png(&context, &oversized_base64, false)
        .expect_err("超大 Base64 必须在解码前拒绝");
    assert_eq!(error.code, ErrorCode::ResourceLimit);
    assert!(clipboard.images.lock().unwrap().is_empty());
    assert_eq!(receipt.version, "1.0.0");
    let cleanup = engine.shutdown();
    assert!(cleanup.is_clean(), "退出清理失败：{cleanup:?}");
}

/// 真实 P12 QuickJS 工作进程也通过同一 HostServiceStack 执行 writePng 与 openUrl。
#[test]
fn script_clipboard_write_png_and_open_url_real_p12() {
    if !worker_available("script_clipboard_write_png_and_open_url_real_p12") {
        return;
    }
    let temp = TempRoot::new("p19h-p12");
    let root = temp.join("isolated");
    let clipboard = Arc::new(RecordingClipboard::default());
    let interaction = Arc::new(RecordingInteraction::default());
    let bindings = HostServiceBindings::default()
        .with_clipboard(clipboard.clone())
        .with_interaction(interaction.clone());
    let engine =
        PluginHostEngine::open_isolated_with_bindings(&root, PluginHostConfig::default(), bindings)
            .expect("打开隔离引擎");
    let plugin_id = "dev.runba.p19.script";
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
    let manifest = json!({
        "schemaVersion": 1,
        "id": plugin_id,
        "name": "P19 script fixture",
        "version": "1.0.0",
        "description": "P19 script host fixture",
        "author": "Runba Test",
        "license": "MIT",
        "apiVersion": 1,
        "minHostVersion": "1.0.0",
        "platforms": ["windows", "macos", "linux"],
        "runtime": "script",
        "entry": "dist/main.js",
        "commands": [{
            "id": "run",
            "title": "运行",
            "accepts": ["text"],
            "mode": "instant"
        }],
        "permissions": ["clipboard.write"]
    });
    let package = build_package(
        &manifest,
        &[
            ("dist/main.js", source.as_bytes()),
            ("README.md", b"# P19\n"),
        ],
    );
    install_package(&engine, &temp, "p19-script.runba", &package);

    let png = qr_like_png(64, 64);
    let written = script_call(
        &engine,
        plugin_id,
        json!({
            "method": "clipboard.writePng",
            "args": { "base64": STANDARD.encode(&png), "sensitive": true }
        }),
    );
    assert!(
        written.get("ok").is_some(),
        "脚本 writePng 应成功：{written}"
    );
    {
        let images = clipboard.images.lock().unwrap();
        assert_eq!(images.len(), 1);
        assert_eq!(images[0].1, "image/png");
        assert_eq!(images[0].2, png);
        assert!(images[0].3);
    }

    interaction
        .state
        .lock()
        .unwrap()
        .confirm_results
        .push_back(false);
    let cancelled = script_call(
        &engine,
        plugin_id,
        json!({
            "method": "app.openUrl",
            "args": { "url": "https://example.com/runba" }
        }),
    );
    assert_eq!(cancelled["ok"]["opened"], json!(false));
    interaction
        .state
        .lock()
        .unwrap()
        .confirm_results
        .push_back(true);
    let confirmed = script_call(
        &engine,
        plugin_id,
        json!({
            "method": "app.openUrl",
            "args": { "url": "https://example.com/runba" }
        }),
    );
    assert_eq!(confirmed["ok"]["opened"], json!(true));
    {
        let state = interaction.state.lock().unwrap();
        assert_eq!(state.confirms.len(), 2);
        assert_eq!(state.opened_urls.len(), 1);
        assert_eq!(state.opened_urls[0].1, "https://example.com/runba");
        assert_eq!(state.events, vec!["confirm", "confirm", "open"]);
    }
    let invalid = script_call(
        &engine,
        plugin_id,
        json!({
            "method": "app.openUrl",
            "args": { "url": "http://example.com/runba" }
        }),
    );
    assert_eq!(invalid["error"], json!("invalid-request"));
    assert_eq!(interaction.state.lock().unwrap().confirms.len(), 2);
    let cleanup = engine.shutdown();
    assert!(cleanup.is_clean(), "退出清理失败：{cleanup:?}");
}

/// files.save 签发的仍是只写句柄，不能传给 clipboard.writeImage 读取；
/// writePng 的直写路径绝不会改变资源句柄方向语义。
#[test]
fn saved_write_handle_remains_rejected_by_clipboard_write_image() {
    let temp = TempRoot::new("p19h-write-handle");
    let root = temp.join("isolated");
    let clipboard = Arc::new(RecordingClipboard::default());
    let target = temp.join("saved.png");
    let bindings = HostServiceBindings::default()
        .with_clipboard(clipboard.clone())
        .with_resources(Arc::new(SaveOnlyResources {
            target: target.clone(),
        }));
    let engine =
        PluginHostEngine::open_isolated_with_bindings(&root, PluginHostConfig::default(), bindings)
            .expect("打开隔离引擎");
    let plugin_id = "dev.runba.p19.savehandle";
    let manifest = json!({
        "schemaVersion": 1,
        "id": plugin_id,
        "name": "P19 save handle fixture",
        "version": "1.0.0",
        "description": "P19 write handle direction fixture",
        "author": "Runba Test",
        "license": "MIT",
        "apiVersion": 1,
        "minHostVersion": "1.0.0",
        "platforms": ["windows", "macos", "linux"],
        "runtime": "nsh",
        "entry": "dist/main.js",
        "commands": [{
            "id": "panel",
            "title": "面板",
            "accepts": ["empty"],
            "mode": "view",
            "permissions": ["clipboard.write", "files.save"]
        }],
        "permissions": ["clipboard.write", "files.save"]
    });
    let package = build_package(
        &manifest,
        &[
            (
                "dist/main.js",
                b"globalThis.runbaMain = async function () { return { kind: \"none\" }; };\n",
            ),
            ("README.md", b"# P19 save handle\n"),
        ],
    );
    install_package(&engine, &temp, "p19-save-handle.runba", &package);
    engine
        .manager()
        .grant_permission(plugin_id, "files.save")
        .expect("授予 files.save 运行时权限");
    let session = open_session(&engine, plugin_id, "panel");
    let saved = dispatch_nsh(
        &engine,
        &session,
        1,
        "files.save",
        json!({"suggestedName": "saved.png", "mime": "image/png"}),
    );
    let handle_id = assert_ok(&saved)
        .get("handle")
        .and_then(|handle| handle.get("id"))
        .and_then(Value::as_str)
        .expect("保存句柄 ID")
        .to_owned();
    let rejected = dispatch_nsh(
        &engine,
        &session,
        2,
        "clipboard.writeImage",
        json!({"handleId": handle_id, "sensitive": false}),
    );
    assert_error_code(&rejected, ErrorCode::PermissionDenied);
    assert!(clipboard.images.lock().unwrap().is_empty());
    assert_eq!(engine.host_service_stack().resource_handle_count(), 1);
    let _ = target;
    let cleanup = engine.shutdown();
    assert!(cleanup.is_clean(), "退出清理失败：{cleanup:?}");
}

/// 默认未注入平台后端时，writePng 与 openUrl 都明确返回 unsupported，
/// 不弹确认、不打开浏览器、不触碰真实剪贴板。
#[test]
fn default_bindings_reject_png_and_open_url_without_side_effects() {
    let temp = TempRoot::new("p19h-default");
    let root = temp.join("isolated");
    let engine = PluginHostEngine::open_isolated(&root).expect("打开默认隔离引擎");
    let plugin_id = "dev.runba.p19.default";
    install_package(&engine, &temp, "p19-default.runba", &nsh_package(plugin_id));
    let session = open_session(&engine, plugin_id, "panel");
    let write = dispatch_nsh(
        &engine,
        &session,
        1,
        "clipboard.writePng",
        json!({"base64": STANDARD.encode(qr_like_png(16, 16))}),
    );
    assert_error_code(&write, ErrorCode::Unsupported);
    let open = dispatch_nsh(
        &engine,
        &session,
        2,
        "app.openUrl",
        json!({"url": "https://example.com/runba"}),
    );
    assert_error_code(&open, ErrorCode::Unsupported);
    let cleanup = engine.shutdown();
    assert!(cleanup.is_clean(), "退出清理失败：{cleanup:?}");
}
