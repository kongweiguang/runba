// @author kongweiguang

//! 桌面受控资源签发与宿主服务包装：用户显式拖入/选择的文件或图片由宿主签发
//! 一次性资源句柄交给插件，插件只能按句柄读取，不接触真实路径；P12/P13 其余能力
//! 仍委托 P17h `HostServiceStack` 与 P17k 原生绑定，不复制权限系统。

use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use runba_contracts::{
    Context, ContextKind, ErrorCode, HostCall, HostMethod, MimeType, Permission, ResourceHandle,
    ResourceKind, ResourceOrigin, Uuid,
};
use runba_nsh_runtime::{
    FileReadBytesOutput, FileReadTextOutput, FileWriteOutput, HostServiceContext, HostServiceError,
    HostServiceResult, HostServices, NetworkFetchOutput,
};
use runba_plugin_host::{ClipboardBackend, ClipboardImage, HostAccessContext, HostServiceStack};
use runba_plugin_manager::{AuthorizationSnapshot, PluginManager};
use runba_script_runtime::{HostCallContext, HostCallError, HostCallHandler};
use serde_json::{Value, json};

const MAX_RESOURCE_BYTES: u64 = 268_435_456;
const MAX_READ_TEXT_BYTES: usize = 1_048_576;
const MAX_READ_BYTES: usize = 4_194_304;
const MAX_CLIPBOARD_IMAGE_BYTES: u64 = 16 * 1024 * 1024;
/// 未选中动作前剪贴板图片暂存上限；超出时淘汰最旧项，防止连续粘贴放大内存。
const MAX_STAGED_CLIPBOARD_IMAGES: usize = 4;
/// 剪贴板图片暂存 TTL；用户清空上下文/窗口隐藏后未及时消费的暂存条目按此过期。
const STAGED_CLIPBOARD_IMAGE_TTL: Duration = Duration::from_secs(300);
/// 剪贴板图片未提供合法展示名时的中性默认名。
const DEFAULT_CLIPBOARD_IMAGE_NAME: &str = "clipboard.png";

/// 显式资源数据来源：文件句柄仍从磁盘有界读取；剪贴板图片把已由显式粘贴端口
/// 验证过的字节保存在宿主内存，避免落盘临时文件或把路径暴露给插件。
#[derive(Clone)]
enum ExplicitResourceSource {
    File(PathBuf),
    ClipboardImage(Arc<[u8]>),
}

/// 剪贴板图片的短暂暂存记录；只用于从前台上下文切换到用户选中动作时签发
/// 绑定插件/版本/代次的真实资源句柄，不写入磁盘、历史或日志。
#[derive(Clone)]
struct StagedClipboardImage {
    name: String,
    mime: String,
    bytes: Arc<[u8]>,
    created_at: Instant,
    expires_at: Instant,
}

/// 桌面签发的受控资源记录；真实路径只停留在宿主内存，句柄记录绑定插件/版本/授权代次。
#[derive(Clone)]
pub struct ExplicitResource {
    plugin_id: String,
    plugin_version: String,
    epoch: u64,
    source: ExplicitResourceSource,
    handle: ResourceHandle,
}

impl ExplicitResource {
    /// 按记录来源有界读取文本；剪贴板图片句柄只允许按字节读取，不伪造成 UTF-8。
    fn read_text(&self, max_bytes: Option<i64>) -> HostServiceResult<(String, bool, i64)> {
        match &self.source {
            ExplicitResourceSource::File(path) => read_text_bounded(path, max_bytes),
            ExplicitResourceSource::ClipboardImage(_) => Err(HostServiceError::new(
                ErrorCode::InvalidRequest,
                "图片资源不支持按文本读取",
            )),
        }
    }

    /// 按记录来源读取有界字节；内存图片与磁盘文件共用偏移、截断与大小语义。
    fn read_bytes(
        &self,
        offset: Option<i64>,
        max_bytes: Option<i64>,
    ) -> HostServiceResult<(Vec<u8>, bool, i64)> {
        match &self.source {
            ExplicitResourceSource::File(path) => read_bytes_bounded(path, offset, max_bytes),
            ExplicitResourceSource::ClipboardImage(bytes) => {
                read_memory_bytes_bounded(bytes, offset, max_bytes)
            }
        }
    }

    /// 读取图片句柄完整字节并复核 16 MiB 上限；内存来源直接复制已验证的暂存字节。
    fn read_image_bytes(&self) -> HostServiceResult<Vec<u8>> {
        match &self.source {
            ExplicitResourceSource::File(path) => read_image_bounded(path, self.handle.size),
            ExplicitResourceSource::ClipboardImage(bytes) => {
                if bytes.is_empty()
                    || bytes.len() as u64 > MAX_CLIPBOARD_IMAGE_BYTES
                    || bytes.len() != self.handle.size as usize
                {
                    return Err(HostServiceError::new(
                        ErrorCode::ResourceLimit,
                        "图片超过 16 MiB 剪贴板上限",
                    ));
                }
                Ok(bytes.to_vec())
            }
        }
    }
}

/// 进程内显式资源表；停止/卸载/更新/重载后按活动版本清理，避免旧句柄跨生命周期复用。
#[derive(Default)]
pub struct ExplicitResources {
    handles: Mutex<HashMap<String, ExplicitResource>>,
    staged_clipboard: Mutex<HashMap<String, StagedClipboardImage>>,
}

impl ExplicitResources {
    /// 创建空资源表；新桌面会话不继承旧进程句柄。
    pub fn new() -> Self {
        Self::default()
    }

    /// 为用户显式提供的文件/图片上下文签发句柄并构造插件可见 Context。
    ///
    /// 文件/图片路径只接受绝对路径普通文件，拒绝符号链接、超限文件与不匹配图片类型；
    /// 剪贴板图片上下文使用宿主暂存令牌解析为内存图片句柄并标记来源 clipboard，任一
    /// 文件失败则不登记任何句柄，避免留下插件永远收不到的路径或内容记录。
    pub fn issue_launcher_context(
        &self,
        plugin_id: &str,
        plugin_version: &str,
        epoch: u64,
        context: &runba_launcher_view::LauncherContext,
    ) -> Result<Context, String> {
        use runba_launcher_view::ContextKind as UiKind;
        let now = Instant::now();
        self.prune_staged_clipboard_at(now);
        if context.kind == UiKind::Image
            && context.origin_paths.is_empty()
            && context.input.trim().is_empty()
        {
            let stage_id = context
                .handle
                .as_deref()
                .ok_or_else(|| "剪贴板图片缺少暂存句柄".to_owned())?;
            let staged = lock(&self.staged_clipboard)
                .get(stage_id)
                .cloned()
                .ok_or_else(|| "剪贴板图片已过期或已被替换，请重新粘贴".to_owned())?;
            let handle = ResourceHandle {
                id: Uuid(runba_plugin_host::new_uuid()),
                kind: ResourceKind::Image,
                name: staged.name.clone(),
                mime: MimeType(staged.mime.clone()),
                size: u32::try_from(staged.bytes.len())
                    .map_err(|_| "资源大小超过协议字段上限".to_owned())?,
                sha256: None,
                origin: ResourceOrigin::Clipboard,
            };
            runba_contracts::validate_resource_handle(&handle)
                .map_err(|_| "资源元数据不符合 v1 契约".to_owned())?;
            let record = ExplicitResource {
                plugin_id: plugin_id.to_owned(),
                plugin_version: plugin_version.to_owned(),
                epoch,
                source: ExplicitResourceSource::ClipboardImage(staged.bytes),
                handle: handle.clone(),
            };
            lock(&self.handles).insert(handle.id.as_str().to_owned(), record);
            return Ok(Context {
                kind: ContextKind::Image,
                handle: Some(handle),
                handles: None,
                text: None,
                url: None,
            });
        }
        let paths: Vec<String> = if context.origin_paths.is_empty() {
            if context.input.trim().is_empty() {
                Vec::new()
            } else {
                vec![context.input.trim().to_owned()]
            }
        } else {
            context.origin_paths.clone()
        };
        if paths.is_empty() {
            return Err("文件/图片上下文缺少受控资源路径".to_owned());
        }
        if paths.len() > 100 {
            return Err("一次最多处理 100 个文件".to_owned());
        }
        let (kind, expected_image) = match context.kind {
            UiKind::Image => (ResourceKind::Image, true),
            UiKind::File => (ResourceKind::File, false),
            UiKind::Files => (ResourceKind::File, false),
            _ => return Err("当前上下文类型不需要文件资源句柄".to_owned()),
        };
        let mut records = Vec::with_capacity(paths.len());
        for raw in &paths {
            let path = PathBuf::from(raw);
            if raw.trim().is_empty() || !path.is_absolute() {
                return Err("资源路径必须是绝对路径".to_owned());
            }
            let metadata = fs::symlink_metadata(&path)
                .map_err(|_| "待处理的资源文件不存在或不可访问".to_owned())?;
            if metadata.file_type().is_symlink() || !metadata.is_file() {
                return Err("待处理资源必须是普通文件，不能是符号链接或目录".to_owned());
            }
            if metadata.len() > MAX_RESOURCE_BYTES {
                return Err("资源大小超过 256 MiB 上限".to_owned());
            }
            let name = validate_display_name(&path)?;
            let mime = infer_mime(&path);
            if expected_image && !mime.starts_with("image/") {
                return Err("图片上下文只接受图片文件".to_owned());
            }
            if expected_image && mime == "image/svg+xml" {
                return Err("不支持将 SVG 作为受控图片交给插件".to_owned());
            }
            let handle = ResourceHandle {
                id: Uuid(runba_plugin_host::new_uuid()),
                kind,
                name,
                mime: MimeType(mime),
                size: u32::try_from(metadata.len())
                    .map_err(|_| "资源大小超过协议字段上限".to_owned())?,
                sha256: None,
                origin: ResourceOrigin::Drop,
            };
            runba_contracts::validate_resource_handle(&handle)
                .map_err(|_| "资源元数据不符合 v1 契约".to_owned())?;
            records.push(ExplicitResource {
                plugin_id: plugin_id.to_owned(),
                plugin_version: plugin_version.to_owned(),
                epoch,
                source: ExplicitResourceSource::File(path),
                handle,
            });
        }
        let handles: Vec<ResourceHandle> =
            records.iter().map(|record| record.handle.clone()).collect();
        {
            let mut table = lock(&self.handles);
            for record in &records {
                table.insert(record.handle.id.as_str().to_owned(), record.clone());
            }
        }
        let (handle, handles_field) = match context.kind {
            UiKind::Files => (None, Some(handles)),
            _ => (handles.into_iter().next(), None),
        };
        Ok(Context {
            kind: match context.kind {
                UiKind::Image => ContextKind::Image,
                UiKind::File => ContextKind::File,
                UiKind::Files => ContextKind::Files,
                _ => unreachable!("上下文类型已在上方筛选"),
            },
            handle,
            handles: handles_field,
            text: None,
            url: None,
        })
    }

    /// 暂存显式粘贴的剪贴板图片并返回不透明令牌；仅测试与宿主内部使用，插件不可见。
    /// 暂存字节只留在内存，超时或超过数量上限时清除最旧项。
    #[cfg(test)]
    pub fn stage_clipboard_image(
        &self,
        name: &str,
        mime: &str,
        bytes: Vec<u8>,
    ) -> Result<String, String> {
        self.stage_clipboard_image_at(name, mime, bytes, Instant::now(), false)
    }

    /// 替换为新粘贴的剪贴板图片：先完成新图校验，再一次性清掉旧暂存，避免新内容
    /// 无效时破坏仍显示的旧上下文。返回新暂存令牌。
    pub fn replace_staged_clipboard_image(
        &self,
        name: &str,
        mime: &str,
        bytes: Vec<u8>,
    ) -> Result<String, String> {
        self.stage_clipboard_image_at(name, mime, bytes, Instant::now(), true)
    }

    /// 暂存实现；单元测试可注入时间验证 TTL，替换模式在同把锁内清空旧暂存。
    fn stage_clipboard_image_at(
        &self,
        name: &str,
        mime: &str,
        bytes: Vec<u8>,
        now: Instant,
        replace: bool,
    ) -> Result<String, String> {
        if bytes.is_empty() {
            return Err("剪贴板图片内容为空".to_owned());
        }
        if bytes.len() as u64 > MAX_CLIPBOARD_IMAGE_BYTES {
            return Err("剪贴板图片超过 16 MiB 上限".to_owned());
        }
        let mime = normalize_clipboard_image_mime(mime)?;
        let name = normalize_clipboard_image_name(name, &mime);
        let id = runba_plugin_host::new_uuid();
        let mut staged = lock(&self.staged_clipboard);
        if replace {
            staged.clear();
        } else {
            prune_staged_clipboard(&mut staged, now);
            if staged.len() >= MAX_STAGED_CLIPBOARD_IMAGES
                && let Some(oldest) = staged
                    .iter()
                    .min_by_key(|(_, entry)| entry.created_at)
                    .map(|(key, _)| key.clone())
            {
                staged.remove(&oldest);
            }
        }
        staged.insert(
            id.clone(),
            StagedClipboardImage {
                name,
                mime,
                bytes: Arc::from(bytes),
                created_at: now,
                expires_at: now + STAGED_CLIPBOARD_IMAGE_TTL,
            },
        );
        Ok(id)
    }

    /// 清除所有尚未签发句柄的剪贴板图片暂存；新的文本/文件粘贴成功或退出时调用。
    pub fn clear_staged_clipboard(&self) {
        lock(&self.staged_clipboard).clear();
    }

    /// 当前未过期的剪贴板图片暂存数量；验收用于确认替换、过期与退出回收。
    pub fn staged_clipboard_count(&self) -> usize {
        let mut staged = lock(&self.staged_clipboard);
        prune_staged_clipboard(&mut staged, Instant::now());
        staged.len()
    }

    /// 清理已过期剪贴板图片暂存；只影响尚未签发句柄的暂存条目。
    pub fn prune_expired_staged_clipboard(&self) {
        self.prune_staged_clipboard_at(Instant::now());
    }

    /// 按注入时间清理过期剪贴板图片暂存；只影响未签发句柄的暂存条目。
    fn prune_staged_clipboard_at(&self, now: Instant) {
        let mut staged = lock(&self.staged_clipboard);
        prune_staged_clipboard(&mut staged, now);
    }

    /// 清空全部显式句柄与剪贴板图片暂存；宿主退出或数据库恢复前调用。
    pub fn clear(&self) {
        lock(&self.handles).clear();
        lock(&self.staged_clipboard).clear();
    }

    /// 查询句柄是否由桌面显式资源表签发；否则由 P17h 内部句柄表处理。
    pub fn contains(&self, handle_id: &str) -> bool {
        lock(&self.handles).contains_key(handle_id)
    }

    /// 按插件/版本/代次查找只读句柄；错误不包含真实路径。
    fn lookup(
        &self,
        handle_id: &str,
        plugin_id: &str,
        plugin_version: &str,
        epoch: u64,
    ) -> HostServiceResult<ExplicitResource> {
        let record = lock(&self.handles)
            .get(handle_id)
            .cloned()
            .ok_or_else(|| HostServiceError::new(ErrorCode::NotFound, "资源句柄不存在或已失效"))?;
        if record.plugin_id != plugin_id || record.epoch != epoch {
            return Err(HostServiceError::new(
                ErrorCode::PermissionDenied,
                "资源句柄不属于当前插件或授权代次",
            ));
        }
        if record.plugin_version != plugin_version {
            return Err(HostServiceError::new(
                ErrorCode::PermissionDenied,
                "资源句柄版本与当前插件版本不一致",
            ));
        }
        Ok(record)
    }

    /// 撤销指定插件全部显式句柄；权限撤销或生命周期停止时调用。
    pub fn revoke_plugin(&self, plugin_id: &str) {
        lock(&self.handles).retain(|_, record| record.plugin_id != plugin_id);
    }

    /// 清理已禁用/卸载/升级插件的显式句柄；由插件命令刷新或窗口事件触发。
    pub fn prune_active(&self, active: &HashMap<String, String>) {
        lock(&self.handles).retain(|_, record| {
            active
                .get(&record.plugin_id)
                .is_some_and(|version| version == &record.plugin_version)
        });
    }

    /// 当前有效句柄数；验收用于确认退出/禁用后没有残留路径记录。
    pub fn len(&self) -> usize {
        lock(&self.handles).len()
    }
}

/// 校验展示文件名：必须纯文件名且不含路径分隔符/控制字符，避免向插件回显目录。
fn validate_display_name(path: &Path) -> Result<String, String> {
    let raw = path
        .file_name()
        .and_then(|value| value.to_str())
        .ok_or_else(|| "资源文件名无法识别".to_owned())?;
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed != raw
        || trimmed == "."
        || trimmed == ".."
        || trimmed.contains('/')
        || trimmed.contains('\\')
        || trimmed.contains(':')
        || trimmed.chars().any(char::is_control)
    {
        return Err("资源文件名不符合纯展示名规则".to_owned());
    }
    Ok(trimmed.to_owned())
}

/// 清理过期的剪贴板图片暂存；调用方持有暂存表锁，保证过期判定与移除原子。
fn prune_staged_clipboard(staged: &mut HashMap<String, StagedClipboardImage>, now: Instant) {
    staged.retain(|_, entry| entry.expires_at > now);
}

/// 校验并归一化剪贴板图片 MIME；只接受安全位图类型，拒绝 SVG 等需要解释器的格式。
fn normalize_clipboard_image_mime(raw: &str) -> Result<String, String> {
    let mime = raw
        .split(';')
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    match mime.as_str() {
        "image/png" | "image/jpeg" | "image/jpg" | "image/bmp" | "image/x-ms-bmp" | "image/gif"
        | "image/webp" => Ok(mime),
        _ => Err("剪贴板图片仅支持 PNG、JPEG、BMP、GIF 与 WebP".to_owned()),
    }
}

/// 过滤剪贴板图片展示名：合法纯文件名保留，空值/路径/控制字符回退中性默认名，
/// 防止异常后端把目录或换行带进标签；真实路径不会出现在图片资源模型中。
fn normalize_clipboard_image_name(raw: &str, mime: &str) -> String {
    let trimmed = raw.trim();
    if !trimmed.is_empty()
        && !trimmed.contains(['/', '\\', ':'])
        && let Ok(valid) = validate_display_name(Path::new(trimmed))
    {
        return valid;
    }
    match mime {
        "image/jpeg" | "image/jpg" => "clipboard.jpg".to_owned(),
        "image/bmp" | "image/x-ms-bmp" => "clipboard.bmp".to_owned(),
        "image/gif" => "clipboard.gif".to_owned(),
        "image/webp" => "clipboard.webp".to_owned(),
        _ => DEFAULT_CLIPBOARD_IMAGE_NAME.to_owned(),
    }
}

/// 按扩展名推断 MIME；与 P17h 保持一致，未知类型回退二进制流。
fn infer_mime(path: &Path) -> String {
    let extension = path
        .extension()
        .and_then(|value| value.to_str())
        .map(str::to_ascii_lowercase)
        .unwrap_or_default();
    match extension.as_str() {
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "webp" => "image/webp",
        "gif" => "image/gif",
        "bmp" => "image/bmp",
        "svg" => "image/svg+xml",
        "txt" | "log" => "text/plain",
        "md" => "text/markdown",
        "json" => "application/json",
        "csv" => "text/csv",
        "html" | "htm" => "text/html",
        "xml" => "application/xml",
        "pdf" => "application/pdf",
        "zip" => "application/zip",
        _ => "application/octet-stream",
    }
    .to_owned()
}

/// 校验当前授权快照、版本、代次、冻结 grants、命令级权限与实时权限。
///
/// 显式资源绕开 P17h 内部资源表，因此在本包装层重做与 P17h `authorize` 同等约束，
/// 避免因 UI 包装而放大插件权限或接受旧代次句柄。
#[allow(clippy::too_many_arguments)]
fn authorize(
    manager: &PluginManager,
    plugin_id: &str,
    plugin_version: &str,
    command_id: &str,
    base: &str,
    required_epoch: u64,
    frozen_grants: Option<&[Permission]>,
) -> HostServiceResult<AuthorizationSnapshot> {
    let snapshot = manager.authorization(plugin_id).map_err(|_| {
        HostServiceError::new(ErrorCode::PermissionDenied, "插件当前未激活或授权不可用")
    })?;
    if !snapshot.effective
        || snapshot.plugin_version != plugin_version
        || snapshot.epoch != required_epoch
    {
        return Err(HostServiceError::new(
            ErrorCode::PermissionDenied,
            "插件授权状态、版本或代次已变化，请重新解析运行时",
        ));
    }
    if !snapshot.effective_granted.iter().any(|grant| grant == base) {
        return Err(HostServiceError::new(
            ErrorCode::PermissionDenied,
            format!("缺少当前生效的 {base} 权限"),
        ));
    }
    if let Some(frozen) = frozen_grants
        && !frozen.iter().any(|grant| grant.as_str() == base)
    {
        return Err(HostServiceError::new(
            ErrorCode::PermissionDenied,
            format!("当前命令的 {base} 权限已被收窄或未获运行时授权"),
        ));
    }
    let details = manager
        .get_plugin(plugin_id)
        .map_err(|_| HostServiceError::new(ErrorCode::PermissionDenied, "插件当前不可用"))?;
    let command = details
        .manifest
        .commands
        .iter()
        .find(|command| command.id.as_str() == command_id)
        .ok_or_else(|| {
            HostServiceError::new(ErrorCode::InvalidRequest, "当前命令不在插件清单中")
        })?;
    if let Some(permissions) = &command.permissions
        && !permissions.iter().any(|grant| grant.as_str() == base)
    {
        return Err(HostServiceError::new(
            ErrorCode::PermissionDenied,
            format!("当前命令未声明 {base} 权限"),
        ));
    }
    if !manager.has_permission(plugin_id, base) {
        return Err(HostServiceError::new(
            ErrorCode::PermissionDenied,
            format!("缺少当前生效的 {base} 权限"),
        ));
    }
    Ok(snapshot)
}

/// 校验 P13 NSH 上下文数据目录与存储命名空间，与 P17h `ensure_live` 保持同一约束。
fn validate_nsh_context(
    manager: &PluginManager,
    context: &HostServiceContext,
) -> HostServiceResult<()> {
    let expected = manager.plugin_data_dir(&context.plugin_id).map_err(|_| {
        HostServiceError::new(
            ErrorCode::PermissionDenied,
            "插件未安装或当前不可访问独立数据目录",
        )
    })?;
    if !expected.is_absolute() || !context.data_dir.is_absolute() || context.data_dir != expected {
        return Err(HostServiceError::new(
            ErrorCode::PermissionDenied,
            "插件数据目录与 P11 隔离记录不一致",
        ));
    }
    if context.storage_namespace != format!("plugin:{}", context.plugin_id)
        || context.settings_namespace != format!("plugin-settings:{}", context.plugin_id)
    {
        return Err(HostServiceError::new(
            ErrorCode::PermissionDenied,
            "插件存储或设置命名空间与 P11 记录不一致",
        ));
    }
    Ok(())
}

/// 有界读取文本：默认/最大 1 MiB，截断回退 UTF-8 字符边界，非法文本拒绝。
fn read_text_bounded(
    path: &Path,
    max_bytes: Option<i64>,
) -> HostServiceResult<(String, bool, i64)> {
    let limit = max_bytes
        .map(|value| value.clamp(1, MAX_READ_TEXT_BYTES as i64) as usize)
        .unwrap_or(MAX_READ_TEXT_BYTES);
    let metadata = fs::symlink_metadata(path)
        .map_err(|_| HostServiceError::new(ErrorCode::NotFound, "待读取文件不存在或不可访问"))?;
    if metadata.file_type().is_symlink() || !metadata.is_file() {
        return Err(HostServiceError::new(
            ErrorCode::InvalidRequest,
            "待读取路径必须是普通文件",
        ));
    }
    let size = metadata.len();
    let mut file = fs::File::open(path)
        .map_err(|_| HostServiceError::new(ErrorCode::Unavailable, "打开待读取文件失败"))?;
    let mut bytes = Vec::with_capacity(limit.min(size as usize));
    file.by_ref()
        .take(limit as u64)
        .read_to_end(&mut bytes)
        .map_err(|_| HostServiceError::new(ErrorCode::Unavailable, "读取文件失败"))?;
    let truncated = size > limit as u64;
    let text = match std::str::from_utf8(&bytes) {
        Ok(text) => text.to_owned(),
        Err(error) if truncated && error.error_len().is_none() => {
            let valid_up_to = error.valid_up_to();
            if bytes.len().saturating_sub(valid_up_to) > 3 {
                return Err(HostServiceError::new(
                    ErrorCode::InvalidRequest,
                    "文件内容不是合法 UTF-8 文本",
                ));
            }
            std::str::from_utf8(&bytes[..valid_up_to])
                .map(str::to_owned)
                .map_err(|_| {
                    HostServiceError::new(ErrorCode::InvalidRequest, "文件内容不是合法 UTF-8 文本")
                })?
        }
        Err(_) => {
            return Err(HostServiceError::new(
                ErrorCode::InvalidRequest,
                "文件内容不是合法 UTF-8 文本",
            ));
        }
    };
    Ok((text, truncated, i64::try_from(size).unwrap_or(i64::MAX)))
}

/// 有界读取字节：支持偏移与最多 4 MiB，返回字节、截断标记与完整大小。
fn read_bytes_bounded(
    path: &Path,
    offset: Option<i64>,
    max_bytes: Option<i64>,
) -> HostServiceResult<(Vec<u8>, bool, i64)> {
    let offset = offset.unwrap_or(0).max(0) as u64;
    let limit = max_bytes
        .map(|value| value.clamp(1, MAX_READ_BYTES as i64) as usize)
        .unwrap_or(MAX_READ_BYTES);
    let metadata = fs::symlink_metadata(path)
        .map_err(|_| HostServiceError::new(ErrorCode::NotFound, "待读取文件不存在或不可访问"))?;
    if metadata.file_type().is_symlink() || !metadata.is_file() {
        return Err(HostServiceError::new(
            ErrorCode::InvalidRequest,
            "待读取路径必须是普通文件",
        ));
    }
    let size = metadata.len();
    let mut file = fs::File::open(path)
        .map_err(|_| HostServiceError::new(ErrorCode::Unavailable, "打开待读取文件失败"))?;
    file.seek(SeekFrom::Start(offset))
        .map_err(|_| HostServiceError::new(ErrorCode::Unavailable, "定位文件读取位置失败"))?;
    let mut bytes = Vec::new();
    file.take(limit as u64)
        .read_to_end(&mut bytes)
        .map_err(|_| HostServiceError::new(ErrorCode::Unavailable, "读取文件失败"))?;
    let truncated = offset.saturating_add(bytes.len() as u64) < size;
    Ok((bytes, truncated, i64::try_from(size).unwrap_or(i64::MAX)))
}

/// 从内存图片读取有界字节片段；偏移/上限/截断与文件读取保持同一语义。
fn read_memory_bytes_bounded(
    bytes: &[u8],
    offset: Option<i64>,
    max_bytes: Option<i64>,
) -> HostServiceResult<(Vec<u8>, bool, i64)> {
    let offset = offset.unwrap_or(0).max(0);
    let start = usize::try_from(offset)
        .unwrap_or(usize::MAX)
        .min(bytes.len());
    let limit = max_bytes
        .map(|value| value.clamp(1, MAX_READ_BYTES as i64) as usize)
        .unwrap_or(MAX_READ_BYTES);
    let end = start.saturating_add(limit).min(bytes.len());
    let slice = bytes[start..end].to_vec();
    let truncated = start.saturating_add(slice.len()) < bytes.len();
    let size = i64::try_from(bytes.len())
        .map_err(|_| HostServiceError::new(ErrorCode::ResourceLimit, "资源大小超过协议字段上限"))?;
    Ok((slice, truncated, size))
}

/// 读取图片句柄完整字节（≤16 MiB）；错误不回显路径。
fn read_image_bounded(path: &Path, expected_size: u32) -> HostServiceResult<Vec<u8>> {
    let metadata = fs::symlink_metadata(path)
        .map_err(|_| HostServiceError::new(ErrorCode::NotFound, "图片资源不存在或不可访问"))?;
    if metadata.file_type().is_symlink() || !metadata.is_file() {
        return Err(HostServiceError::new(
            ErrorCode::InvalidRequest,
            "图片资源必须是普通文件",
        ));
    }
    if metadata.len() > MAX_CLIPBOARD_IMAGE_BYTES
        || u64::from(expected_size) > MAX_CLIPBOARD_IMAGE_BYTES
    {
        return Err(HostServiceError::new(
            ErrorCode::ResourceLimit,
            "图片超过 16 MiB 剪贴板上限",
        ));
    }
    let bytes = fs::read(path)
        .map_err(|_| HostServiceError::new(ErrorCode::Unavailable, "读取图片资源失败"))?;
    if bytes.len() as u64 > MAX_CLIPBOARD_IMAGE_BYTES {
        return Err(HostServiceError::new(
            ErrorCode::ResourceLimit,
            "图片超过 16 MiB 剪贴板上限",
        ));
    }
    Ok(bytes)
}

/// 读取 P12 JSON 参数中的可选整数；类型不符返回 invalid-request。
fn script_opt_i64(call: &HostCall, key: &str) -> Result<Option<i64>, HostCallError> {
    match call.args.get(key) {
        None => Ok(None),
        Some(value) => value.as_i64().map(Some).ok_or_else(|| {
            HostCallError::new(ErrorCode::InvalidRequest, format!("参数 {key} 必须是整数"))
        }),
    }
}

/// 把 HostServiceError 映射为 P12 HostCallError，保持稳定码与 retryable 标记。
fn host_call_error(error: HostServiceError) -> HostCallError {
    let mut mapped = HostCallError::new(error.code, error.message);
    if error.retryable {
        mapped = mapped.retryable(true);
    }
    mapped
}

/// P12 脚本命令宿主处理器：桌面显式资源句柄由本包装读取，其余全部委托 P17h 栈。
#[derive(Clone)]
pub struct DesktopHostCalls {
    inner: Arc<HostServiceStack>,
    manager: PluginManager,
    resources: Arc<ExplicitResources>,
    clipboard: Arc<dyn ClipboardBackend>,
}

impl DesktopHostCalls {
    /// 构造一次命令执行使用的处理器；共享同一显式资源表与平台剪贴板绑定。
    pub fn new(
        inner: Arc<HostServiceStack>,
        manager: PluginManager,
        resources: Arc<ExplicitResources>,
        clipboard: Arc<dyn ClipboardBackend>,
    ) -> Self {
        Self {
            inner,
            manager,
            resources,
            clipboard,
        }
    }

    /// 处理显式资源句柄的 files.readText/files.readBytes/clipboard.writeImage。
    fn call_explicit(
        &self,
        context: HostCallContext<'_>,
        call: &HostCall,
        handle_id: &str,
    ) -> Result<BTreeMap<String, Value>, HostCallError> {
        let descriptor = context.descriptor;
        let request = context.request;
        let base = match call.method {
            HostMethod::FilesReadText | HostMethod::FilesReadBytes => "files.open",
            HostMethod::ClipboardWriteImage => "clipboard.write",
            _ => {
                return Err(HostCallError::new(
                    ErrorCode::InvalidRequest,
                    "不支持的显式资源方法",
                ));
            }
        };
        if descriptor.plugin_id != request.plugin_id.as_str()
            || descriptor.authorization.epoch != request.generation
            || descriptor.version.is_empty()
        {
            return Err(HostCallError::new(
                ErrorCode::PermissionDenied,
                "请求与当前插件描述符代次不一致",
            ));
        }
        let record = self
            .resources
            .lookup(
                handle_id,
                &descriptor.plugin_id,
                &descriptor.version,
                descriptor.authorization.epoch,
            )
            .map_err(host_call_error)?;
        authorize(
            &self.manager,
            &descriptor.plugin_id,
            &descriptor.version,
            request.command_id.as_str(),
            base,
            record.epoch,
            Some(context.grants),
        )
        .map_err(host_call_error)?;
        let mut result = BTreeMap::new();
        match call.method {
            HostMethod::FilesReadText => {
                let max_bytes = script_opt_i64(call, "maxBytes")?;
                let (text, truncated, size) =
                    record.read_text(max_bytes).map_err(host_call_error)?;
                result.insert("text".to_owned(), json!(text));
                result.insert("truncated".to_owned(), json!(truncated));
                result.insert("size".to_owned(), json!(size));
            }
            HostMethod::FilesReadBytes => {
                let offset = script_opt_i64(call, "offset")?;
                let max_bytes = script_opt_i64(call, "maxBytes")?;
                let (bytes, truncated, size) = record
                    .read_bytes(offset, max_bytes)
                    .map_err(host_call_error)?;
                result.insert("base64".to_owned(), json!(STANDARD.encode(bytes)));
                result.insert("truncated".to_owned(), json!(truncated));
                result.insert("size".to_owned(), json!(size));
            }
            HostMethod::ClipboardWriteImage => {
                if record.handle.kind != ResourceKind::Image {
                    return Err(HostCallError::new(
                        ErrorCode::InvalidRequest,
                        "clipboard.writeImage 需要图片资源句柄",
                    ));
                }
                let sensitive = call
                    .args
                    .get("sensitive")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                let bytes = record.read_image_bytes().map_err(host_call_error)?;
                let access = HostAccessContext {
                    plugin_id: descriptor.plugin_id.clone(),
                    plugin_version: descriptor.version.clone(),
                    command_id: request.command_id.as_str().to_owned(),
                    request_id: request.request_id.as_str().to_owned(),
                    instance_id: request.instance_id.as_str().to_owned(),
                    generation: request.generation,
                    data_dir: descriptor.data_dir.clone(),
                    dark: self.inner.theme_dark(),
                };
                let image = ClipboardImage {
                    name: record.handle.name.clone(),
                    mime: record.handle.mime.as_str().to_owned(),
                    bytes,
                };
                self.clipboard
                    .write_image(&access, &image, sensitive)
                    .map_err(host_call_error)?;
            }
            _ => unreachable!("显式资源只拦截三种方法"),
        }
        Ok(result)
    }
}

impl HostCallHandler for DesktopHostCalls {
    /// 先识别桌面显式资源句柄；不是桌面签发的句柄时原样委托 P17h 服务栈。
    fn call(
        &self,
        context: HostCallContext<'_>,
        call: &HostCall,
    ) -> Result<BTreeMap<String, Value>, HostCallError> {
        let handle_id = match call.method {
            HostMethod::FilesReadText
            | HostMethod::FilesReadBytes
            | HostMethod::ClipboardWriteImage => call
                .args
                .get("handleId")
                .and_then(Value::as_str)
                .map(str::to_owned),
            _ => None,
        };
        if let Some(handle_id) = handle_id
            && self.resources.contains(&handle_id)
        {
            return self.call_explicit(context, call, &handle_id);
        }
        self.inner.call(context, call)
    }
}

#[derive(Clone)]
struct NshInner {
    stack: Arc<HostServiceStack>,
    manager: PluginManager,
}

/// P13 NSH 宿主服务包装：显式资源读取走桌面签发句柄，其余方法全部委托 P17h。
pub struct DesktopHostServices {
    resources: Arc<ExplicitResources>,
    clipboard: Arc<dyn ClipboardBackend>,
    inner: Mutex<Option<NshInner>>,
}

impl DesktopHostServices {
    /// 构造未挂接引擎的包装；引擎打开后再调用 `attach` 注入共享 P17h 栈。
    pub fn new(resources: Arc<ExplicitResources>, clipboard: Arc<dyn ClipboardBackend>) -> Self {
        Self {
            resources,
            clipboard,
            inner: Mutex::new(None),
        }
    }

    /// 挂接引擎打开后的共享栈与同一 P11 管理器；必须在使用前完成一次。
    pub fn attach(&self, stack: Arc<HostServiceStack>, manager: PluginManager) {
        *lock(&self.inner) = Some(NshInner { stack, manager });
    }

    /// 取当前内部栈克隆，避免持锁执行文件/系统调用阻塞其他线程。
    fn inner(&self) -> HostServiceResult<NshInner> {
        lock(&self.inner)
            .clone()
            .ok_or_else(|| HostServiceError::new(ErrorCode::Unavailable, "NSH 宿主服务尚未挂接"))
    }

    /// 处理显式资源文件读取：校验 P13 上下文身份、授权代次与命令权限后读取。
    fn read_explicit_files(
        &self,
        context: &HostServiceContext,
        handle_id: &str,
    ) -> HostServiceResult<(NshInner, ExplicitResource)> {
        let inner = self.inner()?;
        validate_nsh_context(&inner.manager, context)?;
        let record = self.resources.lookup(
            handle_id,
            &context.plugin_id,
            &context.plugin_version,
            inner
                .manager
                .authorization(&context.plugin_id)
                .map_err(|_| {
                    HostServiceError::new(ErrorCode::PermissionDenied, "插件当前未激活或授权不可用")
                })?
                .epoch,
        )?;
        authorize(
            &inner.manager,
            &context.plugin_id,
            &context.plugin_version,
            &context.command_id,
            "files.open",
            record.epoch,
            None,
        )?;
        Ok((inner, record))
    }

    /// 处理显式资源写图片：校验 clipboard.write 权限、图片类型与大小后调用平台绑定。
    fn clipboard_write_explicit_image(
        &self,
        context: &HostServiceContext,
        handle_id: &str,
        sensitive: bool,
    ) -> HostServiceResult<()> {
        let inner = self.inner()?;
        validate_nsh_context(&inner.manager, context)?;
        let snapshot = inner
            .manager
            .authorization(&context.plugin_id)
            .map_err(|_| {
                HostServiceError::new(ErrorCode::PermissionDenied, "插件当前未激活或授权不可用")
            })?;
        let record = self.resources.lookup(
            handle_id,
            &context.plugin_id,
            &context.plugin_version,
            snapshot.epoch,
        )?;
        authorize(
            &inner.manager,
            &context.plugin_id,
            &context.plugin_version,
            &context.command_id,
            "clipboard.write",
            record.epoch,
            None,
        )?;
        if record.handle.kind != ResourceKind::Image {
            return Err(HostServiceError::new(
                ErrorCode::InvalidRequest,
                "clipboard.writeImage 需要图片资源句柄",
            ));
        }
        let bytes = record.read_image_bytes()?;
        let access = HostAccessContext {
            plugin_id: context.plugin_id.clone(),
            plugin_version: context.plugin_version.clone(),
            command_id: context.command_id.clone(),
            request_id: context.request_id.clone(),
            instance_id: context.instance_id.clone(),
            generation: context.generation,
            data_dir: context.data_dir.clone(),
            dark: inner.stack.theme_dark(),
        };
        let image = ClipboardImage {
            name: record.handle.name.clone(),
            mime: record.handle.mime.as_str().to_owned(),
            bytes,
        };
        self.clipboard.write_image(&access, &image, sensitive)
    }
}

impl HostServices for DesktopHostServices {
    /// 剪贴板文本读取委托同一 P17h 栈，保持权限与隐私规则一致。
    fn clipboard_read_text(
        &self,
        context: &HostServiceContext,
    ) -> HostServiceResult<Option<String>> {
        self.inner()?.stack.clipboard_read_text(context)
    }

    /// 剪贴板文本写入委托同一 P17h 栈，敏感标记原样传递。
    fn clipboard_write_text(
        &self,
        context: &HostServiceContext,
        text: &str,
        sensitive: bool,
    ) -> HostServiceResult<()> {
        self.inner()?
            .stack
            .clipboard_write_text(context, text, sensitive)
    }

    /// 显式图片句柄由桌面读取并调用平台绑定，其余图片句柄委托 P17h 内部句柄表。
    fn clipboard_write_image(
        &self,
        context: &HostServiceContext,
        handle_id: &str,
        sensitive: bool,
    ) -> HostServiceResult<()> {
        if self.resources.contains(handle_id) {
            return self.clipboard_write_explicit_image(context, handle_id, sensitive);
        }
        self.inner()?
            .stack
            .clipboard_write_image(context, handle_id, sensitive)
    }

    /// 剪贴板历史服务由 P17h/P20 共享栈实现，本包装不绕过权限或另建历史。
    fn clipboard_history(
        &self,
        context: &HostServiceContext,
        op: &str,
        payload: &str,
    ) -> HostServiceResult<String> {
        let stack = self.inner()?.stack;
        <HostServiceStack as HostServices>::clipboard_history(&stack, context, op, payload)
    }

    /// 存储读取委托 P17h 隔离命名空间实现。
    fn storage_get(
        &self,
        context: &HostServiceContext,
        key: &str,
    ) -> HostServiceResult<Option<String>> {
        self.inner()?.stack.storage_get(context, key)
    }

    /// 存储写入委托 P17h 隔离命名空间实现。
    fn storage_set(
        &self,
        context: &HostServiceContext,
        key: &str,
        value: &str,
    ) -> HostServiceResult<()> {
        self.inner()?.stack.storage_set(context, key, value)
    }

    /// 存储删除委托 P17h 隔离命名空间实现。
    fn storage_delete(&self, context: &HostServiceContext, key: &str) -> HostServiceResult<()> {
        self.inner()?.stack.storage_delete(context, key)
    }

    /// 存储列表委托 P17h 隔离命名空间实现。
    fn storage_list(
        &self,
        context: &HostServiceContext,
        prefix: Option<&str>,
    ) -> HostServiceResult<Vec<String>> {
        self.inner()?.stack.storage_list(context, prefix)
    }

    /// 系统文件选择委托 P17h/P17k 原生绑定，句柄归属仍由内部表管理。
    fn files_pick(
        &self,
        context: &HostServiceContext,
        extensions: Option<&[String]>,
    ) -> HostServiceResult<Vec<ResourceHandle>> {
        self.inner()?.stack.files_pick(context, extensions)
    }

    /// 保存位置选择委托 P17h/P17k 原生绑定。
    fn files_save(
        &self,
        context: &HostServiceContext,
        suggested_name: &str,
        mime: Option<&str>,
    ) -> HostServiceResult<ResourceHandle> {
        self.inner()?
            .stack
            .files_save(context, suggested_name, mime)
    }

    /// 显式文件句柄由桌面资源表读取，其余委托 P17h 内部句柄表。
    fn files_read_text(
        &self,
        context: &HostServiceContext,
        handle_id: &str,
        max_bytes: Option<i64>,
    ) -> HostServiceResult<FileReadTextOutput> {
        if self.resources.contains(handle_id) {
            let (_, record) = self.read_explicit_files(context, handle_id)?;
            let (text, truncated, size) = record.read_text(max_bytes)?;
            return Ok(FileReadTextOutput {
                text,
                truncated,
                size,
            });
        }
        self.inner()?
            .stack
            .files_read_text(context, handle_id, max_bytes)
    }

    /// 显式文件句柄字节读取由桌面资源表处理，其余委托 P17h。
    fn files_read_bytes(
        &self,
        context: &HostServiceContext,
        handle_id: &str,
        offset: Option<i64>,
        max_bytes: Option<i64>,
    ) -> HostServiceResult<FileReadBytesOutput> {
        if self.resources.contains(handle_id) {
            let (_, record) = self.read_explicit_files(context, handle_id)?;
            let (bytes, truncated, size) = record.read_bytes(offset, max_bytes)?;
            return Ok(FileReadBytesOutput {
                base64: STANDARD.encode(bytes),
                truncated,
                size,
            });
        }
        self.inner()?
            .stack
            .files_read_bytes(context, handle_id, offset, max_bytes)
    }

    /// 写入文本只支持内部保存句柄，原样委托 P17h。
    fn files_write_text(
        &self,
        context: &HostServiceContext,
        handle_id: &str,
        text: &str,
        append: bool,
    ) -> HostServiceResult<FileWriteOutput> {
        self.inner()?
            .stack
            .files_write_text(context, handle_id, text, append)
    }

    /// 写入字节只支持内部保存句柄，原样委托 P17h。
    fn files_write_bytes(
        &self,
        context: &HostServiceContext,
        handle_id: &str,
        base64: &str,
        append: bool,
    ) -> HostServiceResult<FileWriteOutput> {
        self.inner()?
            .stack
            .files_write_bytes(context, handle_id, base64, append)
    }

    /// 受控网络抓取委托 P17h/P17k 绑定。
    fn network_fetch(
        &self,
        context: &HostServiceContext,
        url: &str,
        method: &str,
    ) -> HostServiceResult<NetworkFetchOutput> {
        self.inner()?.stack.network_fetch(context, url, method)
    }

    /// 安全随机字节委托 P17h 实现。
    fn random_bytes(
        &self,
        context: &HostServiceContext,
        length: usize,
    ) -> HostServiceResult<Vec<u8>> {
        self.inner()?.stack.random_bytes(context, length)
    }

    /// 插件设置读取委托 P17h 隔离命名空间实现。
    fn settings_get(
        &self,
        context: &HostServiceContext,
        key: &str,
    ) -> HostServiceResult<Option<String>> {
        self.inner()?.stack.settings_get(context, key)
    }

    /// 插件设置写入委托 P17h 隔离命名空间实现。
    fn settings_set(
        &self,
        context: &HostServiceContext,
        key: &str,
        value: &str,
    ) -> HostServiceResult<()> {
        self.inner()?.stack.settings_set(context, key, value)
    }

    /// 跨插件命令调用委托 P17h 实现。
    fn command_invoke(
        &self,
        context: &HostServiceContext,
        target_plugin: &str,
        command_id: &str,
    ) -> HostServiceResult<()> {
        self.inner()?
            .stack
            .command_invoke(context, target_plugin, command_id)
    }

    /// 确认对话框委托 P17h/P17k 绑定。
    fn dialog_confirm(
        &self,
        context: &HostServiceContext,
        title: &str,
        message: &str,
        confirm_label: Option<&str>,
        cancel_label: Option<&str>,
    ) -> HostServiceResult<bool> {
        self.inner()?
            .stack
            .dialog_confirm(context, title, message, confirm_label, cancel_label)
    }

    /// 系统通知委托 P17h/P17k 绑定。
    fn notification_show(
        &self,
        context: &HostServiceContext,
        title: &str,
        body: &str,
    ) -> HostServiceResult<()> {
        self.inner()?.stack.notification_show(context, title, body)
    }
}

/// 统一读取内部锁；显式资源表与挂接槽位不保存临时半写状态，锁中毒时继续工作。
fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

#[cfg(test)]
mod tests {
    use super::*;
    use runba_launcher_view::LauncherContext;

    /// 构造不与真实插件绑定的测试插件元数据。
    const PLUGIN_ID: &str = "dev.runba.p25c2.test";
    const PLUGIN_VERSION: &str = "1.0.0";

    /// 暂存剪贴板图片在选中动作时签发来源为 clipboard 的图片句柄，内存读取遵守偏移、
    /// 截断与图片上限，且文本读取被拒绝；清空暂存不影响已签发句柄。
    #[test]
    fn staged_clipboard_image_issues_readable_memory_handle() {
        let resources = ExplicitResources::new();
        let token = resources
            .stage_clipboard_image("pixel.png", "image/png", vec![137, 80, 78, 71])
            .expect("暂存合法图片");
        assert_eq!(resources.staged_clipboard_count(), 1);
        let ui = LauncherContext::image_handle(token, Some("pixel.png"));
        let context = resources
            .issue_launcher_context(PLUGIN_ID, PLUGIN_VERSION, 1, &ui)
            .expect("选中动作应签发图片句柄");
        assert_eq!(context.kind, ContextKind::Image);
        let handle = context.handle.expect("图片句柄");
        assert_eq!(handle.kind, ResourceKind::Image);
        assert_eq!(handle.origin, ResourceOrigin::Clipboard);
        assert_eq!(handle.name, "pixel.png");
        assert_eq!(handle.mime.as_str(), "image/png");
        assert!(resources.contains(handle.id.as_str()));

        let record = resources
            .lookup(handle.id.as_str(), PLUGIN_ID, PLUGIN_VERSION, 1)
            .expect("查找图片句柄");
        assert_eq!(
            record.read_image_bytes().expect("读取图片字节"),
            vec![137, 80, 78, 71]
        );
        assert_eq!(
            record.read_text(None).expect_err("图片不能按文本读取").code,
            ErrorCode::InvalidRequest
        );
        let (bytes, truncated, size) = record
            .read_bytes(Some(1), Some(2))
            .expect("按偏移读取图片字节");
        assert_eq!(bytes, vec![80, 78]);
        assert!(truncated);
        assert_eq!(size, 4);
        let (empty, truncated, size) = record
            .read_bytes(Some(9), Some(2))
            .expect("越过末尾读取返回空片段");
        assert!(empty.is_empty());
        assert!(!truncated);
        assert_eq!(size, 4);

        resources.clear_staged_clipboard();
        assert_eq!(resources.staged_clipboard_count(), 0);
        assert!(
            resources
                .issue_launcher_context(PLUGIN_ID, PLUGIN_VERSION, 1, &ui)
                .is_err(),
            "暂存清除后旧令牌不能再次签发"
        );
        assert_eq!(
            resources
                .lookup(handle.id.as_str(), PLUGIN_ID, PLUGIN_VERSION, 1)
                .expect("已签发句柄保持有效")
                .read_image_bytes()
                .expect("已签发句柄仍可读"),
            vec![137, 80, 78, 71]
        );
    }

    /// 替换、TTL 过期、数量上限与整体清空都回收未签发暂存；非法图片在替换前被拒绝，
    /// 不会破坏仍显示的旧上下文。
    #[test]
    fn staged_clipboard_image_replacement_expiry_and_caps() {
        let resources = ExplicitResources::new();
        let now = Instant::now();
        let old = resources
            .stage_clipboard_image_at("old.png", "image/png", vec![1], now, false)
            .expect("暂存旧图片");
        assert!(
            resources
                .replace_staged_clipboard_image("bad.svg", "image/svg+xml", vec![2])
                .is_err()
        );
        assert_eq!(resources.staged_clipboard_count(), 1);
        let new_token = resources
            .replace_staged_clipboard_image("new.png", "image/png", vec![3, 4])
            .expect("替换为新图片");
        assert_ne!(old, new_token);
        assert_eq!(resources.staged_clipboard_count(), 1);
        assert!(
            resources
                .issue_launcher_context(
                    PLUGIN_ID,
                    PLUGIN_VERSION,
                    1,
                    &LauncherContext::image_handle(old, None)
                )
                .is_err(),
            "被替换的旧暂存令牌必须失效"
        );
        assert!(
            resources
                .issue_launcher_context(
                    PLUGIN_ID,
                    PLUGIN_VERSION,
                    1,
                    &LauncherContext::image_handle(new_token.clone(), None)
                )
                .is_ok()
        );

        resources
            .prune_staged_clipboard_at(now + STAGED_CLIPBOARD_IMAGE_TTL + Duration::from_secs(1));
        assert_eq!(resources.staged_clipboard_count(), 0);
        assert!(
            resources
                .issue_launcher_context(
                    PLUGIN_ID,
                    PLUGIN_VERSION,
                    1,
                    &LauncherContext::image_handle(new_token, None)
                )
                .is_err(),
            "过期暂存令牌必须失效"
        );

        for index in 0..=MAX_STAGED_CLIPBOARD_IMAGES {
            resources
                .stage_clipboard_image_at(
                    &format!("image-{index}.png"),
                    "image/png",
                    vec![index as u8],
                    now,
                    false,
                )
                .expect("暂存图片");
        }
        assert_eq!(
            resources.staged_clipboard_count(),
            MAX_STAGED_CLIPBOARD_IMAGES
        );
        assert!(
            resources
                .stage_clipboard_image("empty", "image/png", Vec::new())
                .is_err()
        );
        resources.clear();
        assert_eq!(resources.staged_clipboard_count(), 0);
        assert_eq!(resources.len(), 0);
    }

    /// 文件上下文仍按路径签发并绑定插件/代次；非法路径与符号链接在登记前拒绝。
    #[test]
    fn file_context_contract_is_unchanged() {
        let resources = ExplicitResources::new();
        let path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("Cargo.toml");
        let ui = LauncherContext::from_paths(std::slice::from_ref(&path)).expect("文件上下文");
        let context = resources
            .issue_launcher_context(PLUGIN_ID, PLUGIN_VERSION, 3, &ui)
            .expect("签发文件句柄");
        let handle = context.handle.expect("文件句柄");
        assert_eq!(handle.kind, ResourceKind::File);
        assert_eq!(handle.origin, ResourceOrigin::Drop);
        let record = resources
            .lookup(handle.id.as_str(), PLUGIN_ID, PLUGIN_VERSION, 3)
            .expect("查找文件句柄");
        assert!(!record.read_text(Some(64)).expect("读取文本").0.is_empty());
        let epoch_error = match resources.lookup(handle.id.as_str(), PLUGIN_ID, PLUGIN_VERSION, 4) {
            Err(error) => error,
            Ok(_) => panic!("代次不匹配必须拒绝"),
        };
        assert_eq!(epoch_error.code, ErrorCode::PermissionDenied);
        resources.clear();
        assert_eq!(resources.len(), 0);
    }
}
