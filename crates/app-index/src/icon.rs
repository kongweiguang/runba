// @author kongweiguang

use std::collections::{BTreeMap, HashSet};
use std::fs;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use runba_contracts::AppId;
use sha2::{Digest, Sha256};

use crate::error::IndexError;
use crate::model::{AppEntry, IconSource};

const MAX_ICON_SOURCE_BYTES: u64 = 8 * 1024 * 1024;
const CACHE_EXTENSIONS: [&str; 5] = ["png", "svg", "icns", "xpm", "ico"];
static ICON_TEMP_COUNTER: AtomicU64 = AtomicU64::new(1);

/// 图标缓存媒体类型；由宿主界面按类型解码，缓存文件保持原始格式（Windows
/// 资源图标除外，会转成标准 PNG），避免在索引层绑定具体 UI 解码库。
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

struct IconPlan {
    key: String,
    media: IconMediaType,
    source_path: PathBuf,
    index: Option<i32>,
    extract_windows_icon: bool,
}

fn icon_plan(source: &IconSource) -> Option<IconPlan> {
    match source {
        IconSource::File { path, index } => plan_file_icon(path, *index),
        IconSource::Theme { name, roots } => {
            let (resolved, media) = resolve_theme_icon(name, roots)?;
            plan_resolved(&resolved, media, None, false)
        }
    }
}

fn plan_file_icon(path: &Path, index: Option<i32>) -> Option<IconPlan> {
    if !path.is_file() {
        return None;
    }
    let extension = path
        .extension()
        .and_then(|value| value.to_str())
        .map(|value| value.to_ascii_lowercase())
        .unwrap_or_default();
    if let Some(media) = IconMediaType::from_extension(&extension) {
        return plan_resolved(path, media, index, false);
    }
    #[cfg(windows)]
    if matches!(
        extension.as_str(),
        "exe" | "dll" | "ico" | "icl" | "cpl" | "scr"
    ) || index.is_some()
    {
        return plan_resolved(path, IconMediaType::Png, index, true);
    }
    #[cfg(not(windows))]
    let _ = index;
    None
}

fn plan_resolved(
    path: &Path,
    media: IconMediaType,
    index: Option<i32>,
    extract_windows_icon: bool,
) -> Option<IconPlan> {
    let metadata = fs::metadata(path).ok().filter(|meta| meta.is_file())?;
    if metadata.len() == 0 || metadata.len() > MAX_ICON_SOURCE_BYTES {
        return None;
    }
    let mut material = String::new();
    material.push_str("runba-icon-v1\n");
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
        extract_windows_icon,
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

/// 懒加载图标：命中缓存直接返回，否则按来源复制原始图像或从 Windows 资源
/// 派生成 PNG，再原子写入缓存。源文件缺失只返回 `None`，不阻断应用可用性。
pub(crate) fn load_icon_for(
    app_id: &AppId,
    source: &IconSource,
    cache_dir: &Path,
) -> Result<Option<AppIcon>, IndexError> {
    let Some(plan) = icon_plan(source) else {
        return Ok(None);
    };
    let _ = plan.index;
    let cache_path = cache_dir.join(format!("{}.{}", plan.key, plan.media.extension()));
    if let Ok(metadata) = fs::metadata(&cache_path)
        && metadata.is_file()
        && metadata.len() > 0
    {
        return Ok(Some(AppIcon {
            app_id: app_id.clone(),
            cache_key: plan.key,
            path: cache_path,
            media_type: plan.media,
            from_cache: true,
        }));
    }
    let bytes = if plan.extract_windows_icon {
        #[cfg(windows)]
        {
            match extract_windows_icon_png(&plan.source_path, plan.index) {
                Some(bytes) => bytes,
                None => return Ok(None),
            }
        }
        #[cfg(not(windows))]
        {
            let _ = &plan.source_path;
            return Ok(None);
        }
    } else {
        match fs::read(&plan.source_path) {
            Ok(bytes) if !bytes.is_empty() && bytes.len() as u64 <= MAX_ICON_SOURCE_BYTES => bytes,
            _ => return Ok(None),
        }
    };
    write_icon_cache(cache_dir, &cache_path, &bytes)?;
    Ok(Some(AppIcon {
        app_id: app_id.clone(),
        cache_key: plan.key,
        path: cache_path,
        media_type: plan.media,
        from_cache: false,
    }))
}

fn write_icon_cache(cache_dir: &Path, cache_path: &Path, bytes: &[u8]) -> Result<(), IndexError> {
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
        let _ = fs::remove_file(&temp_path);
        return Err(IndexError::from_io("replace-icon-cache", &error));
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

/// 从 Windows PE/DLL/ICO 资源按索引提取 HICON 并转成 RGBA PNG。仅做只读 GDI
/// 查询，使用的位图与图标句柄在每条返回路径上显式释放，避免缓存加载泄漏。
#[cfg(windows)]
fn extract_windows_icon_png(path: &Path, index: Option<i32>) -> Option<Vec<u8>> {
    use std::ffi::c_void;
    use std::mem::size_of;
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Graphics::Gdi::{
        BI_RGB, BITMAP, BITMAPINFO, CreateCompatibleDC, DIB_RGB_COLORS, DeleteDC, DeleteObject,
        GetDIBits, GetObjectW,
    };
    use windows_sys::Win32::UI::Shell::ExtractIconExW;
    use windows_sys::Win32::UI::WindowsAndMessaging::{DestroyIcon, GetIconInfo, ICONINFO};

    let wide: Vec<u16> = path
        .as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    let icon_index = index.unwrap_or(0);
    unsafe {
        let mut large_icon = std::ptr::null_mut();
        let extracted = ExtractIconExW(
            wide.as_ptr(),
            icon_index,
            &mut large_icon,
            std::ptr::null_mut(),
            1,
        );
        if extracted == 0 || large_icon.is_null() {
            return None;
        }
        // SAFETY: large_icon 是 ExtractIconExW 刚返回的有效 HICON，参数指针均指向栈上变量。
        let mut info = ICONINFO::default();
        if GetIconInfo(large_icon, &mut info) == 0 {
            DestroyIcon(large_icon);
            return None;
        }
        let mut result = None;
        if !info.hbmColor.is_null() {
            // SAFETY: hbmColor 为 GetIconInfo 填充的有效 HBITMAP，查询 BITMAP 结构只读。
            let mut bitmap = BITMAP::default();
            let got_bitmap = GetObjectW(
                info.hbmColor.cast(),
                size_of::<BITMAP>() as i32,
                (&mut bitmap as *mut BITMAP).cast(),
            );
            let width = bitmap.bmWidth;
            let height = bitmap.bmHeight;
            if got_bitmap > 0 && width > 0 && height > 0 && width <= 512 && height <= 512 {
                // SAFETY: 内存 DC 只用于 GetDIBits 读取像素，不绑定到窗口。
                let dc = CreateCompatibleDC(std::ptr::null_mut());
                if !dc.is_null() {
                    let width_usize = width as usize;
                    let height_usize = height as usize;
                    let mut pixels = vec![0u8; width_usize * height_usize * 4];
                    let mut bitmap_info = BITMAPINFO::default();
                    bitmap_info.bmiHeader.biSize =
                        size_of::<windows_sys::Win32::Graphics::Gdi::BITMAPINFOHEADER>() as u32;
                    bitmap_info.bmiHeader.biWidth = width;
                    bitmap_info.bmiHeader.biHeight = -height;
                    bitmap_info.bmiHeader.biPlanes = 1;
                    bitmap_info.bmiHeader.biBitCount = 32;
                    bitmap_info.bmiHeader.biCompression = BI_RGB;
                    // SAFETY: pixels 长度按 32bpp 计算，BITMAPINFO 描述顶向下 BGRA 输出。
                    let scanlines = GetDIBits(
                        dc,
                        info.hbmColor,
                        0,
                        height as u32,
                        pixels.as_mut_ptr().cast::<c_void>(),
                        &mut bitmap_info,
                        DIB_RGB_COLORS,
                    );
                    DeleteDC(dc);
                    if scanlines > 0 {
                        let has_alpha = pixels.as_chunks::<4>().0.iter().any(|pixel| pixel[3] != 0);
                        for pixel in pixels.as_chunks_mut::<4>().0 {
                            pixel.swap(0, 2);
                            if !has_alpha {
                                pixel[3] = 255;
                            }
                        }
                        result = encode_png_rgba(width as u32, height as u32, &pixels);
                    }
                }
            }
        }
        if !info.hbmColor.is_null() {
            DeleteObject(info.hbmColor.cast());
        }
        if !info.hbmMask.is_null() {
            DeleteObject(info.hbmMask.cast());
        }
        DestroyIcon(large_icon);
        result
    }
}

/// 生成最小合法 RGBA PNG：zlib 使用不压缩 stored 块，自己实现 CRC32 与
/// Adler32，避免为一个延迟图标缓存功能引入额外图像编码依赖。
#[cfg(any(windows, test))]
pub(crate) fn encode_png_rgba(width: u32, height: u32, rgba: &[u8]) -> Option<Vec<u8>> {
    if width == 0 || height == 0 {
        return None;
    }
    let expected = (width as usize)
        .checked_mul(height as usize)?
        .checked_mul(4)?;
    if rgba.len() != expected {
        return None;
    }
    let row_bytes = width as usize * 4;
    let mut raw = Vec::with_capacity((row_bytes + 1) * height as usize);
    for row in rgba.chunks_exact(row_bytes) {
        raw.push(0);
        raw.extend_from_slice(row);
    }
    let mut zlib = Vec::with_capacity(raw.len() + 32);
    zlib.extend_from_slice(&[0x78, 0x01]);
    let mut offset = 0;
    while offset < raw.len() {
        let chunk_len = (raw.len() - offset).min(65_535);
        let last = offset + chunk_len == raw.len();
        zlib.push(if last { 0x01 } else { 0x00 });
        zlib.push((chunk_len & 0xFF) as u8);
        zlib.push(((chunk_len >> 8) & 0xFF) as u8);
        let inverted = !(chunk_len as u16);
        zlib.push((inverted & 0xFF) as u8);
        zlib.push(((inverted >> 8) & 0xFF) as u8);
        zlib.extend_from_slice(&raw[offset..offset + chunk_len]);
        offset += chunk_len;
    }
    zlib.extend_from_slice(&adler32(&raw).to_be_bytes());

    let mut png = Vec::with_capacity(zlib.len() + 64);
    png.extend_from_slice(&[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A]);
    let mut ihdr = Vec::with_capacity(13);
    ihdr.extend_from_slice(&width.to_be_bytes());
    ihdr.extend_from_slice(&height.to_be_bytes());
    ihdr.extend_from_slice(&[8, 6, 0, 0, 0]);
    write_png_chunk(&mut png, b"IHDR", &ihdr);
    write_png_chunk(&mut png, b"IDAT", &zlib);
    write_png_chunk(&mut png, b"IEND", &[]);
    Some(png)
}

#[cfg(any(windows, test))]
fn write_png_chunk(output: &mut Vec<u8>, kind: &[u8; 4], data: &[u8]) {
    output.extend_from_slice(&(data.len() as u32).to_be_bytes());
    let start = output.len();
    output.extend_from_slice(kind);
    output.extend_from_slice(data);
    let crc = crc32(&output[start..]);
    output.extend_from_slice(&crc.to_be_bytes());
}

#[cfg(any(windows, test))]
fn crc32(data: &[u8]) -> u32 {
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

#[cfg(any(windows, test))]
fn adler32(data: &[u8]) -> u32 {
    let mut first = 1u32;
    let mut second = 0u32;
    for byte in data {
        first = (first + u32::from(*byte)) % 65_521;
        second = (second + first) % 65_521;
    }
    (second << 16) | first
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

    /// 自实现 PNG 编码器输出合法签名、IHDR 尺寸、stored zlib 数据与尾块；
    /// 不依赖外部图像库就能验证 Windows 图标派生字节可被标准解码器读取。
    #[test]
    fn png_encoder_writes_valid_headers_and_stored_zlib() {
        let rgba = [
            255, 0, 0, 255, 0, 255, 0, 128, 0, 0, 255, 0, 255, 255, 255, 255,
        ];
        let png = encode_png_rgba(2, 2, &rgba).expect("编码成功");
        assert_eq!(&png[..8], &[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A]);
        assert_eq!(&png[12..16], b"IHDR");
        assert_eq!(u32::from_be_bytes([png[16], png[17], png[18], png[19]]), 2);
        assert_eq!(u32::from_be_bytes([png[20], png[21], png[22], png[23]]), 2);
        assert_eq!(&png[37..41], b"IDAT");
        let idat_len = u32::from_be_bytes([png[33], png[34], png[35], png[36]]) as usize;
        let zlib = &png[41..41 + idat_len];
        assert_eq!(&zlib[..2], &[0x78, 0x01]);
        assert_eq!(zlib[2] & 0x06, 0);
        let block_len = u16::from_le_bytes([zlib[3], zlib[4]]) as usize;
        assert_eq!(block_len, 18);
        let raw = &zlib[7..7 + block_len];
        assert_eq!(&raw[..5], &[0, 255, 0, 0, 255]);
        assert_eq!(&raw[9..14], &[0, 0, 0, 255, 0]);
        let adler_start = 7 + block_len;
        let stored_adler = u32::from_be_bytes([
            zlib[adler_start],
            zlib[adler_start + 1],
            zlib[adler_start + 2],
            zlib[adler_start + 3],
        ]);
        assert_eq!(stored_adler, adler32(raw));
        assert_eq!(&png[png.len() - 8..png.len() - 4], b"IEND");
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
        assert_eq!(
            &bytes[..8],
            &[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A]
        );
        let width = u32::from_be_bytes([bytes[16], bytes[17], bytes[18], bytes[19]]);
        let height = u32::from_be_bytes([bytes[20], bytes[21], bytes[22], bytes[23]]);
        assert!(width > 0 && height > 0 && width <= 512 && height <= 512);
        let second = load_icon_for(&app_id, &source, &cache_dir)
            .expect("缓存读取成功")
            .expect("图标仍在");
        assert!(second.from_cache());
    }
}
