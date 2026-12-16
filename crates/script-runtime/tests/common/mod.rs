// @author kongweiguang

//! P12 集成测试共用夹具：隔离目录、最小清单/描述符/请求与纯内存宿主端口。
//!
//! 所有测试只在系统临时目录创建脚本与数据，不读取真实插件目录、剪贴板或密钥；
//! 宿主调用处理器使用固定返回值，用来验证权限与关联而不触碰系统能力。

#![allow(dead_code)]

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use runba_contracts::{
    CommandId, Context, HostCall, HostMethod, Manifest, Output, OutputKind, PluginId, Request,
    RequestType, Uuid, decode_context, decode_manifest, decode_output, validate_exchange,
    validate_request,
};
use runba_infrastructure::IsolatedWorkspace;
use runba_plugin_manager::{AuthorizationSnapshot, RuntimeDescriptor, SourceInfo, SourceKind};
use runba_script_runtime::{
    HostCallContext, HostCallError, HostCallHandler, ScriptRuntime, ScriptRuntimeConfig,
};
use serde_json::Value;

pub const REQUEST_ID: &str = "018f0c1e-7a2b-7c3d-8e4f-1234567890ab";
pub const INSTANCE_ID: &str = "018f0c1e-7a2b-7c3d-8e4f-1234567890ac";

/// 每个测试独占的系统临时目录；Drop 时清理，避免测试间共享脚本或数据。
pub struct Sandbox {
    workspace: IsolatedWorkspace,
    root: PathBuf,
}

impl Sandbox {
    /// 创建唯一临时根目录并准备 `dist/` 子目录。
    pub fn new(label: &str) -> Self {
        let workspace = IsolatedWorkspace::create(label).expect("创建隔离工作目录");
        let root = workspace.root().to_path_buf();
        fs::create_dir_all(root.join("dist")).expect("创建 dist 目录");
        Self { workspace, root }
    }

    /// 返回隔离根目录。
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// 在 `dist/<name>` 写入文本脚本并返回绝对路径。
    pub fn write_script(&self, name: &str, source: &str) -> PathBuf {
        let path = self.root.join("dist").join(name);
        fs::write(&path, source).expect("写入测试脚本");
        path
    }

    /// 写入任意字节脚本文件，用于字节码/非 UTF-8 拒绝测试。
    pub fn write_script_bytes(&self, name: &str, bytes: &[u8]) -> PathBuf {
        let path = self.root.join("dist").join(name);
        fs::write(&path, bytes).expect("写入测试脚本字节");
        path
    }
}

impl Drop for Sandbox {
    /// 测试结束清理隔离临时目录；清理失败不掩盖原始断言。
    fn drop(&mut self) {
        let _ = self.workspace.cleanup();
    }
}

/// 用 JSON 值构造并通过 P03 契约校验的插件清单。
pub fn manifest_from_value(value: Value) -> Manifest {
    let bytes = serde_json::to_vec(&value).expect("序列化清单");
    decode_manifest(&bytes).expect("清单应通过 v1 契约校验")
}

/// 构造 script 运行时清单；`permissions` 为清单权限，`command_permissions` 为命令收窄。
pub fn script_manifest(permissions: &[&str], command_permissions: Option<&[&str]>) -> Manifest {
    script_manifest_with_id("com.example.script", permissions, command_permissions)
}

/// 使用指定插件 ID 构造 script 清单，供跨插件总进程上限回归使用。
pub fn script_manifest_with_id(
    id: &str,
    permissions: &[&str],
    command_permissions: Option<&[&str]>,
) -> Manifest {
    let mut command = serde_json::json!({
        "id": "run",
        "title": "运行脚本",
        "keywords": ["demo"],
        "accepts": ["text"],
        "mode": "instant"
    });
    if let Some(command_permissions) = command_permissions {
        command["permissions"] = serde_json::json!(command_permissions);
    }
    manifest_from_value(serde_json::json!({
        "schemaVersion": 1,
        "id": id,
        "name": "脚本测试插件",
        "version": "0.1.0",
        "description": "用于 P12 运行时隔离回归",
        "author": "Runba Test",
        "license": "MIT",
        "apiVersion": 1,
        "minHostVersion": "0.1.0",
        "platforms": ["windows", "macos", "linux"],
        "runtime": "script",
        "entry": "dist/main.js",
        "commands": [command],
        "permissions": permissions
    }))
}

/// 构造带独立 view/instant 入口的 nsh 清单。
pub fn nsh_manifest() -> Manifest {
    manifest_from_value(serde_json::json!({
        "schemaVersion": 1,
        "id": "com.example.nsh",
        "name": "NSH 即时测试",
        "version": "0.1.0",
        "description": "验证 nsh instantEntry 路由",
        "author": "Runba Test",
        "license": "MIT",
        "apiVersion": 1,
        "minHostVersion": "0.1.0",
        "platforms": ["windows", "macos", "linux"],
        "runtime": "nsh",
        "entry": "dist/view.js",
        "instantEntry": "dist/instant.js",
        "commands": [
            {
                "id": "view",
                "title": "打开界面",
                "accepts": ["empty", "text"],
                "mode": "view"
            },
            {
                "id": "instant",
                "title": "即时结果",
                "accepts": ["expression"],
                "mode": "instant"
            }
        ],
        "permissions": []
    }))
}

/// 构造 action 运行时清单，声明 open-url 与 copy-text 两个动作。
pub fn action_manifest() -> Manifest {
    manifest_from_value(serde_json::json!({
        "schemaVersion": 1,
        "id": "com.example.actions",
        "name": "声明式动作测试",
        "version": "0.1.0",
        "description": "验证 action 运行时不启动脚本进程",
        "author": "Runba Test",
        "license": "MIT",
        "apiVersion": 1,
        "minHostVersion": "0.1.0",
        "platforms": ["windows", "macos", "linux"],
        "runtime": "action",
        "commands": [
            {
                "id": "open",
                "title": "打开链接",
                "accepts": ["text"],
                "mode": "action",
                "actions": [
                    { "kind": "open-url", "url": "https://example.com/search" },
                    { "kind": "copy-text", "text": "https://example.com" }
                ]
            }
        ],
        "permissions": []
    }))
}

/// 为测试构造 P11 形状的 RuntimeDescriptor；路径都落在隔离根目录内。
pub fn make_descriptor(
    root: &Path,
    manifest: Manifest,
    effective_granted: &[&str],
    epoch: u64,
) -> RuntimeDescriptor {
    let plugin_id = manifest.id.as_str().to_owned();
    let version = manifest.version.as_str().to_owned();
    let entry_path = manifest
        .entry
        .as_ref()
        .map(|entry| root.join(entry.as_str()));
    let instant_entry_path = manifest
        .instant_entry
        .as_ref()
        .map(|entry| root.join(entry.as_str()));
    let declared: Vec<String> = manifest
        .permissions
        .iter()
        .map(|permission| permission.as_str().to_owned())
        .collect();
    let mut effective: Vec<String> = effective_granted
        .iter()
        .map(|permission| (*permission).to_owned())
        .collect();
    effective.sort();
    RuntimeDescriptor {
        plugin_id: plugin_id.clone(),
        plugin_name: manifest.name.clone(),
        version: version.clone(),
        runtime: manifest.runtime,
        root_dir: root.to_path_buf(),
        entry_path,
        instant_entry_path,
        icon_path: None,
        manifest,
        source: SourceInfo {
            kind: SourceKind::Local,
            origin: "p12-fixture.runba".to_owned(),
            official: false,
            publisher_id: None,
            publisher_name: None,
            catalog_sequence: None,
            catalog_digest: None,
            download_sha256: None,
            download_size: None,
        },
        data_dir: root.join("data"),
        settings_namespace: format!("plugin-settings:{plugin_id}"),
        storage_namespace: format!("plugin:{plugin_id}"),
        authorization: AuthorizationSnapshot {
            plugin_id,
            plugin_version: version,
            declared: declared.clone(),
            install_approved: declared.clone(),
            runtime_granted: declared,
            revoked: Vec::new(),
            effective_granted: effective,
            effective: true,
            epoch,
        },
    }
}

/// 解码一个合法上下文 JSON；失败时直接让测试夹具报错。
pub fn context(value: Value) -> Context {
    let bytes = serde_json::to_vec(&value).expect("序列化上下文");
    decode_context(&bytes).expect("上下文应通过 v1 契约校验")
}

/// 构造与描述符同插件/命令的合法 v1 Request。
pub fn make_request(
    manifest: &Manifest,
    command_id: &str,
    context: Context,
    generation: u64,
    timeout_ms: Option<u32>,
) -> Request {
    make_request_with_ids(
        manifest,
        command_id,
        context,
        generation,
        timeout_ms,
        REQUEST_ID,
        INSTANCE_ID,
    )
}

/// 使用指定 requestId/instanceId 构造合法 v1 Request，供多实例隔离与释放回归使用。
pub fn make_request_with_ids(
    manifest: &Manifest,
    command_id: &str,
    context: Context,
    generation: u64,
    timeout_ms: Option<u32>,
    request_id: &str,
    instance_id: &str,
) -> Request {
    let request = Request {
        schema_version: 1,
        r#type: RequestType::Request,
        request_id: Uuid(request_id.to_owned()),
        instance_id: Uuid(instance_id.to_owned()),
        generation,
        plugin_id: PluginId(manifest.id.as_str().to_owned()),
        command_id: CommandId(command_id.to_owned()),
        context,
        timeout_ms,
        locale: None,
    };
    validate_request(&request).expect("请求应通过 v1 契约校验");
    request
}

/// 文本上下文快捷构造。
pub fn text_context(text: &str) -> Context {
    context(serde_json::json!({ "kind": "text", "text": text }))
}

/// 表达式上下文快捷构造。
pub fn expression_context(text: &str) -> Context {
    context(serde_json::json!({ "kind": "expression", "text": text }))
}

/// 校验响应可被 P03 交换规则接受，并解析成功输出。
pub fn assert_ok_output(request: &Request, response: &runba_contracts::Response) -> Output {
    validate_exchange(request, response).expect("响应必须与请求关联且符合 v1");
    assert_eq!(
        response.status,
        runba_contracts::ResponseStatus::Ok,
        "预期成功响应，实际错误：{:?}",
        response.error
    );
    response.output.clone().expect("成功响应必须有 output")
}

/// 构造纯内存宿主端口；记录收到的调用并返回固定测试值，绝不访问真实系统能力。
#[derive(Default)]
pub struct FakeHost {
    pub calls: Mutex<Vec<HostCall>>,
}

impl FakeHost {
    /// 返回已记录的宿主调用副本。
    pub fn calls(&self) -> Vec<HostCall> {
        self.calls.lock().expect("调用记录锁正常").clone()
    }
}

impl HostCallHandler for FakeHost {
    /// 只实现测试需要的只读/存储方法；其余方法拒绝，确保测试不会误触真实剪贴板或文件。
    fn call(
        &self,
        context: HostCallContext<'_>,
        call: &HostCall,
    ) -> Result<BTreeMap<String, Value>, HostCallError> {
        assert_eq!(call.request_id, context.request.request_id);
        assert_eq!(call.instance_id, context.request.instance_id);
        assert_eq!(call.generation, context.request.generation);
        self.calls
            .lock()
            .expect("调用记录锁正常")
            .push(call.clone());
        let mut result = BTreeMap::new();
        match call.method {
            HostMethod::AppInfo => {
                result.insert("version".to_owned(), Value::String("0.1.0".to_owned()));
                result.insert("platform".to_owned(), Value::String("windows".to_owned()));
                Ok(result)
            }
            HostMethod::PlatformInfo => {
                result.insert("platform".to_owned(), Value::String("windows".to_owned()));
                result.insert("arch".to_owned(), Value::String("x86_64".to_owned()));
                result.insert("locales".to_owned(), serde_json::json!(["zh-hans", "en"]));
                Ok(result)
            }
            HostMethod::StorageGet => {
                result.insert("value".to_owned(), Value::String("stored".to_owned()));
                Ok(result)
            }
            HostMethod::StorageSet | HostMethod::LoggerLog => Ok(result),
            HostMethod::ClipboardReadText
            | HostMethod::ClipboardWriteText
            | HostMethod::ClipboardWriteImage
            | HostMethod::ClipboardSubscribe
            | HostMethod::ClipboardUnsubscribe => Err(HostCallError::new(
                runba_contracts::ErrorCode::Internal,
                "测试禁止调用真实剪贴板",
            )),
            HostMethod::FilesPick
            | HostMethod::FilesSave
            | HostMethod::FilesReadText
            | HostMethod::FilesReadBytes
            | HostMethod::FilesWriteText
            | HostMethod::FilesWriteBytes => Err(HostCallError::new(
                runba_contracts::ErrorCode::Internal,
                "测试禁止调用文件能力",
            )),
            _ => Err(HostCallError::unavailable("测试未实现该宿主方法")),
        }
    }
}

/// 创建指向真实 `runba-script-worker` 外部二进制的测试运行时。
pub fn test_runtime(default_timeout_ms: u32) -> ScriptRuntime {
    runtime_with_config(ScriptRuntimeConfig {
        default_timeout_ms,
        ..Default::default()
    })
}

/// 使用调用方配置创建测试运行时，并固定 worker 为 Cargo 构建的真实外部二进制。
pub fn runtime_with_config(mut config: ScriptRuntimeConfig) -> ScriptRuntime {
    let worker = PathBuf::from(env!("CARGO_BIN_EXE_runba-script-worker"));
    assert!(worker.is_file(), "Cargo 应已构建 runba-script-worker");
    config.worker_program = Some(worker);
    ScriptRuntime::new(config).expect("创建测试脚本运行时")
}

/// 解析并校验文本输出，便于断言脚本结果。
pub fn output_text(output: &Output) -> &str {
    assert_eq!(output.kind, OutputKind::Text);
    output.text.as_deref().expect("文本输出必须带 text")
}

/// 将输出重新按 v1 契约校验，确保测试不是只看 assert_eq 而漏掉 schema 问题。
pub fn revalidate_output(output: &Output) {
    let bytes = serde_json::to_vec(output).expect("序列化输出");
    let decoded = decode_output(&bytes).expect("输出应通过 v1 校验");
    assert_eq!(&decoded, output);
}

/// 断言响应为取消状态并返回原因。
pub fn assert_cancelled(
    request: &Request,
    response: &runba_contracts::Response,
) -> runba_contracts::CancelReason {
    validate_exchange(request, response).expect("取消响应必须与请求关联");
    assert_eq!(response.status, runba_contracts::ResponseStatus::Cancelled);
    response.cancel_reason.expect("取消响应必须带 cancelReason")
}

/// 断言响应为错误状态并返回错误正文。
pub fn assert_error(
    request: &Request,
    response: &runba_contracts::Response,
) -> runba_contracts::ErrorBody {
    validate_exchange(request, response).expect("错误响应必须与请求关联");
    assert_eq!(response.status, runba_contracts::ResponseStatus::Error);
    response.error.clone().expect("错误响应必须带 error")
}
