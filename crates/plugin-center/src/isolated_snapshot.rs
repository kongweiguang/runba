// @author kongweiguang

//! 显式隔离测试快照市场：只从调用方指定的本地目录读取签名目录与官方包。
//!
//! 该模式专供测试/验收组装临时市场根，使用与真实市场相同的 `MarketConfig` 验签、
//! 防回退、下载摘要复核和官方来源绑定，但传输完全不访问网络。快照目录中的
//! `public-key.txt` 只进入本次配置的密钥环，绝不回写正式构建配置；调用方还必须提供
//! 与快照目录分离的隔离缓存，避免测试写入污染快照或正式数据。

use std::ffi::{OsStr, OsString};
use std::fs::{self, File};
use std::io::Read;
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;

use runba_market_signature::{
    KeyEntry, KeyRing, MAX_CATALOG_BYTES, MAX_PUBLIC_KEY_TEXT_BYTES, MAX_SIGNATURE_FILE_BYTES,
};
use url::Url;

use crate::backend::CenterError;
use crate::market::{
    FetchError, FetchErrorKind, FetchOptions, MarketConfig, MarketSourceKind, MarketTransport,
};

/// 隔离快照使用的虚拟基础地址；只由本地传输映射到快照根，不会建立任何网络连接。
const SNAPSHOT_BASE_URL: &str = "https://snapshot.runba.invalid";
/// 虚拟入口主机名；只接受固定目录入口 `catalog.json` 与签名文件。
const SNAPSHOT_HOST: &str = "snapshot.runba.invalid";
/// 快照根内的固定目录入口文件名。
const CATALOG_NAME: &str = "catalog.json";
/// 快照根内的固定目录签名文件名。
const SIGNATURE_NAME: &str = "catalog.json.minisig";
/// 快照根内的测试公钥文件名。
const PUBLIC_KEY_NAME: &str = "public-key.txt";
/// 快照根内放置官方 `.runba` 包的子目录名。
const ARTIFACTS_DIR_NAME: &str = "artifacts";
/// 目录契约中官方包下载 URL 的路径前缀；本地只取文件名映射到 `artifacts/`。
const PACKAGE_URL_PREFIX: &str = "/packages/";
/// 每次读取快照文件的块大小；与 HTTP 传输保持相同粒度以便取消及时生效。
const READ_CHUNK_BYTES: usize = 16 * 1024;

/// 构造隔离快照配置错误；配置/路径问题不是瞬时网络故障，统一标记为不可重试。
fn snapshot_error(code: &str, message: impl Into<String>) -> CenterError {
    let mut error = CenterError::new(code, message);
    error.retryable = false;
    error
}

/// 把快照目录读取错误整理成稳定的配置错误，只输出文件名避免泄漏绝对路径。
///
/// 缺失必要文件或目录属于快照布局不完整，统一归类为 `snapshot-invalid`；其余权限/IO
/// 故障保留 `snapshot-io`，方便调用方区分“组装错误”与“环境读取失败”。
fn snapshot_io_error(action: &str, path: &Path, error: &std::io::Error) -> CenterError {
    let name = display_file_name(path);
    let message = format!(
        "{action} {name} 失败：{}",
        crate::market::sanitize_line(&error.to_string())
    );
    if error.kind() == std::io::ErrorKind::NotFound {
        snapshot_error("snapshot-invalid", message)
    } else {
        snapshot_error("snapshot-io", message)
    }
}

/// 返回可安全写入诊断的文件名片段，非 UTF-8 文件名回退到固定占位文本。
fn display_file_name(path: &Path) -> &str {
    path.file_name()
        .and_then(OsStr::to_str)
        .unwrap_or("<snapshot>")
}

/// 判断文件属性是否带 Windows 重解析点标记（符号链接、目录联接、挂载点等）。
///
/// Windows 上仅检查 `file_type().is_symlink()` 会漏掉 junction；直接检查 reparse 属性，
/// 非 Windows 平台由 `file_type().is_symlink()` 承担符号链接检查。
#[cfg(windows)]
fn is_reparse_point(metadata: &fs::Metadata) -> bool {
    use std::os::windows::fs::MetadataExt;

    const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0400;
    metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
}

/// 非 Windows 平台没有独立于符号链接的重解析属性，返回 false 并由 `is_symlink` 判断。
#[cfg(not(windows))]
fn is_reparse_point(_metadata: &fs::Metadata) -> bool {
    false
}

/// 拒绝符号链接或重解析点，避免快照文件经链接逃逸到指定目录之外。
fn ensure_no_reparse(metadata: &fs::Metadata, label: &str) -> Result<(), CenterError> {
    if metadata.file_type().is_symlink() || is_reparse_point(metadata) {
        return Err(snapshot_error(
            "snapshot-invalid",
            format!("隔离快照拒绝符号链接或重解析点：{label}"),
        ));
    }
    Ok(())
}

/// 校验快照固定文件存在、是普通文件、不是重解析点、大小不超限且规范路径仍在根内。
fn check_snapshot_file(
    root: &Path,
    path: &Path,
    max_bytes: u64,
    label: &str,
) -> Result<(), CenterError> {
    let metadata = fs::symlink_metadata(path)
        .map_err(|error| snapshot_io_error("读取隔离快照文件", path, &error))?;
    ensure_no_reparse(&metadata, label)?;
    if !metadata.is_file() {
        return Err(snapshot_error(
            "snapshot-invalid",
            format!("隔离快照缺少普通文件：{label}"),
        ));
    }
    if metadata.len() > max_bytes {
        return Err(snapshot_error(
            "snapshot-invalid",
            format!("隔离快照文件 {label} 超过大小上限 {max_bytes} 字节"),
        ));
    }
    let canonical = fs::canonicalize(path)
        .map_err(|error| snapshot_io_error("解析隔离快照文件路径", path, &error))?;
    if !canonical.starts_with(root) {
        return Err(snapshot_error(
            "snapshot-invalid",
            format!("隔离快照文件越出快照根目录：{label}"),
        ));
    }
    Ok(())
}

/// 有界读取小文件；即使检查后文件被扩大，也最多读取上限加一字节并拒绝超限内容。
fn read_bounded_file(path: &Path, max_bytes: u64) -> Result<Vec<u8>, CenterError> {
    let file =
        File::open(path).map_err(|error| snapshot_io_error("打开隔离快照文件", path, &error))?;
    let mut bytes = Vec::new();
    let mut limited = file.take(max_bytes.saturating_add(1));
    limited
        .read_to_end(&mut bytes)
        .map_err(|error| snapshot_io_error("读取隔离快照文件", path, &error))?;
    if bytes.len() as u64 > max_bytes {
        return Err(snapshot_error(
            "snapshot-invalid",
            format!(
                "隔离快照文件 {} 超过大小上限 {max_bytes} 字节",
                display_file_name(path)
            ),
        ));
    }
    Ok(bytes)
}

/// 校验并打开隔离快照根：固定四类入口必须齐全，且公钥能组成有效信任环。
struct IsolatedSnapshot {
    root: PathBuf,
    artifacts: PathBuf,
    keyring: KeyRing,
}

impl IsolatedSnapshot {
    /// 打开并检查隔离快照目录，任何越界、重解析或非法公钥都在构造配置前拒绝。
    fn open(snapshot_dir: &Path) -> Result<Self, CenterError> {
        if snapshot_dir.as_os_str().is_empty() {
            return Err(snapshot_error("snapshot-invalid", "隔离快照目录不能为空"));
        }
        let root_metadata = fs::symlink_metadata(snapshot_dir)
            .map_err(|error| snapshot_io_error("读取隔离快照目录", snapshot_dir, &error))?;
        ensure_no_reparse(&root_metadata, "快照根目录")?;
        if !root_metadata.is_dir() {
            return Err(snapshot_error(
                "snapshot-invalid",
                "隔离快照根路径必须是目录",
            ));
        }
        let root = fs::canonicalize(snapshot_dir)
            .map_err(|error| snapshot_io_error("解析隔离快照目录", snapshot_dir, &error))?;

        let catalog_path = root.join(CATALOG_NAME);
        check_snapshot_file(&root, &catalog_path, MAX_CATALOG_BYTES as u64, CATALOG_NAME)?;
        let signature_path = root.join(SIGNATURE_NAME);
        check_snapshot_file(
            &root,
            &signature_path,
            MAX_SIGNATURE_FILE_BYTES as u64,
            SIGNATURE_NAME,
        )?;
        let public_key_path = root.join(PUBLIC_KEY_NAME);
        check_snapshot_file(
            &root,
            &public_key_path,
            MAX_PUBLIC_KEY_TEXT_BYTES as u64,
            PUBLIC_KEY_NAME,
        )?;

        let artifacts_raw = root.join(ARTIFACTS_DIR_NAME);
        let artifacts_metadata = fs::symlink_metadata(&artifacts_raw).map_err(|error| {
            snapshot_io_error("读取隔离快照 artifacts 目录", &artifacts_raw, &error)
        })?;
        ensure_no_reparse(&artifacts_metadata, ARTIFACTS_DIR_NAME)?;
        if !artifacts_metadata.is_dir() {
            return Err(snapshot_error(
                "snapshot-invalid",
                "隔离快照缺少 artifacts 目录",
            ));
        }
        let artifacts = fs::canonicalize(&artifacts_raw).map_err(|error| {
            snapshot_io_error("解析隔离快照 artifacts 目录", &artifacts_raw, &error)
        })?;
        if !artifacts.starts_with(&root) {
            return Err(snapshot_error(
                "snapshot-invalid",
                "隔离快照 artifacts 目录越出快照根目录",
            ));
        }

        let key_bytes = read_bounded_file(&public_key_path, MAX_PUBLIC_KEY_TEXT_BYTES as u64)?;
        let key_text = String::from_utf8(key_bytes)
            .map_err(|_| snapshot_error("snapshot-invalid", "隔离快照公钥文件不是合法 UTF-8"))?;
        let entry = KeyEntry::active(&key_text).map_err(|error| {
            snapshot_error(
                "snapshot-invalid",
                format!("隔离快照公钥非法：{}", error.message()),
            )
        })?;
        let keyring = KeyRing::new(vec![entry]).map_err(|error| {
            snapshot_error(
                "snapshot-invalid",
                format!("隔离快照密钥环无效：{}", error.message()),
            )
        })?;
        Ok(Self {
            root,
            artifacts,
            keyring,
        })
    }
}

/// 不解析文件系统链接的路径规范化，仅用于在目录尚不存在时判断与快照根是否重叠。
fn normalize_lexically(path: &Path) -> PathBuf {
    let mut result = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                result.pop();
            }
            other => result.push(other.as_os_str()),
        }
    }
    result
}

/// 解析缓存目录的规范化身份；目录尚不存在时规范化已存在祖先再拼接后缀。
///
/// 这样即便调用方把缓存目录指向快照内部的未创建子目录，也能在配置阶段拒绝重叠，
/// 而不是等后台创建目录后才把缓存文件写进快照。
fn resolve_path_identity(path: &Path) -> Result<PathBuf, CenterError> {
    if path.as_os_str().is_empty() {
        return Err(snapshot_error("snapshot-invalid", "隔离缓存目录不能为空"));
    }
    let absolute = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir()
            .map_err(|error| snapshot_error("snapshot-io", format!("无法获取当前目录：{error}")))?
            .join(path)
    };
    let normalized = normalize_lexically(&absolute);
    match fs::symlink_metadata(&normalized) {
        Ok(_) => {
            return fs::canonicalize(&normalized)
                .map_err(|error| snapshot_io_error("解析隔离缓存目录", &normalized, &error));
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => return Err(snapshot_io_error("读取隔离缓存目录", &normalized, &error)),
    }

    let mut tail: Vec<OsString> = Vec::new();
    let mut cursor = normalized.as_path();
    loop {
        match fs::symlink_metadata(cursor) {
            Ok(_) => break,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                let Some(name) = cursor.file_name() else {
                    return Err(snapshot_error(
                        "snapshot-invalid",
                        "无法解析隔离缓存目录路径",
                    ));
                };
                tail.push(name.to_os_string());
                let Some(parent) = cursor.parent() else {
                    return Err(snapshot_error(
                        "snapshot-invalid",
                        "无法解析隔离缓存目录路径",
                    ));
                };
                cursor = parent;
            }
            Err(error) => return Err(snapshot_io_error("读取隔离缓存目录", cursor, &error)),
        }
    }
    let mut resolved = fs::canonicalize(cursor)
        .map_err(|error| snapshot_io_error("解析隔离缓存目录", cursor, &error))?;
    for part in tail.iter().rev() {
        resolved.push(part);
    }
    Ok(resolved)
}

/// 判断两个规范化路径是否相同或互为祖先，用于阻断缓存与快照目录重叠。
fn paths_overlap(left: &Path, right: &Path) -> bool {
    left == right || left.starts_with(right) || right.starts_with(left)
}

impl MarketConfig {
    /// 构造专供显式隔离测试的快照市场配置。
    ///
    /// `snapshot_dir` 必须提供 `catalog.json`、`catalog.json.minisig`、`public-key.txt`
    /// 和 `artifacts/*.runba`。返回的是真实 `MarketConfig`：目录仍走完整 Ed25519 验签、
    /// 序号防回退与目录契约校验，下载仍按可信目录摘要/大小复核并沿用 P03 v1 原 ID 与
    /// 原签名，只是传输改为纯离线读取本地快照。该配置固定标记为 `IsolatedSnapshot`
    /// 测试来源，插件中心必须明确显示为非正式测试快照且不得产生官方/已发布状态；
    /// `public-key.txt` 只进入本次密钥环，不会污染正式配置；`cache_dir` 必须与
    /// `snapshot_dir` 完全分离，否则拒绝构造。
    pub fn isolated_snapshot(
        cache_dir: &std::path::Path,
        snapshot_dir: &std::path::Path,
    ) -> Result<Self, CenterError> {
        let snapshot = IsolatedSnapshot::open(snapshot_dir)?;
        let cache_identity = resolve_path_identity(cache_dir)?;
        if paths_overlap(&cache_identity, &snapshot.root) {
            return Err(snapshot_error(
                "snapshot-invalid",
                "隔离快照目录与缓存目录不得相同或互相嵌套",
            ));
        }
        Ok(Self {
            base_url: Some(SNAPSHOT_BASE_URL.to_owned()),
            keyring: Some(snapshot.keyring),
            transport: Arc::new(LocalSnapshotTransport {
                root: snapshot.root,
                artifacts: snapshot.artifacts,
            }),
            cache_dir: cache_dir.to_path_buf(),
            source_kind: MarketSourceKind::IsolatedSnapshot,
        })
    }
}

/// 纯离线快照传输：只读固定目录入口与 `artifacts/` 内 `.runba` 包。
struct LocalSnapshotTransport {
    root: PathBuf,
    artifacts: PathBuf,
}

/// 把请求 URL 映射到快照内的安全文件路径；返回路径以及是否属于 artifacts 包。
fn resolve_snapshot_request(
    root: &Path,
    artifacts: &Path,
    raw_url: &str,
) -> Result<(PathBuf, bool), FetchError> {
    let url = Url::parse(raw_url).map_err(|error| {
        FetchError::new(
            FetchErrorKind::InvalidUrl,
            format!(
                "隔离快照资源地址无效：{}",
                crate::market::sanitize_line(&error.to_string())
            ),
        )
    })?;
    if url.scheme() != "https" {
        return Err(FetchError::new(
            FetchErrorKind::InvalidUrl,
            "隔离快照只接受 HTTPS 资源地址",
        ));
    }
    if !url.username().is_empty() || url.password().is_some() {
        return Err(FetchError::new(
            FetchErrorKind::InvalidUrl,
            "隔离快照资源地址不得包含凭据",
        ));
    }
    if url.query().is_some() || url.fragment().is_some() {
        return Err(FetchError::new(
            FetchErrorKind::InvalidUrl,
            "隔离快照资源地址不得包含查询串或片段",
        ));
    }
    let Some(host) = url.host_str() else {
        return Err(FetchError::new(
            FetchErrorKind::InvalidUrl,
            "隔离快照资源地址缺少主机",
        ));
    };
    let path = url.path();
    if let Some(name) = path.strip_prefix(PACKAGE_URL_PREFIX) {
        if !is_safe_artifact_name(name) {
            return Err(FetchError::new(
                FetchErrorKind::InvalidUrl,
                "隔离快照包文件名非法或越出 artifacts 目录",
            ));
        }
        return Ok((artifacts.join(name), true));
    }
    if host != SNAPSHOT_HOST {
        return Err(FetchError::new(
            FetchErrorKind::InvalidUrl,
            "隔离快照只允许读取固定入口文件与包资源",
        ));
    }
    match path {
        "/catalog.json" => Ok((root.join(CATALOG_NAME), false)),
        "/catalog.json.minisig" => Ok((root.join(SIGNATURE_NAME), false)),
        _ => Err(FetchError::new(
            FetchErrorKind::InvalidUrl,
            "隔离快照只允许读取固定目录入口与目录内包",
        )),
    }
}

/// 校验包文件名为单个安全路径组件，拒绝路径分隔符、盘符、URL 编码或控制字符。
fn is_safe_artifact_name(name: &str) -> bool {
    if name.is_empty() || name.len() > 255 || name.len() <= ".runba".len() {
        return false;
    }
    if !name.ends_with(".runba") {
        return false;
    }
    if name
        .bytes()
        .any(|byte| matches!(byte, b'/' | b'\\' | b':' | b'%') || byte.is_ascii_control())
    {
        return false;
    }
    if name.chars().any(char::is_whitespace) {
        return false;
    }
    let mut components = Path::new(name).components();
    matches!(
        (components.next(), components.next()),
        (Some(Component::Normal(part)), None) if part == OsStr::new(name)
    )
}

/// 校验快照根或 artifacts 目录在每次读取时仍是未被替换的普通目录。
fn ensure_snapshot_container(expected: &Path) -> Result<(), FetchError> {
    let metadata = fs::symlink_metadata(expected).map_err(|error| {
        FetchError::new(
            FetchErrorKind::Network,
            format!(
                "读取隔离快照目录失败：{}",
                crate::market::sanitize_line(&error.to_string())
            ),
        )
    })?;
    if metadata.file_type().is_symlink() || is_reparse_point(&metadata) || !metadata.is_dir() {
        return Err(FetchError::new(
            FetchErrorKind::InvalidUrl,
            "隔离快照目录被替换为符号链接、重解析点或非目录",
        ));
    }
    let canonical = fs::canonicalize(expected).map_err(|error| {
        FetchError::new(
            FetchErrorKind::Network,
            format!(
                "解析隔离快照目录失败：{}",
                crate::market::sanitize_line(&error.to_string())
            ),
        )
    })?;
    if canonical != expected {
        return Err(FetchError::new(
            FetchErrorKind::InvalidUrl,
            "隔离快照目录路径发生变化，拒绝继续读取",
        ));
    }
    Ok(())
}

/// 把文件系统读取错误映射为传输错误：缺失文件等价 404，其余归为本地读取失败。
fn map_snapshot_fetch_io(path: &Path, error: std::io::Error) -> FetchError {
    if error.kind() == std::io::ErrorKind::NotFound {
        return FetchError::new(
            FetchErrorKind::HttpStatus(404),
            format!("隔离快照缺少请求的文件：{}", display_file_name(path)),
        );
    }
    FetchError::new(
        FetchErrorKind::Network,
        format!(
            "读取隔离快照文件 {} 失败：{}",
            display_file_name(path),
            crate::market::sanitize_line(&error.to_string())
        ),
    )
}

/// 按块读取并交付快照文件，重复检查重解析/越界/限长并在每块前响应取消。
fn read_snapshot_file(
    root: &Path,
    container: &Path,
    path: &Path,
    options: &mut FetchOptions<'_>,
    sink: &mut dyn FnMut(&[u8]) -> Result<(), FetchError>,
) -> Result<(), FetchError> {
    ensure_snapshot_container(root)?;
    if container != root {
        ensure_snapshot_container(container)?;
    }
    let metadata =
        fs::symlink_metadata(path).map_err(|error| map_snapshot_fetch_io(path, error))?;
    if metadata.file_type().is_symlink() || is_reparse_point(&metadata) {
        return Err(FetchError::new(
            FetchErrorKind::InvalidUrl,
            "隔离快照拒绝符号链接或重解析点",
        ));
    }
    if !metadata.is_file() {
        return Err(FetchError::new(
            FetchErrorKind::InvalidUrl,
            "隔离快照目标不是普通文件",
        ));
    }
    if metadata.len() > options.max_bytes {
        return Err(FetchError::new(
            FetchErrorKind::TooLarge,
            format!("隔离快照文件超过允许的 {} 字节上限", options.max_bytes),
        ));
    }
    let canonical = fs::canonicalize(path).map_err(|error| map_snapshot_fetch_io(path, error))?;
    if !canonical.starts_with(container) || !canonical.starts_with(root) {
        return Err(FetchError::new(
            FetchErrorKind::InvalidUrl,
            "隔离快照文件路径越出允许目录",
        ));
    }
    let mut file = File::open(&canonical).map_err(|error| map_snapshot_fetch_io(path, error))?;
    let total = metadata.len();
    (options.on_progress)(0, Some(total));
    let mut buffer = [0u8; READ_CHUNK_BYTES];
    let mut received = 0u64;
    loop {
        if options.cancel.is_cancelled() {
            return Err(FetchError::new(
                FetchErrorKind::Cancelled,
                "下载已取消，隔离快照读取已停止",
            ));
        }
        let read = file
            .read(&mut buffer)
            .map_err(|error| map_snapshot_fetch_io(path, error))?;
        if read == 0 {
            break;
        }
        received = received.saturating_add(read as u64);
        if received > options.max_bytes {
            return Err(FetchError::new(
                FetchErrorKind::TooLarge,
                format!("隔离快照文件超过允许的 {} 字节上限", options.max_bytes),
            ));
        }
        sink(&buffer[..read])?;
        (options.on_progress)(received, Some(total));
    }
    Ok(())
}

impl MarketTransport for LocalSnapshotTransport {
    /// 解析并读取本地快照资源；取消在任何文件访问前生效，越界/重解析/超限失败关闭。
    fn fetch(
        &self,
        mut options: FetchOptions<'_>,
        sink: &mut dyn FnMut(&[u8]) -> Result<(), FetchError>,
    ) -> Result<(), FetchError> {
        if options.cancel.is_cancelled() {
            return Err(FetchError::new(
                FetchErrorKind::Cancelled,
                "请求已取消，未访问隔离快照",
            ));
        }
        let (path, is_package) =
            resolve_snapshot_request(&self.root, &self.artifacts, options.url)?;
        let container = if is_package {
            self.artifacts.as_path()
        } else {
            self.root.as_path()
        };
        read_snapshot_file(&self.root, container, &path, &mut options, sink)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use runba_application::CancelToken;
    use runba_infrastructure::IsolatedWorkspace;

    /// 官方公开测试公钥单行块，仅用于隔离快照夹具；不包含私钥。
    const TEST_PUBLIC_KEY: &str = "RWR5+zjvQU6+1VycbfJhycuEBHV3aq782US0BTKPqyj5s6le9ASQ096E";

    /// 自动清理的隔离测试目录包装；测试失败时也由 Drop 回收临时根。
    struct TestDir {
        workspace: IsolatedWorkspace,
        root: PathBuf,
    }

    impl TestDir {
        /// 在系统临时目录创建唯一工作区，并返回快照与缓存目录位置。
        fn new(label: &str) -> Self {
            let workspace = IsolatedWorkspace::create(label).expect("创建隔离测试目录");
            let root = workspace.root().to_path_buf();
            Self { workspace, root }
        }

        /// 临时快照根，供测试写入 catalog/signature/public-key/artifacts。
        fn snapshot_dir(&self) -> PathBuf {
            self.root.join("snapshot")
        }

        /// 与快照根分离的隔离缓存目录。
        fn cache_dir(&self) -> PathBuf {
            self.root.join("cache").join("plugin-center")
        }
    }

    impl Drop for TestDir {
        /// 清理临时工作区，避免测试在系统临时目录留下文件。
        fn drop(&mut self) {
            let _ = self.workspace.cleanup();
        }
    }

    /// 写入最小隔离快照结构；调用方可在之后补写文件或替换为负例。
    fn write_snapshot_files(snapshot_dir: &Path) {
        if snapshot_dir.exists() {
            fs::remove_dir_all(snapshot_dir).expect("清理旧隔离快照夹具");
        }
        fs::create_dir_all(snapshot_dir.join(ARTIFACTS_DIR_NAME)).expect("创建 artifacts");
        fs::write(snapshot_dir.join(CATALOG_NAME), b"{\"sequence\":1}").expect("写入目录文件");
        fs::write(snapshot_dir.join(SIGNATURE_NAME), b"dummy-signature").expect("写入签名文件");
        fs::write(
            snapshot_dir.join(PUBLIC_KEY_NAME),
            format!("{TEST_PUBLIC_KEY}\n"),
        )
        .expect("写入测试公钥");
    }

    /// 用给定 URL、上限与取消令牌直接调用传输并收集结果与最终进度。
    fn fetch_bytes(
        transport: &dyn MarketTransport,
        url: &str,
        max_bytes: u64,
        cancel: &CancelToken,
    ) -> Result<(Vec<u8>, u64, Option<u64>), FetchError> {
        let mut bytes = Vec::new();
        let mut progress = (0u64, None::<u64>);
        {
            let mut on_progress = |received: u64, total: Option<u64>| {
                progress = (received, total);
            };
            let options = FetchOptions {
                url,
                max_bytes,
                cancel,
                on_progress: &mut on_progress,
            };
            transport.fetch(options, &mut |chunk| {
                bytes.extend_from_slice(chunk);
                Ok(())
            })?;
        }
        Ok((bytes, progress.0, progress.1))
    }

    /// 创建文件符号链接的跨平台封装，供重解析点用例在权限允许时验证拒绝路径。
    #[cfg(unix)]
    fn create_file_symlink(target: &Path, link: &Path) -> std::io::Result<()> {
        std::os::unix::fs::symlink(target, link)
    }

    /// Windows 上尝试创建文件符号链接；无权限时由调用方跳过以免提权。
    #[cfg(windows)]
    fn create_file_symlink(target: &Path, link: &Path) -> std::io::Result<()> {
        std::os::windows::fs::symlink_file(target, link)
    }

    /// 判断符号链接创建失败是否源于当前主机缺少权限，而不是代码错误。
    fn is_symlink_privilege_error(error: &std::io::Error) -> bool {
        error.kind() == std::io::ErrorKind::PermissionDenied || error.raw_os_error() == Some(1314)
    }

    /// 缺少入口、非法公钥、超大公钥文件与 artifacts 非目录都必须拒绝构造配置。
    #[test]
    fn isolated_snapshot_rejects_incomplete_or_invalid_layout() {
        let env = TestDir::new("p24k-layout");
        let snapshot = env.snapshot_dir();
        let error = MarketConfig::isolated_snapshot(&env.cache_dir(), &snapshot)
            .expect_err("完全缺失的快照必须拒绝");
        assert_eq!(error.code, "snapshot-invalid");
        assert!(!error.retryable);

        write_snapshot_files(&snapshot);
        fs::write(snapshot.join(PUBLIC_KEY_NAME), b"not-a-minisign-key\n").expect("写入非法公钥");
        let error = MarketConfig::isolated_snapshot(&env.cache_dir(), &snapshot)
            .expect_err("非法公钥必须拒绝");
        assert_eq!(error.code, "snapshot-invalid");
        assert!(error.message.contains("公钥"));

        write_snapshot_files(&snapshot);
        fs::remove_dir_all(snapshot.join(ARTIFACTS_DIR_NAME)).expect("移除 artifacts 目录");
        fs::write(snapshot.join(ARTIFACTS_DIR_NAME), b"not a directory").expect("写入同名文件");
        let error = MarketConfig::isolated_snapshot(&env.cache_dir(), &snapshot)
            .expect_err("artifacts 非目录必须拒绝");
        assert_eq!(error.code, "snapshot-invalid");

        write_snapshot_files(&snapshot);
        fs::write(
            snapshot.join(PUBLIC_KEY_NAME),
            vec![b'A'; MAX_PUBLIC_KEY_TEXT_BYTES + 1],
        )
        .expect("写入超大公钥文件");
        let error = MarketConfig::isolated_snapshot(&env.cache_dir(), &snapshot)
            .expect_err("超大公钥文件必须拒绝");
        assert_eq!(error.code, "snapshot-invalid");

        write_snapshot_files(&snapshot);
        let config = MarketConfig::isolated_snapshot(&env.cache_dir(), &snapshot)
            .expect("合法最小快照应可构造");
        assert!(config.is_configured());
        assert_eq!(config.source_kind(), MarketSourceKind::IsolatedSnapshot);
        assert!(config.is_isolated_snapshot());
        assert_eq!(config.source_host().as_deref(), Some(SNAPSHOT_HOST));
    }

    /// 缓存目录与快照相同、嵌套或被快照包含都必须拒绝，防止写入污染快照根。
    #[test]
    fn isolated_snapshot_rejects_overlapping_cache_directory() {
        let env = TestDir::new("p24k-overlap");
        let snapshot = env.snapshot_dir();
        write_snapshot_files(&snapshot);

        let same = MarketConfig::isolated_snapshot(&snapshot, &snapshot)
            .expect_err("缓存与快照相同必须拒绝");
        assert_eq!(same.code, "snapshot-invalid");
        let inside = MarketConfig::isolated_snapshot(&snapshot.join("artifacts/cache"), &snapshot)
            .expect_err("缓存位于快照内必须拒绝");
        assert_eq!(inside.code, "snapshot-invalid");
        let parent = MarketConfig::isolated_snapshot(&env.root, &snapshot)
            .expect_err("快照位于缓存父目录内必须拒绝");
        assert_eq!(parent.code, "snapshot-invalid");
        assert!(
            MarketConfig::isolated_snapshot(&env.cache_dir(), &snapshot)
                .expect("并列隔离缓存应允许")
                .is_configured()
        );
    }

    /// 本地传输只允许固定入口和 artifacts 内安全 `.runba` 包，并执行上限与取消检查。
    #[test]
    fn offline_transport_serves_only_allowed_local_snapshot_files() {
        let env = TestDir::new("p24k-transport");
        let snapshot = env.snapshot_dir();
        write_snapshot_files(&snapshot);
        let catalog = b"{\"sequence\":1,\"plugins\":[]}";
        let signature = b"four-line-signature";
        let package = vec![0x5au8; 4096];
        fs::write(snapshot.join(CATALOG_NAME), catalog).expect("写目录");
        fs::write(snapshot.join(SIGNATURE_NAME), signature).expect("写签名");
        fs::write(
            snapshot
                .join(ARTIFACTS_DIR_NAME)
                .join("demo.pkg-1.0.0.runba"),
            &package,
        )
        .expect("写包");
        fs::write(snapshot.join("extra.runba"), b"outside artifacts").expect("写越界诱饵文件");
        let config =
            MarketConfig::isolated_snapshot(&env.cache_dir(), &snapshot).expect("构造隔离配置");
        let cancel = CancelToken::new();

        let (bytes, received, total) = fetch_bytes(
            config.transport.as_ref(),
            "https://snapshot.runba.invalid/catalog.json",
            MAX_CATALOG_BYTES as u64,
            &cancel,
        )
        .expect("读取固定目录入口");
        assert_eq!(bytes, catalog);
        assert_eq!(received, catalog.len() as u64);
        assert_eq!(total, Some(catalog.len() as u64));
        let (bytes, _, _) = fetch_bytes(
            config.transport.as_ref(),
            "https://snapshot.runba.invalid/catalog.json.minisig",
            MAX_SIGNATURE_FILE_BYTES as u64,
            &cancel,
        )
        .expect("读取固定签名入口");
        assert_eq!(bytes, signature);
        let (bytes, received, total) = fetch_bytes(
            config.transport.as_ref(),
            "https://cdn.runba.test/packages/demo.pkg-1.0.0.runba",
            package.len() as u64,
            &cancel,
        )
        .expect("读取 artifacts 包");
        assert_eq!(bytes, package);
        assert_eq!(received, package.len() as u64);
        assert_eq!(total, Some(package.len() as u64));

        for forbidden in [
            "https://snapshot.runba.invalid/public-key.txt",
            "https://snapshot.runba.invalid/artifacts/demo.pkg-1.0.0.runba",
            "https://cdn.runba.test/catalog.json",
            "https://cdn.runba.test/packages/../catalog.json",
            "https://cdn.runba.test/packages/%2e%2e/evil.runba",
            "https://cdn.runba.test/packages/sub/evil.runba",
            "https://cdn.runba.test/packages/C:evil.runba",
            "https://cdn.runba.test/packages/demo.pkg-1.0.0.runba?x=1",
            "https://cdn.runba.test/packages/demo.pkg-1.0.0.runba#frag",
            "https://user:pass@cdn.runba.test/packages/demo.pkg-1.0.0.runba",
            "http://cdn.runba.test/packages/demo.pkg-1.0.0.runba",
            "https://cdn.runba.test/packages/extra.runba",
            "https://cdn.runba.test/packages/not-a-package.txt",
        ] {
            let error = fetch_bytes(config.transport.as_ref(), forbidden, 1024 * 1024, &cancel)
                .expect_err("越界或非允许资源必须拒绝");
            assert!(
                matches!(
                    error.kind,
                    FetchErrorKind::InvalidUrl | FetchErrorKind::HttpStatus(404)
                ),
                "{forbidden}: {error:?}"
            );
        }
        let error = fetch_bytes(
            config.transport.as_ref(),
            "https://cdn.runba.test/packages/demo.pkg-1.0.0.runba",
            (package.len() - 1) as u64,
            &cancel,
        )
        .expect_err("超过上限必须拒绝");
        assert_eq!(error.kind, FetchErrorKind::TooLarge);

        let cancelled = CancelToken::new();
        cancelled.cancel();
        let error = fetch_bytes(
            config.transport.as_ref(),
            "https://snapshot.runba.invalid/catalog.json",
            MAX_CATALOG_BYTES as u64,
            &cancelled,
        )
        .expect_err("已取消请求不得访问文件");
        assert!(error.is_cancelled());
    }

    /// 配置创建后把快照文件替换为符号链接/重解析点也必须被每次读取的检查拒绝。
    #[test]
    fn offline_transport_rejects_symlink_or_reparse_after_configuration() {
        let env = TestDir::new("p24k-reparse");
        let snapshot = env.snapshot_dir();
        write_snapshot_files(&snapshot);
        let artifact = snapshot
            .join(ARTIFACTS_DIR_NAME)
            .join("demo.pkg-1.0.0.runba");
        fs::write(&artifact, b"safe-package-bytes").expect("写原始包");
        let config =
            MarketConfig::isolated_snapshot(&env.cache_dir(), &snapshot).expect("构造隔离配置");
        let outside = env.root.join("outside.runba");
        fs::write(&outside, b"outside-snapshot-bytes").expect("写外部文件");
        fs::remove_file(&artifact).expect("移除原包以便放置链接");
        match create_file_symlink(&outside, &artifact) {
            Ok(()) => {
                let cancel = CancelToken::new();
                let error = fetch_bytes(
                    config.transport.as_ref(),
                    "https://cdn.runba.test/packages/demo.pkg-1.0.0.runba",
                    1024,
                    &cancel,
                )
                .expect_err("符号链接/重解析点必须拒绝");
                assert_eq!(error.kind, FetchErrorKind::InvalidUrl);
            }
            Err(error) if is_symlink_privilege_error(&error) => {
                eprintln!("当前主机无创建符号链接权限，跳过运行期重解析点用例：{error}");
            }
            Err(error) => panic!("创建测试符号链接失败：{error}"),
        }
    }
}
