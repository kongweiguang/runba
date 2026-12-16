// @author kongweiguang

//! 启动器窗口外壳、顶栏控件与拖动判定的共享度量。
//!
//! 这里集中放置玻璃窗口外观与交互命中的几何参数，避免圆角、顶栏内距、输入区
//! 空白判定和拖动阈值散落在绘制代码中。控制器仍通过 `theme` 的兼容别名读取
//! 布局常量，因此这里调整外壳度量时不会复制出第二套布局规则。

use crate::theme::CONTENT_PAD_X;

/// 窗口逻辑圆角：Windows 11 标准圆角约 8 逻辑像素，在 150% 缩放下为 12 物理像素。
///
/// 根元素裁切与 DWM 窗口圆角必须使用同一值；之前 16 逻辑像素会与系统圆角错位，
/// 在圆角外侧留下方形透明缺口和描边碎片。
pub const WINDOW_RADIUS: f32 = 8.0;
/// 统一外边界细描边宽度（逻辑像素），使用不透明混合色避免半透明描边在透明边缘泛白。
pub const WINDOW_BORDER_WIDTH: f32 = 1.0;
/// 空白区域按住后进入拖动的位移阈值（逻辑像素），低于阈值仍按点击处理。
pub const WINDOW_DRAG_THRESHOLD: f32 = 3.0;

/// 顶栏高度；较旧版 66 逻辑像素收紧 6px，使输入区与分组标题更接近参考图。
pub const TOPBAR_HEIGHT: f32 = 60.0;
/// 顶栏顶部内距；输入区高 44，底部留 8，品牌按钮通过额外上边距保持原点击中心。
pub const TOPBAR_PAD_TOP: f32 = 8.0;
/// 顶栏右侧内距，品牌按钮保持 16px 外边距以兼容既有验收坐标。
pub const TOPBAR_PAD_RIGHT: f32 = 16.0;
/// 输入区与品牌按钮之间的间距。
pub const TOPBAR_GAP: f32 = 12.0;
/// 输入区行高。
pub const INPUT_HEIGHT: f32 = 44.0;
/// 品牌按钮直径与上边距：顶栏 60 内位于 y=16..54，中心仍为 35。
pub const BRAND_SIZE: f32 = 38.0;
/// 品牌按钮距顶栏内容顶部的额外偏移，使高度收紧后中心保持 y=35。
pub const BRAND_TOP_EXTRA: f32 = 8.0;
/// 清除按钮相对输入区的尺寸与位置，与验收点击点保持一致。
pub const CLEAR_BUTTON_SIZE: f32 = 24.0;
pub const CLEAR_BUTTON_TOP: f32 = 10.0;
pub const CLEAR_BUTTON_RIGHT: f32 = 2.0;
/// 输入正文末端到可拖动空白区的安全余量，避免选中文字时误触窗口拖动。
pub const QUERY_BLANK_MARGIN: f32 = 8.0;
/// 输入画布为正文滚动与清除按钮预留的尾部宽度，与绘制代码保持一致。
pub const QUERY_TRAILING_INSET: f32 = 34.0;

/// 分组标题行的上下留白；标题区域高度由 `theme::GROUP_HEAD_HEIGHT` 统一约束。
pub const GROUP_HEAD_PAD_Y: f32 = 0.0;
/// 网格单元顶部、底部内距，使 46px 图标与两行标题在 88px 单元内均匀分布。
pub const CELL_PAD_TOP: f32 = 5.0;
pub const CELL_PAD_BOTTOM: f32 = 5.0;
/// 网格单元左右内距，配合选中态圆角底色保留呼吸空间。
pub const CELL_PAD_X: f32 = 4.0;

/// 计算顶栏中输入区可用宽度。
///
/// 输入区、品牌按钮与两侧内距共同决定宽度；共享函数让点击命中和绘制布局使用
/// 同一个几何来源，避免收窄顶栏后空白拖动区与输入文本区错位。
pub fn topbar_input_width(total_width: f32) -> f32 {
    (total_width - CONTENT_PAD_X - TOPBAR_PAD_RIGHT - TOPBAR_GAP - BRAND_SIZE).max(0.0)
}

/// 判断输入栏内某次按下是否落在可拖动窗口的空白区域。
///
/// 查询为空时整个输入栏视为空白；有查询时只允许正文右侧的空白区域，且避开
/// 清除按钮占位与输入框边界。点击正文时返回 false，保留文本定位与选择行为。
pub fn is_blank_input_drag(
    query_empty: bool,
    click_x: f32,
    input_left_x: f32,
    input_right_x: f32,
    text_width: f32,
    has_clear: bool,
) -> bool {
    if click_x < input_left_x || click_x >= input_right_x {
        return false;
    }
    if query_empty {
        return true;
    }
    let clear_reserve = if has_clear {
        CLEAR_BUTTON_SIZE + CLEAR_BUTTON_RIGHT + QUERY_BLANK_MARGIN
    } else {
        0.0
    };
    let blank_left = input_left_x + text_width.max(0.0) + QUERY_BLANK_MARGIN;
    let blank_right = input_right_x - clear_reserve;
    blank_left < blank_right && click_x > blank_left && click_x < blank_right
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 1.5 倍缩放下圆角应约为 12 物理像素，描边保持 1 逻辑像素。
    #[test]
    fn window_radius_matches_reference_scale() {
        assert_eq!(WINDOW_RADIUS, 8.0);
        assert!((WINDOW_RADIUS * 1.5 - 12.0).abs() < f32::EPSILON);
        assert_eq!(WINDOW_BORDER_WIDTH, 1.0);
    }

    /// 标题、网格间距收紧后仍保持可读的顶栏与单元高度。
    #[test]
    fn compact_spacing_preserves_control_centers() {
        assert_eq!(TOPBAR_HEIGHT, 60.0);
        assert_eq!(TOPBAR_PAD_TOP + BRAND_TOP_EXTRA, 16.0);
        let brand_center = TOPBAR_PAD_TOP + BRAND_TOP_EXTRA + BRAND_SIZE / 2.0;
        assert_eq!(brand_center, 35.0);
        assert_eq!(topbar_input_width(800.0), 718.0);
        assert_eq!(topbar_input_width(680.0), 598.0);
    }

    /// 空白查询允许整栏拖动；有正文时只放开正文右侧空白并避开清除按钮。
    #[test]
    fn blank_input_drag_excludes_text_and_clear_button() {
        assert!(is_blank_input_drag(true, 40.0, 16.0, 734.0, 0.0, false));
        assert!(!is_blank_input_drag(false, 36.0, 16.0, 734.0, 60.0, true));
        assert!(!is_blank_input_drag(false, 75.0, 16.0, 734.0, 60.0, true));
        assert!(is_blank_input_drag(false, 200.0, 16.0, 734.0, 60.0, true));
        assert!(!is_blank_input_drag(false, 710.0, 16.0, 734.0, 60.0, true));
    }
}
