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
    /// 后台粘贴已完成读取但视图尚未按请求令牌接受时为 true；
    /// 待接受条目不能被动作签发，也不计入当前可用的活动暂存数量。
    pending: bool,
}

/// 写入剪贴板图片暂存的方式；区分测试/探针直接暂存与后台待接受暂存，
/// 避免后台旧结果在令牌核验前改动当前上下文依赖的活动暂存。
#[derive(Clone, Copy, PartialEq, Eq)]
enum ClipboardStageWrite {
    /// 追加一个直接可见的活动暂存，保留既有条目直到数量上限。
    AppendActive,
    /// 用新图片整体替换所有暂存，供测试探针与直接替换测试使用。
    ReplaceActive,
    /// 只登记待接受暂存，不触碰当前活动暂存；只有视图接受对应上下文后才提升。
    Pending,
}

/// 桌面签发的受控资源记录；真实路径只停留在宿主内存，句柄记录绑定插件/版本/授权代次。
#[derive(Clone)]
pub struct ExplicitResource {
    plugin_id: String,
    plugin_version: String,
    epoch: u64,
    /// 签发时插件实例绑定代次；NSH 显式资源按此连续性校验，纯新增授权保留，
    /// 撤销/禁用/版本切换/重装等失效边界提升后旧句柄自动被拒。
    binding_epoch: u64,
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
    /// 剪贴板图片上下文使用宿主暂存令牌解析为内存图片句柄并标记来源 clipboard；
    /// 路径上下文按 `LauncherContext::path_origin` 区分拖入（Drop）与显式剪贴板
    /// 粘贴（Clipboard），映射为 v1 `ResourceOrigin`；任一文件失败则不登记任何句柄，
    /// 避免留下插件永远收不到的路径或内容记录。
    #[cfg(test)]
    pub fn issue_launcher_context(
        &self,
        plugin_id: &str,
        plugin_version: &str,
        epoch: u64,
        context: &runba_launcher_view::LauncherContext,
    ) -> Result<Context, String> {
        self.issue_launcher_context_with_binding(plugin_id, plugin_version, epoch, epoch, context)
    }

    /// 生产签发入口：除公开授权 epoch 外同时记录当前实例绑定代次。
    ///
    /// NSH 显式资源在纯新增授权后需要保持可用，但不能用过期 epoch 宽松放行；
    /// 记录绑定代次后仍可对撤销、禁用、版本切换与重装严格拒绝。
    pub fn issue_launcher_context_with_binding(
        &self,
        plugin_id: &str,
        plugin_version: &str,
        epoch: u64,
        binding_epoch: u64,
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
                .filter(|entry| !entry.pending)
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
                binding_epoch,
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
        // 只信任模型层解析出的来源标记；未标记/拖入/选择路径保守保持 v1 Drop，
        // 剪贴板显式粘贴路径才标记 Clipboard，其他来源枚举值不在本层猜测。
        let path_origin = match context.path_origin() {
            runba_launcher_view::model::LauncherContextOrigin::Clipboard => {
                ResourceOrigin::Clipboard
            }
            runba_launcher_view::model::LauncherContextOrigin::Drop => ResourceOrigin::Drop,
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
                origin: path_origin,
            };
            runba_contracts::validate_resource_handle(&handle)
                .map_err(|_| "资源元数据不符合 v1 契约".to_owned())?;
            records.push(ExplicitResource {
                plugin_id: plugin_id.to_owned(),
                plugin_version: plugin_version.to_owned(),
                epoch,
                binding_epoch,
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

    /// 为后台粘贴结果准备待接受图片暂存并返回不透明令牌。
    ///
    /// 视图令牌核验发生前不能改动当前活动暂存：旧文本/文件结果不得清除仍显示的
    /// 图片，旧图片结果也不得替换它。待接受条目与活动条目共享数量上限和 TTL，
    /// 数量满时优先回收最旧的待接受条目，避免新请求挤掉当前上下文依赖的活动图片。
    pub fn prepare_staged_clipboard_image(
        &self,
        name: &str,
        mime: &str,
        bytes: Vec<u8>,
    ) -> Result<String, String> {
        self.insert_staged_clipboard_image(
            name,
            mime,
            bytes,
            Instant::now(),
            ClipboardStageWrite::Pending,
        )
    }

    /// 把视图已接受上下文中的待接受暂存提升为活动暂存并替换旧活动图片。
    ///
    /// 令牌已活动时保持幂等；其他未接受条目保留，因为新请求可能已经并发准备好
    /// 下一张图片，不能因当前上下文事件误删。返回 false 表示令牌不存在或已过期，
    /// 调用方应清掉不再对应当前上下文的旧活动暂存。
    pub fn commit_staged_clipboard_image(&self, stage_token: &str) -> bool {
        self.commit_staged_clipboard_image_at(stage_token, Instant::now())
    }

    /// 按注入时间提升待接受暂存；调用方持有活动/待接受状态的一致性判定。
    fn commit_staged_clipboard_image_at(&self, stage_token: &str, now: Instant) -> bool {
        let mut staged = lock(&self.staged_clipboard);
        prune_staged_clipboard(&mut staged, now);
        let Some(entry) = staged.get_mut(stage_token) else {
            return false;
        };
        entry.pending = false;
        staged.retain(|key, entry| key == stage_token || entry.pending);
        true
    }

    /// 仅清除已对应当前上下文的旧活动暂存，保留后台待接受条目。
    ///
    /// 延迟到达的旧上下文清空事件只能回收旧活动图片；直接清空全部会把较晚请求
    /// 已准备好的新图片一并丢弃，因此隐藏/退出路径才使用 `clear_staged_clipboard`。
    pub fn clear_active_staged_clipboard(&self) {
        lock(&self.staged_clipboard).retain(|_, entry| entry.pending);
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
        let write = if replace {
            ClipboardStageWrite::ReplaceActive
        } else {
            ClipboardStageWrite::AppendActive
        };
        self.insert_staged_clipboard_image(name, mime, bytes, now, write)
    }

    /// 校验图片元数据并按写入模式登记暂存；所有模式共用同一锁与上限约束。
    fn insert_staged_clipboard_image(
        &self,
        name: &str,
        mime: &str,
        bytes: Vec<u8>,
        now: Instant,
        write: ClipboardStageWrite,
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
        match write {
            ClipboardStageWrite::ReplaceActive => staged.clear(),
            ClipboardStageWrite::AppendActive => {
                prune_staged_clipboard(&mut staged, now);
                evict_oldest_staged(&mut staged, false, now);
            }
            ClipboardStageWrite::Pending => {
                prune_staged_clipboard(&mut staged, now);
                evict_oldest_staged(&mut staged, true, now);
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
                pending: write == ClipboardStageWrite::Pending,
            },
        );
        Ok(id)
    }

    /// 清除所有尚未签发句柄的剪贴板图片暂存（含待接受条目）；隐藏窗口与退出时调用。
    pub fn clear_staged_clipboard(&self) {
        lock(&self.staged_clipboard).clear();
    }

    /// 当前未过期的活动剪贴板图片暂存数量；待接受条目不计入验收可签发数量。
    pub fn staged_clipboard_count(&self) -> usize {
        let mut staged = lock(&self.staged_clipboard);
        prune_staged_clipboard(&mut staged, Instant::now());
        staged.values().filter(|entry| !entry.pending).count()
    }

    /// 当前未过期的待接受剪贴板图片暂存数量；供乱序与延迟清理回归核对。
    #[cfg(test)]
    pub fn pending_staged_clipboard_count(&self) -> usize {
        let mut staged = lock(&self.staged_clipboard);
        prune_staged_clipboard(&mut staged, Instant::now());
        staged.values().filter(|entry| entry.pending).count()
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

    /// 按绑定代次查找 NSH 显式句柄：纯新增授权后绑定不变仍可读取，失效边界后拒绝。
    fn lookup_binding(
        &self,
        handle_id: &str,
        plugin_id: &str,
        plugin_version: &str,
        binding_epoch: u64,
    ) -> HostServiceResult<ExplicitResource> {
        let record = lock(&self.handles)
            .get(handle_id)
            .cloned()
            .ok_or_else(|| HostServiceError::new(ErrorCode::NotFound, "资源句柄不存在或已失效"))?;
        if record.plugin_id != plugin_id || record.binding_epoch != binding_epoch {
            return Err(HostServiceError::new(
                ErrorCode::PermissionDenied,
                "资源句柄不属于当前插件或实例绑定代次",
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

/// 在总数达到上限时移除一条暂存；待接受写入优先移除最旧的待接受条目，
/// 没有可回收待接受项时才退回最旧条目，保持总内存上限且不挤掉当前活动图片。
fn evict_oldest_staged(
    staged: &mut HashMap<String, StagedClipboardImage>,
    prefer_pending: bool,
    now: Instant,
) {
    if staged.len() < MAX_STAGED_CLIPBOARD_IMAGES {
        return;
    }
    let oldest = staged
        .iter()
        .filter(|(_, entry)| !prefer_pending || entry.pending)
        .min_by_key(|(_, entry)| entry.created_at)
        .or_else(|| {
            staged
                .iter()
                .filter(|(_, entry)| entry.expires_at > now)
                .min_by_key(|(_, entry)| entry.created_at)
        })
        .map(|(key, _)| key.clone());
    if let Some(oldest) = oldest {
        staged.remove(&oldest);
    }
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

/// 显式资源授权核对方式：脚本句柄严格匹配公开 epoch；NSH 句柄按绑定代次连续。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ResourceAccess {
    /// 脚本请求仍按请求冻结的公开授权 epoch 精确核验。
    ExactEpoch(u64),
    /// NSH 显式资源核对绑定代次，并确保当前公开 epoch 不倒退到签发前。
    Continuity {
        binding_epoch: u64,
        minimum_epoch: u64,
    },
}

/// 校验当前授权快照、版本、代次/绑定连续性、冻结 grants、命令级权限与实时权限。
///
/// 显式资源绕开 P17h 内部资源表，因此在本包装层重做与 P17h `authorize` 同等约束，
/// 避免因 UI 包装而放大插件权限或接受失效句柄。
#[allow(clippy::too_many_arguments)]
fn authorize(
    manager: &PluginManager,
    plugin_id: &str,
    plugin_version: &str,
    command_id: &str,
    base: &str,
    access: ResourceAccess,
    frozen_grants: Option<&[Permission]>,
) -> HostServiceResult<AuthorizationSnapshot> {
    let (snapshot, binding_epoch) =
        manager.authorization_with_binding(plugin_id).map_err(|_| {
            HostServiceError::new(ErrorCode::PermissionDenied, "插件当前未激活或授权不可用")
        })?;
    let access_matches = match access {
        ResourceAccess::ExactEpoch(epoch) => snapshot.epoch == epoch,
        ResourceAccess::Continuity {
            binding_epoch: expected_binding,
            minimum_epoch,
        } => binding_epoch == expected_binding && snapshot.epoch >= minimum_epoch,
    };
    if !snapshot.effective || snapshot.plugin_version != plugin_version || !access_matches {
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
            ResourceAccess::ExactEpoch(record.epoch),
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
        let (_, binding_epoch) = inner
            .manager
            .authorization_with_binding(&context.plugin_id)
            .map_err(|_| {
                HostServiceError::new(ErrorCode::PermissionDenied, "插件当前未激活或授权不可用")
            })?;
        let record = self.resources.lookup_binding(
            handle_id,
            &context.plugin_id,
            &context.plugin_version,
            binding_epoch,
        )?;
        authorize(
            &inner.manager,
            &context.plugin_id,
            &context.plugin_version,
            &context.command_id,
            "files.open",
            ResourceAccess::Continuity {
                binding_epoch: record.binding_epoch,
                minimum_epoch: record.epoch,
            },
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
        let (_, binding_epoch) = inner
            .manager
            .authorization_with_binding(&context.plugin_id)
            .map_err(|_| {
                HostServiceError::new(ErrorCode::PermissionDenied, "插件当前未激活或授权不可用")
            })?;
        let record = self.resources.lookup_binding(
            handle_id,
            &context.plugin_id,
            &context.plugin_version,
            binding_epoch,
        )?;
        authorize(
            &inner.manager,
            &context.plugin_id,
            &context.plugin_version,
            &context.command_id,
            "clipboard.write",
            ResourceAccess::Continuity {
                binding_epoch: record.binding_epoch,
                minimum_epoch: record.epoch,
            },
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
    use runba_launcher_view::model::LauncherContextOrigin;
    use runba_launcher_view::{ContextKind as UiContextKind, LauncherContext};

    /// 构造不与真实插件绑定的测试插件元数据。
    const PLUGIN_ID: &str = "dev.runba.p25c2.test";
    const PLUGIN_VERSION: &str = "1.0.0";

    /// 按给定身份查询显式句柄；成功时 panic 以替代未实现 Debug 的记录类型。
    fn lookup_error(
        resources: &ExplicitResources,
        handle_id: &str,
        plugin_id: &str,
        plugin_version: &str,
        epoch: u64,
    ) -> HostServiceError {
        match resources.lookup(handle_id, plugin_id, plugin_version, epoch) {
            Err(error) => error,
            Ok(_) => panic!("错误插件/版本/代次或已撤销句柄不得被读取"),
        }
    }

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

    /// 待接受图片不计入活动暂存且不可签发；提交只替换活动条目并保留其他待接受
    /// 条目，清活动保留待接受项，整体清空/过期回收全部。
    #[test]
    fn pending_clipboard_image_requires_commit_without_disturbing_other_stages() {
        let resources = ExplicitResources::new();
        let active_token = resources
            .stage_clipboard_image("active.png", "image/png", vec![1, 2])
            .expect("活动图片");
        let pending_token = resources
            .prepare_staged_clipboard_image("pending.png", "image/png", vec![3, 4])
            .expect("待接受图片");
        assert_eq!(resources.staged_clipboard_count(), 1);
        assert_eq!(resources.pending_staged_clipboard_count(), 1);
        assert!(
            resources
                .issue_launcher_context(
                    PLUGIN_ID,
                    PLUGIN_VERSION,
                    1,
                    &LauncherContext::image_handle(pending_token.clone(), None)
                )
                .is_err(),
            "待接受令牌在提交前不得签发"
        );
        assert!(
            resources
                .issue_launcher_context(
                    PLUGIN_ID,
                    PLUGIN_VERSION,
                    1,
                    &LauncherContext::image_handle(active_token.clone(), None)
                )
                .is_ok()
        );

        let other_pending = resources
            .prepare_staged_clipboard_image("other.png", "image/png", vec![5, 6])
            .expect("另一待接受图片");
        assert!(resources.commit_staged_clipboard_image(&pending_token));
        assert_eq!(resources.staged_clipboard_count(), 1);
        assert_eq!(resources.pending_staged_clipboard_count(), 1);
        assert!(
            resources
                .issue_launcher_context(
                    PLUGIN_ID,
                    PLUGIN_VERSION,
                    1,
                    &LauncherContext::image_handle(active_token, None)
                )
                .is_err(),
            "提交新活动图片后旧活动令牌失效"
        );
        assert!(
            resources.commit_staged_clipboard_image(&pending_token),
            "已活动令牌提交保持幂等"
        );
        assert_eq!(resources.pending_staged_clipboard_count(), 1);
        assert!(
            resources
                .issue_launcher_context(
                    PLUGIN_ID,
                    PLUGIN_VERSION,
                    1,
                    &LauncherContext::image_handle(other_pending.clone(), None)
                )
                .is_err(),
            "提交当前图片不得提升其他待接受条目"
        );

        resources.clear_active_staged_clipboard();
        assert_eq!(resources.staged_clipboard_count(), 0);
        assert_eq!(resources.pending_staged_clipboard_count(), 1);
        assert!(resources.commit_staged_clipboard_image(&other_pending));
        assert_eq!(resources.staged_clipboard_count(), 1);
        resources.clear_staged_clipboard();
        assert_eq!(resources.staged_clipboard_count(), 0);
        assert_eq!(resources.pending_staged_clipboard_count(), 0);
    }

    /// 文件上下文仍按路径签发并绑定插件/代次；非法路径与符号链接在登记前拒绝。
    #[test]
    fn file_context_contract_is_unchanged() {
        let resources = ExplicitResources::new();
        let path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("Cargo.toml");
        let ui = LauncherContext::from_paths(std::slice::from_ref(&path)).expect("文件上下文");
        assert_eq!(ui.path_origin(), LauncherContextOrigin::Drop);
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

    /// 剪贴板单文件/多文件按路径签发 v1 句柄，来源为 clipboard，名称/顺序/读取
    /// 与拖入一致，并继续绑定插件/版本/授权代次；错误身份不得读取句柄。
    #[test]
    fn clipboard_file_and_multi_file_handles_keep_v1_contract_and_permissions() {
        let resources = ExplicitResources::new();
        let first = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("Cargo.toml");
        let second = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("src/lib.rs");
        let single_ui = LauncherContext::from_clipboard_paths(std::slice::from_ref(&first))
            .expect("剪贴板单文件上下文");
        assert_eq!(single_ui.kind, UiContextKind::File);
        assert_eq!(single_ui.label, "Cargo.toml");
        assert_eq!(single_ui.path_origin(), LauncherContextOrigin::Clipboard);
        assert_eq!(
            single_ui.origin_paths,
            vec![first.to_string_lossy().to_string()]
        );
        let single = resources
            .issue_launcher_context(PLUGIN_ID, PLUGIN_VERSION, 7, &single_ui)
            .expect("签发剪贴板文件句柄");
        assert_eq!(single.kind, ContextKind::File);
        let handle = single.handle.expect("单文件句柄");
        assert_eq!(handle.kind, ResourceKind::File);
        assert_eq!(handle.origin, ResourceOrigin::Clipboard);
        assert_eq!(handle.name, "Cargo.toml");
        runba_contracts::validate_resource_handle(&handle).expect("句柄保持 v1 契约");
        let record = resources
            .lookup(handle.id.as_str(), PLUGIN_ID, PLUGIN_VERSION, 7)
            .expect("授权身份可查找句柄");
        assert!(!record.read_text(Some(64)).expect("读取文本").0.is_empty());
        for (plugin, version, epoch) in [
            ("dev.runba.other", PLUGIN_VERSION, 7),
            (PLUGIN_ID, "9.9.9", 7),
            (PLUGIN_ID, PLUGIN_VERSION, 8),
        ] {
            let error = lookup_error(&resources, handle.id.as_str(), plugin, version, epoch);
            assert_eq!(error.code, ErrorCode::PermissionDenied);
        }

        let multi_ui = LauncherContext::from_clipboard_paths(&[first.clone(), second.clone()])
            .expect("剪贴板多文件上下文");
        assert_eq!(multi_ui.kind, UiContextKind::Files);
        assert_eq!(multi_ui.label, "Cargo.toml 等 2 个文件");
        assert_eq!(multi_ui.path_origin(), LauncherContextOrigin::Clipboard);
        let multi = resources
            .issue_launcher_context(PLUGIN_ID, PLUGIN_VERSION, 7, &multi_ui)
            .expect("签发多文件句柄");
        assert_eq!(multi.kind, ContextKind::Files);
        assert!(multi.handle.is_none());
        let handles = multi.handles.expect("多文件句柄列表");
        assert_eq!(handles.len(), 2);
        assert_eq!(handles[0].name, "Cargo.toml");
        assert_eq!(handles[1].name, "lib.rs");
        for handle in &handles {
            assert_eq!(handle.kind, ResourceKind::File);
            assert_eq!(handle.origin, ResourceOrigin::Clipboard);
            runba_contracts::validate_resource_handle(handle).expect("多文件句柄保持 v1 契约");
            let record = resources
                .lookup(handle.id.as_str(), PLUGIN_ID, PLUGIN_VERSION, 7)
                .expect("多文件句柄可按授权身份查找");
            assert!(!record.read_text(Some(64)).expect("读取文本").0.is_empty());
        }

        resources.revoke_plugin(PLUGIN_ID);
        assert_eq!(resources.len(), 0, "撤销插件必须回收全部剪贴板文件句柄");
        assert_eq!(
            lookup_error(&resources, handle.id.as_str(), PLUGIN_ID, PLUGIN_VERSION, 7).code,
            ErrorCode::NotFound
        );
    }

    /// 剪贴板中的单张图片文件走路径签发但保留 Image 类型与 clipboard 来源；
    /// 拖入/选择的同一路径仍为 Drop，证明来源由显式上下文标记而非路径推断。
    #[test]
    fn clipboard_image_file_uses_clipboard_origin_while_drag_stays_drop() {
        let resources = ExplicitResources::new();
        let image_path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../launcher-view/assets/icons/calculator.png");
        assert!(image_path.is_file(), "需要仓库内图片样例");
        let clipboard_ui = LauncherContext::from_clipboard_paths(std::slice::from_ref(&image_path))
            .expect("剪贴板图片文件上下文");
        assert_eq!(clipboard_ui.kind, UiContextKind::Image);
        assert_eq!(clipboard_ui.path_origin(), LauncherContextOrigin::Clipboard);
        let clipboard = resources
            .issue_launcher_context(PLUGIN_ID, PLUGIN_VERSION, 9, &clipboard_ui)
            .expect("签发剪贴板图片文件");
        let clipboard_handle = clipboard.handle.expect("图片句柄");
        assert_eq!(clipboard_handle.kind, ResourceKind::Image);
        assert_eq!(clipboard_handle.origin, ResourceOrigin::Clipboard);
        assert_eq!(clipboard_handle.name, "calculator.png");
        let record = resources
            .lookup(clipboard_handle.id.as_str(), PLUGIN_ID, PLUGIN_VERSION, 9)
            .expect("查找图片句柄");
        assert_eq!(
            &record.read_image_bytes().expect("读取图片")[..4],
            &[137, 80, 78, 71]
        );

        let drag_ui = LauncherContext::from_paths(std::slice::from_ref(&image_path))
            .expect("拖入图片文件上下文");
        assert_eq!(drag_ui.kind, UiContextKind::Image);
        assert_eq!(drag_ui.path_origin(), LauncherContextOrigin::Drop);
        let drag = resources
            .issue_launcher_context(PLUGIN_ID, PLUGIN_VERSION, 9, &drag_ui)
            .expect("签发拖入图片文件");
        assert_eq!(
            drag.handle.expect("拖入图片句柄").origin,
            ResourceOrigin::Drop
        );
    }

    /// 剪贴板多文件签发是原子的：任一文件路径失效时不登记任何句柄，便于 UI
    /// 取消/失败反馈后重试且不遗留半授予资源；空路径与错误上下文也不得产生句柄。
    #[test]
    fn failed_clipboard_file_issue_registers_no_partial_handles() {
        let resources = ExplicitResources::new();
        let valid = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("Cargo.toml");
        let missing =
            PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("src/definitely-missing-p25c6.txt");
        let ui =
            LauncherContext::from_clipboard_paths(&[valid, missing]).expect("剪贴板多文件上下文");
        assert_eq!(ui.kind, UiContextKind::Files);
        assert_eq!(ui.path_origin(), LauncherContextOrigin::Clipboard);
        assert!(
            resources
                .issue_launcher_context(PLUGIN_ID, PLUGIN_VERSION, 11, &ui)
                .is_err(),
            "含缺失路径的剪贴板文件列表必须整体拒绝"
        );
        assert_eq!(resources.len(), 0, "失败签发不得登记部分句柄");
        let error = resources
            .issue_launcher_context(
                PLUGIN_ID,
                PLUGIN_VERSION,
                11,
                &LauncherContext::from_text("not a file context"),
            )
            .expect_err("非路径上下文不得签发文件句柄");
        assert!(error.contains("不需要文件资源句柄"));
        assert_eq!(resources.len(), 0);
    }

    /// 显式句柄的撤销/清理彼此隔离：仅清理目标插件的句柄，clear 清空全部并阻止复用。
    #[test]
    fn revoke_and_clear_cancel_clipboard_file_handles_without_leaking_other_plugins() {
        let resources = ExplicitResources::new();
        let path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("Cargo.toml");
        let ui = LauncherContext::from_clipboard_paths(std::slice::from_ref(&path))
            .expect("剪贴板文件上下文");
        let first = resources
            .issue_launcher_context(PLUGIN_ID, PLUGIN_VERSION, 12, &ui)
            .expect("签发第一插件句柄");
        let other_id = "dev.runba.p25c6.other";
        let other = resources
            .issue_launcher_context(other_id, PLUGIN_VERSION, 12, &ui)
            .expect("签发第二插件句柄");
        let first_handle = first.handle.expect("第一句柄");
        let other_handle = other.handle.expect("第二句柄");
        assert_eq!(resources.len(), 2);
        resources.revoke_plugin(PLUGIN_ID);
        assert_eq!(resources.len(), 1);
        assert_eq!(
            lookup_error(
                &resources,
                first_handle.id.as_str(),
                PLUGIN_ID,
                PLUGIN_VERSION,
                12
            )
            .code,
            ErrorCode::NotFound
        );
        assert!(
            resources
                .lookup(other_handle.id.as_str(), other_id, PLUGIN_VERSION, 12)
                .is_ok(),
            "撤销其他插件不得误删本插件句柄"
        );
        resources.clear();
        assert_eq!(resources.len(), 0);
        assert_eq!(
            lookup_error(
                &resources,
                other_handle.id.as_str(),
                other_id,
                PLUGIN_VERSION,
                12
            )
            .code,
            ErrorCode::NotFound
        );
    }

    /// 单次图片写入记录：名称、MIME、字节与敏感标记。
    type RecordingImageWrite = (String, String, Vec<u8>, bool);

    /// 测试用图片剪贴板后端：只记录写入的图片元数据/字节，不触碰真实系统剪贴板。
    #[derive(Default)]
    struct RecordingImageClipboard {
        writes: Mutex<Vec<RecordingImageWrite>>,
    }

    impl ClipboardBackend for RecordingImageClipboard {
        /// 记录宿主经显式图片句柄解析后的真实写入调用。
        fn write_image(
            &self,
            _context: &HostAccessContext,
            image: &ClipboardImage,
            sensitive: bool,
        ) -> HostServiceResult<()> {
            self.writes.lock().unwrap().push((
                image.name.clone(),
                image.mime.clone(),
                image.bytes.clone(),
                sensitive,
            ));
            Ok(())
        }
    }

    /// 构造最小合法 NSH 包；入口复用 P13 夹具编译 JS，覆盖文件与图片上下文。
    fn resource_package(plugin_id: &str, version: &str, permissions: &[&str]) -> Vec<u8> {
        use std::io::{Cursor, Write};
        use zip::write::SimpleFileOptions;
        use zip::{CompressionMethod, ZipWriter};

        let manifest = json!({
            "schemaVersion": 1,
            "id": plugin_id,
            "name": "P25p5 资源面板",
            "version": version,
            "description": "P25p5 explicit resource continuity fixture",
            "author": "Runba Test",
            "license": "MIT",
            "apiVersion": 1,
            "minHostVersion": "1.0.0",
            "platforms": ["windows", "macos", "linux"],
            "runtime": "nsh",
            "entry": "dist/main.js",
            "commands": [{
                "id": "panel",
                "title": "资源面板",
                "accepts": ["empty", "text", "json", "file", "image"],
                "mode": "view",
                "permissions": permissions
            }],
            "permissions": permissions
        });
        let source = include_str!("../../../nsh-runtime/fixtures/p13-plugin/dist/main.js");
        let mut writer = ZipWriter::new(Cursor::new(Vec::new()));
        let options = SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);
        writer.start_file("plugin.json", options).expect("写入清单");
        writer
            .write_all(&serde_json::to_vec(&manifest).expect("编码清单"))
            .expect("写入清单内容");
        writer
            .start_file("dist/main.js", options)
            .expect("写入入口");
        writer.write_all(source.as_bytes()).expect("写入入口源码");
        writer.finish().expect("完成包").into_inner()
    }

    /// 构造与真实 NSH 会话关联的 v1 HostCall 载荷。
    fn resource_call_payload(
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

    /// 从真实 NSH 会话与描述符构造显式资源服务上下文。
    fn resource_host_context(
        descriptor: &runba_plugin_manager::RuntimeDescriptor,
        session: &runba_nsh_runtime::NshSession,
    ) -> HostServiceContext {
        HostServiceContext {
            plugin_id: descriptor.plugin_id.clone(),
            plugin_version: descriptor.version.clone(),
            command_id: session.request.command_id.as_str().to_owned(),
            request_id: session.request.request_id.as_str().to_owned(),
            instance_id: session.request.instance_id.as_str().to_owned(),
            generation: session.request.generation,
            data_dir: descriptor.data_dir.clone(),
            settings_namespace: descriptor.settings_namespace.clone(),
            storage_namespace: descriptor.storage_namespace.clone(),
            dark: false,
        }
    }

    /// 真实 PluginHostEngine + DesktopHostServices 多层回归：文件/图片句柄在
    /// 纯新增授权后保持可用，并在撤销重授、禁用重启、版本切换后全部拒绝。
    #[test]
    fn nsh_explicit_file_and_image_handles_continue_across_pure_grant_and_expire() {
        use runba_infrastructure::IsolatedWorkspace;
        use runba_nsh_runtime::NshLaunch;
        use runba_plugin_host::{HostServiceBindings, PluginHostConfig, PluginHostEngine};

        let workspace = IsolatedWorkspace::create("p25p5-resources").expect("创建隔离工作区");
        let root = workspace.root().join("isolated");
        let plugin_id = "dev.runba.p25p5.resources";
        let permissions = ["storage", "clipboard.write", "clipboard.read", "files.open"];
        let package_path = workspace.root().join("resource-v1.runba");
        fs::write(
            &package_path,
            resource_package(plugin_id, "1.0.0", &permissions),
        )
        .expect("写入 v1 包");

        let clipboard = Arc::new(RecordingImageClipboard::default());
        let resources = Arc::new(ExplicitResources::new());
        let nsh_services = Arc::new(DesktopHostServices::new(
            resources.clone(),
            clipboard.clone(),
        ));
        let bindings = HostServiceBindings::default().with_clipboard(clipboard.clone());
        let config = PluginHostConfig {
            host_services: nsh_services.clone(),
            ..PluginHostConfig::default()
        };
        let engine = PluginHostEngine::open_isolated_with_bindings(&root, config, bindings)
            .expect("打开真实隔离引擎");
        nsh_services.attach(engine.host_service_stack(), engine.manager().clone());
        let report = engine.preflight(&package_path).expect("预检 v1");
        engine
            .confirm(&report.preflight_id, report.required_approval)
            .expect("确认安装 v1");
        let descriptor = engine
            .resolve_descriptor(plugin_id)
            .expect("解析 v1 描述符");
        let (snapshot_before, binding_before) = engine
            .manager()
            .authorization_with_binding(plugin_id)
            .expect("初始授权与绑定");
        assert!(!snapshot_before.has_permission("files.open"));

        let file_path = workspace.root().join("p25p5-resource.txt");
        fs::write(&file_path, b"p25p5-file-content").expect("写入资源文件");
        let file_ui =
            LauncherContext::from_paths(std::slice::from_ref(&file_path)).expect("文件上下文");
        let file_context = resources
            .issue_launcher_context_with_binding(
                plugin_id,
                &descriptor.version,
                snapshot_before.epoch,
                binding_before,
                &file_ui,
            )
            .expect("签发文件句柄");
        let file_handle = file_context.handle.clone().expect("文件句柄");

        let image_token = resources
            .stage_clipboard_image("pixel.png", "image/png", vec![137, 80, 78, 71])
            .expect("暂存测试图片");
        let image_ui = LauncherContext::image_handle(image_token, Some("pixel.png"));
        let image_context = resources
            .issue_launcher_context_with_binding(
                plugin_id,
                &descriptor.version,
                snapshot_before.epoch,
                binding_before,
                &image_ui,
            )
            .expect("签发图片句柄");
        let image_handle = image_context.handle.clone().expect("图片句柄");
        assert_eq!(resources.len(), 2);

        let launch = |context: Context| NshLaunch {
            command_id: "panel".to_owned(),
            context,
            locale: None,
            timeout_ms: None,
        };
        let file_session = engine
            .nsh_runtime()
            .open_instance(&descriptor, &launch(file_context.clone()))
            .expect("带文件上下文打开 NSH 面板");
        let image_session = engine
            .nsh_runtime()
            .open_instance(&descriptor, &launch(image_context.clone()))
            .expect("带图片上下文打开 NSH 面板");
        let denied = engine.nsh_runtime().dispatch_host_call(
            &file_session.token.instance_id,
            resource_call_payload(
                &file_session,
                1,
                "files.readText",
                json!({"handleId": file_handle.id.as_str(), "maxBytes": 4096}),
            ),
        );
        assert_eq!(denied.status, runba_contracts::HostCallResultStatus::Error);
        assert_eq!(
            denied.error.as_ref().map(|error| error.code),
            Some(ErrorCode::PermissionDenied)
        );

        // 两个纯新增授权只推进公开 epoch，绑定代次保持不变。
        let granted_files = engine
            .manager()
            .grant_permission(plugin_id, "files.open")
            .expect("授予 files.open");
        let granted_read = engine
            .manager()
            .grant_permission(plugin_id, "clipboard.read")
            .expect("授予 clipboard.read");
        let (snapshot_after, binding_after) = engine
            .manager()
            .authorization_with_binding(plugin_id)
            .expect("授权后绑定");
        assert!(granted_files.epoch > snapshot_before.epoch);
        assert!(granted_read.epoch > granted_files.epoch);
        assert_eq!(binding_after, binding_before);
        assert_eq!(snapshot_after.epoch, granted_read.epoch);

        let read = engine.nsh_runtime().dispatch_host_call(
            &file_session.token.instance_id,
            resource_call_payload(
                &file_session,
                2,
                "files.readText",
                json!({"handleId": file_handle.id.as_str(), "maxBytes": 4096}),
            ),
        );
        assert_eq!(read.status, runba_contracts::HostCallResultStatus::Ok);
        assert_eq!(
            read.result.as_ref().and_then(|value| value.get("text")),
            Some(&json!("p25p5-file-content"))
        );
        let written = engine.nsh_runtime().dispatch_host_call(
            &image_session.token.instance_id,
            resource_call_payload(
                &image_session,
                3,
                "clipboard.writeImage",
                json!({"handleId": image_handle.id.as_str(), "sensitive": true}),
            ),
        );
        assert_eq!(written.status, runba_contracts::HostCallResultStatus::Ok);
        assert_eq!(
            clipboard.writes.lock().unwrap().last().cloned(),
            Some((
                "pixel.png".to_owned(),
                "image/png".to_owned(),
                vec![137, 80, 78, 71],
                true
            ))
        );
        assert_eq!(
            engine
                .manager()
                .authorization_with_binding(plugin_id)
                .unwrap()
                .1,
            binding_before
        );

        // 撤销后旧句柄立即因绑定变化被拒绝，即使当前面板仍由服务层直接调用。
        let file_host_ctx = resource_host_context(&descriptor, &file_session);
        let image_host_ctx = resource_host_context(&descriptor, &image_session);
        engine
            .manager()
            .revoke_permission(plugin_id, "files.open")
            .expect("撤销 files.open");
        let file_error = nsh_services
            .files_read_text(&file_host_ctx, file_handle.id.as_str(), None)
            .expect_err("撤销后旧文件句柄必须拒绝");
        assert_eq!(file_error.code, ErrorCode::PermissionDenied);
        let image_error = nsh_services
            .clipboard_write_image(&image_host_ctx, image_handle.id.as_str(), false)
            .expect_err("撤销后无关授权变更也不得放行旧图片句柄");
        assert_eq!(image_error.code, ErrorCode::PermissionDenied);

        // 撤销后重新授予：绑定再次推进，旧句柄仍拒绝；新签发句柄可用。
        engine
            .manager()
            .grant_permission(plugin_id, "files.open")
            .expect("重新授予 files.open");
        let regrant_error = nsh_services
            .files_read_text(&file_host_ctx, file_handle.id.as_str(), None)
            .expect_err("撤销重授后旧文件句柄不得复活");
        assert_eq!(regrant_error.code, ErrorCode::PermissionDenied);
        let (regrant_snapshot, regrant_binding) = engine
            .manager()
            .authorization_with_binding(plugin_id)
            .expect("重授后绑定");
        let new_file_context = resources
            .issue_launcher_context_with_binding(
                plugin_id,
                &descriptor.version,
                regrant_snapshot.epoch,
                regrant_binding,
                &file_ui,
            )
            .expect("重授后签发新文件句柄");
        let new_file_handle = new_file_context.handle.clone().expect("新文件句柄");
        let new_read = nsh_services
            .files_read_text(&file_host_ctx, new_file_handle.id.as_str(), None)
            .expect("当前绑定新句柄可读");
        assert_eq!(new_read.text, "p25p5-file-content");

        // 禁用再启用推进绑定并清理运行时权限：旧句柄不能复活。
        engine
            .manager()
            .disable_plugin(plugin_id)
            .expect("禁用插件");
        let disabled_error = nsh_services
            .files_read_text(&file_host_ctx, new_file_handle.id.as_str(), None)
            .expect_err("禁用后旧句柄必须拒绝");
        assert_eq!(disabled_error.code, ErrorCode::PermissionDenied);
        engine
            .manager()
            .enable_plugin(plugin_id)
            .expect("重新启用插件");
        engine
            .manager()
            .grant_permission(plugin_id, "files.open")
            .expect("启用后授予 files.open");
        let (enabled_snapshot, enabled_binding) = engine
            .manager()
            .authorization_with_binding(plugin_id)
            .expect("启用后绑定");
        let enabled_context = resources
            .issue_launcher_context_with_binding(
                plugin_id,
                &descriptor.version,
                enabled_snapshot.epoch,
                enabled_binding,
                &file_ui,
            )
            .expect("启用后签发文件句柄");
        let enabled_handle = enabled_context.handle.clone().expect("启用后句柄");
        let enabled_read = nsh_services
            .files_read_text(&file_host_ctx, enabled_handle.id.as_str(), None)
            .expect("启用后当前绑定新句柄可读");
        assert_eq!(enabled_read.text, "p25p5-file-content");

        // 版本切换后旧 v1 文件/图片句柄全部拒绝，v2 新句柄按当前绑定恢复。
        let package_v2 = workspace.root().join("resource-v2.runba");
        fs::write(
            &package_v2,
            resource_package(plugin_id, "2.0.0", &permissions),
        )
        .expect("写入 v2 包");
        let report_v2 = engine.preflight(&package_v2).expect("预检 v2");
        engine
            .confirm(&report_v2.preflight_id, report_v2.required_approval)
            .expect("升级 v2");
        let version_error = nsh_services
            .files_read_text(&file_host_ctx, enabled_handle.id.as_str(), None)
            .expect_err("版本切换后旧文件句柄必须拒绝");
        assert_eq!(version_error.code, ErrorCode::PermissionDenied);
        let version_image_error = nsh_services
            .clipboard_write_image(&image_host_ctx, image_handle.id.as_str(), false)
            .expect_err("版本切换后旧图片句柄必须拒绝");
        assert_eq!(version_image_error.code, ErrorCode::PermissionDenied);
        engine
            .manager()
            .grant_permission(plugin_id, "files.open")
            .expect("v2 授予 files.open");
        let (v2_snapshot, v2_binding) = engine
            .manager()
            .authorization_with_binding(plugin_id)
            .expect("v2 绑定");
        let descriptor_v2 = engine
            .resolve_descriptor(plugin_id)
            .expect("解析 v2 描述符");
        let v2_context = resources
            .issue_launcher_context_with_binding(
                plugin_id,
                &descriptor_v2.version,
                v2_snapshot.epoch,
                v2_binding,
                &file_ui,
            )
            .expect("v2 签发文件句柄");
        let v2_handle = v2_context.handle.clone().expect("v2 句柄");
        let v2_session = engine
            .nsh_runtime()
            .open_instance(&descriptor_v2, &NshLaunch::empty("panel"))
            .expect("打开 v2 面板");
        let v2_host_ctx = resource_host_context(&descriptor_v2, &v2_session);
        let v2_read = nsh_services
            .files_read_text(&v2_host_ctx, v2_handle.id.as_str(), None)
            .expect("v2 当前绑定新句柄可读");
        assert_eq!(v2_read.text, "p25p5-file-content");
    }
}
