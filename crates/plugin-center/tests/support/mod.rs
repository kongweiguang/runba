// @author kongweiguang

//! P16 测试与验收共用夹具：隔离工作区、真实 ZIP 包、测试密钥与本地临时 HTTPS 站点。
//!
//! 所有密钥、证书和站点都只存在于本 crate 的隔离临时目录/测试夹具中，不读取正式数据、
//! 不连接外网、不修改系统 hosts 或系统证书。`TestTransport` 把逻辑市场域名映射到本地
//! 回环端口，并用测试 CA 校验证书，从而既满足目录契约的 HTTPS 公网域名规则，又能用真实
//! TLS 与真实签名目录跑通完整链路。

#![allow(dead_code)]
// rustls 环形提供者在测试桩中标注了后量子算法弃用提醒；测试夹具只验证本地证书链，
// 不提供网络服务，保留稳定版本以与生产依赖树一致。
#![allow(deprecated)]

use std::collections::BTreeMap;
use std::fs;
use std::io::{Cursor, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::Duration;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use ed25519_dalek::{Signer, SigningKey};
use runba_application::CancelToken;
use runba_infrastructure::{IsolatedWorkspace, StorageEnvironment, StoragePaths};
use runba_market_signature::{KeyEntry, KeyRing, build_trusted_comment, derive_key_id};
use runba_plugin_center::{
    FetchError, FetchErrorKind, FetchOptions, MarketConfig, MarketTransport, PluginCenterBackend,
};
use runba_plugin_manager::{
    LifecycleError, ManagerConfig, PluginLifecycle, RuntimeDescriptor, StopReason,
};
use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer, ServerName};
use rustls::{
    ClientConfig, ClientConnection, RootCertStore, ServerConfig, ServerConnection, StreamOwned,
};
use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, ZipWriter};

/// 测试站点使用的逻辑市场域名（满足契约公网域名规则，不实际访问公网）。
pub const MARKET_HOST: &str = "market.runba.test";
/// 测试站点使用的逻辑下载域名。
pub const CDN_HOST: &str = "cdn.runba.test";
/// 测试站点根地址（保持无显式端口，与目录契约一致）。
pub const MARKET_BASE_URL: &str = "https://market.runba.test";
/// 测试 CA 证书（DER），仅用于校验本地临时站点。
pub const TEST_CA_DER: &[u8] = include_bytes!("../fixtures/local-test-ca.der");
/// 测试服务端叶证书（DER）。
pub const TEST_CERT_DER: &[u8] = include_bytes!("../fixtures/local-test-cert.der");
/// 测试服务端私钥（PKCS#8 DER），仅用于本地回环测试。
pub const TEST_KEY_DER: &[u8] = include_bytes!("../fixtures/local-test-key.der");

/// 测试生命周期端口：记录停止与健康检查并可按版本注入健康失败。
#[derive(Default)]
pub struct FakeLifecycle {
    pub stops: Mutex<Vec<(String, StopReason)>>,
    pub health_calls: Mutex<Vec<(String, String)>>,
    pub fail_health: Mutex<BTreeMap<String, String>>,
    pub commands_changed: AtomicU64,
}

impl FakeLifecycle {
    /// 配置指定版本健康检查失败原因；用于验证 P11 回滚旧版本与数据。
    pub fn set_fail_health(&self, version: &str, message: Option<&str>) {
        let mut guard = self.fail_health.lock().unwrap_or_else(|p| p.into_inner());
        match message {
            Some(message) => {
                guard.insert(version.to_owned(), message.to_owned());
            }
            None => {
                guard.remove(version);
            }
        }
    }

    /// 返回记录到的健康检查调用副本，供测试断言确实走真实激活检查。
    pub fn health_versions(&self) -> Vec<(String, String)> {
        self.health_calls
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clone()
    }

    /// 返回记录到的停止调用副本。
    pub fn stop_calls(&self) -> Vec<(String, StopReason)> {
        self.stops.lock().unwrap_or_else(|p| p.into_inner()).clone()
    }
}

impl PluginLifecycle for FakeLifecycle {
    /// 记录停止原因并返回成功；真实运行时由 desktop/P13 接线替换该端口。
    fn stop_instance(&self, plugin_id: &str, reason: StopReason) -> Result<(), LifecycleError> {
        self.stops
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .push((plugin_id.to_owned(), reason));
        Ok(())
    }

    /// 记录健康检查并按配置的版本失败原因决定是否让 P11 触发回滚/失败保留。
    fn check_health(&self, activation: &RuntimeDescriptor) -> Result<(), LifecycleError> {
        self.health_calls
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .push((activation.plugin_id.clone(), activation.version.clone()));
        if let Some(message) = self
            .fail_health
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .get(&activation.version)
        {
            return Err(LifecycleError::new(message.clone()));
        }
        Ok(())
    }

    /// 统计命令变化通知，确保安装/启停确实触发搜索索引刷新端口。
    fn commands_changed(&self, _commands: &[runba_plugin_manager::RegisteredCommand]) {
        self.commands_changed.fetch_add(1, Ordering::SeqCst);
    }
}

/// 隔离测试环境：临时工作区、P06 测试存储路径、夹具目录与缓存目录。
pub struct TestEnv {
    workspace: IsolatedWorkspace,
    paths: StoragePaths,
    root: PathBuf,
    fixtures: PathBuf,
    cache_dir: PathBuf,
}

impl TestEnv {
    /// 创建独立临时工作区，结束后由 Drop 清理，不接触正式目录。
    pub fn new(label: &str) -> Self {
        let workspace = IsolatedWorkspace::create(label).expect("创建隔离工作区");
        let paths = StoragePaths::under_root(StorageEnvironment::Test, workspace.root())
            .expect("构造隔离存储路径");
        let root = workspace.root().to_path_buf();
        let fixtures = root.join("fixtures");
        let cache_dir = root.join("cache").join("plugin-center");
        fs::create_dir_all(&fixtures).expect("创建夹具目录");
        Self {
            workspace,
            paths,
            root,
            fixtures,
            cache_dir,
        }
    }

    /// 隔离缓存目录，交给 MarketConfig 使用。
    pub fn cache_dir(&self) -> PathBuf {
        self.cache_dir.clone()
    }

    /// 隔离工作区根目录，供测试在其中组装临时市场快照，不接触真实目录。
    pub fn root_dir(&self) -> PathBuf {
        self.root.clone()
    }

    /// 存储路径组，供 P11 管理器打开隔离插件根目录。
    pub fn paths(&self) -> StoragePaths {
        self.paths.clone()
    }

    /// 在夹具目录写入包/文件并返回路径。
    pub fn write_fixture(&self, name: &str, bytes: &[u8]) -> PathBuf {
        let path = self.fixtures.join(name);
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).expect("创建夹具父目录");
        }
        fs::write(&path, bytes).expect("写入夹具文件");
        path
    }

    /// 用测试站点传输、密钥环与生命周期端口打开插件中心后台。
    pub fn backend(
        &self,
        transport: Arc<TestTransport>,
        keyring: KeyRing,
        lifecycle: Arc<FakeLifecycle>,
    ) -> PluginCenterBackend {
        let transport: Arc<dyn MarketTransport> = transport;
        let market =
            MarketConfig::configured(self.cache_dir.clone(), MARKET_BASE_URL, keyring, transport);
        PluginCenterBackend::open(
            self.paths.clone(),
            ManagerConfig::default(),
            lifecycle,
            market,
        )
        .expect("打开插件中心后台")
    }

    /// 用正式未配置市场构造后台，仅用于验证本地导入仍可用。
    pub fn unconfigured_backend(&self, lifecycle: Arc<FakeLifecycle>) -> PluginCenterBackend {
        let market = MarketConfig::production(self.cache_dir.clone());
        PluginCenterBackend::open(
            self.paths.clone(),
            ManagerConfig::default(),
            lifecycle,
            market,
        )
        .expect("打开未配置市场后台")
    }

    /// 已写入夹具的包路径（用于本地导入）。
    pub fn package_path(&self, name: &str) -> PathBuf {
        self.fixtures.join(name)
    }

    /// 当前下载目录，用于断言取消/失败后临时包已清理。
    pub fn downloads_dir(&self) -> PathBuf {
        self.cache_dir.join("downloads")
    }
}

impl Drop for TestEnv {
    /// 清理临时工作区，忽略清理失败以免掩盖测试断言。
    fn drop(&mut self) {
        let _ = self.workspace.cleanup();
    }
}

/// 测试用签名市场：固定测试种子生成 Ed25519 密钥环与四行签名。
pub struct TestMarket {
    seed: [u8; 32],
    public_key_text: String,
    pub key_ring: KeyRing,
}

impl TestMarket {
    /// 用固定测试种子构造密钥环；种子仅存在于测试进程，不写入生产配置。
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
        Self {
            seed,
            public_key_text: public_text,
            key_ring,
        }
    }

    /// 返回测试公钥文本；隔离快照测试用它填写临时根的 `public-key.txt`。
    pub fn public_key_text(&self) -> &str {
        &self.public_key_text
    }

    /// 对原始目录字节生成四行 minisign 兼容签名，序号写入受全局签名保护的注释。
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

/// ZIP 写入条目类型：普通文件或目录。
pub enum ZipEntry<'a> {
    File(&'a str, &'a [u8]),
    Dir(&'a str),
}

/// 用真实 ZIP 写入器生成 Deflate 包，保证 P11 解包与摘要校验走真实路径。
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
            ZipEntry::Dir(name) => {
                let options =
                    SimpleFileOptions::default().compression_method(CompressionMethod::Stored);
                writer.add_directory(*name, options).expect("写入目录条目");
            }
        }
    }
    writer.finish().expect("完成 ZIP").into_inner()
}

/// 最小 PNG 头字节；P11 只要求图标文件存在且是合法包布局，真实界面使用内嵌图标。
pub const PNG_BYTES: &[u8] = &[0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a, 0, 0, 0, 0];

/// 构造真实 NSH 清单 JSON：声明 icon、view 入口、权限与平台，跨三端可安装。
pub fn nsh_manifest(
    id: &str,
    name: &str,
    version: &str,
    description: &str,
    author: &str,
    permissions: &[&str],
) -> Vec<u8> {
    let manifest = serde_json::json!({
        "schemaVersion": 1,
        "id": id,
        "name": name,
        "version": version,
        "description": description,
        "author": author,
        "license": "MIT",
        "icon": "icon.png",
        "apiVersion": 1,
        "minHostVersion": "0.1.0",
        "platforms": ["windows", "macos", "linux"],
        "runtime": "nsh",
        "entry": "dist/view.js",
        "commands": [
            {
                "id": "open",
                "title": "打开插件",
                "accepts": ["empty", "text"],
                "mode": "view"
            }
        ],
        "permissions": permissions
    });
    serde_json::to_vec(&manifest).expect("序列化清单")
}

/// 组装可安装的真实 NSH `.runba` 包；可选附加资产用于慢速下载/取消用例。
pub fn nsh_package(
    id: &str,
    name: &str,
    version: &str,
    description: &str,
    author: &str,
    permissions: &[&str],
    asset: Option<(&str, &[u8])>,
) -> Vec<u8> {
    let manifest = nsh_manifest(id, name, version, description, author, permissions);
    let script = format!(
        "export const plugin = {{ id: '{}', version: '{}' }};\n",
        id, version
    );
    let mut entries: Vec<ZipEntry<'_>> = vec![
        ZipEntry::File("plugin.json", &manifest),
        ZipEntry::File("dist/view.js", script.as_bytes()),
        ZipEntry::File("icon.png", PNG_BYTES),
        ZipEntry::File("README.md", b"# Runba Test Plugin\n"),
    ];
    if let Some((asset_name, data)) = asset {
        entries.push(ZipEntry::File(asset_name, data));
    }
    build_zip(&entries)
}

/// 计算包字节 SHA-256 十六进制，用于构造可信目录摘要。
pub fn sha256_bytes(bytes: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    let digest: [u8; 32] = Sha256::digest(bytes).into();
    digest.iter().map(|byte| format!("{byte:02x}")).collect()
}

/// 构造合法目录 JSON 字节；调用方负责插件按 ID 升序与版本降序。
pub fn catalog_json(sequence: u64, plugins: Vec<serde_json::Value>) -> Vec<u8> {
    let catalog = serde_json::json!({
        "schemaVersion": 1,
        "sequence": sequence,
        "plugins": plugins
    });
    serde_json::to_vec(&catalog).expect("序列化目录")
}

/// 构造目录插件条目；分类列表按契约要求升序传入。
pub fn catalog_plugin(
    id: &str,
    name: &str,
    summary: &str,
    publisher_id: &str,
    publisher_name: &str,
    categories: &[&str],
    versions: Vec<serde_json::Value>,
) -> serde_json::Value {
    serde_json::json!({
        "id": id,
        "name": name,
        "summary": summary,
        "publisher": { "id": publisher_id, "name": publisher_name },
        "categories": categories,
        "icon": format!("https://{CDN_HOST}/icons/{id}.png"),
        "versions": versions
    })
}

/// 构造目录版本条目；下载 URL 使用无端口逻辑 CDN 域名，由本地测试传输映射到回环站点。
pub fn catalog_version(
    version: &str,
    permissions: &[&str],
    sha256: &str,
    size: usize,
    yanked: bool,
) -> serde_json::Value {
    let mut value = serde_json::json!({
        "version": version,
        "apiVersion": 1,
        "minHostVersion": "0.1.0",
        "platforms": ["windows", "macos", "linux"],
        "runtime": "nsh",
        "download": {
            "url": format!("https://{CDN_HOST}/packages/{version}-{sha256}.runba"),
            "size": size,
            "sha256": sha256
        },
        "permissions": permissions,
        "publishedAt": "2026-12-10T00:00:00Z"
    });
    if yanked {
        value["yanked"] = serde_json::Value::Bool(true);
    }
    value
}

/// 本地临时 HTTPS 站点响应内容。
#[derive(Clone)]
pub struct SiteAsset {
    pub status: u16,
    pub content_type: String,
    pub body: Vec<u8>,
}

/// 本地临时 HTTPS 站点：真实 TLS 回环服务器，按路径提供目录、签名与包文件。
pub struct LocalSite {
    port: u16,
    assets: Arc<Mutex<BTreeMap<String, SiteAsset>>>,
    stop: Arc<AtomicBool>,
    join: Option<JoinHandle<()>>,
}

impl LocalSite {
    /// 绑定 127.0.0.1 随机端口并启动测试 TLS 服务线程；不占用真实桌面或系统服务。
    pub fn start() -> Self {
        let cert = CertificateDer::from(TEST_CERT_DER.to_vec());
        let key = PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(TEST_KEY_DER.to_vec()));
        let provider = Arc::new(rustls::crypto::ring::default_provider());
        let config = ServerConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .expect("TLS 版本")
            .with_no_client_auth()
            .with_single_cert(vec![cert], key)
            .expect("测试证书与私钥匹配");
        let config = Arc::new(config);
        let listener = TcpListener::bind(("127.0.0.1", 0)).expect("绑定本地测试端口");
        let port = listener.local_addr().expect("读取本地端口").port();
        listener
            .set_nonblocking(true)
            .expect("设置监听非阻塞用于退出唤醒");
        let assets = Arc::new(Mutex::new(BTreeMap::new()));
        let stop = Arc::new(AtomicBool::new(false));
        let assets_thread = assets.clone();
        let stop_thread = stop.clone();
        let join = std::thread::spawn(move || {
            while !stop_thread.load(Ordering::SeqCst) {
                match listener.accept() {
                    Ok((stream, _)) => {
                        let _ = stream.set_nonblocking(false);
                        let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
                        let _ = stream.set_write_timeout(Some(Duration::from_secs(5)));
                        handle_tls_connection(stream, config.clone(), assets_thread.clone());
                    }
                    Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                        std::thread::sleep(Duration::from_millis(5));
                    }
                    Err(_) => break,
                }
            }
        });
        Self {
            port,
            assets,
            stop,
            join: Some(join),
        }
    }

    /// 实际回环端口，仅测试传输使用；目录 URL 仍保持无显式端口的逻辑域名。
    pub fn port(&self) -> u16 {
        self.port
    }

    /// 写入或替换站点路径响应。
    pub fn set_asset(&self, path: &str, status: u16, content_type: &str, body: Vec<u8>) {
        self.assets
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .insert(
                path.to_owned(),
                SiteAsset {
                    status,
                    content_type: content_type.to_owned(),
                    body,
                },
            );
    }

    /// 发布签名目录到固定入口 `catalog.json` 与 `catalog.json.minisig`。
    pub fn publish_catalog(&self, market: &TestMarket, sequence: u64, catalog: &[u8]) -> String {
        let signature = market.sign_catalog(catalog, sequence);
        self.set_asset("/catalog.json", 200, "application/json", catalog.to_vec());
        self.set_asset(
            "/catalog.json.minisig",
            200,
            "text/plain; charset=utf-8",
            signature.as_bytes().to_vec(),
        );
        signature
    }

    /// 发布包文件到 `/packages/<path>`；返回可放入目录的路径。
    pub fn put_package(&self, path: &str, bytes: &[u8]) {
        self.set_asset(path, 200, "application/octet-stream", bytes.to_vec());
    }
}

impl Drop for LocalSite {
    /// 设置停止标记并连接自身唤醒 accept，再等待服务线程退出。
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        let _ = TcpStream::connect(("127.0.0.1", self.port));
        if let Some(join) = self.join.take() {
            let _ = join.join();
        }
    }
}

/// 单连接 TLS 处理：读取 HTTP 请求行、按路径查响应并以 Content-Length 返回。
fn handle_tls_connection(
    stream: TcpStream,
    config: Arc<ServerConfig>,
    assets: Arc<Mutex<BTreeMap<String, SiteAsset>>>,
) {
    let Ok(connection) = ServerConnection::new(config) else {
        return;
    };
    let mut tls = StreamOwned::new(connection, stream);
    let mut request = Vec::new();
    let mut buffer = [0u8; 1024];
    loop {
        match tls.read(&mut buffer) {
            Ok(0) => return,
            Ok(read) => {
                request.extend_from_slice(&buffer[..read]);
                if request.windows(4).any(|window| window == b"\r\n\r\n") || request.len() > 8192 {
                    break;
                }
            }
            Err(_) => return,
        }
    }
    let request_text = String::from_utf8_lossy(&request);
    let path = request_text
        .lines()
        .next()
        .and_then(|line| line.split_whitespace().nth(1))
        .unwrap_or("/")
        .split('?')
        .next()
        .unwrap_or("/")
        .to_owned();
    let asset = assets
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .get(&path)
        .cloned();
    let (status, content_type, body) = match asset {
        Some(asset) => (asset.status, asset.content_type, asset.body),
        None => (
            404,
            "text/plain".to_owned(),
            format!("missing asset {path}").into_bytes(),
        ),
    };
    let reason = match status {
        200 => "OK",
        404 => "Not Found",
        503 => "Service Unavailable",
        _ => "Status",
    };
    let header = format!(
        "HTTP/1.1 {status} {reason}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    );
    let _ = tls.write_all(header.as_bytes());
    let _ = tls.write_all(&body);
    let _ = tls.flush();
}

/// 测试传输：把逻辑市场域名路由到本地回环 HTTPS 站点，支持在线/断网与分块限速。
pub struct TestTransport {
    port: u16,
    online: AtomicBool,
    chunk_delay_ms: AtomicU64,
}

impl TestTransport {
    /// 指向给定本地回环端口的传输；默认在线、不限速。
    pub fn new(port: u16) -> Self {
        Self {
            port,
            online: AtomicBool::new(true),
            chunk_delay_ms: AtomicU64::new(0),
        }
    }

    /// 切换模拟断网；关闭时直接返回网络错误而不发起连接，用于离线缓存与重试用例。
    pub fn set_online(&self, online: bool) {
        self.online.store(online, Ordering::SeqCst);
    }

    /// 设置每块读取后的延迟毫秒数，用于稳定观察下载进度与中途取消。
    pub fn set_chunk_delay_ms(&self, delay_ms: u64) {
        self.chunk_delay_ms.store(delay_ms, Ordering::SeqCst);
    }
}

impl MarketTransport for TestTransport {
    /// 与生产 HTTPS 相同的按块读取/取消/上限语义，但把连接指向隔离回环站点。
    fn fetch(
        &self,
        options: FetchOptions<'_>,
        sink: &mut dyn FnMut(&[u8]) -> Result<(), FetchError>,
    ) -> Result<(), FetchError> {
        if options.cancel.is_cancelled() {
            return Err(FetchError::new(
                FetchErrorKind::Cancelled,
                "请求已取消，未访问网络",
            ));
        }
        if !self.online.load(Ordering::SeqCst) {
            return Err(FetchError::new(
                FetchErrorKind::Network,
                "模拟断网：无法连接市场",
            ));
        }
        let url = url::Url::parse(options.url).map_err(|error| {
            FetchError::new(FetchErrorKind::InvalidUrl, format!("测试地址无效：{error}"))
        })?;
        let host = url
            .host_str()
            .ok_or_else(|| FetchError::new(FetchErrorKind::InvalidUrl, "测试地址缺少主机"))?
            .to_owned();
        let path = match url.query() {
            Some(query) => format!("{}?{query}", url.path()),
            None => url.path().to_owned(),
        };
        let tcp = TcpStream::connect(("127.0.0.1", self.port)).map_err(|error| {
            FetchError::new(
                FetchErrorKind::Network,
                format!("无法连接本地测试站点：{error}"),
            )
        })?;
        let _ = tcp.set_read_timeout(Some(Duration::from_secs(10)));
        let _ = tcp.set_write_timeout(Some(Duration::from_secs(10)));
        let mut roots = RootCertStore::empty();
        let ca = CertificateDer::from(TEST_CA_DER.to_vec());
        roots.add(ca).map_err(|error| {
            FetchError::new(FetchErrorKind::Network, format!("测试根证书无效：{error}"))
        })?;
        let provider = Arc::new(rustls::crypto::ring::default_provider());
        let config = ClientConfig::builder_with_provider(provider.clone())
            .with_safe_default_protocol_versions()
            .map_err(|error| FetchError::new(FetchErrorKind::Network, error.to_string()))?
            .with_root_certificates(roots)
            .with_no_client_auth();
        let server_name = ServerName::try_from(host.clone()).map_err(|error| {
            FetchError::new(
                FetchErrorKind::InvalidUrl,
                format!("测试主机名无效：{error}"),
            )
        })?;
        let connection = ClientConnection::new(Arc::new(config), server_name)
            .map_err(|error| FetchError::new(FetchErrorKind::Network, error.to_string()))?;
        let mut tls = StreamOwned::new(connection, tcp);
        let request = format!(
            "GET {path} HTTP/1.1\r\nHost: {host}\r\nUser-Agent: runba-p16-test\r\nConnection: close\r\n\r\n"
        );
        tls.write_all(request.as_bytes())
            .map_err(|error| FetchError::new(FetchErrorKind::Network, error.to_string()))?;
        tls.flush()
            .map_err(|error| FetchError::new(FetchErrorKind::Network, error.to_string()))?;
        let mut buffer = [0u8; 16 * 1024];
        let mut header = Vec::new();
        let mut content_length: Option<u64> = None;
        let mut status = 0u16;
        loop {
            if options.cancel.is_cancelled() {
                return Err(FetchError::new(
                    FetchErrorKind::Cancelled,
                    "下载已取消，临时数据已丢弃",
                ));
            }
            let read = tls
                .read(&mut buffer)
                .map_err(|error| FetchError::new(FetchErrorKind::Network, error.to_string()))?;
            if read == 0 {
                return Err(FetchError::new(
                    FetchErrorKind::Network,
                    "本地测试站点在响应头结束前关闭连接",
                ));
            }
            header.extend_from_slice(&buffer[..read]);
            if let Some(index) = header.windows(4).position(|window| window == b"\r\n\r\n") {
                let header_text = String::from_utf8_lossy(&header[..index]).to_string();
                for (line_index, line) in header_text.lines().enumerate() {
                    if line_index == 0 {
                        status = line
                            .split_whitespace()
                            .nth(1)
                            .and_then(|value| value.parse::<u16>().ok())
                            .unwrap_or(0);
                    } else if let Some((key, value)) = line.split_once(':')
                        && key.eq_ignore_ascii_case("content-length")
                    {
                        content_length = value.trim().parse::<u64>().ok();
                    }
                }
                let rest = header[index + 4..].to_vec();
                if !(200..300).contains(&status) {
                    return Err(FetchError::new(
                        FetchErrorKind::HttpStatus(status),
                        format!("服务器返回 HTTP {status}"),
                    ));
                }
                (options.on_progress)(0, content_length);
                let received = rest.len() as u64;
                if received > options.max_bytes {
                    return Err(FetchError::new(
                        FetchErrorKind::TooLarge,
                        "响应超过允许大小上限",
                    ));
                }
                emit_test_chunk(
                    &rest,
                    options.cancel,
                    self.chunk_delay_ms.load(Ordering::SeqCst),
                    sink,
                )?;
                let mut received = received;
                while content_length.is_none_or(|length| received < length) {
                    if options.cancel.is_cancelled() {
                        return Err(FetchError::new(
                            FetchErrorKind::Cancelled,
                            "下载已取消，临时数据已丢弃",
                        ));
                    }
                    let read = tls.read(&mut buffer).map_err(|error| {
                        FetchError::new(FetchErrorKind::Network, error.to_string())
                    })?;
                    if read == 0 {
                        break;
                    }
                    received += read as u64;
                    if received > options.max_bytes {
                        return Err(FetchError::new(
                            FetchErrorKind::TooLarge,
                            "响应超过允许大小上限",
                        ));
                    }
                    emit_test_chunk(
                        &buffer[..read],
                        options.cancel,
                        self.chunk_delay_ms.load(Ordering::SeqCst),
                        sink,
                    )?;
                    (options.on_progress)(received, content_length);
                }
                if let Some(length) = content_length
                    && received < length
                {
                    return Err(FetchError::new(
                        FetchErrorKind::Network,
                        "本地测试站点响应体提前结束",
                    ));
                }
                return Ok(());
            }
            if header.len() > 64 * 1024 {
                return Err(FetchError::new(
                    FetchErrorKind::Network,
                    "测试站点响应头过长",
                ));
            }
        }
    }
}

/// 测试传输分块交付：可选延迟用于让 UI 稳定观察进度并触发取消。
fn emit_test_chunk(
    chunk: &[u8],
    cancel: &CancelToken,
    delay_ms: u64,
    sink: &mut dyn FnMut(&[u8]) -> Result<(), FetchError>,
) -> Result<(), FetchError> {
    if cancel.is_cancelled() {
        return Err(FetchError::new(
            FetchErrorKind::Cancelled,
            "下载已取消，临时数据已丢弃",
        ));
    }
    if delay_ms > 0 {
        std::thread::sleep(Duration::from_millis(delay_ms));
        if cancel.is_cancelled() {
            return Err(FetchError::new(
                FetchErrorKind::Cancelled,
                "下载已取消，临时数据已丢弃",
            ));
        }
    }
    sink(chunk)
}

/// 验收/测试共同使用的标准目录与包构造器：包含官方计算稿纸两个版本、社区 JSON 编辑器、
/// 慢速下载插件，以及未登记的本地包。目录序号与包内容都真实生成并由测试密钥签名。
pub struct StandardFixtures {
    pub site: LocalSite,
    pub transport: Arc<TestTransport>,
    pub market: TestMarket,
    pub packages: BTreeMap<(String, String), Vec<u8>>,
    pub local_package: Vec<u8>,
    pub local_failed_package: Vec<u8>,
    pub local_official_spoof: Vec<u8>,
}

/// 构造标准验收夹具：目录序号 20，真实签名与真实 ZIP 包；可选慢速包载荷。
pub fn standard_fixtures() -> StandardFixtures {
    let site = LocalSite::start();
    let transport = Arc::new(TestTransport::new(site.port()));
    let market = TestMarket::new(16);
    let mut packages: BTreeMap<(String, String), Vec<u8>> = BTreeMap::new();
    let mut put = |id: &str, version: &str, bytes: Vec<u8>| {
        let path = format!("/packages/{version}-{}.runba", sha256_bytes(&bytes));
        site.put_package(&path, &bytes);
        packages.insert((id.to_owned(), version.to_owned()), bytes);
    };

    let calc_v1 = nsh_package(
        "runba.calculator",
        "计算稿纸",
        "1.0.0",
        "像便签一样随手计算，保留每一步上下文。",
        "Runba",
        &["storage"],
        None,
    );
    put("runba.calculator", "1.0.0", calc_v1);
    let calc_v2 = nsh_package(
        "runba.calculator",
        "计算稿纸",
        "1.1.0",
        "像便签一样随手计算，保留每一步上下文。",
        "Runba",
        &["storage", "clipboard.write"],
        None,
    );
    put("runba.calculator", "1.1.0", calc_v2);

    let json_v1 = nsh_package(
        "com.example.json",
        "JSON 编辑器",
        "1.0.0",
        "格式化、压缩、校验，并定位到行列。",
        "Example Studio",
        &["storage", "files.open"],
        None,
    );
    put("com.example.json", "1.0.0", json_v1);

    let mut slow_payload = vec![0u8; 512 * 1024];
    let mut state = 0x1234_5678u32;
    for byte in slow_payload.iter_mut() {
        state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        *byte = (state >> 24) as u8;
    }
    let slow = nsh_package(
        "com.example.slow",
        "大资源示例",
        "1.0.0",
        "用于验证下载进度与取消清理的大包插件。",
        "Example Studio",
        &["storage"],
        Some(("assets/payload.bin", &slow_payload)),
    );
    put("com.example.slow", "1.0.0", slow);
    drop(put);

    let local_package = nsh_package(
        "com.example.local",
        "本地导入示例",
        "0.1.0",
        "从本地 .runba 文件导入的示例插件。",
        "Local Author",
        &["storage"],
        None,
    );
    let local_failed_package = nsh_package(
        "com.example.failed",
        "需要修复示例",
        "0.1.0",
        "用于验证全新安装健康失败后的修复入口。",
        "Local Author",
        &["storage"],
        None,
    );
    let local_official_spoof = nsh_package(
        "runba.calculator",
        "本地伪装计算稿纸",
        "9.9.9",
        "本地包不能接管官方保留 ID。",
        "Spoof",
        &["storage"],
        None,
    );

    let calc_v1_bytes = packages
        .get(&("runba.calculator".to_owned(), "1.0.0".to_owned()))
        .cloned()
        .unwrap_or_default();
    let calc_v2_bytes = packages
        .get(&("runba.calculator".to_owned(), "1.1.0".to_owned()))
        .cloned()
        .unwrap_or_default();
    let json_bytes = packages
        .get(&("com.example.json".to_owned(), "1.0.0".to_owned()))
        .cloned()
        .unwrap_or_default();
    let slow_bytes = packages
        .get(&("com.example.slow".to_owned(), "1.0.0".to_owned()))
        .cloned()
        .unwrap_or_default();

    let plugins = vec![
        catalog_plugin(
            "com.example.json",
            "JSON 编辑器",
            "格式化、压缩、校验，并定位到行列。",
            "example",
            "Example Studio",
            &["developer-tools"],
            vec![catalog_version(
                "1.0.0",
                &["storage", "files.open"],
                &sha256_bytes(&json_bytes),
                json_bytes.len(),
                false,
            )],
        ),
        catalog_plugin(
            "com.example.slow",
            "大资源示例",
            "用于验证下载进度与取消清理的大包插件。",
            "example",
            "Example Studio",
            &["utilities"],
            vec![catalog_version(
                "1.0.0",
                &["storage"],
                &sha256_bytes(&slow_bytes),
                slow_bytes.len(),
                false,
            )],
        ),
        catalog_plugin(
            "runba.calculator",
            "计算稿纸",
            "像便签一样随手计算，保留每一步上下文。",
            "runba",
            "Runba",
            &["productivity"],
            vec![
                catalog_version(
                    "1.1.0",
                    &["storage", "clipboard.write"],
                    &sha256_bytes(&calc_v2_bytes),
                    calc_v2_bytes.len(),
                    false,
                ),
                catalog_version(
                    "1.0.0",
                    &["storage"],
                    &sha256_bytes(&calc_v1_bytes),
                    calc_v1_bytes.len(),
                    false,
                ),
            ],
        ),
    ];
    let catalog = catalog_json(20, plugins);
    site.publish_catalog(&market, 20, &catalog);
    StandardFixtures {
        site,
        transport,
        market,
        packages,
        local_package,
        local_failed_package,
        local_official_spoof,
    }
}

/// 用当前测试夹具的包摘要构造指定序号的目录并发布到站点。
pub fn publish_standard_catalog(
    fixtures: &StandardFixtures,
    sequence: u64,
    include_calculator_v2: bool,
) -> (Vec<u8>, String) {
    let packages = &fixtures.packages;
    let calc_v1 = packages
        .get(&("runba.calculator".to_owned(), "1.0.0".to_owned()))
        .expect("计算稿纸 1.0.0 包存在");
    let calc_v2 = packages
        .get(&("runba.calculator".to_owned(), "1.1.0".to_owned()))
        .expect("计算稿纸 1.1.0 包存在");
    let json_bytes = packages
        .get(&("com.example.json".to_owned(), "1.0.0".to_owned()))
        .expect("JSON 包存在");
    let slow_bytes = packages
        .get(&("com.example.slow".to_owned(), "1.0.0".to_owned()))
        .expect("慢速包存在");
    let mut calc_versions = Vec::new();
    if include_calculator_v2 {
        calc_versions.push(catalog_version(
            "1.1.0",
            &["storage", "clipboard.write"],
            &sha256_bytes(calc_v2),
            calc_v2.len(),
            false,
        ));
    }
    calc_versions.push(catalog_version(
        "1.0.0",
        &["storage"],
        &sha256_bytes(calc_v1),
        calc_v1.len(),
        false,
    ));
    let plugins = vec![
        catalog_plugin(
            "com.example.json",
            "JSON 编辑器",
            "格式化、压缩、校验，并定位到行列。",
            "example",
            "Example Studio",
            &["developer-tools"],
            vec![catalog_version(
                "1.0.0",
                &["storage", "files.open"],
                &sha256_bytes(json_bytes),
                json_bytes.len(),
                false,
            )],
        ),
        catalog_plugin(
            "com.example.slow",
            "大资源示例",
            "用于验证下载进度与取消清理的大包插件。",
            "example",
            "Example Studio",
            &["utilities"],
            vec![catalog_version(
                "1.0.0",
                &["storage"],
                &sha256_bytes(slow_bytes),
                slow_bytes.len(),
                false,
            )],
        ),
        catalog_plugin(
            "runba.calculator",
            "计算稿纸",
            "像便签一样随手计算，保留每一步上下文。",
            "runba",
            "Runba",
            &["productivity"],
            calc_versions,
        ),
    ];
    let catalog = catalog_json(sequence, plugins);
    let signature = fixtures
        .site
        .publish_catalog(&fixtures.market, sequence, &catalog);
    (catalog, signature)
}
