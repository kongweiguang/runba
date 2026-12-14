// @author kongweiguang

//! 剪贴板 DIB/PNG 原始数据的有界解析。
//!
//! Windows 剪贴板通常同时提供 CF_DIB/CF_BITMAP 与注册格式 `PNG`。这里优先把
//! `PNG` 原样交给安全层校验；对常见的 24/32 位未压缩 DIB 自行解析为 RGBA，避免
//! 为图片格式引入额外平台库。无法识别、尺寸超限或压缩格式直接返回 None，由调用
//! 方跳过本次采集，绝不截断破坏图像。

use crate::types::{CapturedContent, MonitorConfig};

/// 解析未压缩 DIB 为自顶向下 RGBA8；失败或超过限制时返回 None。
///
/// 仅支持 24/32 位的 BI_RGB、32 位 BI_BITFIELDS（及含 alpha 掩码的位域），
/// 因为这些格式覆盖 Windows 截图与常见图形应用；RLE/调色板图片不冒险解释。
pub(super) fn decode_dib(bytes: &[u8], config: &MonitorConfig) -> Option<CapturedContent> {
    if bytes.len() < 40 {
        return None;
    }
    let header_size = read_u32(bytes, 0)? as usize;
    if header_size < 40 || header_size > bytes.len() {
        return None;
    }
    let width = read_i32(bytes, 4)?;
    let raw_height = read_i32(bytes, 8)?;
    let planes = read_u16(bytes, 12)?;
    let bit_count = read_u16(bytes, 14)?;
    let compression = read_u32(bytes, 16)?;
    let clr_used = read_u32(bytes, 32)? as usize;
    if width <= 0 || raw_height == 0 || planes != 1 {
        return None;
    }
    let top_down = raw_height < 0;
    let height = raw_height.unsigned_abs();
    let width_u32 = u32::try_from(width).ok()?;
    if width_u32 > config.max_image_dimension || height > config.max_image_dimension {
        return None;
    }
    if !matches!(bit_count, 24 | 32) {
        return None;
    }
    if !matches!(compression, 0 | 3 | 6) {
        return None;
    }
    if compression != 0 && bit_count != 32 {
        return None;
    }

    let (red_mask, green_mask, blue_mask, alpha_mask) = match compression {
        0 => (
            0x00FF_0000,
            0x0000_FF00,
            0x0000_00FF,
            if bit_count == 32 { 0xFF00_0000 } else { 0 },
        ),
        3 => (
            read_u32(bytes, 40)?,
            read_u32(bytes, 44)?,
            read_u32(bytes, 48)?,
            0,
        ),
        6 => (
            read_u32(bytes, 40)?,
            read_u32(bytes, 44)?,
            read_u32(bytes, 48)?,
            read_u32(bytes, 52)?,
        ),
        _ => return None,
    };

    let mask_extra = match compression {
        3 => 12,
        6 => 16,
        _ => 0,
    };
    let palette_bytes = clr_used.checked_mul(4)?;
    let header_plus_masks = if compression == 0 || header_size >= 40 + mask_extra {
        header_size
    } else {
        header_size.checked_add(mask_extra)?
    };
    let pixel_offset = header_plus_masks.checked_add(palette_bytes)?;
    if pixel_offset > bytes.len() {
        return None;
    }

    let row_bytes = width_u32.checked_mul(u32::from(bit_count))?;
    let row_stride = usize::try_from(row_bytes.checked_add(31)? / 32 * 4).ok()?;
    let height_usize = usize::try_from(height).ok()?;
    let total_pixels = usize::try_from(width_u32).ok()?.checked_mul(height_usize)?;
    let rgba_bytes = total_pixels.checked_mul(4)?;
    if rgba_bytes > config.max_image_rgba_bytes {
        return None;
    }
    let data_bytes = row_stride.checked_mul(height_usize)?;
    let data_end = pixel_offset.checked_add(data_bytes)?;
    if data_end > bytes.len() {
        return None;
    }

    let mut pixels = vec![0u8; rgba_bytes];
    let mut has_alpha = false;
    for y in 0..height_usize {
        let source_row = if top_down { y } else { height_usize - 1 - y };
        let row_start = pixel_offset + source_row * row_stride;
        let target_start = y * width_u32 as usize * 4;
        for x in 0..width_u32 as usize {
            let pixel = &bytes[row_start + x * (bit_count as usize / 8)
                ..row_start + (x + 1) * (bit_count as usize / 8)];
            let (red, green, blue, alpha) = if bit_count == 24 {
                (pixel[2], pixel[1], pixel[0], 255u8)
            } else {
                let value = read_u32(pixel, 0)?;
                let red = masked_channel(value, red_mask);
                let green = masked_channel(value, green_mask);
                let blue = masked_channel(value, blue_mask);
                let alpha = if alpha_mask == 0 {
                    255
                } else {
                    masked_channel(value, alpha_mask)
                };
                if alpha != 0 {
                    has_alpha = true;
                }
                (red, green, blue, alpha)
            };
            let index = target_start + x * 4;
            pixels[index] = red;
            pixels[index + 1] = green;
            pixels[index + 2] = blue;
            pixels[index + 3] = alpha;
        }
    }
    if bit_count == 32 && alpha_mask != 0 && !has_alpha {
        // 许多剪贴板位图把 32 位像素的 alpha 全写 0，此时按完全不透明展示，
        // 否则历史面板和后续粘贴会得到全透明图片。
        for chunk in pixels.as_chunks_mut::<4>().0 {
            chunk[3] = 255;
        }
    }
    Some(CapturedContent::Rgba {
        width: width_u32,
        height,
        pixels,
    })
}

/// 按位域把像素通道缩放到 0..=255；掩码为 0 时返回 0，避免除零。
fn masked_channel(value: u32, mask: u32) -> u8 {
    if mask == 0 {
        return 0;
    }
    let shift = mask.trailing_zeros();
    let bits = mask.count_ones();
    let raw = (value & mask) >> shift;
    let max = if bits >= 32 {
        u32::MAX as u64
    } else {
        (1u64 << bits) - 1
    };
    ((u64::from(raw) * 255) / max) as u8
}

/// 有界读取小端 u16，越界返回 None 而不是 panic。
fn read_u16(bytes: &[u8], offset: usize) -> Option<u16> {
    let end = offset.checked_add(2)?;
    let slice = bytes.get(offset..end)?;
    Some(u16::from_le_bytes([slice[0], slice[1]]))
}

/// 有界读取小端 u32，DIB 头/掩码字段解析都经此避免越界访问。
fn read_u32(bytes: &[u8], offset: usize) -> Option<u32> {
    let end = offset.checked_add(4)?;
    let slice = bytes.get(offset..end)?;
    Some(u32::from_le_bytes([slice[0], slice[1], slice[2], slice[3]]))
}

/// 有界读取小端有符号 32 位坐标/高度字段。
fn read_i32(bytes: &[u8], offset: usize) -> Option<i32> {
    read_u32(bytes, offset).map(|value| value as i32)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 构造最小 40 字节 BITMAPINFOHEADER 测试 DIB。
    fn dib_header(width: i32, height: i32, bit_count: u16, pixel_bytes: &[u8]) -> Vec<u8> {
        let mut bytes = vec![0u8; 40];
        bytes[0..4].copy_from_slice(&40u32.to_le_bytes());
        bytes[4..8].copy_from_slice(&width.to_le_bytes());
        bytes[8..12].copy_from_slice(&height.to_le_bytes());
        bytes[12..14].copy_from_slice(&1u16.to_le_bytes());
        bytes[14..16].copy_from_slice(&bit_count.to_le_bytes());
        bytes[16..20].copy_from_slice(&0u32.to_le_bytes());
        bytes.extend_from_slice(pixel_bytes);
        bytes
    }

    /// 24 位 DIB 必须按行补齐并正确翻转自底向上像素，转为 RGBA。
    #[test]
    fn decodes_24_bit_bottom_up_with_row_padding() {
        let pixels = [
            0, 0, 255, 0, // 第一行像素：红 + 1 字节对齐填充
            0, 255, 0, 0, // 第二行像素：绿 + 1 字节对齐填充
        ];
        let bytes = dib_header(1, 2, 24, &pixels);
        let CapturedContent::Rgba {
            width,
            height,
            pixels,
        } = decode_dib(&bytes, &MonitorConfig::default()).expect("合法 24 位 DIB")
        else {
            panic!("应返回 RGBA");
        };
        assert_eq!((width, height), (1, 2));
        assert_eq!(pixels, vec![0, 255, 0, 255, 255, 0, 0, 255]);
    }

    /// 32 位 DIB 的自顶向下负高度、透明通道全零回退与尺寸上限都要正确处理。
    #[test]
    fn decodes_32_bit_top_down_and_enforces_limits() {
        let mut pixels = Vec::new();
        for (blue, green, red) in [(0u8, 0u8, 255u8), (255, 0, 0)] {
            pixels.extend_from_slice(&[blue, green, red, 0]);
        }
        let bytes = dib_header(2, -1, 32, &pixels);
        let CapturedContent::Rgba {
            width,
            height,
            pixels,
        } = decode_dib(&bytes, &MonitorConfig::default()).expect("合法 32 位 DIB")
        else {
            panic!("应返回 RGBA");
        };
        assert_eq!((width, height), (2, 1));
        assert_eq!(
            pixels,
            vec![255, 0, 0, 255, 0, 0, 255, 255],
            "alpha 全零时必须补为不透明"
        );

        let tiny_limits = MonitorConfig {
            max_image_dimension: 1,
            ..MonitorConfig::default()
        };
        assert!(decode_dib(&bytes, &tiny_limits).is_none());
        assert!(decode_dib(&bytes[..20], &MonitorConfig::default()).is_none());
    }
}
