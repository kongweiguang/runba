// @author kongweiguang

//! P17k 系统剪贴板单次读写适配器。
//!
//! 只在 P17h 服务栈核验 `clipboard.read`/`clipboard.write` 权限后处理单次调用：
//! 不注册剪贴板监听、不轮询、不保留历史，相关持续监听与历史服务由 P20 负责。
//! 显式用户粘贴读取（`read_for_paste`）同样只在主窗口用户主动触发时执行一次，
//! 按文件列表 → 文本 → 图片优先级返回有界快照，不读取或写入历史与日志。
//! 敏感标记原样传给平台层：Windows 写入系统剪贴板历史/云同步排除格式，macOS
//! 写入 `org.nspasteboard.ConcealedType`，Linux/X11 写入
//! `x-kde-passwordManagerHint=secret`；平台是否遵守属于系统与第三方剪贴板管理器
//! 行为，适配器只负责按标准格式标记。

use std::borrow::Cow;
use std::io::Cursor;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use runba_contracts::ErrorCode;
use runba_nsh_runtime::{HostServiceError, HostServiceResult};
use runba_plugin_host::{
    ClipboardBackend, ClipboardFile, ClipboardHistoryContent, ClipboardHistoryImage,
    ClipboardImage, HostAccessContext,
};

use super::ensure_context;

/// 与 P17h `files.writeImage`/剪贴板图片上限一致的 16 MiB 防护。
const MAX_CLIPBOARD_IMAGE_BYTES: usize = 16 * 1024 * 1024;
/// 避免解码超大图片耗尽内存的边长上限。
const MAX_CLIPBOARD_IMAGE_DIMENSION: u32 = 8192;
/// 图片解码阶段允许的最大分配量。
const MAX_CLIPBOARD_IMAGE_ALLOC: u64 = 128 * 1024 * 1024;
/// 文件列表条目上限，与 P20h 历史事件源的单次采集上限一致。
const MAX_CLIPBOARD_FILES: usize = 100;
/// 单个文件路径允许的最大 UTF-8 字节数，防止异常长路径传给平台 API。
const MAX_CLIPBOARD_PATH_BYTES: usize = 32_768;
/// 显式粘贴文本上限，与主窗口 `MAX_LAUNCHER_CLIPBOARD_BYTES` 及 v1 文本上限一致。
const MAX_CLIPBOARD_TEXT_BYTES: usize = 1024 * 1024;
/// 文件展示名最大字符数，与 P20h 列表展示上限保持一致。
const MAX_CLIPBOARD_FILE_NAME_CHARS: usize = 256;

/// 已解码为 RGBA8 的剪贴板图片载荷。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct DecodedClipboardImage {
    pub width: usize,
    pub height: usize,
    pub rgba: Vec<u8>,
}

/// 系统剪贴板底层操作接口。
///
/// 抽成接口是为了让单元测试只验证参数校验、敏感标记透传和解码结果，不触碰真实
/// 系统剪贴板；正式实现 `ArboardClipboardOps` 才调用平台 API。
pub(crate) trait ClipboardOps: Send + Sync {
    /// 读取当前系统剪贴板文本；仅在已授权且显式调用时执行一次。
    fn read_text(&self) -> HostServiceResult<Option<String>>;
    /// 显式用户粘贴读取一次有界快照；构造/普通搜索不会调用，不保留副本。
    fn read_for_paste(&self) -> HostServiceResult<Option<ClipboardHistoryContent>>;
    /// 写入文本并把敏感标记交给平台实现。
    fn write_text(&self, text: &str, sensitive: bool) -> HostServiceResult<()>;
    /// 写入已校验并解码的图片并传递敏感标记。
    fn write_image(&self, image: DecodedClipboardImage, sensitive: bool) -> HostServiceResult<()>;
    /// 写入已由桌面层验证存在的文件路径列表并传递敏感标记。
    fn write_files(&self, paths: &[PathBuf], sensitive: bool) -> HostServiceResult<()>;
}

/// 桌面真实剪贴板适配器；构造不打开剪贴板，每次调用单独持有/释放系统剪贴板。
pub(crate) struct NativeClipboard {
    ops: Arc<dyn ClipboardOps>,
}

impl NativeClipboard {
    /// 创建使用 arboard 后端的真实适配器；构造阶段无系统 I/O。
    pub(crate) fn new() -> Self {
        Self {
            ops: Arc::new(ArboardClipboardOps),
        }
    }
}

impl ClipboardBackend for NativeClipboard {
    /// 读取剪贴板文本；只由已授权的显式 `clipboard.readText` 调用触发，绝不轮询。
    fn read_text(&self, context: &HostAccessContext) -> HostServiceResult<Option<String>> {
        ensure_context(context)?;
        self.ops.read_text()
    }

    /// 显式用户粘贴读取；只透传一次快照，校验上下文后不缓存正文或路径。
    fn read_for_paste(
        &self,
        context: &HostAccessContext,
    ) -> HostServiceResult<Option<ClipboardHistoryContent>> {
        ensure_context(context)?;
        self.ops.read_for_paste()
    }

    /// 写入剪贴板文本；敏感标记原样传给底层平台实现。
    fn write_text(
        &self,
        context: &HostAccessContext,
        text: &str,
        sensitive: bool,
    ) -> HostServiceResult<()> {
        ensure_context(context)?;
        self.ops.write_text(text, sensitive)
    }

    /// 写入受控图片句柄内容；先复核大小、MIME 与安全解码再交给平台层。
    fn write_image(
        &self,
        context: &HostAccessContext,
        image: &ClipboardImage,
        sensitive: bool,
    ) -> HostServiceResult<()> {
        ensure_context(context)?;
        let decoded = decode_clipboard_image(image)?;
        self.ops.write_image(decoded, sensitive)
    }

    /// 写入历史记录中的文件列表；只接受宿主已保存且仍存在的绝对路径，
    /// 不把路径回显给插件或日志。
    fn write_files(
        &self,
        context: &HostAccessContext,
        files: &[ClipboardFile],
        sensitive: bool,
    ) -> HostServiceResult<()> {
        ensure_context(context)?;
        let paths = validate_clipboard_files(files)?;
        self.ops.write_files(&paths, sensitive)
    }
}

/// 校验历史文件列表的边界与当前存在性。
///
/// 历史服务只从系统事件源的受控采集或宿主合并结果取得这些路径；这里仍拒绝空
/// 列表、相对路径、非 UTF-8/含 NUL 路径及已删除文件，错误文案不回显真实路径。
fn validate_clipboard_files(files: &[ClipboardFile]) -> HostServiceResult<Vec<PathBuf>> {
    if files.is_empty() {
        return Err(HostServiceError::new(
            ErrorCode::InvalidRequest,
            "剪贴板文件列表不能为空",
        ));
    }
    if files.len() > MAX_CLIPBOARD_FILES {
        return Err(HostServiceError::new(
            ErrorCode::ResourceLimit,
            "剪贴板文件数量超过 100 项上限",
        ));
    }
    let mut paths = Vec::with_capacity(files.len());
    for file in files {
        let path = file.path.as_ref().ok_or_else(|| {
            HostServiceError::new(ErrorCode::NotFound, "剪贴板历史文件路径不可用")
        })?;
        if !path.is_absolute() {
            return Err(HostServiceError::new(
                ErrorCode::InvalidRequest,
                "剪贴板文件路径必须是绝对路径",
            ));
        }
        let Some(path_text) = path.to_str() else {
            return Err(HostServiceError::new(
                ErrorCode::InvalidRequest,
                "剪贴板文件路径包含无法传递的字符",
            ));
        };
        if path_text.is_empty()
            || path_text.len() > MAX_CLIPBOARD_PATH_BYTES
            || path_text.contains('\0')
        {
            return Err(HostServiceError::new(
                ErrorCode::InvalidRequest,
                "剪贴板文件路径长度或字符不受支持",
            ));
        }
        if std::fs::symlink_metadata(path).is_err() {
            return Err(HostServiceError::new(
                ErrorCode::NotFound,
                "剪贴板历史文件已不存在或不可访问",
            ));
        }
        paths.push(path.clone());
    }
    Ok(paths)
}

/// 映射 MIME 到受支持的图片格式；仅支持常见位图，拒绝 SVG 等需要外部解释器的格式。
fn clipboard_image_format(mime: &str) -> Option<image::ImageFormat> {
    match mime.trim().to_ascii_lowercase().as_str() {
        "image/png" => Some(image::ImageFormat::Png),
        "image/jpeg" | "image/jpg" => Some(image::ImageFormat::Jpeg),
        "image/bmp" | "image/x-ms-bmp" => Some(image::ImageFormat::Bmp),
        "image/gif" => Some(image::ImageFormat::Gif),
        "image/webp" => Some(image::ImageFormat::WebP),
        _ => None,
    }
}

/// 校验并解码图片字节为 RGBA8。
///
/// 使用内容猜测格式并要求与声明的 MIME 一致，避免把伪装扩展名的数据交给错误
/// 解码器；同时限制压缩大小、边长与解码分配，防止压缩炸弹拖垮宿主进程。
pub(crate) fn decode_clipboard_image(
    image: &ClipboardImage,
) -> HostServiceResult<DecodedClipboardImage> {
    if image.bytes.is_empty() {
        return Err(HostServiceError::new(
            ErrorCode::InvalidRequest,
            "剪贴板图片内容为空",
        ));
    }
    if image.bytes.len() > MAX_CLIPBOARD_IMAGE_BYTES {
        return Err(HostServiceError::new(
            ErrorCode::ResourceLimit,
            "剪贴板图片超过 16 MiB 上限",
        ));
    }
    let expected = clipboard_image_format(&image.mime).ok_or_else(|| {
        HostServiceError::new(
            ErrorCode::Unsupported,
            "剪贴板图片仅支持 PNG、JPEG、BMP、GIF 与 WebP",
        )
    })?;
    let reader = image::ImageReader::new(Cursor::new(image.bytes.as_slice()))
        .with_guessed_format()
        .map_err(|_| HostServiceError::new(ErrorCode::InvalidRequest, "读取剪贴板图片格式失败"))?;
    if reader.format() != Some(expected) {
        return Err(HostServiceError::new(
            ErrorCode::InvalidRequest,
            "剪贴板图片内容与声明的 MIME 不一致",
        ));
    }
    let mut reader = reader;
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(MAX_CLIPBOARD_IMAGE_DIMENSION);
    limits.max_image_height = Some(MAX_CLIPBOARD_IMAGE_DIMENSION);
    limits.max_alloc = Some(MAX_CLIPBOARD_IMAGE_ALLOC);
    reader.limits(limits);
    let decoded = reader.decode().map_err(|error| match error {
        image::ImageError::Limits(_) => {
            HostServiceError::new(ErrorCode::ResourceLimit, "剪贴板图片尺寸或解码内存超过限制")
        }
        _ => HostServiceError::new(ErrorCode::InvalidRequest, "剪贴板图片内容无法解码"),
    })?;
    let rgba = decoded.to_rgba8();
    let (width, height) = rgba.dimensions();
    if width == 0 || height == 0 {
        return Err(HostServiceError::new(
            ErrorCode::InvalidRequest,
            "剪贴板图片尺寸无效",
        ));
    }
    if width > MAX_CLIPBOARD_IMAGE_DIMENSION || height > MAX_CLIPBOARD_IMAGE_DIMENSION {
        return Err(HostServiceError::new(
            ErrorCode::ResourceLimit,
            "剪贴板图片尺寸超过限制",
        ));
    }
    let bytes = rgba.into_raw();
    if bytes.len() as u64 > MAX_CLIPBOARD_IMAGE_ALLOC {
        return Err(HostServiceError::new(
            ErrorCode::ResourceLimit,
            "剪贴板图片解码结果超过内存限制",
        ));
    }
    Ok(DecodedClipboardImage {
        width: width as usize,
        height: height as usize,
        rgba: bytes,
    })
}

/// 真实系统剪贴板实现；使用 arboard 读取/写入并补齐 Windows 图片敏感标记。
struct ArboardClipboardOps;

impl ClipboardOps for ArboardClipboardOps {
    /// 单次读取系统剪贴板文本；剪贴板为空或非文本时按契约返回 `None`。
    fn read_text(&self) -> HostServiceResult<Option<String>> {
        let mut clipboard = open_arboard_clipboard()?;
        match clipboard.get_text() {
            Ok(text) => Ok(Some(text)),
            Err(arboard::Error::ContentNotAvailable) => Ok(None),
            Err(error) => Err(map_arboard_error(error, "读取系统剪贴板失败")),
        }
    }

    /// 显式粘贴快照：按文件列表 → 文本 → 图片顺序读取首个可用类型，
    /// 所有内容都经上限与安全解码后才返回，空剪贴板返回 `None`。
    fn read_for_paste(&self) -> HostServiceResult<Option<ClipboardHistoryContent>> {
        let mut clipboard = open_arboard_clipboard()?;
        match clipboard.get().file_list() {
            Ok(paths) if !paths.is_empty() => {
                let files = clipboard_files_from_paths(paths)?;
                return Ok(Some(ClipboardHistoryContent::Files(files)));
            }
            Ok(_) | Err(arboard::Error::ContentNotAvailable) => {}
            Err(error) => {
                return Err(map_arboard_error(error, "读取系统剪贴板文件列表失败"));
            }
        }
        match clipboard.get_text() {
            Ok(text) if !text.is_empty() => {
                if text.len() > MAX_CLIPBOARD_TEXT_BYTES {
                    return Err(HostServiceError::new(
                        ErrorCode::ResourceLimit,
                        "剪贴板文本超过 1 MiB 上限",
                    ));
                }
                return Ok(Some(ClipboardHistoryContent::Text(text)));
            }
            Ok(_) | Err(arboard::Error::ContentNotAvailable) => {}
            Err(error) => return Err(map_arboard_error(error, "读取系统剪贴板文本失败")),
        }
        match clipboard.get_image() {
            Ok(image) => {
                let image =
                    clipboard_image_from_rgba(image.width, image.height, image.bytes.into_owned())?;
                return Ok(Some(ClipboardHistoryContent::Image(image)));
            }
            Err(arboard::Error::ContentNotAvailable) => {}
            Err(error) => return Err(map_arboard_error(error, "读取系统剪贴板图片失败")),
        }
        Ok(None)
    }

    /// 单次写入系统剪贴板文本，并在平台支持时附加敏感内容排除标记。
    fn write_text(&self, text: &str, sensitive: bool) -> HostServiceResult<()> {
        let mut clipboard = open_arboard_clipboard()?;
        write_text_platform(&mut clipboard, text, sensitive)?;
        #[cfg(windows)]
        if sensitive {
            finalize_windows_sensitive(&mut clipboard)?;
        }
        Ok(())
    }

    /// 单次写入系统剪贴板图片；Windows 图片写入后必须补写敏感排除格式。
    fn write_image(&self, image: DecodedClipboardImage, sensitive: bool) -> HostServiceResult<()> {
        let mut clipboard = open_arboard_clipboard()?;
        let payload = arboard::ImageData {
            width: image.width,
            height: image.height,
            bytes: Cow::Owned(image.rgba),
        };
        write_image_platform(&mut clipboard, payload, sensitive)?;
        #[cfg(windows)]
        if sensitive {
            finalize_windows_sensitive(&mut clipboard)?;
        }
        Ok(())
    }

    /// 单次写入系统剪贴板文件列表；Windows 使用 CF_HDROP，其他平台明确回退。
    fn write_files(&self, paths: &[PathBuf], sensitive: bool) -> HostServiceResult<()> {
        write_file_list_platform(paths, sensitive)
    }
}

/// 把系统文件列表转换为宿主受控文件载荷；只读取展示名与只读元数据，
/// 拒绝相对路径、失效文件、非 UTF-8 路径、超量条目和过长路径。
fn clipboard_files_from_paths(paths: Vec<PathBuf>) -> HostServiceResult<Vec<ClipboardFile>> {
    if paths.is_empty() {
        return Ok(Vec::new());
    }
    if paths.len() > MAX_CLIPBOARD_FILES {
        return Err(HostServiceError::new(
            ErrorCode::ResourceLimit,
            "剪贴板文件数量超过 100 项上限",
        ));
    }
    let mut files = Vec::with_capacity(paths.len());
    for path in paths {
        if !path.is_absolute() {
            return Err(HostServiceError::new(
                ErrorCode::InvalidRequest,
                "剪贴板文件路径必须是绝对路径",
            ));
        }
        let name = clipboard_display_file_name(&path);
        let size_bytes = std::fs::symlink_metadata(&path)
            .ok()
            .filter(|metadata| metadata.is_file())
            .map(|metadata| metadata.len())
            .unwrap_or(0);
        files.push(ClipboardFile {
            name,
            path: Some(path),
            size_bytes,
        });
    }
    // 复用写入侧的路径存在性、编码和数量复核，避免读端口接受失效路径。
    let _ = validate_clipboard_files(&files)?;
    Ok(files)
}

/// 从路径提取安全展示文件名；真实路径只留在宿主内部字段，不进入展示或错误。
fn clipboard_display_file_name(path: &Path) -> String {
    let raw = path
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| "file".to_owned());
    let cleaned: String = raw
        .chars()
        .filter(|character| !character.is_control())
        .take(MAX_CLIPBOARD_FILE_NAME_CHARS)
        .collect();
    if cleaned.trim().is_empty() {
        "file".to_owned()
    } else {
        cleaned
    }
}

/// 把平台返回的 RGBA 像素编码为受控 PNG；拒绝空尺寸、超限尺寸、
/// 像素长度不一致和超过 16 MiB 的编码结果，避免压缩炸弹或残缺图片进入上下文。
fn clipboard_image_from_rgba(
    width: usize,
    height: usize,
    rgba: Vec<u8>,
) -> HostServiceResult<ClipboardHistoryImage> {
    if width == 0 || height == 0 {
        return Err(HostServiceError::new(
            ErrorCode::InvalidRequest,
            "剪贴板图片尺寸无效",
        ));
    }
    let width_u32 = u32::try_from(width)
        .map_err(|_| HostServiceError::new(ErrorCode::ResourceLimit, "剪贴板图片尺寸超过限制"))?;
    let height_u32 = u32::try_from(height)
        .map_err(|_| HostServiceError::new(ErrorCode::ResourceLimit, "剪贴板图片尺寸超过限制"))?;
    if width_u32 > MAX_CLIPBOARD_IMAGE_DIMENSION || height_u32 > MAX_CLIPBOARD_IMAGE_DIMENSION {
        return Err(HostServiceError::new(
            ErrorCode::ResourceLimit,
            "剪贴板图片尺寸超过限制",
        ));
    }
    let expected = width
        .checked_mul(height)
        .and_then(|pixels| pixels.checked_mul(4))
        .ok_or_else(|| HostServiceError::new(ErrorCode::ResourceLimit, "剪贴板图片尺寸超过限制"))?;
    if rgba.len() != expected {
        return Err(HostServiceError::new(
            ErrorCode::InvalidRequest,
            "剪贴板图片像素数据长度无效",
        ));
    }
    if expected as u64 > MAX_CLIPBOARD_IMAGE_ALLOC {
        return Err(HostServiceError::new(
            ErrorCode::ResourceLimit,
            "剪贴板图片解码结果超过内存限制",
        ));
    }
    let image = image::RgbaImage::from_raw(width_u32, height_u32, rgba)
        .ok_or_else(|| HostServiceError::new(ErrorCode::InvalidRequest, "剪贴板图片尺寸无效"))?;
    let mut bytes = Vec::new();
    image::DynamicImage::ImageRgba8(image)
        .write_to(&mut Cursor::new(&mut bytes), image::ImageFormat::Png)
        .map_err(|_| HostServiceError::new(ErrorCode::InvalidRequest, "剪贴板图片编码失败"))?;
    if bytes.is_empty() {
        return Err(HostServiceError::new(
            ErrorCode::InvalidRequest,
            "剪贴板图片编码失败",
        ));
    }
    if bytes.len() > MAX_CLIPBOARD_IMAGE_BYTES {
        return Err(HostServiceError::new(
            ErrorCode::ResourceLimit,
            "剪贴板图片超过 16 MiB 上限",
        ));
    }
    Ok(ClipboardHistoryImage {
        name: "clipboard.png".to_owned(),
        mime: "image/png".to_owned(),
        bytes,
        width: Some(width_u32),
        height: Some(height_u32),
    })
}

/// 按平台写入文件列表；Windows 清空剪贴板后写入宽字符文件列表，敏感时补排除格式。
fn write_file_list_platform(paths: &[PathBuf], sensitive: bool) -> HostServiceResult<()> {
    #[cfg(windows)]
    {
        use clipboard_win::raw;
        let strings: Vec<&str> = paths
            .iter()
            .map(|path| path.to_str())
            .collect::<Option<Vec<_>>>()
            .ok_or_else(|| {
                HostServiceError::new(
                    ErrorCode::InvalidRequest,
                    "剪贴板文件路径包含无法传递的字符",
                )
            })?;
        if strings.is_empty() {
            return Err(HostServiceError::new(
                ErrorCode::InvalidRequest,
                "剪贴板文件列表不能为空",
            ));
        }
        let _clipboard = clipboard_win::Clipboard::new_attempts(10).map_err(|_| {
            HostServiceError::new(ErrorCode::Unavailable, "系统剪贴板正被其他程序占用").retryable()
        })?;
        raw::empty().map_err(|_| write_file_list_error())?;
        raw::set_file_list(&strings).map_err(|_| write_file_list_error())?;
        if sensitive && mark_windows_sensitive_open().is_err() {
            // 敏感标记失败时清空刚写入的列表，避免未标记内容残留系统剪贴板。
            let _ = raw::empty();
            return Err(sensitive_mark_error());
        }
        Ok(())
    }
    #[cfg(not(windows))]
    {
        let mut clipboard = open_arboard_clipboard()?;
        #[cfg(target_os = "macos")]
        let result = {
            use arboard::SetExtApple;
            if sensitive {
                clipboard.set().exclude_from_history().file_list(paths)
            } else {
                clipboard.set().file_list(paths)
            }
        };
        #[cfg(all(unix, not(target_os = "macos")))]
        let result = {
            use arboard::SetExtLinux;
            if sensitive {
                clipboard.set().exclude_from_history().file_list(paths)
            } else {
                clipboard.set().file_list(paths)
            }
        };
        #[cfg(not(any(target_os = "macos", unix)))]
        let result = {
            let _ = sensitive;
            clipboard.set().file_list(paths)
        };
        result.map_err(|error| map_arboard_error(error, "写入系统剪贴板文件列表失败"))
    }
}

/// Windows 文件列表写入失败的稳定错误，不包含任何真实文件路径。
#[cfg(windows)]
fn write_file_list_error() -> HostServiceError {
    HostServiceError::new(ErrorCode::Unavailable, "写入系统剪贴板文件列表失败")
}

/// Linux 下保留一个 arboard 句柄，避免最后一个本地 `Clipboard` 释放时销毁 X11
/// 选择所有者窗口，导致刚写入的文本/图片/文件列表在用户粘贴前消失；这只是进程级
/// 服务句柄，不读取或缓存用户内容。其他平台仍按单次操作创建和释放。
#[cfg(target_os = "linux")]
static LINUX_CLIPBOARD_KEEPER: std::sync::Mutex<Option<arboard::Clipboard>> =
    std::sync::Mutex::new(None);

/// 打开 arboard 句柄并把平台错误转换为稳定的 v1 错误码。
fn open_arboard_clipboard() -> HostServiceResult<arboard::Clipboard> {
    #[cfg(target_os = "linux")]
    {
        let mut keeper = LINUX_CLIPBOARD_KEEPER
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if keeper.is_none() {
            let clipboard = arboard::Clipboard::new()
                .map_err(|error| map_arboard_error(error, "系统剪贴板当前不可用"))?;
            *keeper = Some(clipboard);
        }
    }
    arboard::Clipboard::new().map_err(|error| map_arboard_error(error, "系统剪贴板当前不可用"))
}

/// 将 arboard 错误映射为 v1 封闭错误码，消息不包含剪贴板正文或平台内部细节。
fn map_arboard_error(error: arboard::Error, fallback: &str) -> HostServiceError {
    match error {
        arboard::Error::ClipboardNotSupported => {
            HostServiceError::new(ErrorCode::Unsupported, "当前桌面环境不支持系统剪贴板")
        }
        arboard::Error::ClipboardOccupied => {
            HostServiceError::new(ErrorCode::Unavailable, "系统剪贴板正被其他程序占用").retryable()
        }
        arboard::Error::ConversionFailure => {
            HostServiceError::new(ErrorCode::InvalidRequest, "内容无法转换为系统剪贴板格式")
        }
        arboard::Error::ContentNotAvailable => {
            HostServiceError::new(ErrorCode::NotFound, "系统剪贴板没有可用文本")
        }
        _ => HostServiceError::new(ErrorCode::Unavailable, fallback),
    }
}

/// 按平台能力写入文本：敏感内容使用 arboard 的排除扩展，避免进入系统历史。
fn write_text_platform(
    clipboard: &mut arboard::Clipboard,
    text: &str,
    sensitive: bool,
) -> HostServiceResult<()> {
    #[cfg(windows)]
    let result = {
        use arboard::SetExtWindows;
        if sensitive {
            clipboard
                .set()
                .exclude_from_monitoring()
                .exclude_from_cloud()
                .exclude_from_history()
                .text(text)
        } else {
            clipboard.set_text(text)
        }
    };
    #[cfg(target_os = "macos")]
    let result = {
        use arboard::SetExtApple;
        if sensitive {
            clipboard.set().exclude_from_history().text(text)
        } else {
            clipboard.set_text(text)
        }
    };
    #[cfg(all(unix, not(target_os = "macos")))]
    let result = {
        use arboard::SetExtLinux;
        if sensitive {
            clipboard.set().exclude_from_history().text(text)
        } else {
            clipboard.set_text(text)
        }
    };
    #[cfg(not(any(windows, unix)))]
    let result = {
        let _ = sensitive;
        clipboard.set_text(text)
    };
    result.map_err(|error| map_arboard_error(error, "写入系统剪贴板失败"))
}

/// 按平台能力写入图片；敏感标记在 Windows 由后置格式写入补齐，其他平台用扩展。
fn write_image_platform(
    clipboard: &mut arboard::Clipboard,
    image: arboard::ImageData<'static>,
    sensitive: bool,
) -> HostServiceResult<()> {
    #[cfg(windows)]
    let result = {
        // arboard 3.7.0 的 Windows 图片写入未应用排除标记，敏感标记由调用方在
        // 写入后通过 `finalize_windows_sensitive` 补齐；这里只负责图片字节。
        let _ = sensitive;
        clipboard.set_image(image)
    };
    #[cfg(target_os = "macos")]
    let result = {
        use arboard::SetExtApple;
        if sensitive {
            clipboard.set().exclude_from_history().image(image)
        } else {
            clipboard.set_image(image)
        }
    };
    #[cfg(all(unix, not(target_os = "macos")))]
    let result = {
        use arboard::SetExtLinux;
        if sensitive {
            clipboard.set().exclude_from_history().image(image)
        } else {
            clipboard.set_image(image)
        }
    };
    #[cfg(not(any(windows, unix)))]
    let result = {
        let _ = sensitive;
        clipboard.set_image(image)
    };
    result.map_err(|error| map_arboard_error(error, "写入系统剪贴板图片失败"))
}

/// Windows 敏感剪贴板写入失败时的统一错误。
#[cfg(windows)]
fn sensitive_mark_error() -> HostServiceError {
    HostServiceError::new(ErrorCode::Unavailable, "系统剪贴板敏感标记失败，已取消写入")
}

/// 在已经打开的 Windows 剪贴板上补写历史与云同步排除格式。
///
/// 拆成已持锁版本供文件列表写入复用：调用方必须先打开剪贴板并完成内容写入，
/// 这里只用 `set_without_clear` 追加零值 DWORD 格式，不读取正文。
#[cfg(windows)]
fn mark_windows_sensitive_open() -> HostServiceResult<()> {
    const FORMATS: [&str; 4] = [
        "ExcludeClipboardContentFromMonitorProcessing",
        "CanIncludeInClipboardHistory",
        "CanUploadClipboardDataToCloud",
        "CanUploadToCloudClipboard",
    ];
    let zero = 0u32.to_ne_bytes();
    for name in FORMATS {
        if let Some(format) = clipboard_win::raw::register_format(name) {
            clipboard_win::raw::set_without_clear(format.get(), &zero)
                .map_err(|_| sensitive_mark_error())?;
        }
    }
    Ok(())
}

/// 在 Windows 当前剪贴板条目上补写历史与云同步排除格式。
///
/// 使用 clipboard-win 的安全封装在已写入内容后追加零值 DWORD 格式；arboard 的
/// `ExcludeClipboardContentFromMonitorProcessing` 与 `CanIncludeInClipboardHistory`
/// 之外再写入官方云格式名，兼容只识别部分格式的系统版本。该操作不读取内容。
#[cfg(windows)]
fn mark_windows_sensitive() -> HostServiceResult<()> {
    let _clipboard =
        clipboard_win::Clipboard::new_attempts(10).map_err(|_| sensitive_mark_error())?;
    mark_windows_sensitive_open()
}

/// Windows 敏感写入失败时尝试清空刚写入的内容，避免无标记的敏感数据残留历史。
#[cfg(windows)]
fn finalize_windows_sensitive(clipboard: &mut arboard::Clipboard) -> HostServiceResult<()> {
    if mark_windows_sensitive().is_ok() {
        return Ok(());
    }
    let _ = clipboard.clear();
    Err(sensitive_mark_error())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;
    use std::sync::Mutex;

    use runba_plugin_host::ClipboardBackend;

    /// 构造字段完整但不对应真实文件的测试上下文。
    fn test_context() -> HostAccessContext {
        HostAccessContext {
            plugin_id: "dev.runba.p17.native".to_owned(),
            plugin_version: "1.0.0".to_owned(),
            command_id: "copy".to_owned(),
            request_id: "request-clipboard".to_owned(),
            instance_id: "instance-clipboard".to_owned(),
            generation: 1,
            data_dir: std::path::PathBuf::from("runba-test-placeholder"),
            dark: false,
        }
    }

    /// 测试剪贴板底层记录调用参数，绝不访问真实系统剪贴板。
    #[derive(Default)]
    struct FakeClipboardState {
        read_result: Option<HostServiceResult<Option<String>>>,
        paste_result: Option<HostServiceResult<Option<ClipboardHistoryContent>>>,
        paste_reads: usize,
        fail_write: Option<HostServiceError>,
        text_writes: Vec<(String, bool)>,
        image_writes: Vec<(DecodedClipboardImage, bool)>,
        file_writes: Vec<(Vec<PathBuf>, bool)>,
    }

    #[derive(Default)]
    struct FakeClipboardOps {
        state: Mutex<FakeClipboardState>,
    }

    impl ClipboardOps for FakeClipboardOps {
        /// 返回预置读取结果，缺省视为剪贴板没有文本。
        fn read_text(&self) -> HostServiceResult<Option<String>> {
            self.state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .read_result
                .clone()
                .unwrap_or(Ok(None))
        }

        /// 返回预置的显式粘贴快照并记录读取次数，绝不访问真实剪贴板。
        fn read_for_paste(&self) -> HostServiceResult<Option<ClipboardHistoryContent>> {
            let mut state = self
                .state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            state.paste_reads += 1;
            state.paste_result.clone().unwrap_or(Ok(None))
        }

        /// 记录文本与敏感标记；预置失败时原样返回错误且不记录写入。
        fn write_text(&self, text: &str, sensitive: bool) -> HostServiceResult<()> {
            let mut state = self
                .state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if let Some(error) = state.fail_write.clone() {
                return Err(error);
            }
            state.text_writes.push((text.to_owned(), sensitive));
            Ok(())
        }

        /// 记录解码后的图片与敏感标记；预置失败时原样返回错误。
        fn write_image(
            &self,
            image: DecodedClipboardImage,
            sensitive: bool,
        ) -> HostServiceResult<()> {
            let mut state = self
                .state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if let Some(error) = state.fail_write.clone() {
                return Err(error);
            }
            state.image_writes.push((image, sensitive));
            Ok(())
        }

        /// 记录文件路径列表与敏感标记；预置失败时原样返回错误。
        fn write_files(&self, paths: &[PathBuf], sensitive: bool) -> HostServiceResult<()> {
            let mut state = self
                .state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if let Some(error) = state.fail_write.clone() {
                return Err(error);
            }
            state.file_writes.push((paths.to_vec(), sensitive));
            Ok(())
        }
    }

    /// 用内存替身替换系统后端，验证适配器只透传参数而不触碰平台。
    fn fake_clipboard() -> (NativeClipboard, Arc<FakeClipboardOps>) {
        let ops = Arc::new(FakeClipboardOps::default());
        let clipboard = NativeClipboard {
            ops: ops.clone() as Arc<dyn ClipboardOps>,
        };
        (clipboard, ops)
    }

    /// 生成一张 2×1 RGBA PNG 作为合法剪贴板图片样本。
    fn tiny_png() -> Vec<u8> {
        let mut pixels = Vec::with_capacity(8);
        pixels.extend_from_slice(&[255, 0, 0, 255]);
        pixels.extend_from_slice(&[0, 255, 0, 128]);
        let image = image::RgbaImage::from_raw(2, 1, pixels).expect("构造测试图片");
        let mut bytes = Vec::new();
        image::DynamicImage::ImageRgba8(image)
            .write_to(&mut Cursor::new(&mut bytes), image::ImageFormat::Png)
            .expect("编码测试 PNG");
        bytes
    }

    /// 文本读写应透传敏感标记，并把底层错误原样映射为 v1 错误。
    #[test]
    fn clipboard_text_propagates_sensitive_flag_and_errors() {
        let (clipboard, ops) = fake_clipboard();
        let context = test_context();
        ops.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .read_result = Some(Ok(Some("clipboard-text".to_owned())));
        assert_eq!(
            clipboard.read_text(&context).expect("读取文本"),
            Some("clipboard-text".to_owned())
        );

        clipboard
            .write_text(&context, "normal", false)
            .expect("写入普通文本");
        clipboard
            .write_text(&context, "secret", true)
            .expect("写入敏感文本");
        let state = ops
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        assert_eq!(
            state.text_writes,
            vec![("normal".to_owned(), false), ("secret".to_owned(), true)]
        );
        drop(state);

        ops.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .fail_write =
            Some(HostServiceError::new(ErrorCode::Unavailable, "测试剪贴板占用").retryable());
        let error = clipboard
            .write_text(&context, "x", false)
            .expect_err("底层失败必须返回错误");
        assert_eq!(error.code, ErrorCode::Unavailable);
        assert!(error.retryable);
    }

    /// 图片写入必须解码为 RGBA8 并透传敏感标记，非法格式/内容/大小在底层前拒绝。
    #[test]
    fn clipboard_image_decodes_and_validates_before_ops() {
        let (clipboard, ops) = fake_clipboard();
        let context = test_context();
        let image = ClipboardImage {
            name: "pixel.png".to_owned(),
            mime: "image/png".to_owned(),
            bytes: tiny_png(),
        };
        clipboard
            .write_image(&context, &image, true)
            .expect("写入合法图片");
        let state = ops
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        assert_eq!(state.image_writes.len(), 1);
        let (decoded, sensitive) = &state.image_writes[0];
        assert!(*sensitive);
        assert_eq!((decoded.width, decoded.height), (2, 1));
        assert_eq!(decoded.rgba, vec![255, 0, 0, 255, 0, 255, 0, 128]);
        drop(state);

        let unsupported = ClipboardImage {
            name: "vector.svg".to_owned(),
            mime: "image/svg+xml".to_owned(),
            bytes: b"<svg/>".to_vec(),
        };
        assert_eq!(
            clipboard
                .write_image(&context, &unsupported, false)
                .expect_err("SVG 必须拒绝")
                .code,
            ErrorCode::Unsupported
        );
        let corrupt = ClipboardImage {
            name: "bad.png".to_owned(),
            mime: "image/png".to_owned(),
            bytes: b"not-a-png".to_vec(),
        };
        assert_eq!(
            clipboard
                .write_image(&context, &corrupt, false)
                .expect_err("损坏图片必须拒绝")
                .code,
            ErrorCode::InvalidRequest
        );
        let mismatch = ClipboardImage {
            name: "mismatch.jpg".to_owned(),
            mime: "image/jpeg".to_owned(),
            bytes: tiny_png(),
        };
        assert_eq!(
            clipboard
                .write_image(&context, &mismatch, false)
                .expect_err("MIME 不一致必须拒绝")
                .code,
            ErrorCode::InvalidRequest
        );
        let oversized = ClipboardImage {
            name: "huge.png".to_owned(),
            mime: "image/png".to_owned(),
            bytes: vec![0u8; MAX_CLIPBOARD_IMAGE_BYTES + 1],
        };
        assert_eq!(
            clipboard
                .write_image(&context, &oversized, false)
                .expect_err("超限图片必须拒绝")
                .code,
            ErrorCode::ResourceLimit
        );
        assert_eq!(
            ops.state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .image_writes
                .len(),
            1,
            "校验失败时不能调用底层写入"
        );
    }

    /// 缺少有效上下文的调用必须在到达底层前被拒绝。
    #[test]
    fn clipboard_rejects_invalid_context_without_calling_ops() {
        let (clipboard, ops) = fake_clipboard();
        let mut context = test_context();
        context.plugin_id.clear();
        let error = clipboard
            .write_text(&context, "secret", true)
            .expect_err("无效上下文必须拒绝");
        assert_eq!(error.code, ErrorCode::PermissionDenied);
        assert!(
            ops.state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .text_writes
                .is_empty()
        );
    }

    /// 文件列表写入只把存在的绝对路径交给底层，并拒绝空列表、相对路径、
    /// 缺失路径与超量条目，错误不回显真实路径。
    #[test]
    fn clipboard_files_validate_paths_and_limits_before_ops() {
        let (clipboard, ops) = fake_clipboard();
        let context = test_context();
        let existing = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("Cargo.toml");
        let files = [ClipboardFile {
            name: "Cargo.toml".to_owned(),
            path: Some(existing.clone()),
            size_bytes: 1,
        }];
        clipboard
            .write_files(&context, &files, false)
            .expect("存在的绝对路径应写入");
        clipboard
            .write_files(&context, &files, true)
            .expect("敏感标记应透传");
        {
            let state = ops
                .state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            assert_eq!(
                state.file_writes,
                vec![
                    (vec![existing.clone()], false),
                    (vec![existing.clone()], true),
                ]
            );
        }

        let missing = [ClipboardFile {
            name: "missing.txt".to_owned(),
            path: Some(
                PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("runba-p20m-missing-file.txt"),
            ),
            size_bytes: 0,
        }];
        let error = clipboard
            .write_files(&context, &missing, false)
            .expect_err("不存在路径必须拒绝");
        assert_eq!(error.code, ErrorCode::NotFound);
        assert!(!error.message.contains("missing.txt"));

        let no_path = [ClipboardFile {
            name: "secret.txt".to_owned(),
            path: None,
            size_bytes: 0,
        }];
        assert_eq!(
            clipboard
                .write_files(&context, &no_path, false)
                .expect_err("无路径必须拒绝")
                .code,
            ErrorCode::NotFound
        );
        let relative = [ClipboardFile {
            name: "rel.txt".to_owned(),
            path: Some(PathBuf::from("relative/file.txt")),
            size_bytes: 0,
        }];
        assert_eq!(
            clipboard
                .write_files(&context, &relative, false)
                .expect_err("相对路径必须拒绝")
                .code,
            ErrorCode::InvalidRequest
        );
        assert_eq!(
            clipboard
                .write_files(&context, &[], false)
                .expect_err("空列表必须拒绝")
                .code,
            ErrorCode::InvalidRequest
        );
        let too_many = (0..=MAX_CLIPBOARD_FILES)
            .map(|index| ClipboardFile {
                name: format!("f{index}.txt"),
                path: Some(existing.clone()),
                size_bytes: 1,
            })
            .collect::<Vec<_>>();
        assert_eq!(
            clipboard
                .write_files(&context, &too_many, false)
                .expect_err("超量列表必须拒绝")
                .code,
            ErrorCode::ResourceLimit
        );
        assert_eq!(
            ops.state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .file_writes
                .len(),
            2,
            "校验失败时不能调用底层写入"
        );

        let mut invalid = test_context();
        invalid.plugin_id.clear();
        assert_eq!(
            clipboard
                .write_files(&invalid, &files, false)
                .expect_err("无效上下文必须拒绝")
                .code,
            ErrorCode::PermissionDenied
        );
    }

    /// 支持的 MIME 映射保持稳定，避免声明格式与解码器错位。
    #[test]
    fn clipboard_image_format_mapping_is_explicit() {
        assert_eq!(
            clipboard_image_format("image/png"),
            Some(image::ImageFormat::Png)
        );
        assert_eq!(
            clipboard_image_format("IMAGE/JPEG"),
            Some(image::ImageFormat::Jpeg)
        );
        assert_eq!(clipboard_image_format("image/svg+xml"), None);
    }

    /// 显式粘贴端口只透传一次文本/图片/文件快照，并在上下文无效时不调用底层。
    #[test]
    fn clipboard_explicit_paste_reads_text_image_and_files_through_port() {
        let (clipboard, ops) = fake_clipboard();
        let context = test_context();
        {
            let mut state = ops
                .state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            state.paste_result = Some(Ok(Some(ClipboardHistoryContent::Text("pasted".to_owned()))));
        }
        assert_eq!(
            clipboard.read_for_paste(&context).expect("读取文本快照"),
            Some(ClipboardHistoryContent::Text("pasted".to_owned()))
        );

        let image = clipboard_image_from_rgba(2, 1, vec![255, 0, 0, 255, 0, 255, 0, 128])
            .expect("编码测试图片");
        {
            let mut state = ops
                .state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            state.paste_result = Some(Ok(Some(ClipboardHistoryContent::Image(image.clone()))));
        }
        assert_eq!(
            clipboard.read_for_paste(&context).expect("读取图片快照"),
            Some(ClipboardHistoryContent::Image(image))
        );

        let existing = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("Cargo.toml");
        let files = clipboard_files_from_paths(vec![existing.clone()]).expect("构造文件快照");
        assert_eq!(files.len(), 1);
        assert_eq!(files[0].name, "Cargo.toml");
        assert!(files[0].size_bytes > 0);
        {
            let mut state = ops
                .state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            state.paste_result = Some(Ok(Some(ClipboardHistoryContent::Files(files.clone()))));
        }
        assert_eq!(
            clipboard.read_for_paste(&context).expect("读取文件快照"),
            Some(ClipboardHistoryContent::Files(files))
        );

        {
            let mut state = ops
                .state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            state.paste_result = Some(Err(HostServiceError::new(
                ErrorCode::Unavailable,
                "测试剪贴板错误",
            )));
        }
        assert_eq!(
            clipboard
                .read_for_paste(&context)
                .expect_err("底层错误必须映射")
                .code,
            ErrorCode::Unavailable
        );
        assert_eq!(
            ops.state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .paste_reads,
            4
        );

        let mut invalid = test_context();
        invalid.command_id.clear();
        assert_eq!(
            clipboard
                .read_for_paste(&invalid)
                .expect_err("无效上下文必须拒绝")
                .code,
            ErrorCode::PermissionDenied
        );
        assert_eq!(
            ops.state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .paste_reads,
            4,
            "上下文拒绝不得进入底层读取"
        );
    }

    /// 多文件快照保持宿主路径顺序且只向展示层提供纯文件名，不把目录路径回显给插件。
    #[test]
    fn clipboard_explicit_paste_keeps_multi_file_order_without_path_names() {
        let (clipboard, ops) = fake_clipboard();
        let context = test_context();
        let first = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("Cargo.toml");
        let second = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("src/lib.rs");
        let files = clipboard_files_from_paths(vec![first.clone(), second.clone()])
            .expect("多文件快照应通过验证");
        assert_eq!(files.len(), 2);
        assert_eq!(files[0].name, "Cargo.toml");
        assert_eq!(files[1].name, "lib.rs");
        assert_eq!(files[0].path.as_deref(), Some(first.as_path()));
        assert_eq!(files[1].path.as_deref(), Some(second.as_path()));
        {
            let mut state = ops
                .state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            state.paste_result = Some(Ok(Some(ClipboardHistoryContent::Files(files.clone()))));
        }
        let snapshot = clipboard
            .read_for_paste(&context)
            .expect("读取多文件快照")
            .expect("非空多文件快照");
        let ClipboardHistoryContent::Files(returned) = snapshot else {
            panic!("应返回文件列表快照：{snapshot:?}");
        };
        assert_eq!(returned, files);
        assert!(returned.iter().all(|file| !file.name.contains('/')));
        assert!(returned.iter().all(|file| !file.name.contains('\\')));
        assert_eq!(
            ops.state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .paste_reads,
            1
        );
    }

    /// 图片与文件转换在进入上下文前应用尺寸、像素长度、条目数与存在性限制。
    #[test]
    fn clipboard_paste_helpers_enforce_bounds_without_real_clipboard() {
        assert_eq!(
            clipboard_image_from_rgba(0, 1, Vec::new())
                .expect_err("零宽度必须拒绝")
                .code,
            ErrorCode::InvalidRequest
        );
        assert_eq!(
            clipboard_image_from_rgba(MAX_CLIPBOARD_IMAGE_DIMENSION as usize + 1, 1, vec![0; 4])
                .expect_err("超限尺寸必须拒绝")
                .code,
            ErrorCode::ResourceLimit
        );
        assert_eq!(
            clipboard_image_from_rgba(2, 1, vec![0; 7])
                .expect_err("像素长度不符必须拒绝")
                .code,
            ErrorCode::InvalidRequest
        );
        let encoded = clipboard_image_from_rgba(2, 1, vec![255, 0, 0, 255, 0, 255, 0, 128])
            .expect("合法图片应编码");
        assert_eq!(encoded.mime, "image/png");
        assert_eq!((encoded.width, encoded.height), (Some(2), Some(1)));
        let decoded = decode_clipboard_image(&ClipboardImage {
            name: "paste.png".to_owned(),
            mime: "image/png".to_owned(),
            bytes: encoded.bytes.clone(),
        })
        .expect("编码结果必须是合法 PNG");
        assert_eq!((decoded.width, decoded.height), (2, 1));

        let existing = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("Cargo.toml");
        assert_eq!(
            clipboard_files_from_paths(vec![PathBuf::from("relative.txt")])
                .expect_err("相对路径必须拒绝")
                .code,
            ErrorCode::InvalidRequest
        );
        let missing = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("runba-p25c-missing.txt");
        assert_eq!(
            clipboard_files_from_paths(vec![missing])
                .expect_err("缺失文件必须拒绝")
                .code,
            ErrorCode::NotFound
        );
        let too_many = (0..=MAX_CLIPBOARD_FILES)
            .map(|_| existing.clone())
            .collect::<Vec<_>>();
        assert_eq!(
            clipboard_files_from_paths(too_many)
                .expect_err("超量文件必须拒绝")
                .code,
            ErrorCode::ResourceLimit
        );
    }
}
