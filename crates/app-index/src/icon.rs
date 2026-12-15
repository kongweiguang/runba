// @author kongweiguang

use std::collections::{BTreeMap, HashSet};
use std::fs;
use std::io::{Read as _, Write as _};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use runba_contracts::AppId;
use sha2::{Digest, Sha256};

use crate::error::IndexError;
use crate::model::{AppEntry, IconSource};

/// 原始图标文件复制上限；PE/ICO 使用流式或按目录读取，不受整文件大小限制。
const MAX_ICON_SOURCE_BYTES: u64 = 16 * 1024 * 1024;
/// `.ico` 容器最大读取大小，防止损坏或恶意文件一次占满内存。
const MAX_ICO_FILE_BYTES: u64 = 32 * 1024 * 1024;
/// PE 文件只读头部、节表与目标图标资源，允许大型 Electron 应用；仍拒绝异常巨型文件。
const MAX_PE_FILE_BYTES: u64 = 8 * 1024 * 1024 * 1024;
/// 单个图标资源/帧上限，避免资源目录声明异常大小后分配过多内存。
const MAX_ICON_RESOURCE_BYTES: usize = 8 * 1024 * 1024;
/// 解码后图标边长上限；Windows 标准图标最大 256，预留到 2048 防止恶意尺寸。
const MAX_ICON_DIMENSION: u32 = 2048;
/// 缓存格式版本：升级提取算法（高分辨率、ICO 转 PNG、Store 与 Shell 提取）后
/// 必须改变键空间，让旧版 32px 或错误缓存自然失效并在下次加载时自动重建。
const ICON_CACHE_REVISION: &str = "runba-icon-v3";
const CACHE_EXTENSIONS: [&str; 5] = ["png", "svg", "icns", "xpm", "ico"];
static ICON_TEMP_COUNTER: AtomicU64 = AtomicU64::new(1);

/// 图标缓存媒体类型；由宿主界面按类型解码，缓存文件保持原始格式（Windows
/// 资源图标、ICO、Store/Shell 图标统一转成标准 PNG），避免在索引层绑定具体 UI 解码库。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum IconMediaType {
    Png,
    Svg,
    Icns,
    Xpm,
    Ico,
}

impl IconMediaType {
    pub fn extension(self) -> &'static str {
        match self {
            Self::Png => "png",
            Self::Svg => "svg",
            Self::Icns => "icns",
            Self::Xpm => "xpm",
            Self::Ico => "ico",
        }
    }

    pub fn mime_type(self) -> &'static str {
        match self {
            Self::Png => "image/png",
            Self::Svg => "image/svg+xml",
            Self::Icns => "image/icns",
            Self::Xpm => "image/x-xpixmap",
            Self::Ico => "image/x-icon",
        }
    }

    /// 按扩展名识别可直接复制的原始图像；Windows 的 `.ico` 会改走帧解码转 PNG，
    /// 不在此处提前按原始 ICO 媒体类型复制。
    fn from_extension(extension: &str) -> Option<Self> {
        match extension.to_ascii_lowercase().as_str() {
            "png" => Some(Self::Png),
            "svg" => Some(Self::Svg),
            "icns" => Some(Self::Icns),
            "xpm" => Some(Self::Xpm),
            "ico" => Some(Self::Ico),
            _ => None,
        }
    }
}

/// 懒加载后的图标缓存结果：宿主直接按路径读取缓存文件；`appId` 与缓存键
/// 都不含明文路径，`from_cache` 区分本次命中磁盘缓存还是刚刚派生写入。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppIcon {
    app_id: AppId,
    cache_key: String,
    path: PathBuf,
    media_type: IconMediaType,
    from_cache: bool,
}

impl AppIcon {
    pub fn app_id(&self) -> &AppId {
        &self.app_id
    }

    pub fn cache_key(&self) -> &str {
        &self.cache_key
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn media_type(&self) -> IconMediaType {
        self.media_type
    }

    pub fn from_cache(&self) -> bool {
        self.from_cache
    }

    /// 读取缓存图标字节，供不经文件路径直接上传纹理的界面使用；文件不可读
    /// 时返回不含路径的 I/O 错误。
    pub fn bytes(&self) -> Result<Vec<u8>, IndexError> {
        fs::read(&self.path).map_err(|error| IndexError::from_io("read-icon-cache", &error))
    }
}

/// 图标派生方式：原始图像直接复制，Windows 图标按容器类型解析并统一产出 PNG。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum IconExtract {
    Raw,
    #[cfg(windows)]
    WindowsIco,
    #[cfg(windows)]
    WindowsPe,
    #[cfg(windows)]
    WindowsShell,
}

impl IconExtract {
    /// 缓存键中记录派生方式，防止同一路径未来采用不同提取策略时错误复用旧缓存。
    fn tag(self) -> &'static str {
        match self {
            Self::Raw => "raw",
            #[cfg(windows)]
            Self::WindowsIco => "ico",
            #[cfg(windows)]
            Self::WindowsPe => "pe",
            #[cfg(windows)]
            Self::WindowsShell => "shell",
        }
    }
}

struct IconPlan {
    key: String,
    media: IconMediaType,
    source_path: PathBuf,
    index: Option<i32>,
    extract: IconExtract,
}

fn icon_plan(source: &IconSource) -> Option<IconPlan> {
    match source {
        IconSource::File { path, index } => plan_file_icon(path, *index),
        IconSource::Theme { name, roots } => {
            let (resolved, media) = resolve_theme_icon(name, roots)?;
            let metadata = fs::metadata(&resolved).ok().filter(|meta| meta.is_file())?;
            if metadata.len() == 0 || metadata.len() > MAX_ICON_SOURCE_BYTES {
                return None;
            }
            plan_resolved(&resolved, media, None, IconExtract::Raw, &metadata)
        }
    }
}

/// 根据来源路径决定提取策略：Windows 上 `.ico` 解码最佳帧、PE 只读资源、
/// 其他文件交给 Shell 获取系统图标；大 EXE 不因文件体积被拒绝。
fn plan_file_icon(path: &Path, index: Option<i32>) -> Option<IconPlan> {
    let metadata = fs::metadata(path).ok().filter(|meta| meta.is_file())?;
    if metadata.len() == 0 {
        return None;
    }
    let extension = path
        .extension()
        .and_then(|value| value.to_str())
        .map(|value| value.to_ascii_lowercase())
        .unwrap_or_default();
    #[cfg(windows)]
    {
        if extension == "ico" {
            if metadata.len() > MAX_ICO_FILE_BYTES {
                return None;
            }
            return plan_resolved(
                path,
                IconMediaType::Png,
                index,
                IconExtract::WindowsIco,
                &metadata,
            );
        }
        if matches!(
            extension.as_str(),
            "exe" | "dll" | "icl" | "cpl" | "scr" | "ocx" | "drv"
        ) {
            if metadata.len() > MAX_PE_FILE_BYTES {
                return None;
            }
            return plan_resolved(
                path,
                IconMediaType::Png,
                index,
                IconExtract::WindowsPe,
                &metadata,
            );
        }
        if let Some(media) = IconMediaType::from_extension(&extension) {
            if metadata.len() > MAX_ICON_SOURCE_BYTES {
                return None;
            }
            return plan_resolved(path, media, index, IconExtract::Raw, &metadata);
        }
        // `.url`、`.bat`、`.chm`、`.msi`、`.txt` 等由系统 Shell 提供图标；
        // 只有系统也无法提供时才由上层回落通用文件图标。
        if metadata.len() > MAX_PE_FILE_BYTES {
            return None;
        }
        plan_resolved(
            path,
            IconMediaType::Png,
            index,
            IconExtract::WindowsShell,
            &metadata,
        )
    }
    #[cfg(not(windows))]
    {
        let _ = index;
        let media = IconMediaType::from_extension(&extension)?;
        if metadata.len() > MAX_ICON_SOURCE_BYTES {
            return None;
        }
        plan_resolved(path, media, index, IconExtract::Raw, &metadata)
    }
}

/// 汇总缓存键材料并记录派生方式与源文件元数据；键中不含明文应用名，
/// 但能随源文件修改和提取算法版本变化自动重建，避免复用旧分辨率缓存。
fn plan_resolved(
    path: &Path,
    media: IconMediaType,
    index: Option<i32>,
    extract: IconExtract,
    metadata: &fs::Metadata,
) -> Option<IconPlan> {
    let mut material = String::new();
    material.push_str(ICON_CACHE_REVISION);
    material.push('\n');
    material.push_str(extract.tag());
    material.push('\n');
    material.push_str(media.extension());
    material.push('\n');
    material.push_str(&path.to_string_lossy().replace('\\', "/"));
    material.push('\n');
    material.push_str(&index.map(|value| value.to_string()).unwrap_or_default());
    material.push('\n');
    material.push_str(&metadata.len().to_string());
    material.push('\n');
    if let Ok(modified) = metadata.modified()
        && let Ok(duration) = modified.duration_since(std::time::UNIX_EPOCH)
    {
        material.push_str(&duration.as_nanos().to_string());
    }
    let digest = Sha256::digest(material.as_bytes());
    let mut key = String::with_capacity(64);
    for byte in digest {
        use std::fmt::Write as _;
        let _ = write!(&mut key, "{byte:02x}");
    }
    Some(IconPlan {
        key,
        media,
        source_path: path.to_path_buf(),
        index,
        extract,
    })
}

fn resolve_theme_icon(name: &str, roots: &[PathBuf]) -> Option<(PathBuf, IconMediaType)> {
    for root in roots {
        for extension in ["png", "svg", "xpm"] {
            let direct = root.join(format!("{name}.{extension}"));
            if direct.is_file()
                && let Some(media) = IconMediaType::from_extension(extension)
            {
                return Some((direct, media));
            }
        }
        for size in [256u32, 128, 64, 48, 32, 24, 16] {
            for extension in ["png", "svg", "xpm"] {
                let candidate = root
                    .join("hicolor")
                    .join(format!("{size}x{size}"))
                    .join("apps")
                    .join(format!("{name}.{extension}"));
                if candidate.is_file()
                    && let Some(media) = IconMediaType::from_extension(extension)
                {
                    return Some((candidate, media));
                }
            }
        }
    }
    None
}

/// 计算图标缓存键但不读取/写出图标内容；刷新清理用同一键判断缓存是否仍
/// 被引用，图标源文件大小或修改时间变化会自然得到新键并淘汰旧缓存。
pub(crate) fn icon_cache_key(source: &IconSource) -> Option<String> {
    icon_plan(source).map(|plan| plan.key)
}

/// 懒加载图标：缓存命中且格式完整时直接返回，否则按来源解码/派生 PNG 再原子写入。
/// 源文件缺失或系统确实无图只返回 `None`，不阻断应用可用性。
pub(crate) fn load_icon_for(
    app_id: &AppId,
    source: &IconSource,
    cache_dir: &Path,
) -> Result<Option<AppIcon>, IndexError> {
    let Some(plan) = icon_plan(source) else {
        return Ok(None);
    };
    let cache_path = cache_dir.join(format!("{}.{}", plan.key, plan.media.extension()));
    if cache_is_usable(&cache_path, plan.media) {
        return Ok(Some(AppIcon {
            app_id: app_id.clone(),
            cache_key: plan.key,
            path: cache_path,
            media_type: plan.media,
            from_cache: true,
        }));
    }
    let bytes = match plan.extract {
        IconExtract::Raw => read_raw_icon(&plan.source_path),
        #[cfg(windows)]
        IconExtract::WindowsIco => extract_windows_ico_png(&plan.source_path)
            .or_else(|| windows_shell_png(&plan.source_path, plan.index)),
        #[cfg(windows)]
        IconExtract::WindowsPe => extract_pe_icon_png(&plan.source_path, plan.index)
            .or_else(|| windows_private_extract_png(&plan.source_path, plan.index))
            .or_else(|| windows_shell_png(&plan.source_path, plan.index)),
        #[cfg(windows)]
        IconExtract::WindowsShell => windows_shell_png(&plan.source_path, plan.index),
    };
    let Some(bytes) = bytes else {
        return Ok(None);
    };
    if plan.media == IconMediaType::Png && !is_valid_png(&bytes) {
        return Ok(None);
    }
    // 多个条目共用同一来源键时可能同时提取：落盘前再次检查，若另一任务
    // 已写出完整缓存则直接复用，避免重复写和 Windows 覆盖竞态。
    if cache_is_usable(&cache_path, plan.media) {
        return Ok(Some(AppIcon {
            app_id: app_id.clone(),
            cache_key: plan.key,
            path: cache_path,
            media_type: plan.media,
            from_cache: true,
        }));
    }
    write_icon_cache(cache_dir, &cache_path, &bytes, plan.media)?;
    Ok(Some(AppIcon {
        app_id: app_id.clone(),
        cache_key: plan.key,
        path: cache_path,
        media_type: plan.media,
        from_cache: false,
    }))
}

/// 只复制受支持的原始图像文件，并对读取大小再次设限，防止来源在探测后被替换。
fn read_raw_icon(path: &Path) -> Option<Vec<u8>> {
    let bytes = fs::read(path).ok()?;
    if bytes.is_empty() || bytes.len() as u64 > MAX_ICON_SOURCE_BYTES {
        return None;
    }
    Some(bytes)
}

/// 缓存命中校验：PNG 必须完整包含合法块结构、CRC 与 IEND，其他原始媒体
/// 只检查非空。尾部截断的旧缓存不能仅凭头部通过校验，必须在读取时重建。
fn cache_is_usable(path: &Path, media: IconMediaType) -> bool {
    let Ok(metadata) = fs::metadata(path) else {
        return false;
    };
    if !metadata.is_file() || metadata.len() == 0 {
        return false;
    }
    if media != IconMediaType::Png {
        return true;
    }
    if metadata.len() > MAX_ICON_SOURCE_BYTES {
        return false;
    }
    let Ok(bytes) = fs::read(path) else {
        return false;
    };
    is_valid_png(&bytes)
}

/// 判断 PNG 魔数；用于避免把 ICO 内嵌 PNG 帧或损坏缓存误当普通图像。
fn is_png_signature(bytes: &[u8]) -> bool {
    bytes.len() >= 8 && bytes[..8] == [0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A]
}

/// 校验 PNG 头与 IHDR：只读取前 33 字节即可确认签名、块类型与合法边长。
fn is_valid_png_header(header: &[u8]) -> bool {
    if header.len() < 33 || !is_png_signature(header) {
        return false;
    }
    if header[8..12] != [0, 0, 0, 13] || &header[12..16] != b"IHDR" {
        return false;
    }
    let width = u32::from_be_bytes([header[16], header[17], header[18], header[19]]);
    let height = u32::from_be_bytes([header[20], header[21], header[22], header[23]]);
    width > 0
        && height > 0
        && width <= MAX_ICON_DIMENSION
        && height <= MAX_ICON_DIMENSION
        && header.len() >= 33
}

/// 校验完整 PNG：逐块检查长度、CRC 与 IEND，拒绝尾部截断或损坏字节；
/// 仅校验 33 字节头部会把缺少 IEND/IDAT 的旧缓存误判为可用。
fn is_valid_png(bytes: &[u8]) -> bool {
    if !is_valid_png_header(bytes) {
        return false;
    }
    let mut offset = 8usize;
    let mut saw_ihdr = false;
    let mut saw_idat = false;
    let mut saw_iend = false;
    while offset < bytes.len() {
        if offset + 12 > bytes.len() {
            return false;
        }
        let length = u32::from_be_bytes([
            bytes[offset],
            bytes[offset + 1],
            bytes[offset + 2],
            bytes[offset + 3],
        ]) as usize;
        let Some(data_start) = offset.checked_add(8) else {
            return false;
        };
        let Some(data_end) = data_start.checked_add(length) else {
            return false;
        };
        let Some(crc_end) = data_end.checked_add(4) else {
            return false;
        };
        if crc_end > bytes.len() {
            return false;
        }
        let kind = &bytes[offset + 4..data_start];
        if offset == 8 {
            if kind != b"IHDR" || length != 13 {
                return false;
            }
            saw_ihdr = true;
        }
        if kind == b"IDAT" {
            saw_idat = true;
        }
        let expected = u32::from_be_bytes([
            bytes[data_end],
            bytes[data_end + 1],
            bytes[data_end + 2],
            bytes[data_end + 3],
        ]);
        if png_crc32(&bytes[offset + 4..data_end]) != expected {
            return false;
        }
        offset = crc_end;
        if kind == b"IEND" {
            if length != 0 {
                return false;
            }
            saw_iend = true;
            break;
        }
    }
    saw_ihdr && saw_idat && saw_iend && offset == bytes.len()
}

/// PNG 使用的标准 CRC-32（多项式 0xEDB88320）；不引入额外校验依赖。
fn png_crc32(data: &[u8]) -> u32 {
    let mut crc = 0xFFFF_FFFFu32;
    for byte in data {
        crc ^= u32::from(*byte);
        for _ in 0..8 {
            if crc & 1 != 0 {
                crc = (crc >> 1) ^ 0xEDB8_8320;
            } else {
                crc >>= 1;
            }
        }
    }
    !crc
}

/// 原子写入图标缓存并容忍共享来源并发写：先写进程内唯一临时文件，发布失败时
/// 若目标已被另一任务写成完整缓存则直接成功；目标为损坏旧缓存时移除后重试一次。
fn write_icon_cache(
    cache_dir: &Path,
    cache_path: &Path,
    bytes: &[u8],
    media: IconMediaType,
) -> Result<(), IndexError> {
    fs::create_dir_all(cache_dir)
        .map_err(|error| IndexError::from_io("create-icon-cache-directory", &error))?;
    let counter = ICON_TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
    let temp_path = cache_dir.join(format!(
        ".tmp-{}-{}-{counter}",
        std::process::id(),
        cache_path
            .file_stem()
            .and_then(|value| value.to_str())
            .unwrap_or("icon")
    ));
    let write_result = (|| -> std::io::Result<()> {
        let mut file = fs::File::create(&temp_path)?;
        file.write_all(bytes)?;
        file.sync_all()?;
        Ok(())
    })();
    if let Err(error) = write_result {
        let _ = fs::remove_file(&temp_path);
        return Err(IndexError::from_io("write-icon-cache", &error));
    }
    if let Err(error) = fs::rename(&temp_path, cache_path) {
        if cache_is_usable(cache_path, media) {
            let _ = fs::remove_file(&temp_path);
            return Ok(());
        }
        // 目标可能是损坏旧缓存或并发发布瞬间占用；移除后仅重试一次。
        let _ = fs::remove_file(cache_path);
        if let Err(second) = fs::rename(&temp_path, cache_path) {
            let _ = fs::remove_file(&temp_path);
            if cache_is_usable(cache_path, media) {
                return Ok(());
            }
            return Err(IndexError::from_io("replace-icon-cache", &second));
        }
        let _ = error;
    }
    Ok(())
}

/// 清理不再被任何有效条目引用的图标缓存文件；只删除符合 `<64位hex>.<ext>`
/// 命名规则的文件，其他用户文件与正在写入的临时文件保持不变，删除失败留待下次。
pub(crate) fn cleanup_icon_cache(entries: &BTreeMap<String, AppEntry>, cache_dir: &Path) -> usize {
    let mut referenced = HashSet::new();
    for entry in entries.values() {
        if let Some(source) = &entry.icon
            && let Some(key) = icon_cache_key(source)
        {
            referenced.insert(key);
        }
    }
    let Ok(dir) = fs::read_dir(cache_dir) else {
        return 0;
    };
    let mut removed = 0usize;
    for entry in dir.flatten() {
        let path = entry.path();
        if !path.is_file() {
            continue;
        }
        let Some(name) = path.file_name().and_then(|value| value.to_str()) else {
            continue;
        };
        let Some((stem, extension)) = name.rsplit_once('.') else {
            continue;
        };
        let is_our_cache = stem.len() == 64
            && stem
                .bytes()
                .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
            && CACHE_EXTENSIONS.contains(&extension);
        if !is_our_cache || referenced.contains(stem) {
            continue;
        }
        if fs::remove_file(&path).is_ok() {
            removed += 1;
        }
    }
    removed
}

/// 生成标准 RGBA PNG：使用已锁定 png 编码器压缩，避免 256px 图标缓存膨胀；
/// 仍限制边长与缓冲区长度，防止异常调用分配过量内存。
#[cfg(any(windows, test))]
pub(crate) fn encode_png_rgba(width: u32, height: u32, rgba: &[u8]) -> Option<Vec<u8>> {
    if width == 0 || height == 0 || width > MAX_ICON_DIMENSION || height > MAX_ICON_DIMENSION {
        return None;
    }
    let expected = (width as usize)
        .checked_mul(height as usize)?
        .checked_mul(4)?;
    if rgba.len() != expected {
        return None;
    }
    let mut output = Vec::new();
    {
        let mut encoder = png::Encoder::new(&mut output, width, height);
        encoder.set_color(png::ColorType::Rgba);
        encoder.set_depth(png::BitDepth::Eight);
        encoder.set_compression(png::Compression::Fast);
        let mut writer = encoder.write_header().ok()?;
        writer.write_image_data(rgba).ok()?;
    }
    Some(output)
}

/// 解析 ICO/RT_ICON 中的 DIB 帧（BITMAPINFOHEADER + 调色板 + XOR 像素 + AND 掩码）为 PNG。
///
/// Windows 32bpp 图标可能全部 alpha 为 0（旧式未写 alpha），此时回退 AND 掩码；
/// 低位深帧按调色板与掩码计算透明，所有路径统一输出标准 RGBA PNG。
#[cfg(windows)]
fn decode_ico_dib_png(data: &[u8]) -> Option<Vec<u8>> {
    if data.len() < 40 {
        return None;
    }
    let header_size = read_u32_le(data, 0)? as usize;
    if header_size < 40 || header_size > data.len() {
        return None;
    }
    let width_i = read_i32_le(data, 4)?;
    let height_i = read_i32_le(data, 8)?;
    if width_i <= 0 || height_i == 0 {
        return None;
    }
    let width = width_i as usize;
    let height_abs = height_i.unsigned_abs() as usize;
    if height_abs < 2 || !height_abs.is_multiple_of(2) {
        return None;
    }
    let height = height_abs / 2;
    if width > MAX_ICON_DIMENSION as usize
        || height > MAX_ICON_DIMENSION as usize
        || width == 0
        || height == 0
    {
        return None;
    }
    let bit_count = read_u16_le(data, 14)?;
    let compression = read_u32_le(data, 16)?;
    if compression != 0 {
        // BI_BITFIELDS 等少见编码交给系统 Shell 兜底，避免在索引层引入复杂位域组合。
        return None;
    }
    if !matches!(bit_count, 1 | 4 | 8 | 24 | 32) {
        return None;
    }
    let clr_used = read_u32_le(data, 32)? as usize;
    let palette_count = if bit_count <= 8 {
        if clr_used > 0 && clr_used <= (1usize << bit_count) {
            clr_used
        } else {
            1usize << bit_count
        }
    } else {
        0
    };
    let palette_offset = header_size;
    let palette_bytes = palette_count.checked_mul(4)?;
    let xor_offset = palette_offset.checked_add(palette_bytes)?;
    let row_stride = (width * bit_count as usize).div_ceil(32) * 4;
    let xor_size = row_stride.checked_mul(height)?;
    let xor_end = xor_offset.checked_add(xor_size)?;
    if xor_end > data.len() {
        return None;
    }
    let mask_stride = width.div_ceil(32) * 4;
    let mask_size = mask_stride.checked_mul(height)?;
    let has_mask = xor_end
        .checked_add(mask_size)
        .is_some_and(|end| end <= data.len());
    if palette_count > 0 && palette_offset + palette_bytes > data.len() {
        return None;
    }
    let palette = if palette_count > 0 {
        &data[palette_offset..palette_offset + palette_bytes]
    } else {
        &[]
    };
    let mask_start = xor_end;
    let mut rgba = vec![0u8; width.checked_mul(height)?.checked_mul(4)?];
    let mut has_alpha = false;
    for y in 0..height {
        let source_row = height - 1 - y;
        let xor_row = xor_offset + source_row * row_stride;
        let mask_row = mask_start + source_row * mask_stride;
        for x in 0..width {
            let (red, green, blue, alpha): (u8, u8, u8, u8) = match bit_count {
                32 => {
                    let pixel = xor_row + x * 4;
                    let b = *data.get(pixel)?;
                    let g = *data.get(pixel + 1)?;
                    let r = *data.get(pixel + 2)?;
                    let a = *data.get(pixel + 3)?;
                    (r, g, b, a)
                }
                24 => {
                    let pixel = xor_row + x * 3;
                    let b = *data.get(pixel)?;
                    let g = *data.get(pixel + 1)?;
                    let r = *data.get(pixel + 2)?;
                    (r, g, b, mask_alpha(data, has_mask, mask_row, x))
                }
                8 => {
                    let index = *data.get(xor_row + x)? as usize;
                    let (r, g, b) = palette_rgb(palette, palette_count, index)?;
                    (r, g, b, mask_alpha(data, has_mask, mask_row, x))
                }
                4 => {
                    let byte = *data.get(xor_row + x / 2)?;
                    let index = if x % 2 == 0 { byte >> 4 } else { byte & 0x0F } as usize;
                    let (r, g, b) = palette_rgb(palette, palette_count, index)?;
                    (r, g, b, mask_alpha(data, has_mask, mask_row, x))
                }
                1 => {
                    let byte = *data.get(xor_row + x / 8)?;
                    let index = ((byte >> (7 - (x % 8))) & 1) as usize;
                    let (r, g, b) = palette_rgb(palette, palette_count, index)?;
                    (r, g, b, mask_alpha(data, has_mask, mask_row, x))
                }
                _ => return None,
            };
            let out = (y * width + x) * 4;
            rgba[out] = red;
            rgba[out + 1] = green;
            rgba[out + 2] = blue;
            rgba[out + 3] = alpha;
            if alpha != 0 {
                has_alpha = true;
            }
        }
    }
    if bit_count == 32 && !has_alpha {
        // 32bpp 帧没有任何非零 alpha：先用 AND 掩码决定透明，无掩码则按不透明处理。
        if has_mask {
            for y in 0..height {
                let source_row = height - 1 - y;
                let mask_row = mask_start + source_row * mask_stride;
                for x in 0..width {
                    let alpha = mask_alpha(data, true, mask_row, x);
                    let out = (y * width + x) * 4;
                    rgba[out + 3] = alpha;
                    if alpha == 0 {
                        rgba[out] = 0;
                        rgba[out + 1] = 0;
                        rgba[out + 2] = 0;
                    }
                }
            }
        } else {
            for pixel in rgba.as_chunks_mut::<4>().0 {
                pixel[3] = 255;
            }
        }
    }
    // 清除完全透明像素的残留 RGB，避免缩放插值在边缘渗出黑/白色。
    for pixel in rgba.as_chunks_mut::<4>().0 {
        if pixel[3] == 0 {
            pixel[0] = 0;
            pixel[1] = 0;
            pixel[2] = 0;
        }
    }
    encode_png_rgba(width as u32, height as u32, &rgba)
}

#[cfg(windows)]
/// 从 BGRA 调色板读取指定索引的 RGB；越界返回 None 防止损坏 DIB 触发 panic。
fn palette_rgb(palette: &[u8], count: usize, index: usize) -> Option<(u8, u8, u8)> {
    if index >= count {
        return None;
    }
    let offset = index.checked_mul(4)?;
    let blue = *palette.get(offset)?;
    let green = *palette.get(offset + 1)?;
    let red = *palette.get(offset + 2)?;
    Some((red, green, blue))
}

#[cfg(windows)]
/// 读取 ICO AND 掩码位：1 表示透明、0 表示不透明；缺失掩码按不透明处理。
fn mask_alpha(data: &[u8], has_mask: bool, mask_row: usize, x: usize) -> u8 {
    if !has_mask {
        return 255;
    }
    let Some(byte) = data.get(mask_row + x / 8) else {
        return 255;
    };
    if (*byte >> (7 - (x % 8))) & 1 != 0 {
        0
    } else {
        255
    }
}

/// 从独立 `.ico` 文件挑选最大/最高位深的帧：PNG 帧直接复用原始字节，
/// DIB 帧按掩码解码为 PNG；多尺寸文件优先 256px 以适配高 DPI。
#[cfg(windows)]
fn extract_windows_ico_png(path: &Path) -> Option<Vec<u8>> {
    let bytes = fs::read(path).ok()?;
    if bytes.is_empty() || bytes.len() as u64 > MAX_ICO_FILE_BYTES {
        return None;
    }
    if read_u16_le(&bytes, 0)? != 0 || read_u16_le(&bytes, 2)? != 1 {
        return None;
    }
    let count = read_u16_le(&bytes, 4)? as usize;
    if count == 0 || count > 512 {
        return None;
    }
    let directory_end = 6usize.checked_add(count.checked_mul(16)?)?;
    if directory_end > bytes.len() {
        return None;
    }
    struct Frame {
        area: u32,
        bit_count: u16,
        is_png: bool,
        order: usize,
        offset: usize,
        size: usize,
    }
    let mut frames = Vec::with_capacity(count);
    for index in 0..count {
        let entry = 6 + index * 16;
        let width = if bytes[entry] == 0 {
            256u32
        } else {
            u32::from(bytes[entry])
        };
        let height = if bytes[entry + 1] == 0 {
            256u32
        } else {
            u32::from(bytes[entry + 1])
        };
        let bit_count = read_u16_le(&bytes, entry + 6)?;
        let size = read_u32_le(&bytes, entry + 8)? as usize;
        let offset = read_u32_le(&bytes, entry + 12)? as usize;
        let end = offset.checked_add(size)?;
        if width == 0
            || height == 0
            || width > MAX_ICON_DIMENSION
            || height > MAX_ICON_DIMENSION
            || size == 0
            || size > MAX_ICON_RESOURCE_BYTES
            || end > bytes.len()
        {
            continue;
        }
        let is_png = is_png_signature(&bytes[offset..end]);
        frames.push(Frame {
            area: width.saturating_mul(height),
            bit_count,
            is_png,
            order: index,
            offset,
            size,
        });
    }
    if frames.is_empty() {
        return None;
    }
    frames.sort_by(|left, right| {
        right
            .area
            .cmp(&left.area)
            .then_with(|| right.bit_count.cmp(&left.bit_count))
            .then_with(|| right.is_png.cmp(&left.is_png))
            .then_with(|| left.order.cmp(&right.order))
    });
    for frame in frames {
        let data = &bytes[frame.offset..frame.offset + frame.size];
        let png = if is_png_signature(data) {
            is_valid_png(data).then(|| data.to_vec())
        } else {
            decode_ico_dib_png(data)
        };
        if png.is_some() {
            return png;
        }
    }
    None
}

/// 有界读取小端 u16；PE/ICO 解析全部使用带边界检查的读取避免坏文件越界。
#[cfg(windows)]
fn read_u16_le(bytes: &[u8], offset: usize) -> Option<u16> {
    let slice = bytes.get(offset..offset + 2)?;
    Some(u16::from_le_bytes([slice[0], slice[1]]))
}

/// 有界读取小端 u32；供资源目录、节表和 ICO 目录字段解析共用。
#[cfg(windows)]
fn read_u32_le(bytes: &[u8], offset: usize) -> Option<u32> {
    let slice = bytes.get(offset..offset + 4)?;
    Some(u32::from_le_bytes([slice[0], slice[1], slice[2], slice[3]]))
}

/// 有界读取小端 i32；用于 DIB 宽高与图标索引等有符号字段。
#[cfg(windows)]
fn read_i32_le(bytes: &[u8], offset: usize) -> Option<i32> {
    Some(i32::from_le_bytes(
        read_u32_le(bytes, offset)?.to_le_bytes(),
    ))
}

/// 读取 PE 中指定图标资源并输出 PNG：只解析 DOS/PE/节表与资源树，按需 seek
/// 读取目标图标字节，避免将 200MiB+ 的 Electron 可执行文件整体载入内存。
#[cfg(windows)]
fn extract_pe_icon_png(path: &Path, index: Option<i32>) -> Option<Vec<u8>> {
    use std::io::{Seek, SeekFrom};

    struct Section {
        virtual_address: u32,
        virtual_size: u32,
        raw_size: u32,
        raw_pointer: u32,
    }
    fn map_rva(sections: &[Section], rva: u32) -> Option<u64> {
        for section in sections {
            let span = section.virtual_size.max(section.raw_size);
            let Some(end) = section.virtual_address.checked_add(span) else {
                continue;
            };
            if rva >= section.virtual_address && rva < end {
                let delta = rva - section.virtual_address;
                if delta < section.raw_size {
                    return Some(u64::from(section.raw_pointer) + u64::from(delta));
                }
                return None;
            }
        }
        None
    }
    fn read_at(file: &mut fs::File, offset: u64, len: usize) -> Option<Vec<u8>> {
        if len > MAX_ICON_RESOURCE_BYTES {
            return None;
        }
        let metadata = file.metadata().ok()?;
        let end = offset.checked_add(len as u64)?;
        if end > metadata.len() {
            return None;
        }
        file.seek(SeekFrom::Start(offset)).ok()?;
        let mut buffer = vec![0u8; len];
        file.read_exact(&mut buffer).ok()?;
        Some(buffer)
    }
    fn dir_entries(
        file: &mut fs::File,
        sections: &[Section],
        res_rva: u32,
        dir_rel: u32,
    ) -> Option<Vec<(u32, u32)>> {
        let offset = map_rva(sections, res_rva.checked_add(dir_rel)?)?;
        let header = read_at(file, offset, 16)?;
        let named = u16::from_le_bytes([*header.get(12)?, *header.get(13)?]) as usize;
        let ids = u16::from_le_bytes([*header.get(14)?, *header.get(15)?]) as usize;
        let total = named.checked_add(ids)?;
        if total > 4096 {
            return None;
        }
        let raw = read_at(file, offset.checked_add(16)?, total.checked_mul(8)?)?;
        let mut result = Vec::with_capacity(total);
        for i in 0..total {
            let base = i * 8;
            let id = read_u32_le(&raw, base)?;
            let value = read_u32_le(&raw, base + 4)?;
            if id & 0x8000_0000 == 0 {
                result.push((id, value));
            }
        }
        Some(result)
    }
    fn resource_bytes(
        file: &mut fs::File,
        sections: &[Section],
        res_rva: u32,
        name_dir_rel: u32,
        resource_id: u32,
    ) -> Option<Vec<u8>> {
        let name_entries = dir_entries(file, sections, res_rva, name_dir_rel)?;
        let (_, language_value) = name_entries
            .into_iter()
            .find(|(id, _)| *id == resource_id)?;
        let data_entry_value = if language_value & 0x8000_0000 != 0 {
            let language_entries =
                dir_entries(file, sections, res_rva, language_value & 0x7FFF_FFFF)?;
            let (_, value) = language_entries.into_iter().next()?;
            if value & 0x8000_0000 != 0 {
                return None;
            }
            value
        } else {
            language_value
        };
        let data_entry_offset = map_rva(sections, res_rva.checked_add(data_entry_value)?)?;
        let data_entry = read_at(file, data_entry_offset, 16)?;
        let data_rel = read_u32_le(&data_entry, 0)?;
        let size = read_u32_le(&data_entry, 4)? as usize;
        if size == 0 || size > MAX_ICON_RESOURCE_BYTES {
            return None;
        }
        let data_offset = map_rva(sections, res_rva.checked_add(data_rel)?)?;
        read_at(file, data_offset, size)
    }

    let mut file = fs::File::open(path).ok()?;
    let metadata = file.metadata().ok()?;
    if metadata.len() < 0x40 || metadata.len() > MAX_PE_FILE_BYTES {
        return None;
    }
    let mz = read_at(&mut file, 0, 0x40)?;
    if mz[0..2] != *b"MZ" {
        return None;
    }
    let pe_offset = u64::from(read_u32_le(&mz, 0x3C)?);
    let pe_header = read_at(&mut file, pe_offset, 24)?;
    if pe_header[0..4] != *b"PE\0\0" {
        return None;
    }
    let section_count = read_u16_le(&pe_header, 6)? as usize;
    let optional_size = read_u16_le(&pe_header, 20)? as usize;
    if section_count == 0 || section_count > 96 || optional_size > 4096 {
        return None;
    }
    let optional = read_at(&mut file, pe_offset.checked_add(24)?, optional_size)?;
    let magic = read_u16_le(&optional, 0)?;
    let (data_directory_offset, number_of_rva_offset) = match magic {
        0x10B => (96usize, 92usize),
        0x20B => (112usize, 108usize),
        _ => return None,
    };
    if optional.len() < number_of_rva_offset + 4 || optional.len() < data_directory_offset + 3 * 8 {
        return None;
    }
    let number_of_rva = read_u32_le(&optional, number_of_rva_offset)?;
    if number_of_rva <= 2 {
        return None;
    }
    let resource_rva = read_u32_le(&optional, data_directory_offset + 2 * 8)?;
    let resource_size = read_u32_le(&optional, data_directory_offset + 2 * 8 + 4)?;
    if resource_rva == 0 || resource_size == 0 {
        return None;
    }
    let section_table_offset = pe_offset
        .checked_add(24)?
        .checked_add(optional_size as u64)?;
    let section_bytes = read_at(&mut file, section_table_offset, section_count * 40)?;
    let mut sections = Vec::with_capacity(section_count);
    for i in 0..section_count {
        let base = i * 40;
        sections.push(Section {
            virtual_size: read_u32_le(&section_bytes, base + 8)?,
            virtual_address: read_u32_le(&section_bytes, base + 12)?,
            raw_size: read_u32_le(&section_bytes, base + 16)?,
            raw_pointer: read_u32_le(&section_bytes, base + 20)?,
        });
    }
    let root_entries = dir_entries(&mut file, &sections, resource_rva, 0)?;
    let group_type = root_entries.iter().find(|(id, _)| *id == 14)?.1;
    if group_type & 0x8000_0000 == 0 {
        return None;
    }
    let group_rel = group_type & 0x7FFF_FFFF;
    let icon_type = root_entries.iter().find(|(id, _)| *id == 3)?.1;
    if icon_type & 0x8000_0000 == 0 {
        return None;
    }
    let icon_rel = icon_type & 0x7FFF_FFFF;
    let mut groups: Vec<(u32, u32)> = dir_entries(&mut file, &sections, resource_rva, group_rel)?
        .into_iter()
        .collect();
    if groups.is_empty() {
        return None;
    }
    groups.sort_by_key(|(id, _)| *id);
    let selected_group = match index {
        Some(value) if value < 0 => value.checked_abs()? as u32,
        Some(value) => {
            let position = value as usize;
            groups
                .get(position)
                .or_else(|| groups.first())
                .map(|(id, _)| *id)?
        }
        None => groups.first().map(|(id, _)| *id)?,
    };
    let group_bytes = resource_bytes(
        &mut file,
        &sections,
        resource_rva,
        group_rel,
        selected_group,
    )?;
    if group_bytes.len() < 6 {
        return None;
    }
    if read_u16_le(&group_bytes, 0)? != 0 || read_u16_le(&group_bytes, 2)? != 1 {
        return None;
    }
    let frame_count = read_u16_le(&group_bytes, 4)? as usize;
    if frame_count == 0 || frame_count > 512 {
        return None;
    }
    struct GroupFrame {
        area: u32,
        bit_count: u16,
        resource_id: u16,
        order: usize,
    }
    let mut frames = Vec::with_capacity(frame_count);
    for order in 0..frame_count {
        let base = 6 + order * 14;
        if base + 14 > group_bytes.len() {
            return None;
        }
        let width = if group_bytes[base] == 0 {
            256u32
        } else {
            u32::from(group_bytes[base])
        };
        let height = if group_bytes[base + 1] == 0 {
            256u32
        } else {
            u32::from(group_bytes[base + 1])
        };
        if width == 0 || height == 0 || width > MAX_ICON_DIMENSION || height > MAX_ICON_DIMENSION {
            continue;
        }
        let bit_count = read_u16_le(&group_bytes, base + 6)?;
        let resource_id = read_u16_le(&group_bytes, base + 12)?;
        frames.push(GroupFrame {
            area: width.saturating_mul(height),
            bit_count,
            resource_id,
            order,
        });
    }
    if frames.is_empty() {
        return None;
    }
    frames.sort_by(|left, right| {
        right
            .area
            .cmp(&left.area)
            .then_with(|| right.bit_count.cmp(&left.bit_count))
            .then_with(|| left.order.cmp(&right.order))
    });
    for frame in frames {
        let Some(data) = resource_bytes(
            &mut file,
            &sections,
            resource_rva,
            icon_rel,
            u32::from(frame.resource_id),
        ) else {
            continue;
        };
        let png = if is_png_signature(&data) {
            is_valid_png(&data).then_some(data)
        } else {
            decode_ico_dib_png(&data)
        };
        if png.is_some() {
            return png;
        }
    }
    None
}

/// 使用 PrivateExtractIconsW 在手动 PE 解析失败时按尺寸提取备用图标，
/// 相比 ExtractIconExW 可请求 256px 并保留 32bpp alpha。
#[cfg(windows)]
fn windows_private_extract_png(path: &Path, index: Option<i32>) -> Option<Vec<u8>> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::UI::WindowsAndMessaging::{DestroyIcon, PrivateExtractIconsW};

    let wide: Vec<u16> = path
        .as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    unsafe {
        for size in [256i32, 128, 48, 32] {
            let mut icon: windows_sys::Win32::UI::WindowsAndMessaging::HICON = std::ptr::null_mut();
            let count = PrivateExtractIconsW(
                wide.as_ptr(),
                index.unwrap_or(0),
                size,
                size,
                &mut icon,
                std::ptr::null_mut(),
                1,
                0,
            );
            if count == 0 || icon.is_null() {
                continue;
            }
            let png = hicon_to_png(icon);
            DestroyIcon(icon);
            if png.is_some() {
                return png;
            }
        }
    }
    None
}

/// 通过 Shell 图像工厂获取路径/快捷方式目标的系统图标（支持 `.url`、`.chm`、
/// `.msi` 或关联文件），失败再退回 SHGetFileInfoW 的 32px 系统图标。
#[cfg(windows)]
fn windows_shell_png(path: &Path, index: Option<i32>) -> Option<Vec<u8>> {
    use std::ffi::c_void;
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Foundation::{S_FALSE, S_OK, SIZE};
    use windows_sys::Win32::Graphics::Gdi::HBITMAP;
    use windows_sys::Win32::System::Com::{
        COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE, CoInitializeEx, CoUninitialize,
    };
    use windows_sys::Win32::UI::Shell::{
        SHCreateItemFromParsingName, SIIGBF_BIGGERSIZEOK, SIIGBF_ICONONLY,
    };
    use windows_sys::core::GUID;

    #[repr(C)]
    struct IShellItemImageFactoryVtbl {
        query_interface:
            unsafe extern "system" fn(*mut c_void, *const GUID, *mut *mut c_void) -> i32,
        add_ref: unsafe extern "system" fn(*mut c_void) -> u32,
        release: unsafe extern "system" fn(*mut c_void) -> u32,
        get_image: unsafe extern "system" fn(*mut c_void, SIZE, i32, *mut HBITMAP) -> i32,
    }
    const IID_ISHELL_ITEM_IMAGE_FACTORY: GUID =
        GUID::from_u128(0xbcc18b79_ba16_442f_80c4_8a59c30c463b);

    let wide: Vec<u16> = path
        .as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    unsafe {
        let init = CoInitializeEx(
            std::ptr::null(),
            (COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE) as u32,
        );
        let should_uninitialize = init == S_OK || init == S_FALSE;
        let mut png = None;
        let mut factory: *mut c_void = std::ptr::null_mut();
        let hr = SHCreateItemFromParsingName(
            wide.as_ptr(),
            std::ptr::null_mut(),
            &IID_ISHELL_ITEM_IMAGE_FACTORY as *const GUID,
            &mut factory,
        );
        if hr >= 0 && !factory.is_null() {
            let vtable = *(factory as *const *const IShellItemImageFactoryVtbl);
            for size in [256i32, 64] {
                let mut bitmap: HBITMAP = std::ptr::null_mut();
                let get_hr = ((*vtable).get_image)(
                    factory,
                    SIZE { cx: size, cy: size },
                    SIIGBF_ICONONLY | SIIGBF_BIGGERSIZEOK,
                    &mut bitmap,
                );
                if get_hr >= 0 && !bitmap.is_null() {
                    png = hbitmap_to_png(bitmap);
                    windows_sys::Win32::Graphics::Gdi::DeleteObject(bitmap.cast());
                    if png.is_some() {
                        break;
                    }
                }
            }
            let _ = ((*vtable).release)(factory);
        }
        if png.is_none() && index.is_none() {
            png = shell_get_file_info_png(&wide);
        }
        if png.is_none() {
            png = windows_private_extract_png(path, index);
        }
        if png.is_none() {
            png = shell_get_file_info_png(&wide);
        }
        if should_uninitialize {
            CoUninitialize();
        }
        png
    }
}

/// 调用 SHGetFileInfoW 获取系统关联图标并转成 PNG；作为 Shell 图像工厂失败后的
/// 最后系统来源，只有无法取得 HICON 时返回 None 由上层使用内嵌兜底图标。
#[cfg(windows)]
fn shell_get_file_info_png(wide: &[u16]) -> Option<Vec<u8>> {
    use std::mem::size_of;
    use windows_sys::Win32::UI::Shell::{SHFILEINFOW, SHGFI_ICON, SHGFI_LARGEICON, SHGetFileInfoW};
    use windows_sys::Win32::UI::WindowsAndMessaging::{DestroyIcon, HICON};

    let mut info = SHFILEINFOW::default();
    // SAFETY: wide 是以 NUL 结尾的绝对路径；info 是合法输出缓冲区。
    let result = unsafe {
        SHGetFileInfoW(
            wide.as_ptr(),
            0,
            &mut info,
            size_of::<SHFILEINFOW>() as u32,
            SHGFI_ICON | SHGFI_LARGEICON,
        )
    };
    if result == 0 || info.hIcon.is_null() {
        return None;
    }
    let icon: HICON = info.hIcon;
    // SAFETY: SHGetFileInfoW 成功时返回有效 HICON，转换后显式销毁。
    unsafe {
        let converted = hicon_to_png(icon);
        DestroyIcon(icon);
        converted
    }
}

/// 解码后的 1bpp 掩码位图：`bits` 为逐像素 0/1，1 在 AND 掩码中代表透明。
#[cfg(windows)]
struct MaskBits {
    width: i32,
    height: i32,
    bits: Vec<u8>,
}

#[cfg(windows)]
impl MaskBits {
    /// 按坐标读取掩码位，越界按不透明 0 处理，避免损坏 HICON 越界访问。
    fn at(&self, x: i32, y: i32) -> u8 {
        if x < 0 || y < 0 || x >= self.width || y >= self.height {
            return 0;
        }
        let offset = y as usize * self.width as usize + x as usize;
        self.bits.get(offset).copied().unwrap_or(0)
    }
}

/// 把 HBITMAP 读出为 RGBA 像素（保持原始 alpha）；GDI 输出为 BGRA，统一
/// 转换为 RGBA 后再由调用方决定是否用 AND 掩码补充透明信息。
#[cfg(windows)]
fn hbitmap_to_rgba(
    bitmap: windows_sys::Win32::Graphics::Gdi::HBITMAP,
) -> Option<(i32, i32, Vec<u8>)> {
    use std::ffi::c_void;
    use std::mem::size_of;
    use std::ptr;
    use windows_sys::Win32::Graphics::Gdi::{
        BI_RGB, BITMAP, BITMAPINFO, CreateCompatibleDC, DIB_RGB_COLORS, DeleteDC, GetDIBits,
        GetObjectW,
    };

    unsafe {
        let mut info = BITMAP::default();
        if GetObjectW(
            bitmap.cast(),
            size_of::<BITMAP>() as i32,
            (&mut info as *mut BITMAP).cast(),
        ) <= 0
        {
            return None;
        }
        let width = info.bmWidth;
        let height = info.bmHeight;
        if width <= 0
            || height <= 0
            || width > MAX_ICON_DIMENSION as i32
            || height > MAX_ICON_DIMENSION as i32
        {
            return None;
        }
        let dc = CreateCompatibleDC(ptr::null_mut());
        if dc.is_null() {
            return None;
        }
        let mut pixels = vec![0u8; width as usize * height as usize * 4];
        let mut bitmap_info = BITMAPINFO::default();
        bitmap_info.bmiHeader.biSize =
            size_of::<windows_sys::Win32::Graphics::Gdi::BITMAPINFOHEADER>() as u32;
        bitmap_info.bmiHeader.biWidth = width;
        bitmap_info.bmiHeader.biHeight = -height;
        bitmap_info.bmiHeader.biPlanes = 1;
        bitmap_info.bmiHeader.biBitCount = 32;
        bitmap_info.bmiHeader.biCompression = BI_RGB;
        let lines = GetDIBits(
            dc,
            bitmap,
            0,
            height as u32,
            pixels.as_mut_ptr().cast::<c_void>(),
            &mut bitmap_info,
            DIB_RGB_COLORS,
        );
        DeleteDC(dc);
        if lines <= 0 {
            return None;
        }
        for pixel in pixels.as_chunks_mut::<4>().0 {
            pixel.swap(0, 2);
        }
        Some((width, height, pixels))
    }
}

/// 读取 HICON 的 1bpp 掩码位图（顶向下）；使用显式调色板与连续 BITMAPINFO
/// 存储，避免不同 GDI 版本下 1bpp 转换失败。
#[cfg(windows)]
fn read_bitmap_mask(bitmap: windows_sys::Win32::Graphics::Gdi::HBITMAP) -> Option<MaskBits> {
    use std::ffi::c_void;
    use std::mem::size_of;
    use std::ptr;
    use windows_sys::Win32::Graphics::Gdi::{
        BI_RGB, BITMAP, BITMAPINFO, CreateCompatibleDC, DIB_RGB_COLORS, DeleteDC, GetDIBits,
        GetObjectW, RGBQUAD,
    };

    #[repr(C)]
    struct BmiWithPalette {
        info: BITMAPINFO,
        extra: [RGBQUAD; 3],
    }

    unsafe {
        let mut info = BITMAP::default();
        if GetObjectW(
            bitmap.cast(),
            size_of::<BITMAP>() as i32,
            (&mut info as *mut BITMAP).cast(),
        ) <= 0
        {
            return None;
        }
        let width = info.bmWidth;
        let height = info.bmHeight;
        if width <= 0
            || height <= 0
            || width > MAX_ICON_DIMENSION as i32
            || height > MAX_ICON_DIMENSION as i32
        {
            return None;
        }
        let stride = (width as usize).div_ceil(32) * 4;
        let mut packed = vec![0u8; stride.checked_mul(height as usize)?];
        let dc = CreateCompatibleDC(ptr::null_mut());
        if dc.is_null() {
            return None;
        }
        let mut bmi = BmiWithPalette {
            info: BITMAPINFO::default(),
            extra: [RGBQUAD::default(); 3],
        };
        bmi.info.bmiHeader.biSize =
            size_of::<windows_sys::Win32::Graphics::Gdi::BITMAPINFOHEADER>() as u32;
        bmi.info.bmiHeader.biWidth = width;
        bmi.info.bmiHeader.biHeight = -height;
        bmi.info.bmiHeader.biPlanes = 1;
        bmi.info.bmiHeader.biBitCount = 1;
        bmi.info.bmiHeader.biCompression = BI_RGB;
        // 调色板表项 0=黑(不透明)，1=白(AND 掩码透明)。
        bmi.info.bmiColors[0] = RGBQUAD {
            rgbBlue: 0,
            rgbGreen: 0,
            rgbRed: 0,
            rgbReserved: 0,
        };
        bmi.extra[0] = RGBQUAD {
            rgbBlue: 255,
            rgbGreen: 255,
            rgbRed: 255,
            rgbReserved: 0,
        };
        let lines = GetDIBits(
            dc,
            bitmap,
            0,
            height as u32,
            packed.as_mut_ptr().cast::<c_void>(),
            &mut bmi.info as *mut BITMAPINFO,
            DIB_RGB_COLORS,
        );
        DeleteDC(dc);
        if lines <= 0 {
            return None;
        }
        let mut bits = vec![0u8; width as usize * height as usize];
        for y in 0..height as usize {
            let row = &packed[y * stride..(y + 1) * stride];
            for x in 0..width as usize {
                let byte = row[x / 8];
                let bit = (byte >> (7 - (x % 8))) & 1;
                bits[y * width as usize + x] = bit;
            }
        }
        Some(MaskBits {
            width,
            height,
            bits,
        })
    }
}

/// 把 HICON 的彩色位图与 AND 掩码合成 RGBA：颜色位图有有效 alpha 时保留 alpha
/// 但仍剔除掩码透明像素；alpha 全为 0 时完全由掩码决定透明，避免黑底块。
#[cfg(windows)]
fn compose_color_icon_rgba(
    width: i32,
    height: i32,
    mut pixels: Vec<u8>,
    mask: Option<&MaskBits>,
) -> Option<Vec<u8>> {
    if width <= 0 || height <= 0 || pixels.len() != width as usize * height as usize * 4 {
        return None;
    }
    let has_alpha = pixels.as_chunks::<4>().0.iter().any(|pixel| pixel[3] != 0);
    let mask_matches = mask.is_some_and(|bits| bits.width == width && bits.height == height);
    for (index, pixel) in pixels.as_chunks_mut::<4>().0.iter_mut().enumerate() {
        let x = (index % width as usize) as i32;
        let y = (index / width as usize) as i32;
        let transparent = mask_matches && mask.is_some_and(|bits| bits.at(x, y) != 0);
        let alpha = if transparent {
            0
        } else if has_alpha {
            pixel[3]
        } else {
            255
        };
        pixel[3] = alpha;
        if alpha == 0 {
            pixel[0] = 0;
            pixel[1] = 0;
            pixel[2] = 0;
        }
    }
    Some(pixels)
}

/// 把单色 HICON 的双层掩码（上半 AND、下半 XOR）转换为透明底的 RGBA；
/// AND=1 保持透明，AND=0 时 XOR 决定黑/白，覆盖经典单色系统图标。
#[cfg(windows)]
fn mono_mask_to_rgba(width: i32, height: i32, mask: &MaskBits) -> Option<Vec<u8>> {
    if width <= 0 || height <= 0 || mask.width != width || mask.height != height * 2 {
        return None;
    }
    let mut pixels = vec![0u8; width as usize * height as usize * 4];
    for y in 0..height {
        for x in 0..width {
            let and_bit = mask.at(x, y);
            let xor_bit = mask.at(x, y + height);
            let offset = (y as usize * width as usize + x as usize) * 4;
            if and_bit != 0 {
                continue;
            }
            let value = if xor_bit != 0 { 255 } else { 0 };
            pixels[offset] = value;
            pixels[offset + 1] = value;
            pixels[offset + 2] = value;
            pixels[offset + 3] = 255;
        }
    }
    Some(pixels)
}

/// 把 HICON 转成 RGBA PNG：同时处理彩色位图 alpha、AND 掩码与无彩色位图的
/// 单色双层掩码；所有 GDI 句柄在转换结束后统一释放。
#[cfg(windows)]
fn hicon_to_png(icon: windows_sys::Win32::UI::WindowsAndMessaging::HICON) -> Option<Vec<u8>> {
    use windows_sys::Win32::Graphics::Gdi::DeleteObject;
    use windows_sys::Win32::UI::WindowsAndMessaging::{GetIconInfo, ICONINFO};

    unsafe {
        let mut info = ICONINFO::default();
        if GetIconInfo(icon, &mut info) == 0 {
            return None;
        }
        let result = if !info.hbmColor.is_null() {
            match hbitmap_to_rgba(info.hbmColor) {
                Some((width, height, pixels)) => {
                    let mask = if info.hbmMask.is_null() {
                        None
                    } else {
                        read_bitmap_mask(info.hbmMask)
                    };
                    compose_color_icon_rgba(width, height, pixels, mask.as_ref())
                        .and_then(|rgba| encode_png_rgba(width as u32, height as u32, &rgba))
                }
                None => None,
            }
        } else if !info.hbmMask.is_null() {
            read_bitmap_mask(info.hbmMask).and_then(|mask| {
                let width = mask.width;
                let height = mask.height / 2;
                mono_mask_to_rgba(width, height, &mask)
                    .and_then(|rgba| encode_png_rgba(width as u32, height as u32, &rgba))
            })
        } else {
            None
        };
        if !info.hbmColor.is_null() {
            DeleteObject(info.hbmColor.cast());
        }
        if !info.hbmMask.is_null() {
            DeleteObject(info.hbmMask.cast());
        }
        result
    }
}

/// 把 HBITMAP 转成 RGBA PNG；用于 Shell 图像工厂位图，位图无 alpha 时按不透明
/// 处理（HICON 路径另用 AND 掩码恢复透明）。
#[cfg(windows)]
fn hbitmap_to_png(bitmap: windows_sys::Win32::Graphics::Gdi::HBITMAP) -> Option<Vec<u8>> {
    let (width, height, mut pixels) = hbitmap_to_rgba(bitmap)?;
    let has_alpha = pixels.as_chunks::<4>().0.iter().any(|pixel| pixel[3] != 0);
    if !has_alpha {
        for pixel in pixels.as_chunks_mut::<4>().0 {
            pixel[3] = 255;
        }
    }
    encode_png_rgba(width as u32, height as u32, &pixels)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{ApplicationSource, Candidate, IndexPlatform, LaunchTarget};
    use crate::test_support::{TestEnv, touch_modified};
    use runba_contracts::AppId;
    use std::collections::BTreeMap;
    use std::path::Path;

    fn entry_with_icon(icon: IconSource, exe: &Path) -> AppEntry {
        Candidate {
            title: "Icon Test".to_owned(),
            source: ApplicationSource::StartMenu,
            launch: LaunchTarget::Program {
                path: exe.to_path_buf(),
                env: BTreeMap::new(),
            },
            arguments: Vec::new(),
            working_dir: None,
            icon: Some(icon),
        }
        .into_entry(IndexPlatform::current())
        .expect("合成应用条目")
    }

    /// 自实现 PNG 编码器输出合法 PNG 并可被标准解码器读回原始 RGBA；
    /// 不依赖外部图像库就能验证 Windows 图标派生字节可被标准解码器读取。
    #[test]
    fn png_encoder_writes_valid_headers_and_stored_zlib() {
        let rgba = [
            255, 0, 0, 255, 0, 255, 0, 128, 0, 0, 255, 0, 255, 255, 255, 255,
        ];
        let png = encode_png_rgba(2, 2, &rgba).expect("编码成功");
        assert!(is_valid_png(&png));
        let decoder = png::Decoder::new(std::io::Cursor::new(&png));
        let mut reader = decoder.read_info().expect("PNG 头可读");
        let mut decoded = vec![0u8; reader.output_buffer_size().expect("输出缓冲大小")];
        let frame = reader.next_frame(&mut decoded).expect("PNG 帧可解码");
        assert_eq!((frame.width, frame.height), (2, 2));
        assert_eq!(frame.color_type, png::ColorType::Rgba);
        assert_eq!(&decoded[..frame.buffer_size()], &rgba);
        assert!(encode_png_rgba(0, 1, &[]).is_none());
        assert!(encode_png_rgba(2, 2, &[0; 3]).is_none());
    }

    /// 图标缓存必须延迟创建：首次读取才写文件，命中缓存不重复读写；图标源
    /// 修改时间变化得到新缓存键，刷新清理只删除未引用缓存，不动无关文件。
    #[test]
    fn lazy_icon_cache_tracks_changes_and_cleans_only_unreferenced_files() {
        let env = TestEnv::new("p07-icon-cache");
        let source_dir = env.root().join("src");
        std::fs::create_dir_all(&source_dir).expect("创建来源目录");
        let png_path = source_dir.join("app.png");
        let png_bytes = encode_png_rgba(1, 1, &[1, 2, 3, 255]).expect("测试 PNG");
        std::fs::write(&png_path, &png_bytes).expect("写图标源");
        let exe = source_dir.join("app.exe");
        std::fs::write(&exe, b"placeholder").expect("写可执行占位");
        let cache_dir = env.paths().icon_cache_dir();
        assert!(!cache_dir.exists());
        let app_id = AppId("w:test-icon".to_owned());
        let source = IconSource::File {
            path: png_path.clone(),
            index: None,
        };
        let first = load_icon_for(&app_id, &source, &cache_dir)
            .expect("第一次加载成功")
            .expect("应有图标");
        assert!(!first.from_cache());
        assert_eq!(first.media_type(), IconMediaType::Png);
        assert_eq!(first.bytes().expect("读缓存"), png_bytes);
        assert_eq!(
            first.path(),
            cache_dir.join(format!("{}.png", first.cache_key()))
        );
        let second = load_icon_for(&app_id, &source, &cache_dir)
            .expect("第二次加载成功")
            .expect("应有图标");
        assert!(second.from_cache());
        assert_eq!(second.cache_key(), first.cache_key());

        std::fs::write(cache_dir.join("keep-me.txt"), b"user file").expect("写无关文件");
        touch_modified(&png_path);
        let entry = entry_with_icon(source.clone(), &exe);
        let mut entries = BTreeMap::new();
        entries.insert(entry.id().as_str().to_owned(), entry);
        let removed = cleanup_icon_cache(&entries, &cache_dir);
        assert_eq!(removed, 1);
        assert!(!first.path().exists());
        assert!(cache_dir.join("keep-me.txt").exists());

        let updated = load_icon_for(&app_id, &source, &cache_dir)
            .expect("变化后加载成功")
            .expect("应有图标");
        assert!(!updated.from_cache());
        assert_ne!(updated.cache_key(), first.cache_key());
        entries.clear();
        assert_eq!(cleanup_icon_cache(&entries, &cache_dir), 1);
        assert!(cache_dir.join("keep-me.txt").exists());
    }

    /// 只截断尾部 IEND 的旧缓存头部仍完整，必须通过完整块/CRC 检验识别并重建；
    /// 仅校验 33 字节头部会让这类损坏缓存被永久命中。
    #[test]
    fn truncated_png_cache_tail_is_repaired() {
        let env = TestEnv::new("p07-icon-truncated-tail");
        let source_dir = env.root().join("src");
        std::fs::create_dir_all(&source_dir).expect("创建来源目录");
        let png_path = source_dir.join("app.png");
        let png_bytes = encode_png_rgba(
            4,
            4,
            &[
                255, 0, 0, 255, 0, 255, 0, 128, 0, 0, 255, 0, 255, 255, 255, 255,
            ]
            .repeat(4),
        )
        .expect("测试 PNG");
        std::fs::write(&png_path, &png_bytes).expect("写图标源");
        let cache_dir = env.paths().icon_cache_dir();
        let app_id = AppId("w:test-truncated".to_owned());
        let source = IconSource::File {
            path: png_path,
            index: None,
        };
        let first = load_icon_for(&app_id, &source, &cache_dir)
            .expect("首次加载成功")
            .expect("应有图标");
        let cache_path = first.path().to_path_buf();
        let truncated_len = png_bytes.len() - 8;
        std::fs::write(&cache_path, &png_bytes[..truncated_len]).expect("截断缓存尾部");
        assert!(!cache_is_usable(&cache_path, IconMediaType::Png));
        let repaired = load_icon_for(&app_id, &source, &cache_dir)
            .expect("修复加载成功")
            .expect("应有图标");
        assert!(!repaired.from_cache());
        assert_eq!(repaired.bytes().expect("读缓存"), png_bytes);
    }

    /// 多个应用条目共用同一来源图标键并发加载时都必须成功返回，不能因
    /// Windows 覆盖竞争或重复写失败落入永久占位，且磁盘缓存保持完整 CRC。
    #[test]
    fn concurrent_shared_icon_loads_succeed_and_leave_valid_cache() {
        let env = TestEnv::new("p07-icon-concurrent");
        let source_dir = env.root().join("src");
        std::fs::create_dir_all(&source_dir).expect("创建来源目录");
        let png_path = source_dir.join("shared.png");
        let png_bytes = encode_png_rgba(
            8,
            8,
            &[
                10, 20, 30, 255, 40, 50, 60, 128, 70, 80, 90, 0, 100, 110, 120, 255,
            ]
            .repeat(16),
        )
        .expect("测试 PNG");
        std::fs::write(&png_path, &png_bytes).expect("写共享图标源");
        let cache_dir = env.paths().icon_cache_dir();
        let barrier = std::sync::Barrier::new(8);
        let source = IconSource::File {
            path: png_path,
            index: None,
        };
        std::thread::scope(|scope| {
            let handles: Vec<_> = (0..8)
                .map(|index| {
                    let source = source.clone();
                    let cache_dir = cache_dir.clone();
                    let png_bytes = png_bytes.clone();
                    let barrier = &barrier;
                    scope.spawn(move || {
                        barrier.wait();
                        let app_id = AppId(format!("w:shared-{index}"));
                        let result = load_icon_for(&app_id, &source, &cache_dir)
                            .expect("并发加载不应返回 I/O 错误")
                            .expect("并发加载应有图标");
                        assert_eq!(result.bytes().expect("读取缓存"), png_bytes);
                        assert_eq!(result.media_type(), IconMediaType::Png);
                    })
                })
                .collect();
            for handle in handles {
                handle.join().expect("加载线程不应 panic");
            }
        });
        let cached: Vec<_> = std::fs::read_dir(&cache_dir)
            .expect("读取缓存目录")
            .flatten()
            .filter(|entry| entry.path().extension().is_some_and(|ext| ext == "png"))
            .collect();
        assert_eq!(cached.len(), 1, "共享来源只应生成一个缓存文件");
        assert!(is_valid_png(
            &std::fs::read(cached[0].path()).expect("读缓存")
        ));
    }

    /// 缓存中的损坏/截断 PNG 必须被识别并重建，旧版本残留不会一直显示空白。
    #[test]
    fn corrupt_png_cache_is_repaired() {
        let env = TestEnv::new("p07-icon-corrupt-cache");
        let source_dir = env.root().join("src");
        std::fs::create_dir_all(&source_dir).expect("创建来源目录");
        let png_path = source_dir.join("app.png");
        let png_bytes = encode_png_rgba(
            2,
            2,
            &[255, 0, 0, 255, 0, 0, 0, 0, 0, 255, 0, 255, 0, 0, 255, 128],
        )
        .expect("测试 PNG");
        std::fs::write(&png_path, &png_bytes).expect("写图标源");
        let cache_dir = env.paths().icon_cache_dir();
        let app_id = AppId("w:test-corrupt".to_owned());
        let source = IconSource::File {
            path: png_path,
            index: None,
        };
        let key = icon_cache_key(&source).expect("缓存键");
        std::fs::create_dir_all(&cache_dir).expect("建缓存目录");
        let cache_path = cache_dir.join(format!("{key}.png"));
        std::fs::write(&cache_path, b"old-broken-cache").expect("写损坏缓存");
        let icon = load_icon_for(&app_id, &source, &cache_dir)
            .expect("修复加载成功")
            .expect("应有图标");
        assert!(!icon.from_cache());
        assert_eq!(icon.bytes().expect("读缓存"), png_bytes);
    }

    /// 主题图标按 hicolor 尺寸与 pixmaps 路径延迟解析，缺失图标名称不产生缓存。
    #[test]
    fn theme_icon_resolves_hicolor_and_missing_returns_none() {
        let env = TestEnv::new("p07-icon-theme");
        let theme_root = env.root().join("icons");
        let app_dir = theme_root.join("hicolor").join("64x64").join("apps");
        std::fs::create_dir_all(&app_dir).expect("创建主题目录");
        let png = encode_png_rgba(1, 1, &[9, 8, 7, 255]).expect("PNG");
        std::fs::write(app_dir.join("demo-app.png"), png).expect("写主题图标");
        let cache_dir = env.paths().icon_cache_dir();
        let app_id = AppId("l:theme".to_owned());
        let source = IconSource::Theme {
            name: "demo-app".to_owned(),
            roots: vec![theme_root],
        };
        let icon = load_icon_for(&app_id, &source, &cache_dir)
            .expect("主题加载成功")
            .expect("主题图标存在");
        assert_eq!(icon.media_type(), IconMediaType::Png);
        let missing = IconSource::Theme {
            name: "no-such-icon".to_owned(),
            roots: vec![],
        };
        assert!(
            load_icon_for(&app_id, &missing, &cache_dir)
                .expect("缺失不报错")
                .is_none()
        );
    }

    /// 真实系统可执行文件图标只在隔离缓存目录派生 PNG；只读取系统文件，
    /// 不运行任何用户应用，系统文件缺失时测试自动跳过。
    #[cfg(windows)]
    #[test]
    fn extracts_png_icon_from_system_executable_read_only() {
        let system_root = std::env::var_os("SystemRoot")
            .map(std::path::PathBuf::from)
            .unwrap_or_else(|| std::path::PathBuf::from(r"C:\Windows"));
        let exe = system_root.join("System32").join("notepad.exe");
        if !exe.is_file() {
            return;
        }
        let env = TestEnv::new("p07-icon-extract");
        let cache_dir = env.paths().icon_cache_dir();
        let app_id = AppId("w:notepad-test".to_owned());
        let source = IconSource::File {
            path: exe,
            index: None,
        };
        let icon = load_icon_for(&app_id, &source, &cache_dir)
            .expect("提取调用成功")
            .expect("系统程序应有图标");
        let bytes = icon.bytes().expect("读取派生 PNG");
        assert!(is_valid_png(&bytes));
        let width = u32::from_be_bytes([bytes[16], bytes[17], bytes[18], bytes[19]]);
        let height = u32::from_be_bytes([bytes[20], bytes[21], bytes[22], bytes[23]]);
        assert!(width > 0 && height > 0 && width <= 512 && height <= 512);
        let second = load_icon_for(&app_id, &source, &cache_dir)
            .expect("缓存读取成功")
            .expect("图标仍在");
        assert!(second.from_cache());
    }

    /// 构造带透明像素与 AND 掩码的 2x2 32bpp ICO：选择最大帧解码后必须保持
    /// 透明角落与 RGBA 顺序，不能把透明底当成白色或黑色不透明块。
    #[cfg(windows)]
    #[test]
    fn decodes_ico_dib_frame_with_transparency() {
        // BITMAPINFOHEADER (40 bytes) + 2x2 BGRA (16 bytes, bottom-up) + mask row (4 bytes)
        let mut dib = Vec::new();
        dib.extend_from_slice(&40u32.to_le_bytes());
        dib.extend_from_slice(&2i32.to_le_bytes());
        dib.extend_from_slice(&4i32.to_le_bytes()); // height * 2
        dib.extend_from_slice(&1u16.to_le_bytes());
        dib.extend_from_slice(&32u16.to_le_bytes());
        dib.extend_from_slice(&0u32.to_le_bytes());
        dib.extend_from_slice(&0u32.to_le_bytes());
        for _ in 0..4 {
            dib.extend_from_slice(&0i32.to_le_bytes());
        }
        // 底行 (source y=1): 红不透明 + 绿半透明；顶行 (source y=0): 蓝不透明 + 全透明
        dib.extend_from_slice(&[0, 0, 255, 255, 0, 255, 0, 128]);
        dib.extend_from_slice(&[255, 0, 0, 255, 0, 0, 0, 0]);
        dib.extend_from_slice(&[0b0011_0000, 0, 0, 0]);
        let png = decode_ico_dib_png(&dib).expect("DIB 解码成功");
        assert!(is_valid_png(&png));
        let decoder = png::Decoder::new(std::io::Cursor::new(&png));
        let mut reader = decoder.read_info().expect("PNG 可读");
        let mut pixels = vec![0u8; reader.output_buffer_size().expect("缓冲")];
        reader.next_frame(&mut pixels).expect("PNG 可解码");
        assert_eq!(
            pixels,
            vec![0, 0, 255, 255, 0, 0, 0, 0, 255, 0, 0, 255, 0, 255, 0, 128]
        );

        // 独立 ICO：一个 256x256 PNG 帧 + 一个较小 DIB 帧，应直接取 PNG 帧原字节。
        let png_frame =
            encode_png_rgba(2, 2, &[0, 0, 0, 0, 1, 2, 3, 255, 4, 5, 6, 255, 7, 8, 9, 64])
                .expect("PNG");
        let mut ico = Vec::new();
        ico.extend_from_slice(&0u16.to_le_bytes());
        ico.extend_from_slice(&1u16.to_le_bytes());
        ico.extend_from_slice(&2u16.to_le_bytes());
        let mut first = vec![0u8; 16];
        first[0] = 0;
        first[1] = 0;
        first[6..8].copy_from_slice(&32u16.to_le_bytes());
        first[8..12].copy_from_slice(&(png_frame.len() as u32).to_le_bytes());
        first[12..16].copy_from_slice(&(6u32 + 32).to_le_bytes());
        ico.extend_from_slice(&first);
        let mut second = vec![0u8; 16];
        second[0] = 16;
        second[1] = 16;
        second[6..8].copy_from_slice(&32u16.to_le_bytes());
        second[8..12].copy_from_slice(&(dib.len() as u32).to_le_bytes());
        second[12..16].copy_from_slice(&(6u32 + 32 + png_frame.len() as u32).to_le_bytes());
        ico.extend_from_slice(&second);
        ico.extend_from_slice(&png_frame);
        ico.extend_from_slice(&dib);
        let env = TestEnv::new("p07-ico-test");
        let ico_path = env.root().join("demo.ico");
        std::fs::write(&ico_path, ico).expect("写 ICO");
        let extracted = extract_windows_ico_png(&ico_path).expect("ICO 提取成功");
        assert_eq!(extracted, png_frame);
    }

    /// 32bpp 颜色位图 alpha 全为 0（旧式 HICON）时由 AND 掩码决定透明，不能把
    /// 透明底强制涂成不透明黑块；同时保留彩色像素与透明像素清理结果。
    #[cfg(windows)]
    #[test]
    fn compose_color_icon_uses_mask_when_alpha_is_zero() {
        let pixels = vec![
            255, 0, 0, 0, 0, 255, 0, 0, // 第一行：红/绿均未写 alpha
            0, 0, 255, 0, 255, 255, 255, 0,
        ];
        let mask = MaskBits {
            width: 2,
            height: 2,
            bits: vec![1, 0, 1, 0],
        };
        let rgba = compose_color_icon_rgba(2, 2, pixels.clone(), Some(&mask)).expect("合成成功");
        assert_eq!(rgba[3], 0, "左侧掩码透明必须透明");
        assert_eq!(rgba[7], 255, "右侧不透明像素 alpha=255");
        assert_eq!(&rgba[4..7], &[0, 255, 0], "不透明颜色保持");
        assert_eq!(rgba[11], 0);
        assert_eq!(rgba[15], 255);
        // 已有 alpha 的位图保留自身 alpha，同时掩码透明位强制归零。
        let mut with_alpha = pixels;
        with_alpha[3] = 128;
        with_alpha[7] = 200;
        let rgba = compose_color_icon_rgba(2, 2, with_alpha, Some(&mask)).expect("合成成功");
        assert_eq!(rgba[3], 0);
        assert_eq!(rgba[7], 200);
        // 没有任何掩码且 alpha 全零时按不透明处理，避免非 HICON 位图整块消失。
        let rgba = compose_color_icon_rgba(2, 2, vec![0; 16], None).expect("合成成功");
        assert!(rgba.as_chunks::<4>().0.iter().all(|pixel| pixel[3] == 255));
    }

    /// 单色 HICON 的无彩色位图双层掩码：AND=1 透明，AND=0 由 XOR 决定黑白，
    /// 覆盖经典单色系统图标而不再直接失败。
    #[cfg(windows)]
    #[test]
    fn mono_mask_composes_transparent_black_and_white() {
        // 上半 AND：左列 1(透明)、右列 0(绘制)；下半 XOR：左列 0、右列 1(白)。
        let mask = MaskBits {
            width: 2,
            height: 4,
            bits: vec![1, 0, 1, 0, 0, 1, 0, 1],
        };
        let rgba = mono_mask_to_rgba(2, 2, &mask).expect("单色合成成功");
        assert_eq!(&rgba[0..4], &[0, 0, 0, 0]);
        assert_eq!(&rgba[4..8], &[255, 255, 255, 255]);
        assert_eq!(&rgba[8..12], &[0, 0, 0, 0]);
        assert_eq!(&rgba[12..16], &[255, 255, 255, 255]);
    }

    /// 通过真实 GDI HICON 构造（颜色位图全零 alpha + AND 掩码）验证句柄路径：
    /// 输出 PNG 左列透明、右列不透明且颜色保留；同时验证 hbmColor 为空的单色图标。
    #[cfg(windows)]
    #[test]
    fn hicon_conversion_preserves_mask_transparency_and_monochrome() {
        use std::ffi::c_void;
        use windows_sys::Win32::Graphics::Gdi::{CreateBitmap, DeleteObject};
        use windows_sys::Win32::UI::WindowsAndMessaging::{
            CreateIconIndirect, DestroyIcon, ICONINFO,
        };

        fn decode_png(bytes: &[u8]) -> (u32, u32, Vec<u8>) {
            let decoder = png::Decoder::new(std::io::Cursor::new(bytes));
            let mut reader = decoder.read_info().expect("PNG 可读");
            let mut pixels = vec![0u8; reader.output_buffer_size().expect("缓冲")];
            let frame = reader.next_frame(&mut pixels).expect("PNG 可解码");
            (frame.width, frame.height, pixels)
        }

        unsafe {
            // 2x2 32bpp 颜色位图，全部 alpha=0（模拟旧式 HICON）：底行蓝/白，顶行红/绿。
            let color_pixels: [u8; 16] =
                [255, 0, 0, 0, 255, 255, 255, 0, 0, 0, 255, 0, 0, 255, 0, 0];
            let color = CreateBitmap(2, 2, 1, 32, color_pixels.as_ptr().cast::<c_void>());
            // 2x2 1bpp AND 掩码：左右列分别为 1(透明)与 0(不透明)，行字节 word 对齐。
            let mask_bits: [u8; 4] = [0x80, 0x00, 0x80, 0x00];
            let mask = CreateBitmap(2, 2, 1, 1, mask_bits.as_ptr().cast::<c_void>());
            assert!(!color.is_null() && !mask.is_null(), "创建测试位图失败");
            let icon_info = ICONINFO {
                fIcon: 1,
                xHotspot: 0,
                yHotspot: 0,
                hbmMask: mask,
                hbmColor: color,
            };
            let icon = CreateIconIndirect(&icon_info);
            assert!(!icon.is_null(), "创建测试 HICON 失败");
            DeleteObject(color.cast());
            DeleteObject(mask.cast());
            let png = hicon_to_png(icon).expect("HICON 转换成功");
            DestroyIcon(icon);
            let (width, height, pixels) = decode_png(&png);
            assert_eq!((width, height), (2, 2));
            assert_eq!(pixels[3], 0, "掩码左列必须透明而非黑底");
            assert_eq!(pixels[11], 0);
            assert_eq!(pixels[7], 255, "掩码右列保持不透明");
            assert_eq!(pixels[15], 255);
            let right_colors = [&pixels[4..7], &pixels[12..15]];
            assert!(right_colors.contains(&&[0u8, 255, 0][..]));
            assert!(right_colors.contains(&&[255u8, 255, 255][..]));

            // hbmColor 为空、hbmMask 含上下两层 1bpp 掩码的单色图标必须能转换。
            let mono_bits: [u8; 8] = [0x40, 0, 0x00, 0, 0x00, 0, 0x80, 0];
            let mono_mask = CreateBitmap(2, 4, 1, 1, mono_bits.as_ptr().cast::<c_void>());
            assert!(!mono_mask.is_null(), "创建单色掩码失败");
            let mono_info = ICONINFO {
                fIcon: 1,
                xHotspot: 0,
                yHotspot: 0,
                hbmMask: mono_mask,
                hbmColor: std::ptr::null_mut(),
            };
            let mono_icon = CreateIconIndirect(&mono_info);
            assert!(!mono_icon.is_null(), "创建单色 HICON 失败");
            DeleteObject(mono_mask.cast());
            let mono_png = hicon_to_png(mono_icon).expect("单色 HICON 转换成功");
            DestroyIcon(mono_icon);
            let (width, height, pixels) = decode_png(&mono_png);
            assert_eq!((width, height), (2, 2));
            assert!(pixels.as_chunks::<4>().0.iter().any(|pixel| pixel[3] == 0));
            assert!(
                pixels
                    .as_chunks::<4>()
                    .0
                    .iter()
                    .any(|pixel| pixel[3] == 255)
            );
        }
    }

    /// Shell 关联图标兜底（如 .txt/.url）不得把透明底变成黑块：真实系统图标
    /// 经 Shell 图像工厂或 HICON 掩码路径转换后至少存在透明像素。
    #[cfg(windows)]
    #[test]
    fn shell_association_icon_keeps_transparent_pixels() {
        let env = TestEnv::new("p07-shell-icon-alpha");
        let path = env.root().join("sample.txt");
        std::fs::write(&path, b"sample").expect("写测试文件");
        let png = windows_shell_png(&path, None).expect("Shell 图标可用");
        assert!(is_valid_png(&png));
        let decoder = png::Decoder::new(std::io::Cursor::new(&png));
        let mut reader = decoder.read_info().expect("PNG 可读");
        let mut pixels = vec![0u8; reader.output_buffer_size().expect("缓冲")];
        let frame = reader.next_frame(&mut pixels).expect("PNG 可解码");
        let pixel_count = frame.buffer_size() / 4;
        assert!(
            pixels.as_chunks::<4>().0.iter().any(|pixel| pixel[3] == 0),
            "Shell 图标透明底被涂成不透明：{pixel_count} 像素"
        );
    }

    /// 本机存在飞书 icon.ico 与大型 Figma/Code 可执行文件时直接验证真实来源：
    /// 飞书取 256px PNG 帧、Figma 等大型 PE 不再因 8MiB 大小上限被拒，且输出透明 PNG。
    #[cfg(windows)]
    #[test]
    fn extracts_local_real_icons_when_present() {
        let local = std::env::var_os("LOCALAPPDATA").map(std::path::PathBuf::from);
        let Some(local) = local else {
            return;
        };
        let env = TestEnv::new("p07-real-icons");
        let cache_dir = env.paths().icon_cache_dir();
        let feishu = local.join("Feishu").join("icon.ico");
        if feishu.is_file() {
            let app_id = AppId("w:real-feishu".to_owned());
            let source = IconSource::File {
                path: feishu,
                index: None,
            };
            let icon = load_icon_for(&app_id, &source, &cache_dir)
                .expect("加载飞书图标")
                .expect("飞书应有自身图标");
            let bytes = icon.bytes().expect("读取飞书 PNG");
            assert!(is_valid_png(&bytes));
            let width = u32::from_be_bytes([bytes[16], bytes[17], bytes[18], bytes[19]]);
            let height = u32::from_be_bytes([bytes[20], bytes[21], bytes[22], bytes[23]]);
            assert!(width >= 128 && height >= 128, "飞书应取到高分辨率图标");
        }
        let figma_dir = local.join("Figma");
        if figma_dir.is_dir()
            && let Ok(entries) = std::fs::read_dir(&figma_dir)
        {
            let figma = entries.flatten().find_map(|entry| {
                let candidate = entry.path().join("Figma.exe");
                candidate.is_file().then_some(candidate)
            });
            if let Some(figma) = figma {
                let app_id = AppId("w:real-figma".to_owned());
                let source = IconSource::File {
                    path: figma,
                    index: None,
                };
                let icon = load_icon_for(&app_id, &source, &cache_dir)
                    .expect("加载 Figma 图标")
                    .expect("Figma 应有自身图标");
                let bytes = icon.bytes().expect("读取 Figma PNG");
                assert!(is_valid_png(&bytes));
                let width = u32::from_be_bytes([bytes[16], bytes[17], bytes[18], bytes[19]]);
                let height = u32::from_be_bytes([bytes[20], bytes[21], bytes[22], bytes[23]]);
                assert!(width >= 128 && height >= 128, "Figma 应取到高分辨率图标");
            }
        }
    }
}
