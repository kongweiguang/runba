// @author kongweiguang

//! P11 集成测试共用工具：隔离临时工作区、真实 ZIP 打包、签名市场目录与可观测生命周期端口。

#![allow(dead_code)]

use std::collections::BTreeMap;
use std::fs;
use std::io::{Cursor, Write};
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use ed25519_dalek::{Signer, SigningKey};
use runba_infrastructure::{IsolatedWorkspace, StorageEnvironment, StoragePaths};
use runba_market_signature::{KeyEntry, KeyRing, build_trusted_comment, derive_key_id};
use runba_plugin_manager::{
    LifecycleError, ManagerConfig, PluginLifecycle, PluginManager, RuntimeDescriptor, SourceKind,
    StopReason,
};
use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, ZipWriter};

/// 测试工作区：Drop 时清理临时目录；管理器只持有路径，不长期占用文件句柄。
pub struct TestEnv {
    workspace: IsolatedWorkspace,
    paths: StoragePaths,
    root: PathBuf,
    fixtures: PathBuf,
}

impl TestEnv {
    /// 在系统临时目录创建唯一隔离工作区并构造 P06 测试环境路径。
    pub fn new(label: &str) -> Self {
        let workspace = IsolatedWorkspace::create(label).expect("创建隔离工作区");
        let paths = StoragePaths::under_root(StorageEnvironment::Test, workspace.root())
            .expect("构造隔离路径");
        let root = workspace.root().to_path_buf();
        let fixtures = root.join("fixtures");
        fs::create_dir_all(&fixtures).expect("创建夹具目录");
        Self {
            workspace,
            paths,
            root,
            fixtures,
        }
    }

    /// 默认配置：当前平台、宿主 0.1.0、预置六款官方保留 ID。
    pub fn config(&self) -> ManagerConfig {
        ManagerConfig::default()
    }

    /// 使用默认无运行时钩子打开管理器。
    pub fn manager(&self) -> PluginManager {
        PluginManager::open_default(self.paths.clone(), self.config()).expect("打开插件管理器")
    }

    /// 使用指定配置和生命周期端口打开管理器。
    pub fn manager_with(
        &self,
        config: ManagerConfig,
        lifecycle: Arc<dyn PluginLifecycle>,
    ) -> PluginManager {
        PluginManager::open(self.paths.clone(), config, lifecycle).expect("打开插件管理器")
    }

    /// 在隔离夹具目录写入包文件并返回绝对路径。
    pub fn write_package(&self, name: &str, bytes: &[u8]) -> PathBuf {
        let path = self.fixtures.join(name);
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).expect("创建包父目录");
        }
        fs::write(&path, bytes).expect("写入测试包");
        path
    }

    /// 返回隔离工作区根路径；仅用于清理断言，不接触正式目录。
    pub fn root(&self) -> &PathBuf {
        &self.root
    }

    /// 返回标准存储路径组。
    pub fn paths(&self) -> &StoragePaths {
        &self.paths
    }
}

impl Drop for TestEnv {
    /// 测试结束清理临时工作区；清理失败不掩盖测试本身断言。
    fn drop(&mut self) {
        let _ = self.workspace.cleanup();
    }
}

/// 测试用 ZIP 条目；支持普通文件、目录与符号链接模式，用于构造真实压缩包异常样本。
pub enum ZipEntry<'a> {
    File(&'a str, &'a [u8]),
    FileMode(&'a str, &'a [u8], u32),
    Dir(&'a str),
}

/// 用真实 ZIP 写入器生成包字节，默认 Deflate 压缩并保留目录/链接模式。
pub fn build_zip(entries: &[ZipEntry<'_>]) -> Vec<u8> {
    let mut writer = ZipWriter::new(Cursor::new(Vec::new()));
    for entry in entries {
        match entry {
            ZipEntry::File(name, data) => {
                let options =
                    SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);
                writer.start_file(*name, options).expect("写入文件条目");
                writer.write_all(data).expect("写入条目内容");
            }
            ZipEntry::FileMode(name, data, mode) => {
                let options = SimpleFileOptions::default()
                    .compression_method(CompressionMethod::Deflated)
                    .system(zip::System::Unix)
                    .external_attributes(mode << 16);
                writer.start_file(*name, options).expect("写入带模式条目");
                writer.write_all(data).expect("写入条目内容");
            }
            ZipEntry::Dir(name) => {
                let options =
                    SimpleFileOptions::default().compression_method(CompressionMethod::Stored);
                writer.add_directory(*name, options).expect("写入目录条目");
            }
        }
    }
    writer.finish().expect("完成 ZIP").into_inner()
}

/// 原始 ZIP 构造器：用于生成重复条目名、加密标记或不支持压缩方法等写入器拒绝的恶意样本。
pub struct RawZipEntry<'a> {
    pub name: &'a str,
    pub data: &'a [u8],
    pub flags: u16,
    pub method: u16,
}

/// 手工构造最小 ZIP（Stored 条目），只在测试中使用；CRC 由 crc32fast 计算保证合法结构。
pub fn build_raw_zip(entries: &[RawZipEntry<'_>]) -> Vec<u8> {
    let mut output = Vec::new();
    let mut central = Vec::new();
    for entry in entries {
        let offset = output.len() as u32;
        let crc = crc32fast::hash(entry.data);
        let name = entry.name.as_bytes();
        output.extend_from_slice(&0x0403_4b50u32.to_le_bytes());
        output.extend_from_slice(&20u16.to_le_bytes());
        output.extend_from_slice(&entry.flags.to_le_bytes());
        output.extend_from_slice(&entry.method.to_le_bytes());
        output.extend_from_slice(&0u16.to_le_bytes());
        output.extend_from_slice(&0u16.to_le_bytes());
        output.extend_from_slice(&crc.to_le_bytes());
        output.extend_from_slice(&(entry.data.len() as u32).to_le_bytes());
        output.extend_from_slice(&(entry.data.len() as u32).to_le_bytes());
        output.extend_from_slice(&(name.len() as u16).to_le_bytes());
        output.extend_from_slice(&0u16.to_le_bytes());
        output.extend_from_slice(name);
        output.extend_from_slice(entry.data);

        central.extend_from_slice(&0x0201_4b50u32.to_le_bytes());
        central.extend_from_slice(&20u16.to_le_bytes());
        central.extend_from_slice(&20u16.to_le_bytes());
        central.extend_from_slice(&entry.flags.to_le_bytes());
        central.extend_from_slice(&entry.method.to_le_bytes());
        central.extend_from_slice(&0u16.to_le_bytes());
        central.extend_from_slice(&0u16.to_le_bytes());
        central.extend_from_slice(&crc.to_le_bytes());
        central.extend_from_slice(&(entry.data.len() as u32).to_le_bytes());
        central.extend_from_slice(&(entry.data.len() as u32).to_le_bytes());
        central.extend_from_slice(&(name.len() as u16).to_le_bytes());
        central.extend_from_slice(&0u16.to_le_bytes());
        central.extend_from_slice(&0u16.to_le_bytes());
        central.extend_from_slice(&0u16.to_le_bytes());
        central.extend_from_slice(&0u16.to_le_bytes());
        central.extend_from_slice(&0u32.to_le_bytes());
        central.extend_from_slice(&offset.to_le_bytes());
        central.extend_from_slice(name);
    }
    let central_offset = output.len() as u32;
    let central_size = central.len() as u32;
    output.extend_from_slice(&central);
    output.extend_from_slice(&0x0605_4b50u32.to_le_bytes());
    output.extend_from_slice(&0u16.to_le_bytes());
    output.extend_from_slice(&0u16.to_le_bytes());
    output.extend_from_slice(&(entries.len() as u16).to_le_bytes());
    output.extend_from_slice(&(entries.len() as u16).to_le_bytes());
    output.extend_from_slice(&central_size.to_le_bytes());
    output.extend_from_slice(&central_offset.to_le_bytes());
    output.extend_from_slice(&0u16.to_le_bytes());
    output
}

/// 生成合法的 script 插件清单 JSON。
pub fn script_manifest(id: &str, version: &str, permissions: &[&str]) -> Vec<u8> {
    let manifest = serde_json::json!({
        "schemaVersion": 1,
        "id": id,
        "name": "测试脚本插件",
        "version": version,
        "description": "用于 P11 安装事务验证的脚本插件",
        "author": "Runba Test",
        "license": "MIT",
        "apiVersion": 1,
        "minHostVersion": "0.1.0",
        "platforms": ["windows", "macos", "linux"],
        "runtime": "script",
        "entry": "dist/main.js",
        "commands": [
            {
                "id": "run",
                "title": "运行脚本",
                "keywords": ["demo"],
                "accepts": ["text"],
                "mode": "instant",
                "permissions": permissions.iter().take(1).copied().collect::<Vec<_>>()
            }
        ],
        "permissions": permissions
    });
    serde_json::to_vec(&manifest).expect("序列化清单")
}

/// 生成合法的 nsh 清单：包含 view 与 instant 命令及独立入口，可选图标。
pub fn nsh_manifest(id: &str, version: &str, permissions: &[&str]) -> Vec<u8> {
    let manifest = serde_json::json!({
        "schemaVersion": 1,
        "id": id,
        "name": "测试界面插件",
        "version": version,
        "description": "用于 P11 安装事务验证的界面插件",
        "author": "Runba Test",
        "license": "MIT",
        "icon": "icon.png",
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
        "permissions": permissions
    });
    serde_json::to_vec(&manifest).expect("序列化清单")
}

/// 内置六款官方插件之一的真实清单结构样本（来自契约夹具的 calculator 形状）。
pub fn official_calculator_manifest(version: &str) -> Vec<u8> {
    let manifest = serde_json::json!({
        "schemaVersion": 1,
        "id": "runba.calculator",
        "name": "计算稿纸",
        "version": version,
        "description": "四则运算、括号、百分比与常用函数，支持即时结果和计算稿纸界面。",
        "author": "Runba",
        "license": "MIT",
        "icon": "icon.png",
        "apiVersion": 1,
        "minHostVersion": "0.1.0",
        "platforms": ["windows", "macos", "linux"],
        "runtime": "nsh",
        "entry": "dist/view.js",
        "instantEntry": "dist/instant.js",
        "commands": [
            {
                "id": "evaluate",
                "title": "计算表达式",
                "keywords": ["calc"],
                "accepts": ["expression", "number"],
                "mode": "instant",
                "permissions": ["clipboard.write"]
            },
            {
                "id": "worksheet",
                "title": "打开计算稿纸",
                "accepts": ["empty", "text"],
                "mode": "view"
            }
        ],
        "permissions": ["clipboard.write", "storage"]
    });
    serde_json::to_vec(&manifest).expect("序列化清单")
}

/// 小型合法 PNG 头部字节，用于满足图标存在性检查（不参与解码）。
pub const PNG_BYTES: &[u8] = &[0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a, 0, 0, 0, 0];

/// 组装一个最小可安装 script 包（实时 ZIP）。
pub fn script_package(id: &str, version: &str, permissions: &[&str]) -> Vec<u8> {
    let manifest = script_manifest(id, version, permissions);
    let script = format!("export const version = '{}';\n", version);
    build_zip(&[
        ZipEntry::File("plugin.json", &manifest),
        ZipEntry::File("dist/main.js", script.as_bytes()),
        ZipEntry::File("README.md", b"# Demo\n"),
    ])
}

/// 组装一个最小可安装 nsh 包（含独立 entry/instantEntry 与图标）。
pub fn nsh_package(id: &str, version: &str, permissions: &[&str]) -> Vec<u8> {
    let manifest = nsh_manifest(id, version, permissions);
    let view = format!("export const view = '{}';\n", version);
    let instant = format!("export const instant = '{}';\n", version);
    build_zip(&[
        ZipEntry::File("plugin.json", &manifest),
        ZipEntry::File("dist/view.js", view.as_bytes()),
        ZipEntry::File("dist/instant.js", instant.as_bytes()),
        ZipEntry::File("icon.png", PNG_BYTES),
        ZipEntry::File("assets/data.txt", b"asset"),
        ZipEntry::File("locales/zh.json", b"{\"title\":\"test\"}"),
    ])
}

/// 组装官方 calculator 形状的真实 ZIP 包。
pub fn official_calculator_package(version: &str) -> Vec<u8> {
    let manifest = official_calculator_manifest(version);
    build_zip(&[
        ZipEntry::File("plugin.json", &manifest),
        ZipEntry::File("dist/view.js", b"export const view = 'runba.calculator';\n"),
        ZipEntry::File(
            "dist/instant.js",
            b"export const instant = 'runba.calculator';\n",
        ),
        ZipEntry::File("icon.png", PNG_BYTES),
    ])
}

/// 可观测的测试生命周期端口：记录停止与健康检查调用，可配置失败与数据篡改。
#[derive(Default)]
pub struct FakeLifecycle {
    pub stops: Mutex<Vec<(String, StopReason)>>,
    pub health_calls: Mutex<Vec<(String, String)>>,
    pub health_epochs: Mutex<Vec<(String, String, u64)>>,
    pub held_lock: Mutex<Option<std::fs::File>>,
    pub lock_on_fail: Mutex<Option<(String, String)>>,
    pub commands_changed: AtomicUsize,
    pub fail_stop: Mutex<Option<String>>,
    pub fail_stop_only: Mutex<Option<StopReason>>,
    pub fail_health: Mutex<BTreeMap<String, String>>,
    pub mutate_before_failing: Mutex<Option<(String, String, String)>>,
}

impl FakeLifecycle {
    /// 配置下一次及以后 stop_instance 失败的消息。
    pub fn set_fail_stop(&self, message: Option<&str>) {
        *self.fail_stop.lock().expect("锁正常") = message.map(str::to_owned);
        *self.fail_stop_only.lock().expect("锁正常") = None;
    }

    /// 仅在指定停止原因时失败，用于验证健康失败后停止新实例失败但旧实例可正常停止。
    pub fn set_fail_stop_for_reason(&self, message: Option<&str>, reason: StopReason) {
        *self.fail_stop.lock().expect("锁正常") = message.map(str::to_owned);
        *self.fail_stop_only.lock().expect("锁正常") = Some(reason);
    }

    /// 配置指定版本的运行时健康检查失败消息。
    pub fn set_fail_health(&self, version: &str, message: Option<&str>) {
        let mut guard = self.fail_health.lock().expect("锁正常");
        match message {
            Some(message) => {
                guard.insert(version.to_owned(), message.to_owned());
            }
            None => {
                guard.remove(version);
            }
        }
    }

    /// 配置健康检查在失败前向激活数据目录写入指定文件，模拟新版本迁移改动了数据。
    pub fn set_mutate_before_failing(&self, value: Option<(&str, &str, &str)>) {
        *self.mutate_before_failing.lock().expect("锁正常") =
            value.map(|(version, file, content)| {
                (version.to_owned(), file.to_owned(), content.to_owned())
            });
    }

    /// 返回已记录的停止调用副本。
    pub fn stop_calls(&self) -> Vec<(String, StopReason)> {
        self.stops.lock().expect("锁正常").clone()
    }

    /// 返回已记录的健康检查调用副本。
    pub fn health_call_versions(&self) -> Vec<(String, String)> {
        self.health_calls.lock().expect("锁正常").clone()
    }

    /// 返回已记录健康检查调用及描述符授权代次。
    pub fn health_epoch_calls(&self) -> Vec<(String, String, u64)> {
        self.health_epochs.lock().expect("锁正常").clone()
    }

    /// 配置在指定版本健康钩子中打开独占文件句柄（Windows 上用于模拟占用数据目录）。
    pub fn set_lock_on_fail(&self, value: Option<(&str, &str)>) {
        *self.lock_on_fail.lock().expect("锁正常") =
            value.map(|(version, file)| (version.to_owned(), file.to_owned()));
    }

    /// 释放健康钩子持有的独占文件句柄，供重启恢复前模拟用户关闭占用。
    pub fn release_held_lock(&self) {
        *self.held_lock.lock().expect("锁正常") = None;
    }
}

/// 打开独占文件句柄；Windows 使用 share_mode(0) 使目录清理真实失败，其他平台尽力保持打开。
#[cfg(windows)]
fn open_exclusive_lock(path: &std::path::Path) -> std::fs::File {
    use std::os::windows::fs::OpenOptionsExt as _;
    std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .share_mode(0)
        .open(path)
        .expect("打开独占测试句柄")
}

/// 非 Windows 平台打开普通只读句柄，仅用于保持文件存在；占用失败断言在 Windows 上运行。
#[cfg(not(windows))]
fn open_exclusive_lock(path: &std::path::Path) -> std::fs::File {
    std::fs::OpenOptions::new()
        .read(true)
        .open(path)
        .expect("打开测试句柄")
}

impl PluginLifecycle for FakeLifecycle {
    /// 记录停止原因；配置失败时返回错误但不修改插件数据，便于验证注册表保持原状。
    fn stop_instance(&self, plugin_id: &str, reason: StopReason) -> Result<(), LifecycleError> {
        self.stops
            .lock()
            .expect("锁正常")
            .push((plugin_id.to_owned(), reason));
        if let Some(message) = self.fail_stop.lock().expect("锁正常").clone() {
            let only = *self.fail_stop_only.lock().expect("锁正常");
            if only.is_none_or(|expected| expected == reason) {
                return Err(LifecycleError::new(message));
            }
        }
        Ok(())
    }

    /// 记录健康检查；按配置先模拟迁移写入、打开独占文件句柄再返回失败或直接成功。
    fn check_health(&self, activation: &RuntimeDescriptor) -> Result<(), LifecycleError> {
        self.health_calls
            .lock()
            .expect("锁正常")
            .push((activation.plugin_id.clone(), activation.version.clone()));
        self.health_epochs.lock().expect("锁正常").push((
            activation.plugin_id.clone(),
            activation.version.clone(),
            activation.authorization.epoch,
        ));
        if let Some((version, file, content)) =
            self.mutate_before_failing.lock().expect("锁正常").clone()
            && version == activation.version
        {
            fs::create_dir_all(&activation.data_dir).expect("创建模拟数据目录");
            fs::write(activation.data_dir.join(file), content).expect("写入模拟迁移数据");
        }
        if let Some((version, file)) = self.lock_on_fail.lock().expect("锁正常").clone()
            && version == activation.version
        {
            fs::create_dir_all(&activation.data_dir).expect("创建模拟数据目录");
            let path = activation.data_dir.join(file);
            fs::write(&path, b"locked").expect("写入锁定占位文件");
            let file_handle = open_exclusive_lock(&path);
            *self.held_lock.lock().expect("锁正常") = Some(file_handle);
        }
        if let Some(message) = self
            .fail_health
            .lock()
            .expect("锁正常")
            .get(&activation.version)
        {
            return Err(LifecycleError::new(message.clone()));
        }
        Ok(())
    }

    /// 统计命令集合变化通知次数；测试断言提交/禁用/卸载确实重新注册命令。
    fn commands_changed(&self, _commands: &[runba_plugin_manager::RegisteredCommand]) {
        self.commands_changed.fetch_add(1, Ordering::SeqCst);
    }
}

/// 测试用签名市场：固定种子生成真实 Ed25519 密钥与 minisign 兼容签名目录。
pub struct TestMarket {
    pub seed: [u8; 32],
    pub key_ring: KeyRing,
}

impl TestMarket {
    /// 用固定 32 字节种子构造密钥环；种子仅用于测试，不出现在生产路径。
    pub fn new(seed_byte: u8) -> Self {
        let seed = [seed_byte; 32];
        let signing = SigningKey::from_bytes(&seed);
        let public_bytes = signing.verifying_key().to_bytes();
        let key_id = derive_key_id(&public_bytes);
        let mut blob = Vec::new();
        blob.extend_from_slice(b"Ed");
        blob.extend_from_slice(&key_id);
        blob.extend_from_slice(&public_bytes);
        let public_text = format!(
            "untrusted comment: runba test key\n{}\n",
            STANDARD.encode(blob)
        );
        let key_ring = KeyRing::new(vec![KeyEntry::active(&public_text).expect("测试公钥合法")])
            .expect("测试密钥环非空");
        Self { seed, key_ring }
    }

    /// 对原始目录字节生成四行 minisign 兼容签名文本，序号写入受全局签名保护的注释。
    pub fn sign_catalog(&self, catalog_bytes: &[u8], sequence: u64) -> String {
        let signing = SigningKey::from_bytes(&self.seed);
        let public_bytes = signing.verifying_key().to_bytes();
        let key_id = derive_key_id(&public_bytes);
        let signature = signing.sign(catalog_bytes);
        let signature_bytes = signature.to_bytes();
        let mut blob = Vec::new();
        blob.extend_from_slice(b"Ed");
        blob.extend_from_slice(&key_id);
        blob.extend_from_slice(&signature_bytes);
        let trusted_comment = build_trusted_comment(sequence).expect("测试序号合法");
        let mut global_message = Vec::new();
        global_message.extend_from_slice(&signature_bytes);
        global_message.extend_from_slice(trusted_comment.as_bytes());
        let global_signature = signing.sign(&global_message).to_bytes();
        format!(
            "untrusted comment: runba test signature\n{}\ntrusted comment: {}\n{}\n",
            STANDARD.encode(blob),
            trusted_comment,
            STANDARD.encode(global_signature)
        )
    }
}

/// 构造单版本/多版本合法目录 JSON 字节；所有 URL 使用契约允许的 HTTPS 形状。
pub fn catalog_json(sequence: u64, plugins: Vec<serde_json::Value>) -> Vec<u8> {
    let catalog = serde_json::json!({
        "schemaVersion": 1,
        "sequence": sequence,
        "plugins": plugins
    });
    serde_json::to_vec(&catalog).expect("序列化目录")
}

/// 构造目录插件条目：versions 需按语义版本降序传入。
pub fn catalog_plugin(
    id: &str,
    publisher_id: &str,
    publisher_name: &str,
    versions: Vec<serde_json::Value>,
) -> serde_json::Value {
    serde_json::json!({
        "id": id,
        "name": "测试目录插件",
        "summary": "用于 P11 市场来源绑定测试",
        "publisher": { "id": publisher_id, "name": publisher_name },
        "categories": ["utilities"],
        "icon": "https://cdn.example.com/icons/test.png",
        "versions": versions
    })
}

/// 构造目录版本条目；参数来自真实包清单与摘要，可逐项替换制造不一致样本。
pub fn catalog_version(
    version: &str,
    runtime: &str,
    permissions: &[&str],
    sha256: &str,
    size: usize,
    yanked: bool,
) -> serde_json::Value {
    let permissions: Vec<&str> = permissions.to_vec();
    let mut value = serde_json::json!({
        "version": version,
        "apiVersion": 1,
        "minHostVersion": "0.1.0",
        "platforms": ["windows", "macos", "linux"],
        "runtime": runtime,
        "download": {
            "url": format!("https://cdn.example.com/packages/{version}.runba"),
            "size": size,
            "sha256": sha256
        },
        "permissions": permissions,
        "publishedAt": "2026-01-01T00:00:00Z"
    });
    if yanked {
        value["yanked"] = serde_json::Value::Bool(true);
    }
    value
}

/// 汇总包的 SHA-256 十六进制，供目录摘要字段使用。
pub fn sha256_bytes(bytes: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    let digest: [u8; 32] = Sha256::digest(bytes).into();
    digest.iter().map(|byte| format!("{byte:02x}")).collect()
}

/// 断言错误类别并返回错误，方便后续检查字段。
pub fn assert_kind<T: std::fmt::Debug>(
    result: Result<T, runba_plugin_manager::ManagerError>,
    expected: runba_plugin_manager::ManagerErrorKind,
) -> runba_plugin_manager::ManagerError {
    match result {
        Ok(value) => panic!("期望错误 {expected}，实际成功：{value:?}"),
        Err(error) => {
            assert_eq!(error.kind(), expected, "{error}");
            error
        }
    }
}

/// 判断字符串是否包含指定子串的简易断言辅助。
pub fn source_kind_of(path: &std::path::Path) -> SourceKind {
    let _ = path;
    SourceKind::Local
}
