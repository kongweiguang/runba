// @author kongweiguang

//! 受控宿主服务端口与本地隔离存储实现。
//!
//! 运行时自身只处理元数据、主题、日志、窗口意图与 v1 校验；剪贴板、文件选择、
//! 网络、对话框、通知、跨插件命令和系统随机数全部委托给注入的 `HostServices`。
//! 默认 `LocalHostServices` 只实现按插件数据目录隔离的 storage/settings，其余敏感
//! 方法返回 unsupported，确保 P13 不触碰真实剪贴板、文件系统选择器或网络。P17/P20
//! 可按需注入真实受控实现，并在每个方法内继续做自己的用户确认与资源校验。

use std::collections::BTreeMap;
use std::fs;
use std::path::PathBuf;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};

use nsh_engine::{StorageBackend, StorageChange};
use runba_contracts::{ErrorCode, ResourceHandle};

/// 传给宿主服务的只读上下文；来自当前调用冻结的 v1 请求与 P11 描述符。
#[derive(Debug, Clone)]
pub struct HostServiceContext {
    pub plugin_id: String,
    pub plugin_version: String,
    pub command_id: String,
    pub request_id: String,
    pub instance_id: String,
    pub generation: u64,
    pub data_dir: PathBuf,
    pub settings_namespace: String,
    pub storage_namespace: String,
    pub dark: bool,
}

/// 受控宿主服务错误；错误码必须落在 v1 HostCallResult 的封闭集合内。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostServiceError {
    pub code: ErrorCode,
    pub message: String,
    pub retryable: bool,
}

impl HostServiceError {
    /// 构造错误并把说明清洗成单行，避免 HostCallResult 校验失败或泄露控制字符。
    pub fn new(code: ErrorCode, message: impl Into<String>) -> Self {
        Self {
            code,
            message: crate::error::sanitize_message(&message.into()),
            retryable: false,
        }
    }

    /// 标记为可重试的暂时性错误，供界面展示重试入口。
    pub fn retryable(mut self) -> Self {
        self.retryable = true;
        self
    }

    /// 构造默认 unsupported 错误，表示该宿主尚未接入此类敏感服务。
    pub fn unsupported(feature: &str) -> Self {
        Self::new(
            ErrorCode::Unsupported,
            format!("受控宿主服务尚未接入 {feature}"),
        )
    }

    /// 构造 invalid-request 错误，用于类型转换与参数边界失败。
    pub fn invalid_request(message: impl Into<String>) -> Self {
        Self::new(ErrorCode::InvalidRequest, message)
    }
}

/// 受控服务的统一结果类型。
pub type HostServiceResult<T> = Result<T, HostServiceError>;

/// 网络抓取输出；运行时只转成 v1 扁平 result 字段，不自行联网。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NetworkFetchOutput {
    pub status: i64,
    pub mime: String,
    pub text: String,
    pub truncated: bool,
}

/// 文本文件有界读取结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileReadTextOutput {
    pub text: String,
    pub truncated: bool,
    pub size: i64,
}

/// 字节文件有界读取结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileReadBytesOutput {
    pub base64: String,
    pub truncated: bool,
    pub size: i64,
}

/// 文件写入回执。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileWriteOutput {
    pub written: i64,
    pub sha256: String,
}

/// 仅存在于当前引擎生命周期的原生 storage 占位实现。
///
/// NSH 自带的 `nsh/storage` 不经过 P03 权限目录；若给真实 `data_dir` 持久化，插件即可
/// 绕过受控 `storage` 权限。这里接受 load 为空、拒绝写入持久化（只允许本次内存状态），
/// 让持久化存储统一走宿主通道的 `storage.*` 权限核验与 LocalHostServices。
#[derive(Debug, Default)]
pub(crate) struct EphemeralStorage;

impl StorageBackend for EphemeralStorage {
    /// 每次引擎启动得到空存储，不读取插件数据目录中的遗留文档。
    fn load(&self) -> Result<BTreeMap<String, String>, String> {
        Ok(BTreeMap::new())
    }

    /// 拒绝落盘并阻止原生存储持久化绕过 P03 权限；变更只在当前引擎内存中生效。
    fn write(&self, _change: StorageChange) -> Result<(), String> {
        Err("原生 nsh/storage 不持久化；请使用受控 host.call 的 storage 权限".to_owned())
    }
}

/// 受控宿主服务端口；默认实现全部返回 unsupported，迫使调用方显式接入敏感能力。
pub trait HostServices: Send + Sync {
    /// 读取剪贴板文本；仅权限核验通过后由运行时调用。
    fn clipboard_read_text(
        &self,
        _context: &HostServiceContext,
    ) -> HostServiceResult<Option<String>> {
        Err(HostServiceError::unsupported("clipboard.readText"))
    }

    /// 写入剪贴板文本；敏感标记由宿主继续传递给系统剪贴板服务。
    fn clipboard_write_text(
        &self,
        _context: &HostServiceContext,
        _text: &str,
        _sensitive: bool,
    ) -> HostServiceResult<()> {
        Err(HostServiceError::unsupported("clipboard.writeText"))
    }

    /// 写入剪贴板图片句柄；不允许插件提供裸字节或路径。
    fn clipboard_write_image(
        &self,
        _context: &HostServiceContext,
        _handle_id: &str,
        _sensitive: bool,
    ) -> HostServiceResult<()> {
        Err(HostServiceError::unsupported("clipboard.writeImage"))
    }

    /// 直接复制插件生成的 PNG 字节；实现负责有界 PNG 校验与敏感标记透传。
    fn clipboard_write_png(
        &self,
        _context: &HostServiceContext,
        _base64: &str,
        _sensitive: bool,
    ) -> HostServiceResult<()> {
        Err(HostServiceError::unsupported("clipboard.writePng"))
    }

    /// 受控剪贴板历史服务；`op` 与有界 JSON `payload` 已通过 v1 契约校验，
    /// 权限、单独授权、活请求与实际执行由宿主服务实现负责，默认明确拒绝。
    fn clipboard_history(
        &self,
        _context: &HostServiceContext,
        _op: &str,
        _payload: &str,
    ) -> HostServiceResult<String> {
        Err(HostServiceError::unsupported("clipboard.history"))
    }

    /// 读取插件隔离存储中的一个键，不存在返回 None。
    fn storage_get(
        &self,
        _context: &HostServiceContext,
        _key: &str,
    ) -> HostServiceResult<Option<String>> {
        Err(HostServiceError::unsupported("storage.get"))
    }

    /// 写入插件隔离存储；实现必须把数据限制在插件自己的命名空间。
    fn storage_set(
        &self,
        _context: &HostServiceContext,
        _key: &str,
        _value: &str,
    ) -> HostServiceResult<()> {
        Err(HostServiceError::unsupported("storage.set"))
    }

    /// 删除插件隔离存储中的键；不存在视为成功。
    fn storage_delete(&self, _context: &HostServiceContext, _key: &str) -> HostServiceResult<()> {
        Err(HostServiceError::unsupported("storage.delete"))
    }

    /// 列出插件隔离存储键，支持可选前缀过滤，返回升序键列表。
    fn storage_list(
        &self,
        _context: &HostServiceContext,
        _prefix: Option<&str>,
    ) -> HostServiceResult<Vec<String>> {
        Err(HostServiceError::unsupported("storage.list"))
    }

    /// 让用户逐次选择待打开文件，返回宿主签发的资源句柄。
    fn files_pick(
        &self,
        _context: &HostServiceContext,
        _extensions: Option<&[String]>,
    ) -> HostServiceResult<Vec<ResourceHandle>> {
        Err(HostServiceError::unsupported("files.pick"))
    }

    /// 让用户逐次选择保存位置，返回宿主签发的写入句柄。
    fn files_save(
        &self,
        _context: &HostServiceContext,
        _suggested_name: &str,
        _mime: Option<&str>,
    ) -> HostServiceResult<ResourceHandle> {
        Err(HostServiceError::unsupported("files.save"))
    }

    /// 按句柄有界读取文本；运行时已交给合同校验参数上限。
    fn files_read_text(
        &self,
        _context: &HostServiceContext,
        _handle_id: &str,
        _max_bytes: Option<i64>,
    ) -> HostServiceResult<FileReadTextOutput> {
        Err(HostServiceError::unsupported("files.readText"))
    }

    /// 按句柄有界读取字节并返回标准 Base64。
    fn files_read_bytes(
        &self,
        _context: &HostServiceContext,
        _handle_id: &str,
        _offset: Option<i64>,
        _max_bytes: Option<i64>,
    ) -> HostServiceResult<FileReadBytesOutput> {
        Err(HostServiceError::unsupported("files.readBytes"))
    }

    /// 按保存句柄写入文本，返回实际字节数与 SHA-256。
    fn files_write_text(
        &self,
        _context: &HostServiceContext,
        _handle_id: &str,
        _text: &str,
        _append: bool,
    ) -> HostServiceResult<FileWriteOutput> {
        Err(HostServiceError::unsupported("files.writeText"))
    }

    /// 按保存句柄写入 Base64 字节，返回实际字节数与 SHA-256。
    fn files_write_bytes(
        &self,
        _context: &HostServiceContext,
        _handle_id: &str,
        _base64: &str,
        _append: bool,
    ) -> HostServiceResult<FileWriteOutput> {
        Err(HostServiceError::unsupported("files.writeBytes"))
    }

    /// 通过宿主受控 HTTP 栈抓取授权域名的 HTTPS 资源。
    fn network_fetch(
        &self,
        _context: &HostServiceContext,
        _url: &str,
        _method: &str,
    ) -> HostServiceResult<NetworkFetchOutput> {
        Err(HostServiceError::unsupported("network.fetch"))
    }

    /// 从系统安全随机源读取 1–1024 字节；关联 ID 生成器不能替代本方法。
    fn random_bytes(
        &self,
        _context: &HostServiceContext,
        _length: usize,
    ) -> HostServiceResult<Vec<u8>> {
        Err(HostServiceError::unsupported("random.bytes"))
    }

    /// 读取插件设置命名空间中的键。
    fn settings_get(
        &self,
        _context: &HostServiceContext,
        _key: &str,
    ) -> HostServiceResult<Option<String>> {
        Err(HostServiceError::unsupported("settings.get"))
    }

    /// 写入插件设置命名空间。
    fn settings_set(
        &self,
        _context: &HostServiceContext,
        _key: &str,
        _value: &str,
    ) -> HostServiceResult<()> {
        Err(HostServiceError::unsupported("settings.set"))
    }

    /// 把受控调用交给目标插件；运行时已核验 command.invoke 权限与目标参数。
    fn command_invoke(
        &self,
        _context: &HostServiceContext,
        _target_plugin: &str,
        _command_id: &str,
    ) -> HostServiceResult<()> {
        Err(HostServiceError::unsupported("command.invoke"))
    }

    /// 请求宿主确认对话框；无界面自动化环境可拒绝或返回预设结果。
    fn dialog_confirm(
        &self,
        _context: &HostServiceContext,
        _title: &str,
        _message: &str,
        _confirm_label: Option<&str>,
        _cancel_label: Option<&str>,
    ) -> HostServiceResult<bool> {
        Err(HostServiceError::unsupported("dialog.confirm"))
    }

    /// 请求宿主显示通知；不直接调用平台通知 API。
    fn notification_show(
        &self,
        _context: &HostServiceContext,
        _title: &str,
        _body: &str,
    ) -> HostServiceResult<()> {
        Err(HostServiceError::unsupported("notification.show"))
    }

    /// 请求宿主确认后打开 HTTPS 链接；返回是否实际确认并打开，默认拒绝且不打开。
    fn app_open_url(&self, _context: &HostServiceContext, _url: &str) -> HostServiceResult<bool> {
        Err(HostServiceError::unsupported("app.openUrl"))
    }
}

/// 默认受控服务：只提供插件隔离数据目录下的 storage/settings JSON 存储。
///
/// 其他敏感能力保持 unsupported，避免 P13 在测试或宿主误接时触碰真实剪贴板、
/// 文件选择器、网络或系统通知。存储路径固定使用 `context.data_dir/runtime-host/`，
/// 该目录来自 P11 的插件独立数据目录，不读写用户全局设置或其他插件数据。
#[derive(Debug, Default)]
pub struct LocalHostServices;

static LOCAL_STORE_LOCK: Mutex<()> = Mutex::new(());
static LOCAL_STORE_TMP: AtomicU64 = AtomicU64::new(1);

impl LocalHostServices {
    /// 创建无状态本地服务；每个调用都根据传入上下文解析隔离路径。
    pub fn new() -> Self {
        Self
    }

    /// 读取某个隔离 JSON 对象文件；损坏时返回 internal，不静默覆盖原件。
    fn load_map(path: &PathBuf) -> HostServiceResult<BTreeMap<String, String>> {
        match fs::read(path) {
            Ok(bytes) => serde_json::from_slice(&bytes).map_err(|error| {
                HostServiceError::new(ErrorCode::Internal, format!("隔离存储文件损坏：{error}"))
            }),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(BTreeMap::new()),
            Err(error) => Err(HostServiceError::new(
                ErrorCode::Internal,
                format!("读取隔离存储失败：{error}"),
            )),
        }
    }

    /// 原子写回隔离 JSON 对象文件；先写同目录临时文件再替换，避免半写状态。
    fn save_map(path: &PathBuf, map: &BTreeMap<String, String>) -> HostServiceResult<()> {
        let parent = path
            .parent()
            .ok_or_else(|| HostServiceError::new(ErrorCode::Internal, "隔离存储路径缺少父目录"))?;
        fs::create_dir_all(parent).map_err(|error| {
            HostServiceError::new(
                ErrorCode::Internal,
                format!("创建隔离存储目录失败：{error}"),
            )
        })?;
        let bytes = serde_json::to_vec(map).map_err(|error| {
            HostServiceError::new(ErrorCode::Internal, format!("序列化隔离存储失败：{error}"))
        })?;
        let seq = LOCAL_STORE_TMP.fetch_add(1, Ordering::Relaxed);
        let tmp = parent.join(format!(
            "{}.tmp-{}-{seq}",
            path.file_name()
                .and_then(|name| name.to_str())
                .unwrap_or("store"),
            std::process::id()
        ));
        fs::write(&tmp, bytes).map_err(|error| {
            HostServiceError::new(ErrorCode::Internal, format!("写入隔离存储失败：{error}"))
        })?;
        fs::rename(&tmp, path).map_err(|error| {
            let _ = fs::remove_file(&tmp);
            HostServiceError::new(
                ErrorCode::Internal,
                format!("替换隔离存储文件失败：{error}"),
            )
        })
    }

    /// 解析存储文件路径；所有键只存在值里，不参与路径拼接。
    fn store_path(context: &HostServiceContext, file: &str) -> PathBuf {
        context.data_dir.join("runtime-host").join(file)
    }

    /// 通用读取；持进程内锁避免同一文件的并发读改写互相覆盖。
    fn read_entry(
        context: &HostServiceContext,
        file: &str,
        key: &str,
    ) -> HostServiceResult<Option<String>> {
        let _guard = LOCAL_STORE_LOCK
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let path = Self::store_path(context, file);
        Ok(Self::load_map(&path)?.get(key).cloned())
    }

    /// 通用写入；空值按普通字符串保存，不把内容写进日志。
    fn write_entry(
        context: &HostServiceContext,
        file: &str,
        key: &str,
        value: Option<&str>,
    ) -> HostServiceResult<()> {
        let _guard = LOCAL_STORE_LOCK
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let path = Self::store_path(context, file);
        let mut map = Self::load_map(&path)?;
        match value {
            Some(value) => {
                map.insert(key.to_owned(), value.to_owned());
            }
            None => {
                map.remove(key);
            }
        }
        Self::save_map(&path, &map)
    }

    /// 前缀列出键；结果排序保证跨平台一致。
    fn list_entries(
        context: &HostServiceContext,
        file: &str,
        prefix: Option<&str>,
    ) -> HostServiceResult<Vec<String>> {
        let _guard = LOCAL_STORE_LOCK
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let path = Self::store_path(context, file);
        let map = Self::load_map(&path)?;
        Ok(map
            .keys()
            .filter(|key| prefix.is_none_or(|prefix| key.starts_with(prefix)))
            .cloned()
            .collect())
    }
}

impl HostServices for LocalHostServices {
    /// 存储读取走隔离目录 `storage.json`，不读取其他插件数据。
    fn storage_get(
        &self,
        context: &HostServiceContext,
        key: &str,
    ) -> HostServiceResult<Option<String>> {
        Self::read_entry(context, "storage.json", key)
    }

    /// 存储写入走隔离目录 `storage.json`，值可为任意文本。
    fn storage_set(
        &self,
        context: &HostServiceContext,
        key: &str,
        value: &str,
    ) -> HostServiceResult<()> {
        Self::write_entry(context, "storage.json", key, Some(value))
    }

    /// 存储删除在键不存在时仍幂等成功。
    fn storage_delete(&self, context: &HostServiceContext, key: &str) -> HostServiceResult<()> {
        Self::write_entry(context, "storage.json", key, None)
    }

    /// 存储列表按前缀过滤并升序返回。
    fn storage_list(
        &self,
        context: &HostServiceContext,
        prefix: Option<&str>,
    ) -> HostServiceResult<Vec<String>> {
        Self::list_entries(context, "storage.json", prefix)
    }

    /// 设置读取与 storage 分开文件，避免用户数据与设置混写。
    fn settings_get(
        &self,
        context: &HostServiceContext,
        key: &str,
    ) -> HostServiceResult<Option<String>> {
        Self::read_entry(context, "settings.json", key)
    }

    /// 设置写入独立 `settings.json`，仍限定在插件自己的数据目录内。
    fn settings_set(
        &self,
        context: &HostServiceContext,
        key: &str,
        value: &str,
    ) -> HostServiceResult<()> {
        Self::write_entry(context, "settings.json", key, Some(value))
    }
}
