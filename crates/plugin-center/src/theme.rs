// @author kongweiguang

//! 插件中心主题、字体与图标辅助：复用 P09 已验收的色板与内嵌图标资产。
//!
//! 独立窗口与启动器保持同一套石墨/暖白视觉，不引入组件库或外部图片请求；
//! 自定义线性图标只在 P09 图标集缺少对应语义时补充，未知名称统一回退到 info。

use gpui_kit::{AnyElement, Hsla, ImageSource, IntoElement, Styled, img, px, svg};
use runba_launcher_view::icons::{
    cached_icon_image, mono_svg as launcher_mono_svg, resolve_icon_name,
};
use runba_launcher_view::theme::{ThemeKind, ThemePalette};

pub use runba_launcher_view::theme::{display_font, mono_font, ui_font};

/// 插件中心亮暗主题包装；调用方显式传入系统解析结果，视图不直接读系统设置。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CenterTheme {
    pub kind: ThemeKind,
}

impl CenterTheme {
    /// 按亮/暗主题生成色板；字段访问通过 palette 保持唯一来源。
    pub fn new(kind: ThemeKind) -> Self {
        Self { kind }
    }

    /// 当前主题色板，直接复用启动器 800/680 已验收的颜色 token。
    pub fn palette(self) -> ThemePalette {
        ThemePalette::for_kind(self.kind)
    }

    /// 返回相反主题，供演示与验收切换双主题截图。
    pub fn toggled(self) -> Self {
        Self {
            kind: self.kind.toggled(),
        }
    }

    /// 当前是否暗色主题；局部覆盖层需要根据亮暗调整半透明底色。
    pub fn is_dark(self) -> bool {
        self.kind == ThemeKind::Dark
    }
}

impl Default for CenterTheme {
    /// 默认暗色，与原型首页和插件中心参考截图一致。
    fn default() -> Self {
        Self {
            kind: ThemeKind::Dark,
        }
    }
}

/// 插件中心需要的线性图标；优先复用 P09 图标集，缺项按 24px 网格补充。
pub fn center_icon_svg(name: &str) -> String {
    let custom = match name {
        "back" => r#"<path d="M19 12H5M11 6l-6 6 6 6"/>"#,
        "refresh" => r#"<path d="M20 11a8 8 0 1 0-1 5.5"/><path d="M20 4.5V11h-6.5"/>"#,
        "shield" => {
            r#"<path d="M12 3l7 2.8v5.4c0 4.3-2.9 7.6-7 9.3-4.1-1.7-7-5-7-9.3V5.8z"/><path d="M8.8 12l2.2 2.2 4.2-4.4"/>"#
        }
        "download" => {
            r#"<path d="M12 3v11M7.5 9.5L12 14l4.5-4.5"/><path d="M4.5 17.5v2.5h15v-2.5"/>"#
        }
        "grid" => {
            r#"<rect x="3.5" y="3.5" width="7" height="7" rx="1.6"/><rect x="13.5" y="3.5" width="7" height="7" rx="1.6"/><rect x="3.5" y="13.5" width="7" height="7" rx="1.6"/><rect x="13.5" y="13.5" width="7" height="7" rx="1.6"/>"#
        }
        "layers" => {
            r#"<path d="M12 3.5l8 4.2-8 4.2-8-4.2z"/><path d="M4 12l8 4.2 8-4.2M4 16.2l8 4.2 8-4.2"/>"#
        }
        "lock" => {
            r#"<rect x="5" y="10" width="14" height="10" rx="2.2"/><path d="M8 10V7.5a4 4 0 0 1 8 0V10"/><path d="M12 14v2.5"/>"#
        }
        "play" => r#"<path d="M7 4.8l11 7.2-11 7.2z"/>"#,
        "upload" => r#"<path d="M12 15V4M7.5 8.5L12 4l4.5 4.5"/><path d="M4.5 17.5v2.5h15v-2.5"/>"#,
        "package" => {
            r#"<path d="M12 3l8 4.2v9.6L12 21l-8-4.2V7.2z"/><path d="M4 7.2l8 4.3 8-4.3M12 11.5V21"/>"#
        }
        "check-circle" => r#"<circle cx="12" cy="12" r="9"/><path d="M7.8 12.2l2.8 2.8 5.6-5.8"/>"#,
        "alert" => r#"<circle cx="12" cy="12" r="9"/><path d="M12 7.5v5.5M12 16.2v.6"/>"#,
        "shield-off" => {
            r#"<path d="M12 3l7 2.8v5.4c0 4.3-2.9 7.6-7 9.3-4.1-1.7-7-5-7-9.3V5.8z"/><path d="M8.5 9.5l7 7"/>"#
        }
        "local" => {
            r#"<path d="M4 7.5A2.5 2.5 0 0 1 6.5 5h4L13 8h4.5A2.5 2.5 0 0 1 20 10.5v7A2.5 2.5 0 0 1 17.5 20h-11A2.5 2.5 0 0 1 4 17.5z"/><path d="M12 11v5M9.5 13.5L12 11l2.5 2.5"/>"#
        }
        _ => return launcher_mono_svg(name),
    };
    format!(
        r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="#ffffff" stroke-width="1.7" stroke-linecap="round" stroke-linejoin="round">{custom}</svg>"##
    )
}

/// 绘制单色线性图标；颜色由主题 token 传入，未知图标回退 info。
pub fn mono_icon(name: &str, size: f32, color: Hsla) -> AnyElement {
    let svg_data = center_icon_svg(name);
    svg()
        .data(svg_data.as_bytes())
        .w(px(size))
        .h(px(size))
        .flex_none()
        .text_color(color)
        .into_any_element()
}

/// 绘制插件彩色图标；复用 P09 内嵌 PNG 瓦片，未知插件回退中性图标而不是空白。
pub fn plugin_icon(icon_key: &str, size: f32) -> AnyElement {
    let resolved = resolve_icon_name(icon_key);
    let image = cached_icon_image(resolved);
    img(ImageSource::Image(image))
        .w(px(size))
        .h(px(size))
        .flex_none()
        .into_any_element()
}

/// 权限图标语义映射：剪贴板、文件、网络、存储或通用锁，辅助快速识别权限类型。
pub fn permission_icon(permission: &str) -> &'static str {
    if permission.contains("剪贴板") || permission.starts_with("clipboard") {
        "clipboard"
    } else if permission.contains("文件") || permission.starts_with("files") {
        "folder"
    } else if permission.contains("网络") || permission.starts_with("network") {
        "globe"
    } else if permission.contains("存储") || permission == "storage" || permission == "settings" {
        "layers"
    } else {
        "lock"
    }
}

/// 分类图标映射，始终与文字名称同时显示，避免只凭图标猜分类。
pub fn category_icon(category_id: &str) -> &'static str {
    match category_id {
        "developer-tools" => "braces",
        "productivity" => "sparkle",
        "security" => "shield",
        "utilities" => "grid",
        "local" => "local",
        _ => "grid",
    }
}
