// @author kongweiguang
//! P13 测试共用：真实磁盘夹具打包、P11 安装、受控宿主服务与 v1 HostCall 构造。

#![allow(dead_code)]

use std::collections::BTreeMap;
use std::fs;
use std::io::{Cursor, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;

use runba_contracts::{
    HostCall, HostCallResult, HostCallResultStatus, Manifest, Request, decode_manifest,
};
use runba_infrastructure::{IsolatedWorkspace, StorageEnvironment, StoragePaths};
use runba_nsh_runtime::{
    HostServiceContext, HostServiceError, HostServiceResult, HostServices, LocalHostServices,
    NshLifecycle, NshRuntime, NshRuntimeConfig,
};
use runba_plugin_manager::{
    AuthorizationSnapshot, InstallApproval, ManagerConfig, PackageSource, PluginLifecycle,
    PluginManager, RuntimeDescriptor, SourceInfo, SourceKind,
};
use serde_json::{Value, json};
use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, ZipWriter};

pub const PLUGIN_ID: &str = "dev.runba.p13.fixture";

/// 解析 crate 内夹具目录；测试从源码目录或 workspace 根启动都读取同一份磁盘资产。
pub fn fixture_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("fixtures/p13-plugin")
}

/// 读取真实 v1 插件清单；打包与手动描述符共用磁盘来源，避免测试夹具漂移。
pub fn fixture_plugin_json() -> Vec<u8> {
    fs::read(fixture_dir().join("plugin.json")).expect("读取 P13 插件清单")
}

/// 读取 NSH CLI 从 App.tsx 编译出的磁盘 JS；运行时每次都读盘而非内嵌。
pub fn fixture_main_js() -> Vec<u8> {
    fs::read(fixture_dir().join("dist/main.js")).expect("读取 P13 TSX 编译 JS")
}

/// 读取由 TSX 编译的完整 nsh/base 组件夹具（Toast/ToastStack/Select/Editor）。
pub fn fixture_base_ui_js() -> Vec<u8> {
    fs::read(PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("fixtures/base-ui/dist/main.js"))
        .expect("读取 base-ui 组件夹具")
}

/// 读取依赖宿主登记额外 UI 集 p13/extra 的回归夹具。
pub fn fixture_extra_ui_js() -> Vec<u8> {
    fs::read(PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("fixtures/base-ui/extra.js"))
        .expect("读取 extra-ui 夹具")
}

/// 读取语法损坏 JS；用于验证真实磁盘坏包不会静默加载或误报成功。
pub fn fixture_broken_js() -> Vec<u8> {
    fs::read(PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("fixtures/broken.js"))
        .expect("读取损坏 JS 夹具")
}

/// 在内存中构造真实 `.runba` ZIP，内容来自磁盘上的 TSX 编译产物。
pub fn build_fixture_package() -> Vec<u8> {
    build_package_with_manifest_bytes(fixture_plugin_json())
}

/// 用指定清单字节打包同一磁盘入口 JS，供非空上下文健康检查等变体测试复用。
pub fn build_package_with_manifest_bytes(manifest_bytes: Vec<u8>) -> Vec<u8> {
    let mut writer = ZipWriter::new(Cursor::new(Vec::new()));
    let options = SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);
    for (name, bytes) in [
        ("plugin.json", manifest_bytes),
        ("dist/main.js", fixture_main_js()),
        ("README.md", b"# P13 fixture\n".to_vec()),
    ] {
        writer.start_file(name, options).expect("写入 ZIP 条目");
        writer.write_all(&bytes).expect("写入条目内容");
    }
    writer.finish().expect("完成 ZIP").into_inner()
}

/// 隔离测试工作区；只使用系统临时目录，Drop 时清理。
pub struct TestWorkspace {
    workspace: IsolatedWorkspace,
    paths: StoragePaths,
    root: PathBuf,
}

impl TestWorkspace {
    /// 在系统临时目录创建唯一隔离工作区，不读写真实配置或插件数据。
    pub fn new(label: &str) -> Self {
        let workspace = IsolatedWorkspace::create(label).expect("创建隔离工作区");
        let paths = StoragePaths::under_root(StorageEnvironment::Test, workspace.root())
            .expect("构造隔离存储路径");
        let root = workspace.root().to_path_buf();
        Self {
            workspace,
            paths,
            root,
        }
    }

    /// 返回测试环境隔离的 P06 存储路径，供 P11 管理器使用。
    pub fn paths(&self) -> &StoragePaths {
        &self.paths
    }

    /// 返回隔离根目录；仅用于定位临时夹具与断言清理，不当作正式目录。
    pub fn root(&self) -> &Path {
        &self.root
    }
}

impl Drop for TestWorkspace {
    /// 测试结束清理临时目录；清理失败不掩盖测试断言结果。
    fn drop(&mut self) {
        let _ = self.workspace.cleanup();
    }
}

/// 可阻塞的调用闸门，用于构造“后端处理中实例被停止”的迟到回调测试。
#[derive(Default)]
pub struct CallGate {
    entered: Mutex<bool>,
    release: Mutex<bool>,
    entered_cv: Condvar,
    release_cv: Condvar,
}

impl CallGate {
    /// 用共享 Arc 让测试线程与后端服务看到同一个闸门对象。
    pub fn new() -> Arc<Self> {
        Arc::new(Self::default())
    }

    /// 后端通知已进入并在释放前阻塞；超时返回 false 防止测试悬挂。
    pub fn enter_and_wait(&self, timeout: Duration) -> bool {
        let mut entered = self.entered.lock().unwrap_or_else(|p| p.into_inner());
        *entered = true;
        self.entered_cv.notify_all();
        drop(entered);
        let mut release = self.release.lock().unwrap_or_else(|p| p.into_inner());
        let deadline = std::time::Instant::now() + timeout;
        while !*release {
            let remaining = deadline.saturating_duration_since(std::time::Instant::now());
            if remaining.is_zero() {
                return false;
            }
            let (guard, _) = self
                .release_cv
                .wait_timeout(release, remaining)
                .unwrap_or_else(|p| p.into_inner());
            release = guard;
        }
        true
    }

    /// 等待后端确实进入挂起状态；测试主线程轮询。
    pub fn wait_entered(&self, timeout: Duration) -> bool {
        let entered = self.entered.lock().unwrap_or_else(|p| p.into_inner());
        let deadline = std::time::Instant::now() + timeout;
        let mut entered = entered;
        while !*entered {
            let remaining = deadline.saturating_duration_since(std::time::Instant::now());
            if remaining.is_zero() {
                return false;
            }
            let (guard, _) = self
                .entered_cv
                .wait_timeout(entered, remaining)
                .unwrap_or_else(|p| p.into_inner());
            entered = guard;
        }
        true
    }

    /// 放行被挂起的后端调用。
    pub fn release(&self) {
        let mut release = self.release.lock().unwrap_or_else(|p| p.into_inner());
        *release = true;
        self.release_cv.notify_all();
    }
}

/// 受控宿主服务替身：记录剪贴板写入/读取次数，storage 转发到隔离 LocalHostServices。
pub struct RecordingServices {
    local: LocalHostServices,
    pub clipboard_writes: Mutex<Vec<(String, bool)>>,
    pub clipboard_reads: AtomicUsize,
    pub gate: Mutex<Option<Arc<CallGate>>>,
}

impl Default for RecordingServices {
    /// 初始化空记录与隔离 LocalHostServices，确保默认构造也不会触碰系统服务。
    fn default() -> Self {
        Self {
            local: LocalHostServices::new(),
            clipboard_writes: Mutex::new(Vec::new()),
            clipboard_reads: AtomicUsize::new(0),
            gate: Mutex::new(None),
        }
    }
}

impl RecordingServices {
    /// 以共享 Arc 暴露替身，运行时可将其作为 `Arc<dyn HostServices>` 持有。
    pub fn new() -> Arc<Self> {
        Arc::new(Self::default())
    }

    /// 读取剪贴板写入次数；用于证明撤权/旧回调后不会再次到达服务。
    pub fn write_count(&self) -> usize {
        self.clipboard_writes
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .len()
    }

    /// 复制剪贴板写入记录，验证文本与 sensitive 标记原样经宿主传递。
    pub fn writes(&self) -> Vec<(String, bool)> {
        self.clipboard_writes
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clone()
    }
}

impl HostServices for RecordingServices {
    /// 用内存返回值模拟受控读取，不访问真实系统剪贴板。
    fn clipboard_read_text(
        &self,
        _context: &HostServiceContext,
    ) -> HostServiceResult<Option<String>> {
        self.clipboard_reads.fetch_add(1, Ordering::SeqCst);
        Ok(Some("fake-clipboard".to_owned()))
    }

    /// 记录写入并可按闸门挂起，用于验证后端进行中停止实例后结果被丢弃。
    fn clipboard_write_text(
        &self,
        _context: &HostServiceContext,
        text: &str,
        sensitive: bool,
    ) -> HostServiceResult<()> {
        let gate = self.gate.lock().unwrap_or_else(|p| p.into_inner()).clone();
        if let Some(gate) = gate
            && !gate.enter_and_wait(Duration::from_secs(8))
        {
            return Err(HostServiceError::new(
                runba_contracts::ErrorCode::Timeout,
                "测试闸门等待超时",
            ));
        }
        self.clipboard_writes
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .push((text.to_owned(), sensitive));
        Ok(())
    }

    /// 存储读写全部转发到隔离 LocalHostServices，验证真实文件布局但不越出插件目录。
    fn storage_get(
        &self,
        context: &HostServiceContext,
        key: &str,
    ) -> HostServiceResult<Option<String>> {
        self.local.storage_get(context, key)
    }

    /// 转发存储写入；键值校验仍由运行时合同层完成。
    fn storage_set(
        &self,
        context: &HostServiceContext,
        key: &str,
        value: &str,
    ) -> HostServiceResult<()> {
        self.local.storage_set(context, key, value)
    }

    /// 转发存储删除，保持与生产 LocalHostServices 相同的幂等语义。
    fn storage_delete(&self, context: &HostServiceContext, key: &str) -> HostServiceResult<()> {
        self.local.storage_delete(context, key)
    }

    /// 转发前缀列表，测试断言隔离存储键可见性。
    fn storage_list(
        &self,
        context: &HostServiceContext,
        prefix: Option<&str>,
    ) -> HostServiceResult<Vec<String>> {
        self.local.storage_list(context, prefix)
    }

    /// 转发设置读取到独立设置文件，验证 storage/settings 命名空间隔离。
    fn settings_get(
        &self,
        context: &HostServiceContext,
        key: &str,
    ) -> HostServiceResult<Option<String>> {
        self.local.settings_get(context, key)
    }

    /// 转发设置写入，不改写用户真实配置。
    fn settings_set(
        &self,
        context: &HostServiceContext,
        key: &str,
        value: &str,
    ) -> HostServiceResult<()> {
        self.local.settings_set(context, key, value)
    }
}

/// 打开隔离管理器、安装真实夹具包并返回管理器、运行时与 P11 运行时描述符。
pub fn install_fixture(
    workspace: &TestWorkspace,
    services: Arc<dyn HostServices>,
    config: NshRuntimeConfig,
) -> (
    PluginManager,
    NshRuntime,
    RuntimeDescriptor,
    Arc<NshLifecycle>,
) {
    let lifecycle = Arc::new(NshLifecycle::new());
    let manager = PluginManager::open(
        workspace.paths().clone(),
        ManagerConfig::default(),
        lifecycle.clone() as Arc<dyn PluginLifecycle>,
    )
    .expect("打开 P11 管理器");
    let oracle = Arc::new(manager.clone());
    let runtime = NshRuntime::new(oracle, services, config).expect("构造 NSH 运行时");
    lifecycle.attach(runtime.clone());
    let package_path = workspace.root().join("p13-fixture.runba");
    fs::write(&package_path, build_fixture_package()).expect("写入测试包");
    let report = manager
        .preflight(PackageSource::local(&package_path))
        .expect("预检测试包");
    let approval = InstallApproval::all(&report.manifest);
    let receipt = manager
        .confirm_install(&report.preflight_id, &approval)
        .expect("安装测试包");
    assert_eq!(receipt.state, runba_plugin_manager::PluginState::Active);
    let descriptor = manager
        .resolve_plugin_runtime(PLUGIN_ID)
        .expect("解析运行时描述符");
    (manager, runtime, descriptor, lifecycle)
}

/// 生成带可控权限与命令级收窄的单插件描述符，入口仍使用真实磁盘夹具 JS。
pub fn manual_descriptor(
    root: &Path,
    permissions: &[&str],
    effective_granted: &[&str],
    command_permissions: Option<&[&str]>,
) -> RuntimeDescriptor {
    fs::create_dir_all(root.join("dist")).expect("创建插件夹具目录");
    fs::write(root.join("dist/main.js"), fixture_main_js()).expect("写入夹具 JS");
    let mut manifest_value: Value =
        serde_json::from_slice(&fixture_plugin_json()).expect("解析夹具清单 JSON");
    manifest_value["permissions"] = json!(permissions);
    if let Some(command_permissions) = command_permissions {
        manifest_value["commands"][0]["permissions"] = json!(command_permissions);
    }
    let manifest_bytes = serde_json::to_vec(&manifest_value).expect("编码清单");
    let manifest: Manifest = decode_manifest(&manifest_bytes).expect("清单符合 v1");
    let data_dir = root.join("data");
    fs::create_dir_all(&data_dir).expect("创建插件隔离数据目录");
    let declared: Vec<String> = permissions.iter().map(|p| (*p).to_owned()).collect();
    let effective: Vec<String> = effective_granted.iter().map(|p| (*p).to_owned()).collect();
    RuntimeDescriptor {
        plugin_id: PLUGIN_ID.to_owned(),
        plugin_name: manifest.name.clone(),
        version: manifest.version.as_str().to_owned(),
        runtime: runba_contracts::Runtime::Nsh,
        root_dir: root.to_path_buf(),
        entry_path: Some(root.join("dist/main.js")),
        instant_entry_path: None,
        icon_path: None,
        manifest,
        source: SourceInfo {
            kind: SourceKind::Local,
            origin: "p13-fixture.runba".to_owned(),
            official: false,
            publisher_id: None,
            publisher_name: None,
            catalog_sequence: None,
            catalog_digest: None,
            download_sha256: None,
            download_size: None,
        },
        data_dir,
        settings_namespace: format!("plugin-settings:{PLUGIN_ID}"),
        storage_namespace: format!("plugin:{PLUGIN_ID}"),
        authorization: AuthorizationSnapshot {
            plugin_id: PLUGIN_ID.to_owned(),
            plugin_version: "1.0.0".to_owned(),
            declared,
            install_approved: effective.clone(),
            runtime_granted: Vec::new(),
            revoked: Vec::new(),
            effective_granted: effective,
            effective: true,
            epoch: 1,
        },
    }
}

/// 生成合法关联的 v1 HostCall JSON；call_id 使用固定 v4 形状便于断言。
pub fn call_payload(request: &Request, counter: u64, method: &str, args: Value) -> Value {
    json!({
        "schemaVersion": 1,
        "type": "host-call",
        "callId": format!("4c000000-0000-4000-8000-{counter:012x}"),
        "requestId": request.request_id.as_str(),
        "instanceId": request.instance_id.as_str(),
        "generation": request.generation,
        "method": method,
        "args": args,
    })
}

/// 构造带指定调用关联的 v1 HostCall 结构，供计划中直接调用校验 API 的断言。
pub fn decode_call(payload: &Value) -> HostCall {
    runba_contracts::decode_host_call(&serde_json::to_vec(payload).expect("编码调用"))
        .expect("调用信封有效")
}

/// 断言 HostCallResult 为成功并返回结果字段，集中错误输出便于定位。
pub fn assert_result_ok(result: &HostCallResult) -> &BTreeMap<String, Value> {
    assert_eq!(
        result.status,
        HostCallResultStatus::Ok,
        "期望 ok，实际错误：{:?}",
        result.error
    );
    result.result.as_ref().expect("ok 回执必须带 result")
}

/// 断言 HostCallResult 为错误并精确比对封闭错误码，防止只靠文案断言。
pub fn assert_result_error(result: &HostCallResult, expected: runba_contracts::ErrorCode) {
    assert_eq!(
        result.status,
        HostCallResultStatus::Error,
        "期望 error，实际结果：{:?}",
        result.result
    );
    let error = result.error.as_ref().expect("error 回执必须带 error");
    assert_eq!(error.code, expected, "错误码不符：{:?}", error);
}
