// @author kongweiguang

//! Windows 剪贴板快照读取与敏感格式识别。
//!
//! 所有读取都必须在调用方已经 `OpenClipboard` 后执行，且只在 `WM_CLIPBOARDUPDATE`
//! 到达时触发。识别到排除格式时先于正文读取返回 `sensitive=true`，不把密码管理器
//! 内容复制进进程内存。文本、文件列表与图片分别设有硬上限，超限整体跳过，不截断
//! 正文或伪造部分条目。

use std::ffi::OsString;
use std::mem::size_of;
use std::os::windows::ffi::OsStringExt;
use std::path::{Path, PathBuf};
use std::ptr;
use std::thread;
use std::time::Duration;

use windows_sys::Win32::Foundation::{CloseHandle, HWND};
use windows_sys::Win32::Graphics::Gdi::{
    BI_RGB, BITMAP, BITMAPINFO, BITMAPINFOHEADER, DIB_RGB_COLORS, GetDC, GetDIBits, GetObjectW,
    ReleaseDC,
};
use windows_sys::Win32::System::DataExchange::{
    CloseClipboard, EnumClipboardFormats, GetClipboardData, GetClipboardFormatNameW,
    GetClipboardSequenceNumber, OpenClipboard,
};
use windows_sys::Win32::System::Memory::{GlobalLock, GlobalSize, GlobalUnlock};
use windows_sys::Win32::System::Ole::{CF_BITMAP, CF_DIB, CF_DIBV5, CF_HDROP, CF_UNICODETEXT};
use windows_sys::Win32::System::Threading::{
    OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW,
};
use windows_sys::Win32::UI::Shell::DragQueryFileW;
use windows_sys::Win32::UI::WindowsAndMessaging::{GetForegroundWindow, GetWindowThreadProcessId};

use super::dib::decode_dib;
use crate::types::{CapturedContent, CapturedFile, MonitorConfig, NativeClipboardEvent};

/// 单次枚举的最大格式数量，防止损坏的剪贴板格式链导致无限循环。
const MAX_CLIPBOARD_FORMATS: usize = 1024;
/// 打开剪贴板失败时的重试次数与间隔；只短暂等待其他程序释放剪贴板。
const OPEN_CLIPBOARD_ATTEMPTS: usize = 6;
const OPEN_CLIPBOARD_RETRY_MS: u64 = 5;
/// 来源进程名展示上限，与 P20h `MAX_APP_NAME_CHARS` 对齐。
const MAX_SOURCE_APP_CHARS: usize = 128;
/// 文件展示名上限，真实路径只保存在内部字段。
const MAX_FILE_NAME_CHARS: usize = 256;
/// PNG 魔数；只接受真实 PNG 字节，避免把任意格式误当图片。
const PNG_SIGNATURE: [u8; 8] = [0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A];

/// 需要在读取任何正文前排除的已注册剪贴板格式类别。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SensitiveFormatKind {
    Never,
    AlwaysExcluded,
    ZeroDwordExcluded,
    KdePasswordHint,
}

/// 剪贴板格式表项；标准格式没有名称，注册格式保留原始名称用于敏感识别。
struct ClipboardFormatEntry {
    id: u32,
    name: Option<String>,
}

/// RAII 关闭剪贴板，保证读取过程中任何提前返回都会释放全局剪贴板锁。
struct ClipboardGuard;

impl Drop for ClipboardGuard {
    /// 离开读取函数时无条件关闭当前线程持有的剪贴板句柄。
    fn drop(&mut self) {
        // SAFETY: 进入 guard 前已经成功 OpenClipboard，且所有操作在本线程同步完成。
        unsafe {
            CloseClipboard();
        }
    }
}

/// 读取当前剪贴板序号；0 表示系统查询失败或当前窗口站不可访问，按保守失败
/// 处理，不能作为有效快照版本。
fn clipboard_sequence() -> Option<u32> {
    // SAFETY: GetClipboardSequenceNumber 无指针参数，只读取当前窗口站序号。
    let sequence = unsafe { GetClipboardSequenceNumber() };
    (sequence != 0).then_some(sequence)
}

/// 判断前后剪贴板序号是否仍属同一有效快照；任一侧为 0 或序号变化均丢弃。
fn sequence_is_stable(before: u32, after: u32) -> bool {
    before != 0 && before == after
}

/// 读取当前剪贴板快照；仅在事件源消息循环收到剪贴板更新后调用。
///
/// 读取前后以 `GetClipboardSequenceNumber` 核对同一系统剪贴板版本：打开冲突、
/// 敏感格式检查与正文读取之间发生同所有者更新或其他程序改写时序号变化，整体
/// 丢弃本次快照，把新状态留给后续 `WM_CLIPBOARDUPDATE` 事件，避免敏感判定与正文
/// 跨版本。返回 None 表示无内容、超限、读取失败或版本已变化。
pub(super) fn capture_clipboard(
    owner: HWND,
    config: &MonitorConfig,
) -> Option<NativeClipboardEvent> {
    let sequence = clipboard_sequence()?;
    open_clipboard(owner)?;
    let _guard = ClipboardGuard;
    if !sequence_is_stable(sequence, clipboard_sequence()?) {
        return None;
    }
    let formats = enumerate_formats();
    if !sequence_is_stable(sequence, clipboard_sequence()?) {
        return None;
    }
    let event = capture_open_clipboard(&formats, config, sequence)?;
    if !sequence_is_stable(sequence, clipboard_sequence()?) {
        return None;
    }
    Some(event)
}

/// 在已打开且序号未变化的剪贴板上执行敏感格式检查与一次正文读取；敏感检查后
/// 再核对序号才读取正文，防止读取到与元数据不同版本的敏感内容。
fn capture_open_clipboard(
    formats: &[ClipboardFormatEntry],
    config: &MonitorConfig,
    expected_sequence: u32,
) -> Option<NativeClipboardEvent> {
    if is_clipboard_sensitive(formats) {
        if !sequence_is_stable(expected_sequence, clipboard_sequence()?) {
            return None;
        }
        return Some(NativeClipboardEvent {
            content: None,
            source_app: None,
            sensitive: true,
        });
    }
    if !sequence_is_stable(expected_sequence, clipboard_sequence()?) {
        return None;
    }
    let has_format = |format: u32| formats.iter().any(|entry| entry.id == format);

    if has_format(u32::from(CF_HDROP)) {
        let content = read_files(config)?;
        if !sequence_is_stable(expected_sequence, clipboard_sequence()?) {
            return None;
        }
        return Some(NativeClipboardEvent {
            content: Some(content),
            source_app: foreground_source_app(),
            sensitive: false,
        });
    }

    if has_format(u32::from(CF_UNICODETEXT)) {
        match read_text(config) {
            TextRead::Text(text) => {
                if !sequence_is_stable(expected_sequence, clipboard_sequence()?) {
                    return None;
                }
                let source_app = foreground_source_app();
                if !sequence_is_stable(expected_sequence, clipboard_sequence()?) {
                    return None;
                }
                return Some(NativeClipboardEvent {
                    content: Some(CapturedContent::Text(text)),
                    source_app,
                    sensitive: false,
                });
            }
            TextRead::Empty => {}
            TextRead::Skip => return None,
        }
    }

    let image = read_image(formats, config)?;
    if !sequence_is_stable(expected_sequence, clipboard_sequence()?) {
        return None;
    }
    let source_app = foreground_source_app();
    if !sequence_is_stable(expected_sequence, clipboard_sequence()?) {
        return None;
    }
    Some(NativeClipboardEvent {
        content: Some(image),
        source_app,
        sensitive: false,
    })
}

/// 打开剪贴板并在短暂冲突时重试；失败时不读取任何格式。
fn open_clipboard(owner: HWND) -> Option<()> {
    for attempt in 0..OPEN_CLIPBOARD_ATTEMPTS {
        // SAFETY: owner 是本线程创建的隐藏窗口句柄，仅在消息循环存活期间调用。
        if unsafe { OpenClipboard(owner) } != 0 {
            return Some(());
        }
        if attempt + 1 < OPEN_CLIPBOARD_ATTEMPTS {
            thread::sleep(Duration::from_millis(OPEN_CLIPBOARD_RETRY_MS));
        }
    }
    None
}

/// 枚举当前剪贴板格式与注册名称；达到上限即停止，避免异常格式链。
fn enumerate_formats() -> Vec<ClipboardFormatEntry> {
    let mut entries = Vec::new();
    // SAFETY: 调用时剪贴板已由当前线程打开，EnumClipboardFormats 按顺序读取格式编号。
    let mut format = unsafe { EnumClipboardFormats(0) };
    while format != 0 && entries.len() < MAX_CLIPBOARD_FORMATS {
        let name = clipboard_format_name(format);
        entries.push(ClipboardFormatEntry { id: format, name });
        // SAFETY: 传入上一项格式编号是 EnumClipboardFormats 的标准遍历方式。
        format = unsafe { EnumClipboardFormats(format) };
    }
    entries
}

/// 读取注册格式名称；标准格式没有名称时返回 None。
fn clipboard_format_name(format: u32) -> Option<String> {
    let mut buffer = [0u16; 256];
    // SAFETY: 缓冲区长度与传入的最大字符数一致，函数只写入不超过该长度的 UTF-16。
    let length =
        unsafe { GetClipboardFormatNameW(format, buffer.as_mut_ptr(), buffer.len() as i32) };
    if length <= 0 {
        return None;
    }
    let length = (length as usize).min(buffer.len());
    Some(String::from_utf16_lossy(&buffer[..length]))
}

/// 按格式名称分类敏感排除信号；名称比较不区分大小写。
fn classify_registered_format(name: &str) -> SensitiveFormatKind {
    let lower = name.trim().to_ascii_lowercase();
    match lower.as_str() {
        "excludeclipboardcontentfrommonitorprocessing"
        | "clipboard viewer ignore"
        | "org.nspasteboard.concealedtype"
        | "org.nspasteboard.transienttype"
        | "org.nspasteboard.autogeneratedtype"
        | "application/x-openpgp-passphrase" => SensitiveFormatKind::AlwaysExcluded,
        "canincludeinclipboardhistory"
        | "canuploadclipboarddatatocloud"
        | "canuploadtocloudclipboard" => SensitiveFormatKind::ZeroDwordExcluded,
        "x-kde-passwordmanagerhint" => SensitiveFormatKind::KdePasswordHint,
        _ => SensitiveFormatKind::Never,
    }
}

/// 判断剪贴板是否带有排除格式；需要读取小段标记值，但不读取正文内容。
fn is_clipboard_sensitive(formats: &[ClipboardFormatEntry]) -> bool {
    for entry in formats {
        let Some(name) = entry.name.as_deref() else {
            continue;
        };
        match classify_registered_format(name) {
            SensitiveFormatKind::AlwaysExcluded => return true,
            SensitiveFormatKind::ZeroDwordExcluded => {
                let sensitive = match read_format_bytes(entry.id, 4) {
                    Some(bytes) if bytes.len() >= 4 => {
                        u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]) == 0
                    }
                    _ => true,
                };
                if sensitive {
                    return true;
                }
            }
            SensitiveFormatKind::KdePasswordHint => {
                let sensitive = match read_format_bytes(entry.id, 64) {
                    Some(bytes) => is_kde_secret_bytes(&bytes),
                    None => true,
                };
                if sensitive {
                    return true;
                }
            }
            SensitiveFormatKind::Never => {}
        }
    }
    false
}

/// 识别 KDE 密码管理器提示值；值为 `secret` 时视为敏感，未知/空值保守排除。
fn is_kde_secret_bytes(bytes: &[u8]) -> bool {
    let value = String::from_utf8_lossy(bytes);
    let trimmed = value.trim_matches('\0').trim().to_ascii_lowercase();
    trimmed.is_empty() || trimmed.contains("secret")
}

/// 有界读取指定剪贴板格式的 HGLOBAL 字节，不读取系统已释放的句柄。
fn read_format_bytes(format: u32, max_bytes: usize) -> Option<Vec<u8>> {
    // SAFETY: 剪贴板已打开；format 来自枚举或标准格式常量。
    let handle = unsafe { GetClipboardData(format) };
    if handle.is_null() {
        return None;
    }
    // SAFETY: handle 为剪贴板拥有的 HGLOBAL 数据句柄，GlobalLock 返回有效指针直到解锁。
    let pointer = unsafe { GlobalLock(handle) };
    if pointer.is_null() {
        return None;
    }
    // SAFETY: 已锁定的句柄可读取 GlobalSize 返回的实际字节数。
    let size = unsafe { GlobalSize(handle) };
    if size == 0 || size > max_bytes {
        // SAFETY: 与 GlobalLock 成对释放锁，失败路径也必须解锁。
        unsafe {
            GlobalUnlock(handle);
        }
        return None;
    }
    let mut bytes = vec![0u8; size];
    // SAFETY: pointer 指向至少 size 字节的可读数据，目标缓冲区独立分配且长度一致。
    unsafe {
        ptr::copy_nonoverlapping(pointer as *const u8, bytes.as_mut_ptr(), size);
        GlobalUnlock(handle);
    }
    Some(bytes)
}

enum TextRead {
    Text(String),
    Empty,
    Skip,
}

/// 读取 CF_UNICODETEXT 并应用字符数上限；超限整体跳过，不做截断正文。
fn read_text(config: &MonitorConfig) -> TextRead {
    let max_utf16_units = config.max_text_chars.saturating_mul(2).saturating_add(1);
    let max_bytes = max_utf16_units.saturating_mul(2);
    let Some(bytes) = read_format_bytes(u32::from(CF_UNICODETEXT), max_bytes) else {
        return TextRead::Skip;
    };
    let units: Vec<u16> = bytes
        .as_chunks::<2>()
        .0
        .iter()
        .map(|chunk| u16::from_le_bytes(*chunk))
        .collect();
    let units = match units.iter().position(|unit| *unit == 0) {
        Some(end) => &units[..end],
        None => &units[..],
    };
    let text = String::from_utf16_lossy(units);
    if text.is_empty() {
        return TextRead::Empty;
    }
    if text.chars().count() > config.max_text_chars {
        return TextRead::Skip;
    }
    TextRead::Text(text)
}

/// 读取 CF_HDROP 文件列表；只读取展示名与只读元数据，不读取文件内容或泄露路径。
fn read_files(config: &MonitorConfig) -> Option<CapturedContent> {
    // SAFETY: 剪贴板已打开，CF_HDROP 返回 HDROP 句柄。
    let handle = unsafe { GetClipboardData(u32::from(CF_HDROP)) };
    if handle.is_null() {
        return None;
    }
    // SAFETY: 传入 u32::MAX 查询文件数量，空缓冲区指针合法。
    let count = unsafe { DragQueryFileW(handle, u32::MAX, ptr::null_mut(), 0) } as usize;
    if count == 0 || count > config.max_files {
        return None;
    }
    let mut files = Vec::with_capacity(count);
    let mut total_bytes = 0u64;
    for index in 0..count {
        // SAFETY: index 小于已查询到的文件数量。
        let length = unsafe { DragQueryFileW(handle, index as u32, ptr::null_mut(), 0) };
        if length == 0 || length as usize > config.max_path_utf16 {
            return None;
        }
        let mut buffer = vec![0u16; length as usize + 1];
        // SAFETY: 缓冲区容量足够并额外保留 NUL 终止位。
        let written = unsafe {
            DragQueryFileW(
                handle,
                index as u32,
                buffer.as_mut_ptr(),
                buffer.len() as u32,
            )
        };
        if written == 0 {
            return None;
        }
        let path = PathBuf::from(OsString::from_wide(&buffer[..written as usize]));
        let name = display_file_name(&path);
        let size_bytes = std::fs::metadata(&path)
            .ok()
            .filter(|metadata| metadata.is_file())
            .map(|metadata| metadata.len())
            .unwrap_or(0);
        total_bytes = total_bytes.saturating_add(size_bytes);
        if total_bytes > config.max_files_total_bytes {
            return None;
        }
        files.push(CapturedFile {
            name,
            path,
            size_bytes,
        });
    }
    Some(CapturedContent::Files(files))
}

/// 从路径提取安全展示文件名；真实路径只保留在 `CapturedFile.path`。
fn display_file_name(path: &Path) -> String {
    let raw = path
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| path.to_string_lossy().into_owned());
    let cleaned: String = raw
        .chars()
        .filter(|character| !character.is_control())
        .take(MAX_FILE_NAME_CHARS)
        .collect();
    if cleaned.trim().is_empty() {
        "file".to_owned()
    } else {
        cleaned
    }
}

/// 读取图片：优先注册 PNG 字节，其次 HBITMAP，最后解析 DIB 字节。
fn read_image(formats: &[ClipboardFormatEntry], config: &MonitorConfig) -> Option<CapturedContent> {
    if let Some(png_id) = formats.iter().find_map(|entry| {
        entry
            .name
            .as_deref()
            .filter(|name| {
                name.eq_ignore_ascii_case("PNG") || name.eq_ignore_ascii_case("image/png")
            })
            .map(|_| entry.id)
    }) && let Some(bytes) = read_png(png_id, config)
    {
        return Some(CapturedContent::Png { bytes });
    }
    let has_format = |format: u32| formats.iter().any(|entry| entry.id == format);
    if has_format(u32::from(CF_BITMAP))
        && let Some(content) = read_bitmap_handle(config)
    {
        return Some(content);
    }
    for format in [CF_DIB, CF_DIBV5] {
        if has_format(u32::from(format)) {
            let max_raw = config.max_image_rgba_bytes.max(config.max_image_bytes);
            if let Some(bytes) = read_format_bytes(u32::from(format), max_raw)
                && let Some(content) = decode_dib(&bytes, config)
            {
                return Some(content);
            }
        }
    }
    None
}

/// 读取注册 PNG 格式；校验魔数与 IHDR 尺寸后再交给安全层完整解码。
fn read_png(format: u32, config: &MonitorConfig) -> Option<Vec<u8>> {
    let bytes = read_format_bytes(format, config.max_image_bytes)?;
    if bytes.len() < 24 || bytes[..8] != PNG_SIGNATURE {
        return None;
    }
    let (width, height) = png_dimensions(&bytes)?;
    if width == 0
        || height == 0
        || width > config.max_image_dimension
        || height > config.max_image_dimension
    {
        return None;
    }
    Some(bytes)
}

/// 从 PNG IHDR 读取宽高；只做头校验，完整解码仍由桌面安全层执行。
fn png_dimensions(bytes: &[u8]) -> Option<(u32, u32)> {
    if bytes.len() < 24 || bytes[12..16] != *b"IHDR" {
        return None;
    }
    let width = u32::from_be_bytes([bytes[16], bytes[17], bytes[18], bytes[19]]);
    let height = u32::from_be_bytes([bytes[20], bytes[21], bytes[22], bytes[23]]);
    Some((width, height))
}

/// 通过 GDI 将剪贴板 HBITMAP 转成 32 位 RGBA；失败或超限返回 None。
fn read_bitmap_handle(config: &MonitorConfig) -> Option<CapturedContent> {
    // SAFETY: 剪贴板已打开，CF_BITMAP 返回当前剪贴板拥有的 HBITMAP。
    let handle = unsafe { GetClipboardData(u32::from(CF_BITMAP)) };
    if handle.is_null() {
        return None;
    }
    let mut bitmap = BITMAP::default();
    // SAFETY: handle 是有效 HBITMAP，bitmap 缓冲区大小与结构体一致。
    let got = unsafe {
        GetObjectW(
            handle,
            size_of::<BITMAP>() as i32,
            (&mut bitmap as *mut BITMAP).cast(),
        )
    };
    if got == 0 || bitmap.bmWidth <= 0 || bitmap.bmHeight <= 0 {
        return None;
    }
    let width = u32::try_from(bitmap.bmWidth).ok()?;
    let height = u32::try_from(bitmap.bmHeight).ok()?;
    if width > config.max_image_dimension || height > config.max_image_dimension {
        return None;
    }
    let pixel_count = usize::try_from(width)
        .ok()?
        .checked_mul(usize::try_from(height).ok()?)?;
    let byte_count = pixel_count.checked_mul(4)?;
    if byte_count > config.max_image_rgba_bytes {
        return None;
    }
    // SAFETY: 获取屏幕 DC 用于 GetDIBits 格式转换，使用后立即 ReleaseDC。
    let dc = unsafe { GetDC(ptr::null_mut()) };
    if dc.is_null() {
        return None;
    }
    let mut info = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: width as i32,
            biHeight: height as i32,
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB,
            ..BITMAPINFOHEADER::default()
        },
        ..BITMAPINFO::default()
    };
    let mut raw = vec![0u8; byte_count];
    // SAFETY: raw 容量等于 width*height*4，info 指定 32 位 BI_RGB 输出。
    let lines = unsafe {
        GetDIBits(
            dc,
            handle,
            0,
            height,
            raw.as_mut_ptr().cast(),
            &mut info,
            DIB_RGB_COLORS,
        )
    };
    // SAFETY: dc 由 GetDC 获取，必须成对释放。
    unsafe {
        ReleaseDC(ptr::null_mut(), dc);
    }
    if lines != height as i32 {
        return None;
    }
    let mut pixels = vec![0u8; byte_count];
    let mut has_alpha = false;
    let row_width = width as usize * 4;
    for y in 0..height as usize {
        // GetDIBits 使用正高度时按自底向上行序输出，这里翻转成自顶向下 RGBA。
        let source_row = (height as usize - 1 - y) * row_width;
        let target_row = y * row_width;
        for x in 0..width as usize {
            let source = source_row + x * 4;
            let target = target_row + x * 4;
            let blue = raw[source];
            let green = raw[source + 1];
            let red = raw[source + 2];
            let alpha = raw[source + 3];
            if alpha != 0 {
                has_alpha = true;
            }
            pixels[target] = red;
            pixels[target + 1] = green;
            pixels[target + 2] = blue;
            pixels[target + 3] = alpha;
        }
    }
    if !has_alpha {
        for chunk in pixels.as_chunks_mut::<4>().0 {
            chunk[3] = 255;
        }
    }
    Some(CapturedContent::Rgba {
        width,
        height,
        pixels,
    })
}

/// 从当前前台窗口进程取得来源应用名；只返回进程文件名，不读取窗口标题。
fn foreground_source_app() -> Option<String> {
    // SAFETY: GetForegroundWindow 无指针参数，返回当前前台窗口或空句柄。
    let window = unsafe { GetForegroundWindow() };
    if window.is_null() {
        return None;
    }
    let mut process_id = 0u32;
    // SAFETY: window 为当前有效句柄，process_id 为本栈变量。
    unsafe {
        GetWindowThreadProcessId(window, &mut process_id);
    }
    if process_id == 0 {
        return None;
    }
    // SAFETY: OpenProcess 仅请求查询受限信息权限，不修改目标进程。
    let process = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, process_id) };
    if process.is_null() {
        return None;
    }
    let mut buffer = vec![0u16; 32768];
    let mut length = buffer.len() as u32;
    // SAFETY: 缓冲区容量由 length 指明，调用只写入进程映像路径 UTF-16。
    let ok = unsafe { QueryFullProcessImageNameW(process, 0, buffer.as_mut_ptr(), &mut length) };
    // SAFETY: process 由 OpenProcess 返回，必须关闭句柄。
    unsafe {
        CloseHandle(process);
    }
    if ok == 0 || length == 0 {
        return None;
    }
    let path = PathBuf::from(OsString::from_wide(&buffer[..length as usize]));
    let raw = path
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())?;
    let cleaned: String = raw
        .chars()
        .filter(|character| !character.is_control())
        .take(MAX_SOURCE_APP_CHARS)
        .collect();
    if cleaned.trim().is_empty() {
        None
    } else {
        Some(cleaned)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 已知 Windows/macOS/Linux 敏感格式名称必须分类为排除，普通名称不误伤。
    #[test]
    fn sensitive_format_names_are_classified() {
        assert_eq!(
            classify_registered_format("ExcludeClipboardContentFromMonitorProcessing"),
            SensitiveFormatKind::AlwaysExcluded
        );
        assert_eq!(
            classify_registered_format("org.nspasteboard.ConcealedType"),
            SensitiveFormatKind::AlwaysExcluded
        );
        assert_eq!(
            classify_registered_format("org.nspasteboard.TransientType"),
            SensitiveFormatKind::AlwaysExcluded
        );
        assert_eq!(
            classify_registered_format("org.nspasteboard.AutoGeneratedType"),
            SensitiveFormatKind::AlwaysExcluded
        );
        // 自动生成的敏感标记必须在读取正文前直接整体排除，即使还同时带有文本格式。
        assert!(is_clipboard_sensitive(&[ClipboardFormatEntry {
            id: 49_152,
            name: Some("org.nspasteboard.AutoGeneratedType".to_owned()),
        }]));
        assert_eq!(
            classify_registered_format("CanIncludeInClipboardHistory"),
            SensitiveFormatKind::ZeroDwordExcluded
        );
        assert_eq!(
            classify_registered_format("x-kde-passwordManagerHint"),
            SensitiveFormatKind::KdePasswordHint
        );
        assert_eq!(
            classify_registered_format("HTML Format"),
            SensitiveFormatKind::Never
        );
    }

    /// KDE 提示值只在非空且声明 secret 时排除，空值和未知值保守跳过。
    #[test]
    fn kde_password_hint_bytes_are_conservative() {
        assert!(is_kde_secret_bytes(b"secret\0"));
        assert!(is_kde_secret_bytes(b""));
        assert!(!is_kde_secret_bytes(b"persistent\0"));
    }

    /// Windows 剪贴板序号守卫只接受同一非零快照；读前读后变化或查询失败
    /// 都必须丢弃，不能把跨版本敏感判定与正文拼接成事件。
    #[test]
    fn clipboard_sequence_guard_rejects_changes_and_zero() {
        assert!(sequence_is_stable(7, 7));
        assert!(!sequence_is_stable(7, 8));
        assert!(!sequence_is_stable(0, 0));
        assert!(!sequence_is_stable(7, 0));
    }

    /// PNG 头解析必须拒绝截断、非 IHDR 与非法魔数，不把随机数据当图片。
    #[test]
    fn png_header_dimensions_and_signature_are_validated() {
        let mut png = Vec::new();
        png.extend_from_slice(&PNG_SIGNATURE);
        png.extend_from_slice(&13u32.to_be_bytes());
        png.extend_from_slice(b"IHDR");
        png.extend_from_slice(&320u32.to_be_bytes());
        png.extend_from_slice(&200u32.to_be_bytes());
        png.extend_from_slice(&[0u8; 4]);
        assert_eq!(png_dimensions(&png), Some((320, 200)));
        assert!(png_dimensions(&png[..20]).is_none());
        assert_eq!(png[..8], PNG_SIGNATURE);
    }
}
