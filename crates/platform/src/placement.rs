// @author kongweiguang

//! 屏幕定位与工作区约束的纯计算部分。
//!
//! Win32 只负责查询显示器、工作区和 DPI，所有几何决策放在这里以便在没有真实窗口
//! 的情况下验证多屏负坐标、缩放和窄屏夹紧；P09 可直接复用同一结果放置 GPUI 窗口。

use serde::{Deserialize, Serialize};

/// 物理像素矩形；坐标使用虚拟桌面坐标系，允许副屏位于负坐标区域。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct Rect {
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
}

impl Rect {
    /// 构造物理矩形；宽高保持调用方输入，由几何函数负责夹紧，避免查询阶段悄悄改值。
    pub const fn new(x: i32, y: i32, width: i32, height: i32) -> Self {
        Self {
            x,
            y,
            width,
            height,
        }
    }

    /// 判断点是否落在矩形内（含左上、不含右下），供显示器或点击区域测试使用。
    pub fn contains(&self, x: i32, y: i32) -> bool {
        x >= self.x
            && y >= self.y
            && x < self.x.saturating_add(self.width)
            && y < self.y.saturating_add(self.height)
    }
}

/// 一次显示放置的完整证据：实际窗口矩形、显示器矩形、工作区矩形和有效 DPI。
///
/// 同时携带显示器与工作区，使 P09 能在任务栏变化或窗口被移动后核对该窗口是否仍在
/// 原显示器范围内，而不必再次调用平台 API。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WindowPlacement {
    pub rect: Rect,
    pub work_area: Rect,
    pub monitor: Rect,
    pub dpi: u32,
}

/// 显示器查询结果；供 P09 在不立刻显示窗口时读取当前光标所在屏幕的工作区和 DPI。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DisplayInfo {
    pub monitor: Rect,
    pub work_area: Rect,
    pub dpi: u32,
}

impl DisplayInfo {
    /// 按给定逻辑窗口大小计算放置，复用统一的上缘和夹紧规则。
    pub fn placement(&self, logical_width: f64, logical_height: f64) -> WindowPlacement {
        compute_placement(
            self.monitor,
            self.work_area,
            self.dpi,
            logical_width,
            logical_height,
        )
    }
}

/// 界面设计基准：默认逻辑宽度 800，八列网格；高度留给 P09 内容自适应，这里先给
/// 一个能容纳首页两行和搜索两行的保守值，调用方可以传自己的逻辑高度。
pub const DEFAULT_LOGICAL_WIDTH: f64 = 800.0;
pub const DEFAULT_LOGICAL_HEIGHT: f64 = 560.0;

/// 把 DPI 归一为逻辑像素换算比例，与 GPUI 窗口适配器保持同一套 96 DPI 基准。
///
/// 低于 96 或 0 的异常返回值按 96 处理，避免尺寸被错误压到不可用范围；Windows
/// 实际返回的最小有效 DPI 也是 96，因此此归一不会影响正常多屏缩放。
pub fn dpi_scale(dpi: u32) -> f64 {
    let effective = if dpi == 0 { 96 } else { dpi.max(96) };
    f64::from(effective) / 96.0
}

/// 在工作区内按物理尺寸水平、垂直居中放置矩形。
///
/// 宽高先夹紧到工作区，避免小屏或高缩放下出现负尺寸或越界；坐标统一用 i64
/// 计算，兼容位于负坐标的副屏和任务栏造成的不对称工作区。
pub fn center_rect_in_work_area(work: Rect, width: i32, height: i32) -> Rect {
    let work_width = work.width.max(1);
    let work_height = work.height.max(1);
    let width = width.max(1).min(work_width);
    let height = height.max(1).min(work_height);
    let x = i64::from(work.x) + (i64::from(work_width) - i64::from(width)) / 2;
    let y = i64::from(work.y) + (i64::from(work_height) - i64::from(height)) / 2;
    Rect::new(
        x.clamp(i64::from(i32::MIN), i64::from(i32::MAX)) as i32,
        y.clamp(i64::from(i32::MIN), i64::from(i32::MAX)) as i32,
        width,
        height,
    )
}

/// 把窗口矩形夹紧到工作区内，尽量保持原有宽高和位置。
///
/// 当显示器被移除、分辨率改变或任务栏移动后，窗口可能完全落在工作区外；此时要
/// 优先保证整个窗口可见，再尽量贴近原位置，不能只把右下角截回屏幕。
pub fn clamp_rect_to_work_area(rect: Rect, work: Rect) -> Rect {
    let work_width = work.width.max(1);
    let work_height = work.height.max(1);
    let width = rect.width.max(1).min(work_width);
    let height = rect.height.max(1).min(work_height);
    let max_x = work.x.saturating_add(work_width - width);
    let max_y = work.y.saturating_add(work_height - height);
    let x = rect.x.clamp(work.x, max_x);
    let y = rect.y.clamp(work.y, max_y);
    Rect::new(x, y, width, height)
}

/// 按显示器工作区和 DPI 计算启动器窗口位置。
///
/// 宽高按调用方传入的逻辑尺寸乘缩放后夹紧到工作区，并在工作区内水平、垂直
/// 居中。调用方需要传入真实窗口尺寸而不是占位高度，否则垂直位置会随占位值
/// 偏移；最小/最大尺寸约束仍由调用方在传入前处理。
pub fn compute_placement(
    monitor: Rect,
    work_area: Rect,
    dpi: u32,
    logical_width: f64,
    logical_height: f64,
) -> WindowPlacement {
    let effective_dpi = if dpi == 0 { 96 } else { dpi.max(96) };
    let scale = dpi_scale(effective_dpi);
    let logical_width = if logical_width.is_finite() && logical_width > 0.0 {
        logical_width
    } else {
        DEFAULT_LOGICAL_WIDTH
    };
    let logical_height = if logical_height.is_finite() && logical_height > 0.0 {
        logical_height
    } else {
        DEFAULT_LOGICAL_HEIGHT
    };
    let work_width = work_area.width.max(1);
    let work_height = work_area.height.max(1);
    let scaled_width = (logical_width * scale).round() as i64;
    let scaled_height = (logical_height * scale).round() as i64;
    let width = scaled_width.clamp(1, i64::from(work_width)) as i32;
    let height = scaled_height.clamp(1, i64::from(work_height)) as i32;
    let rect = center_rect_in_work_area(work_area, width, height);
    WindowPlacement {
        rect,
        work_area,
        monitor,
        dpi: effective_dpi,
    }
}

/// 用真实可见矩形覆盖最近放置矩形，保留显示器、工作区和 DPI 上下文。
///
/// GPUI 适配器会按实际内容高度重新居中或拖动窗口，平台状态若继续报告占位高度
/// 的旧矩形，会与真实窗口坐标不一致；统一由本函数生成对外状态快照。
pub fn align_placement_to_visible_rect(
    placement: Option<WindowPlacement>,
    visible_rect: Option<Rect>,
) -> Option<WindowPlacement> {
    match (placement, visible_rect) {
        (Some(mut placement), Some(rect)) => {
            placement.rect = rect;
            Some(placement)
        }
        (placement, _) => placement,
    }
}

/// 屏幕布局变化后重新核对已显示窗口是否仍在工作区内。
///
/// 只把窗口夹回工作区，不强行重算居中位置，避免用户在正常屏幕上每次切屏都被移动；
/// 只有完全越界或尺寸超出当前工作区时才调整。
pub fn ensure_visible_on_work_area(
    rect: Rect,
    monitor: Rect,
    work_area: Rect,
    dpi: u32,
) -> WindowPlacement {
    WindowPlacement {
        rect: clamp_rect_to_work_area(rect, work_area),
        work_area,
        monitor,
        dpi: if dpi == 0 { 96 } else { dpi },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 100% 缩放主屏上窗口应按真实宽高在水平、垂直方向都居中。
    #[test]
    fn centers_on_primary_work_area() {
        let monitor = Rect::new(0, 0, 1920, 1080);
        let work = Rect::new(0, 0, 1920, 1040);
        let placement = compute_placement(monitor, work, 96, 800.0, 560.0);
        assert_eq!(placement.rect.width, 800);
        assert_eq!(placement.rect.height, 560);
        assert_eq!(placement.rect.x, 560);
        assert_eq!(placement.rect.y, 240);
        assert!(placement.rect.y + placement.rect.height <= work.y + work.height);
        assert_eq!(placement.dpi, 96);
    }

    /// 同一工作区传入不同真实内容高度时，垂直中心必须随实际高度变化而不是按占位值。
    #[test]
    fn vertical_center_tracks_actual_content_height() {
        let monitor = Rect::new(0, 0, 1920, 1080);
        let work = Rect::new(0, 0, 1920, 1040);
        let compact = compute_placement(monitor, work, 96, 800.0, 208.0);
        let expanded = compute_placement(monitor, work, 96, 800.0, 640.0);
        assert_eq!(compact.rect.y, 416);
        assert_eq!(expanded.rect.y, 200);
        assert_ne!(compact.rect.y, expanded.rect.y);
        assert_eq!(compact.rect.x, expanded.rect.x);
    }

    /// 150% 缩放副屏位于左侧负坐标时，尺寸按 DPI 放大并在工作区内双向居中。
    #[test]
    fn scales_and_centers_on_negative_secondary_monitor() {
        let monitor = Rect::new(-2560, -200, 2560, 1440);
        let work = Rect::new(-2560, -200, 2560, 1380);
        let placement = compute_placement(monitor, work, 144, 800.0, 560.0);
        assert_eq!(placement.rect.width, 1200);
        assert_eq!(placement.rect.height, 840);
        assert_eq!(placement.rect.x, -2560 + (2560 - 1200) / 2);
        assert_eq!(placement.rect.y, -200 + (1380 - 840) / 2);
        assert!(placement.rect.x >= work.x);
        assert!(placement.rect.x + placement.rect.width <= work.x + work.width);
        assert!(placement.rect.y >= work.y);
        assert!(placement.rect.y + placement.rect.height <= work.y + work.height);
    }

    /// 工作区小于逻辑窗口时不能溢出屏幕或出现负尺寸，坐标回到工作区原点。
    #[test]
    fn clamps_when_work_area_smaller_than_window() {
        let monitor = Rect::new(0, 0, 640, 480);
        let work = Rect::new(0, 0, 600, 440);
        let placement = compute_placement(monitor, work, 192, 800.0, 560.0);
        assert_eq!(placement.rect.width, 600);
        assert_eq!(placement.rect.height, 440);
        assert_eq!(placement.rect, Rect::new(0, 0, 600, 440));
    }

    /// 小于最小工作区、带负坐标偏移和异常 DPI 时也必须给出合法矩形。
    #[test]
    fn clamps_negative_work_area_and_normalizes_invalid_dpi() {
        let work = Rect::new(-900, -500, 500, 400);
        let placement = compute_placement(work, work, 0, 800.0, 560.0);
        assert_eq!(placement.dpi, 96);
        assert_eq!(placement.rect, Rect::new(-900, -500, 500, 400));
        let centered = center_rect_in_work_area(Rect::new(-100, 20, 101, 51), 80, 40);
        assert_eq!(centered, Rect::new(-100 + 10, 20 + 5, 80, 40));
    }

    /// 状态快照用真实可见矩形覆盖占位矩形，同时保留工作区和 DPI。
    #[test]
    fn align_placement_uses_visible_rect_without_losing_work_area() {
        let placement = compute_placement(
            Rect::new(0, 0, 1920, 1080),
            Rect::new(0, 0, 1920, 1040),
            96,
            800.0,
            560.0,
        );
        let visible = Rect::new(560, 416, 800, 208);
        let aligned =
            align_placement_to_visible_rect(Some(placement), Some(visible)).expect("应有放置结果");
        assert_eq!(aligned.rect, visible);
        assert_eq!(aligned.work_area, placement.work_area);
        assert_eq!(aligned.monitor, placement.monitor);
        assert_eq!(aligned.dpi, placement.dpi);
        assert!(align_placement_to_visible_rect(None, Some(visible)).is_none());
    }

    /// 窗口越界后应被完整拉回工作区，且保持原尺寸（在工作区能容纳时）。
    #[test]
    fn clamps_offscreen_window_back_into_work_area() {
        let work = Rect::new(-1280, 0, 1280, 984);
        let moved = clamp_rect_to_work_area(Rect::new(100, -50, 800, 600), work);
        assert_eq!(moved, Rect::new(-800, 0, 800, 600));
        let too_wide = clamp_rect_to_work_area(Rect::new(-2000, 0, 2000, 2000), work);
        assert_eq!(too_wide, Rect::new(-1280, 0, 1280, 984));
    }

    /// 显示器变化时只在越界时移动，正常范围内的窗口位置保持不动。
    #[test]
    fn ensure_visible_keeps_inside_rect_untouched() {
        let monitor = Rect::new(0, 0, 1920, 1080);
        let work = Rect::new(0, 0, 1920, 1040);
        let inside = Rect::new(560, 80, 800, 560);
        let placement = ensure_visible_on_work_area(inside, monitor, work, 96);
        assert_eq!(placement.rect, inside);
        let outside =
            ensure_visible_on_work_area(Rect::new(3000, 2000, 800, 560), monitor, work, 96);
        assert_eq!(outside.rect, Rect::new(1120, 480, 800, 560));
    }

    /// 坐标判断用于显示器归属与测试边界，右/下边界不算包含。
    #[test]
    fn rect_contains_uses_half_open_bounds() {
        let rect = Rect::new(-10, 20, 100, 50);
        assert!(rect.contains(-10, 20));
        assert!(rect.contains(89, 69));
        assert!(!rect.contains(90, 20));
        assert!(!rect.contains(-11, 20));
        assert!(!rect.contains(-10, 70));
    }
}
