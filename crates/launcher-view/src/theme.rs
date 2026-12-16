// @author kongweiguang

//! 主题色板与布局度量，数值取自已验收的 P02 原型 `design/assets/styles.css`。
//!
//! 视图层只读取这里的 token 与常量，不在绘制代码里散落颜色或尺寸；
//! 这样双主题和 800→680 宽度收缩能按同一套度量复核，并可与原型截图逐项比对。

use gpui_kit::{Font, FontFallbacks, FontWeight, Hsla, rgb, rgba};
use serde::{Deserialize, Serialize};

/// 亮暗主题；系统主题可在宿主侧解析后显式传入，视图不直接读系统设置。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ThemeKind {
    Dark,
    Light,
}

impl ThemeKind {
    /// 返回相反主题，供演示/测试切换双主题。
    pub fn toggled(self) -> Self {
        match self {
            Self::Dark => Self::Light,
            Self::Light => Self::Dark,
        }
    }
}

/// 启动器界面语言；由设置解析后显式传入，控制器不直接读取系统区域设置。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum LanguageKind {
    #[default]
    ZhCn,
    EnUs,
}

/// 原型与设计文档约定的主窗口逻辑宽度；缩窄到 680 时网格降为六列。
pub const DEFAULT_WINDOW_WIDTH: f32 = 800.0;
/// 原型约定的紧凑窗口宽度，对应六列。
pub const COMPACT_WINDOW_WIDTH: f32 = 680.0;
/// 内容区高度上限：窗口总高不超过 640 时只滚动内容区，保持顶部输入区固定。
pub const MAX_WINDOW_HEIGHT: f32 = 640.0;
/// 窗口最小逻辑高度，避免空态或错误态把窗口压到不可操作。
pub const MIN_WINDOW_HEIGHT: f32 = 200.0;

/// 窗口圆角：与 DWM 标准 8 逻辑像素对齐，150% 缩放下约 12 物理像素。
pub const RADIUS_WINDOW: f32 = crate::layout::WINDOW_RADIUS;
/// 单元格圆角，较旧版 12px 收紧，选中态仍是完整圆角底色。
pub const RADIUS_TILE: f32 = 10.0;
/// 顶部输入区高度；由 66 收紧到 60，输入框与品牌按钮中心保持既有命中位置。
pub const TOPBAR_HEIGHT: f32 = crate::layout::TOPBAR_HEIGHT;
/// 内容区与顶栏共享的左右内距；输入文字、分组标题与网格首格左沿统一从此处起笔。
/// 取 16px 兼顾参考图约 12–13px 的紧凑留白与 8/6 列下整数单元格宽度（96/108px）。
pub const CONTENT_PAD_X: f32 = 16.0;
/// 内容区底部内距；去掉说明小字后保留适当的底部呼吸空间。
pub const CONTENT_PAD_BOTTOM: f32 = 16.0;
/// 分组头占位；去掉冗余副标题后由 32 收紧到 24。
pub const GROUP_HEAD_HEIGHT: f32 = 24.0;
/// 分组之间间距；略收紧但保留可识别的分组呼吸。
pub const GROUP_GAP: f32 = 14.0;
/// 用户要求的图标可见尺寸约 36–40px，取 38px；图片含 4px 外阴影留白共 46px。
pub const ICON_VISIBLE: f32 = 38.0;
/// 图标图片逻辑边长（可见 38px 加四周各 4px 柔光阴影）。
pub const ICON_BOX: f32 = 46.0;
/// 网格单元格高度：5px 上内距 + 46px 图标 + 32px 两行标题 + 5px 下内距。
pub const CELL_HEIGHT: f32 = 88.0;
/// 即时结果行高（原型 `.instant { min-height: 58px }`）。
pub const INSTANT_ROW_HEIGHT: f32 = 58.0;
/// 上下文标签行总高：标签 30px + 底部 8px 留白。
pub const CHIPS_HEIGHT: f32 = 38.0;
/// 启动失败提示卡片高度（两行文字 + 内距）。
pub const NOTICE_HEIGHT: f32 = 62.0;
/// 启动失败提示卡片与后续内容间距。
pub const NOTICE_GAP: f32 = 12.0;
/// 首次启动说明行高度：低干扰界面不再绘制长说明条，仅保留控制器字段兼容。
pub const FIRST_NOTE_HEIGHT: f32 = 0.0;
/// 空态高度：插画、简洁标题与主次操作按钮，不再附带说明段与 Esc 提示小字。
pub const EMPTY_STATE_HEIGHT: f32 = 204.0;

/// 解析后的双主题颜色集合；字段名与原型 CSS 变量一一对应，便于回查。
#[derive(Clone, Copy, Debug)]
pub struct ThemePalette {
    pub kind: ThemeKind,
    pub win_top: Hsla,
    pub win_bottom: Hsla,
    /// 玻璃启用时的半透明顶部底色；仅叠加在系统模糊层上，不改变前景 alpha。
    pub glass_top: Hsla,
    /// 玻璃启用时的半透明底部底色。
    pub glass_bottom: Hsla,
    /// 玻璃启用时的窗口细描边，使用不透明混合色避免透明边缘产生亮边。
    pub glass_border: Hsla,
    /// 系统禁用透明或模糊不可用时的实色圆角细描边。
    pub solid_border: Hsla,
    pub border: Hsla,
    pub border_strong: Hsla,
    pub text: Hsla,
    pub text2: Hsla,
    pub muted: Hsla,
    pub faint: Hsla,
    pub placeholder: Hsla,
    pub line: Hsla,
    pub line_strong: Hsla,
    pub sel: Hsla,
    pub sel_border: Hsla,
    pub hover: Hsla,
    pub card: Hsla,
    pub card_strong: Hsla,
    pub accent: Hsla,
    pub accent_hover: Hsla,
    pub accent_soft: Hsla,
    pub accent_line: Hsla,
    pub match_color: Hsla,
    pub danger: Hsla,
    pub danger_soft: Hsla,
    pub danger_border: Hsla,
    pub warning: Hsla,
    pub success: Hsla,
    pub popover: Hsla,
    pub scroll: Hsla,
    pub brand_top: Hsla,
    pub brand_mid: Hsla,
    pub brand_bottom: Hsla,
    pub brand_border: Hsla,
    pub brand_shadow: Hsla,
    pub white: Hsla,
    pub kbd_bg: Hsla,
    pub toast_bg: Hsla,
}

impl ThemePalette {
    /// 按主题返回完整色板；暗色与亮色数值直接来自 P02 已验收样式表。
    pub fn for_kind(kind: ThemeKind) -> Self {
        match kind {
            ThemeKind::Dark => Self::dark(),
            ThemeKind::Light => Self::light(),
        }
    }

    /// 石墨深色：窗口 #18191E→#121317，选中底为 11% 白，暖橙命中色 #FFB067。
    /// 品牌按钮采用与新应用图标一致的深石墨渐变，细亮边和中性阴影保证在暗色表面可辨。
    fn dark() -> Self {
        Self {
            kind: ThemeKind::Dark,
            win_top: rgb(0x18191E).into(),
            win_bottom: rgb(0x121317).into(),
            glass_top: rgba(0x1C1D22C0).into(),
            glass_bottom: rgba(0x15161BC8).into(),
            glass_border: rgb(0x3B3D46).into(),
            solid_border: rgb(0x33353C).into(),
            border: rgba(0xFFFFFF13).into(),
            border_strong: rgba(0xFFFFFF1F).into(),
            text: rgb(0xF3F4F7).into(),
            text2: rgb(0xD7D9DF).into(),
            muted: rgb(0x9DA1AB).into(),
            faint: rgb(0x828691).into(),
            placeholder: rgb(0x878B96).into(),
            line: rgba(0xFFFFFF13).into(),
            line_strong: rgba(0xFFFFFF1F).into(),
            sel: rgba(0xFFFFFF22).into(),
            sel_border: rgba(0xFFFFFF1C).into(),
            hover: rgba(0xFFFFFF0F).into(),
            card: rgba(0xFFFFFF0A).into(),
            card_strong: rgba(0xFFFFFF0F).into(),
            accent: rgb(0x6E7DFF).into(),
            accent_hover: rgb(0x7F8CFF).into(),
            accent_soft: rgba(0x6E7DFF29).into(),
            accent_line: rgba(0x6E7DFF57).into(),
            match_color: rgb(0xFFB067).into(),
            danger: rgb(0xFF8585).into(),
            danger_soft: rgba(0xFF6F6F1A).into(),
            danger_border: rgba(0xFF787833).into(),
            warning: rgb(0xFFC46B).into(),
            success: rgb(0x64D6A4).into(),
            popover: rgb(0x1C1D23).into(),
            scroll: rgba(0xFFFFFF2E).into(),
            brand_top: rgb(0x3C4043).into(),
            brand_mid: rgb(0x2D3037).into(),
            brand_bottom: rgb(0x1F2427).into(),
            brand_border: rgba(0xFFFFFF38).into(),
            brand_shadow: rgba(0x00000099).into(),
            white: rgb(0xFFFFFF).into(),
            kbd_bg: rgba(0xFFFFFF0A).into(),
            toast_bg: rgb(0x1C1D23).into(),
        }
    }

    /// 暖白浅色：窗口 #FFFFFF→#F7F8FA，选中底为 9% 墨色，命中色 #B4570A 保证对比度。
    /// 品牌按钮沿用同一深石墨渐变，以浅色细边框和中性投影在亮底上保持清晰轮廓。
    fn light() -> Self {
        Self {
            kind: ThemeKind::Light,
            win_top: rgb(0xFFFFFF).into(),
            win_bottom: rgb(0xF6F7F9).into(),
            glass_top: rgba(0xFFFFFFC0).into(),
            glass_bottom: rgba(0xF3F5F9CA).into(),
            glass_border: rgb(0xD0D3DA).into(),
            solid_border: rgb(0xD4D7DE).into(),
            border: rgba(0x11152116).into(),
            border_strong: rgba(0x11152124).into(),
            text: rgb(0x1B1D23).into(),
            text2: rgb(0x3C4049).into(),
            muted: rgb(0x666B77).into(),
            faint: rgb(0x848995).into(),
            placeholder: rgb(0x858A95).into(),
            line: rgba(0x11152116).into(),
            line_strong: rgba(0x11152124).into(),
            sel: rgba(0x151A281F).into(),
            sel_border: rgba(0x151A2818).into(),
            hover: rgba(0x151A280F).into(),
            card: rgba(0x151A2809).into(),
            card_strong: rgba(0x151A280E).into(),
            accent: rgb(0x526DFF).into(),
            accent_hover: rgb(0x445EE8).into(),
            accent_soft: rgba(0x526DFF1A).into(),
            accent_line: rgba(0x526DFF40).into(),
            match_color: rgb(0xB4570A).into(),
            danger: rgb(0xC64141).into(),
            danger_soft: rgba(0xC6414112).into(),
            danger_border: rgba(0xC6414130).into(),
            warning: rgb(0x9A6410).into(),
            success: rgb(0x167A54).into(),
            popover: rgb(0xFFFFFF).into(),
            scroll: rgba(0x1115212E).into(),
            brand_top: rgb(0x3C4043).into(),
            brand_mid: rgb(0x2D3037).into(),
            brand_bottom: rgb(0x1F2427).into(),
            brand_border: rgba(0xFFFFFF4D).into(),
            brand_shadow: rgba(0x00000059).into(),
            white: rgb(0xFFFFFF).into(),
            kbd_bg: rgba(0x151A2809).into(),
            toast_bg: rgb(0xFFFFFF).into(),
        }
    }
}

/// 启动器根视图的最终底色与描边：玻璃模式使用半透明渐变，实色降级使用原不透明色板。
///
/// 描边始终取不透明度 100% 的混合色，避免在透明/半透明边缘叠出亮边；返回值的
/// 前景颜色不在此处调整，文字与图标继续使用完整 alpha 的 token。
pub struct LauncherSurface {
    pub top: Hsla,
    pub bottom: Hsla,
    pub border: Hsla,
}

impl ThemePalette {
    /// 按当前表面模式选择根视图背景与细描边。
    pub fn launcher_surface(&self, glass: bool) -> LauncherSurface {
        if glass {
            LauncherSurface {
                top: self.glass_top,
                bottom: self.glass_bottom,
                border: self.glass_border,
            }
        } else {
            LauncherSurface {
                top: self.win_top,
                bottom: self.win_bottom,
                border: self.solid_border,
            }
        }
    }
}

/// 界面字体族与回退链，与原型 `--font-ui` 一致。
///
/// GPUI 需要一个主族名加显式回退数组，中文才会落到微软雅黑 UI；
/// 权重由调用方按原型数值（450–610）传入，保持字号层级一致。
pub fn ui_font(weight: f32) -> Font {
    Font {
        family: "Segoe UI Variable Text".into(),
        fallbacks: Some(FontFallbacks::from_fonts(vec![
            "Microsoft YaHei UI".to_owned(),
            "Segoe UI".to_owned(),
            "Microsoft YaHei".to_owned(),
        ])),
        weight: FontWeight(weight),
        ..Default::default()
    }
}

/// 顶部大字号输入用的展示字体族，对应原型 `--font-display`。
pub fn display_font(weight: f32) -> Font {
    Font {
        family: "Segoe UI Variable Display".into(),
        fallbacks: Some(FontFallbacks::from_fonts(vec![
            "Segoe UI Variable Text".to_owned(),
            "Microsoft YaHei UI".to_owned(),
            "Segoe UI".to_owned(),
        ])),
        weight: FontWeight(weight),
        ..Default::default()
    }
}

/// 等宽字体族，用于即时结果、快捷键与诊断元信息，对应原型 `--font-mono`。
pub fn mono_font(weight: f32) -> Font {
    Font {
        family: "Cascadia Mono".into(),
        fallbacks: Some(FontFallbacks::from_fonts(vec![
            "Cascadia Code".to_owned(),
            "Consolas".to_owned(),
            "Microsoft YaHei UI".to_owned(),
        ])),
        weight: FontWeight(weight),
        ..Default::default()
    }
}

/// 按原型断点计算列数：≥760 八列，≥620 六列，≥500 五列，其余四列。
///
/// 默认 800 宽为八列，缩窄到 680 自动落到六列；列数同时决定首页“最近使用两行、
/// 已固定一行”的截断数量，因此必须由同一函数供布局、分组和方向键导航复用。
pub fn columns_for_width(width: f32) -> usize {
    if width >= 760.0 {
        8
    } else if width >= 620.0 {
        6
    } else if width >= 500.0 {
        5
    } else {
        4
    }
}

/// 按列数给出“最近使用/搜索结果”收起时的两行容量。
pub fn two_line_capacity(columns: usize) -> usize {
    columns.saturating_mul(2)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 列数断点必须与原型 updateColumns 一致，保证 800→八列、680→六列。
    #[test]
    fn columns_follow_accepted_breakpoints() {
        assert_eq!(columns_for_width(800.0), 8);
        assert_eq!(columns_for_width(760.0), 8);
        assert_eq!(columns_for_width(759.0), 6);
        assert_eq!(columns_for_width(680.0), 6);
        assert_eq!(columns_for_width(620.0), 6);
        assert_eq!(columns_for_width(619.0), 5);
        assert_eq!(columns_for_width(500.0), 5);
        assert_eq!(columns_for_width(499.0), 4);
        assert_eq!(columns_for_width(360.0), 4);
    }

    /// 双主题的窗口底色、强调色和命中色必须不同，避免复制粘贴时两套色板混同。
    #[test]
    fn themes_have_distinct_palettes() {
        let dark = ThemePalette::for_kind(ThemeKind::Dark);
        let light = ThemePalette::for_kind(ThemeKind::Light);
        assert_ne!(dark.text, light.text);
        assert_ne!(dark.match_color, light.match_color);
        assert_ne!(dark.danger, light.danger);
        assert_eq!(dark.accent, rgb(0x6E7DFF).into());
        assert_eq!(light.accent, rgb(0x526DFF).into());
        assert_eq!(ThemeKind::Dark.toggled(), ThemeKind::Light);
    }

    /// 玻璃底色必须半透明且前景保持不透明，实色降级与描边必须完全不透明。
    #[test]
    fn glass_surface_is_translucent_with_opaque_foreground_and_border() {
        for kind in [ThemeKind::Dark, ThemeKind::Light] {
            let palette = ThemePalette::for_kind(kind);
            let glass = palette.launcher_surface(true);
            let solid = palette.launcher_surface(false);
            assert!(glass.top.a < 1.0 && glass.bottom.a < 1.0);
            assert_eq!(glass.border.a, 1.0);
            assert_eq!(solid.top.a, 1.0);
            assert_eq!(solid.bottom.a, 1.0);
            assert_eq!(solid.border.a, 1.0);
            assert_eq!(palette.text.a, 1.0);
            assert_eq!(palette.text2.a, 1.0);
        }
    }
}
