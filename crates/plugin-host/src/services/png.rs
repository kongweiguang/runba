// @author kongweiguang

//! 剪贴板 PNG 直接复制的有界校验：标准 Base64 解码、PNG 签名/块结构/CRC、
//! IHDR 颜色与位深合法性、体积/边长/像素上限。
//!
//! 设计原因：二维码等插件生成的新 PNG 没有宿主只读文件句柄，不能把 `files.save`
//! 的写句柄放宽为读；因此提供独立的受控字节直写通道，但仍必须拒绝坏数据与超大
//! 图片。这里不替代平台 ClipboardBackend 的最终图片解码（真实平台实现还会做完整
//! 像素解码与格式检查），只保证进入后端的字节是结构自洽、CRC 正确、尺寸受限的 PNG。

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use runba_contracts::ErrorCode;
use runba_nsh_runtime::{HostServiceError, HostServiceResult};

/// `clipboard.writePng` 解码后的 PNG 最大字节数；与 v1 base64 参数 8 MiB 字符上限
/// 对齐（6 MiB 原始字节），避免先分配超大缓冲再检查。
pub(super) const MAX_PNG_BYTES: usize = 6 * 1024 * 1024;
/// PNG 单边最大像素数；覆盖二维码 1024 px 与常见剪贴板图片，阻止超大空白图。
pub(super) const MAX_PNG_SIDE: u32 = 8_192;
/// PNG 总像素上限（约 4096×4096 以内）；与官方二维码识别限制保持同一量级。
pub(super) const MAX_PNG_PIXELS: u64 = 16_000_000;
/// v1 HostCall base64 参数最多 8 MiB 字符（含填充）。
const MAX_PNG_BASE64_CHARS: usize = 8 * 1024 * 1024;
/// PNG 文件固定签名。
const PNG_SIGNATURE: [u8; 8] = [0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a];

/// 解码并校验一次 `clipboard.writePng` 输入，返回可直接交给 ClipboardBackend 的字节。
pub(super) fn decode_png_base64(base64: &str) -> HostServiceResult<Vec<u8>> {
    if base64.is_empty() {
        return Err(invalid_png("PNG 数据不能为空"));
    }
    if base64.len() > MAX_PNG_BASE64_CHARS {
        return Err(HostServiceError::new(
            ErrorCode::ResourceLimit,
            "PNG Base64 超过 v1 上限",
        ));
    }
    let bytes = STANDARD
        .decode(base64)
        .map_err(|_| invalid_png("PNG 数据不是标准 Base64"))?;
    if bytes.len() > MAX_PNG_BYTES {
        return Err(HostServiceError::new(
            ErrorCode::ResourceLimit,
            format!("PNG 超过 {} MiB 体积上限", MAX_PNG_BYTES / 1024 / 1024),
        ));
    }
    validate_png_bytes(&bytes)?;
    Ok(bytes)
}

/// 校验 PNG 字节的签名、块顺序/长度/CRC、IHDR 语义与体积/像素限制。
fn validate_png_bytes(bytes: &[u8]) -> HostServiceResult<()> {
    if bytes.len() < PNG_SIGNATURE.len() || bytes[..PNG_SIGNATURE.len()] != PNG_SIGNATURE {
        return Err(invalid_png("数据不是合法 PNG"));
    }
    let mut offset = PNG_SIGNATURE.len();
    let mut saw_ihdr = false;
    let mut saw_plte = false;
    let mut saw_idat = false;
    let mut saw_iend = false;
    let mut color_type = 0_u8;
    let mut idat_bytes = 0_usize;
    while offset < bytes.len() {
        if bytes.len() - offset < 12 {
            return Err(invalid_png("PNG 块头不完整"));
        }
        let length = u32::from_be_bytes(
            bytes[offset..offset + 4]
                .try_into()
                .expect("PNG 块长度恰为 4 字节"),
        ) as usize;
        let Some(data_start) = offset.checked_add(8) else {
            return Err(invalid_png("PNG 块长度越界"));
        };
        let Some(data_end) = data_start.checked_add(length) else {
            return Err(invalid_png("PNG 块长度越界"));
        };
        let Some(chunk_end) = data_end.checked_add(4) else {
            return Err(invalid_png("PNG 块长度越界"));
        };
        if chunk_end > bytes.len() {
            return Err(invalid_png("PNG 块长度超出文件"));
        }
        let chunk_type = &bytes[offset + 4..offset + 8];
        if !chunk_type.iter().all(u8::is_ascii_alphabetic) {
            return Err(invalid_png("PNG 块类型非法"));
        }
        let data = &bytes[data_start..data_end];
        let expected_crc = read_be_u32(&bytes[data_end..chunk_end]);
        if png_crc32(&bytes[offset + 4..data_end]) != expected_crc {
            return Err(invalid_png("PNG 块 CRC 校验失败"));
        }
        match chunk_type {
            b"IHDR" => {
                if saw_ihdr || offset != PNG_SIGNATURE.len() || length != 13 {
                    return Err(invalid_png("PNG IHDR 位置、长度或重复非法"));
                }
                let width = read_be_u32(&data[..4]);
                let height = read_be_u32(&data[4..8]);
                let bit_depth = data[8];
                let parsed_color = data[9];
                let compression = data[10];
                let filter = data[11];
                let interlace = data[12];
                if width == 0 || height == 0 {
                    return Err(invalid_png("PNG 宽高必须大于 0"));
                }
                if width > MAX_PNG_SIDE || height > MAX_PNG_SIDE {
                    return Err(HostServiceError::new(
                        ErrorCode::ResourceLimit,
                        format!("PNG 边长超过 {MAX_PNG_SIDE} 像素上限"),
                    ));
                }
                let pixels = u64::from(width) * u64::from(height);
                if pixels > MAX_PNG_PIXELS {
                    return Err(HostServiceError::new(
                        ErrorCode::ResourceLimit,
                        format!("PNG 像素数量超过 {MAX_PNG_PIXELS} 上限"),
                    ));
                }
                if !valid_color_depth(parsed_color, bit_depth)
                    || compression != 0
                    || filter != 0
                    || interlace > 1
                {
                    return Err(invalid_png("PNG 颜色类型、位深或编码参数非法"));
                }
                color_type = parsed_color;
                saw_ihdr = true;
            }
            b"PLTE" => {
                if !saw_ihdr || saw_idat {
                    return Err(invalid_png("PNG 调色板位置非法"));
                }
                if data.is_empty() || data.len() > 768 || !data.len().is_multiple_of(3) {
                    return Err(invalid_png("PNG 调色板长度非法"));
                }
                saw_plte = true;
            }
            b"IDAT" => {
                if !saw_ihdr {
                    return Err(invalid_png("PNG 缺少 IHDR"));
                }
                if color_type == 3 && !saw_plte {
                    return Err(invalid_png("索引 PNG 缺少调色板"));
                }
                saw_idat = true;
                idat_bytes = idat_bytes.saturating_add(length);
            }
            b"IEND" => {
                if length != 0 {
                    return Err(invalid_png("PNG IEND 长度必须为 0"));
                }
                if !saw_idat || idat_bytes == 0 {
                    return Err(invalid_png("PNG 缺少图像数据"));
                }
                if chunk_end != bytes.len() {
                    return Err(invalid_png("PNG IEND 后存在多余数据"));
                }
                saw_iend = true;
                offset = chunk_end;
                break;
            }
            _ => {
                if !saw_ihdr {
                    return Err(invalid_png("PNG 首块必须是 IHDR"));
                }
                // PNG 规定未知关键块（首字母大写）必须拒绝；辅助块允许跳过。
                if chunk_type[0] & 0x20 == 0 {
                    return Err(invalid_png("PNG 包含未知关键块"));
                }
            }
        }
        offset = chunk_end;
    }
    if !saw_ihdr || !saw_idat || !saw_iend || offset != bytes.len() {
        return Err(invalid_png("PNG 缺少必要块或结构不完整"));
    }
    Ok(())
}

/// 判断颜色类型与位深组合是否符合 PNG 规范；避免伪造位深触发后续解码异常。
fn valid_color_depth(color_type: u8, bit_depth: u8) -> bool {
    match color_type {
        0 => matches!(bit_depth, 1 | 2 | 4 | 8 | 16),
        2 => matches!(bit_depth, 8 | 16),
        3 => matches!(bit_depth, 1 | 2 | 4 | 8),
        4 => matches!(bit_depth, 8 | 16),
        6 => matches!(bit_depth, 8 | 16),
        _ => false,
    }
}

/// 读取大端 32 位整数；调用方已保证切片长度至少 4。
fn read_be_u32(bytes: &[u8]) -> u32 {
    u32::from_be_bytes([bytes[0], bytes[1], bytes[2], bytes[3]])
}

/// 标准 PNG CRC-32（IEEE 多项式）；验证每个块可防止损坏数据进入剪贴板。
fn png_crc32(data: &[u8]) -> u32 {
    let mut crc = 0xffff_ffff_u32;
    for byte in data {
        crc ^= u32::from(*byte);
        for _ in 0..8 {
            crc = if crc & 1 != 0 {
                (crc >> 1) ^ 0xedb8_8320
            } else {
                crc >> 1
            };
        }
    }
    !crc
}

/// 构造稳定的 PNG 数据错误，不回显 Base64 或文件内容。
fn invalid_png(message: &str) -> HostServiceError {
    HostServiceError::new(ErrorCode::InvalidRequest, message)
}
