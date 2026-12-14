// @author kongweiguang

//! 设置窗口的视觉主题与线性图标辅助。
//!
//! 颜色、字体与间距复用 P09/P16 已验收的石墨/暖白色板，不引入新组件库或外部
//! 资源；仅在 P09 线性图标集缺少语义时补充设置页专用图标，未知名称统一回退 info。

use gpui_kit::{AnyElement, Hsla, IntoElement, Styled, px, svg};
use runba_launcher_view::icons::mono_svg as launcher_mono_svg;
use runba_launcher_view::theme::{ThemeKind, ThemePalette};

use crate::model::ThemeSetting;

pub use runba_launcher_view::theme::{display_font, mono_font, ui_font};

/// 按设置值解析实际主题；跟随系统时只消费宿主传入的 `system_dark`，不直接读系统设置。
pub fn resolve_theme(setting: ThemeSetting, system_dark: bool) -> ThemeKind {
    match setting {
        ThemeSetting::System => {
            if system_dark {
                ThemeKind::Dark
            } else {
                ThemeKind::Light
            }
        }
        ThemeSetting::Light => ThemeKind::Light,
        ThemeSetting::Dark => ThemeKind::Dark,
    }
}

/// 返回指定主题的已验收色板，供页面统一取色。
pub fn palette_for(setting: ThemeSetting, system_dark: bool) -> ThemePalette {
    ThemePalette::for_kind(resolve_theme(setting, system_dark))
}

/// 设置页需要的线性图标；优先补充设置/命令/模板等语义，其余回退 P09 图标集。
pub fn settings_icon_svg(name: &str) -> String {
    let custom = match name {
        "settings" | "gear" => {
            r#"<circle cx="12" cy="12" r="3.1"/><path d="M12 2.8v2.6M12 18.6v2.6M2.8 12h2.6M18.6 12h2.6M5.5 5.5l1.9 1.9M16.6 16.6l1.9 1.9M18.5 5.5l-1.9 1.9M7.4 16.6l-1.9 1.9"/>"#
        }
        "sun" => {
            r#"<circle cx="12" cy="12" r="3.6"/><path d="M12 3v2.2M12 18.8V21M3 12h2.2M18.8 12H21M5.6 5.6l1.6 1.6M16.8 16.8l1.6 1.6M18.4 5.6l-1.6 1.6M7.2 16.8l-1.6 1.6"/>"#
        }
        "moon" => r#"<path d="M19.5 14.2A8.2 8.2 0 0 1 9.8 4.5a8.3 8.3 0 1 0 9.7 9.7z"/>"#,
        "sliders" => {
            r#"<path d="M4 7h10M18 7h2M4 17h2M10 17h10"/><circle cx="16" cy="7" r="2"/><circle cx="8" cy="17" r="2"/>"#
        }
        "command" => {
            r#"<path d="M9 6.5A2.5 2.5 0 1 0 6.5 9H9zM15 6.5A2.5 2.5 0 1 1 17.5 9H15zM9 17.5A2.5 2.5 0 1 1 6.5 15H9zM15 17.5A2.5 2.5 0 1 0 17.5 15H15z"/><rect x="9" y="9" width="6" height="6"/>"#
        }
        "plugin" | "package" => {
            r#"<path d="M12 3l8 4.2v9.6L12 21l-8-4.2V7.2z"/><path d="M4 7.2l8 4.3 8-4.3M12 11.5V21"/>"#
        }
        "app" | "grid" => {
            r#"<rect x="3.5" y="3.5" width="7" height="7" rx="1.6"/><rect x="13.5" y="3.5" width="7" height="7" rx="1.6"/><rect x="3.5" y="13.5" width="7" height="7" rx="1.6"/><rect x="13.5" y="13.5" width="7" height="7" rx="1.6"/>"#
        }
        "lock" => {
            r#"<rect x="5" y="10" width="14" height="10" rx="2.2"/><path d="M8 10V7.5a4 4 0 0 1 8 0V10"/><path d="M12 14v2.5"/>"#
        }
        "shield" => {
            r#"<path d="M12 3l7 2.8v5.4c0 4.3-2.9 7.6-7 9.3-4.1-1.7-7-5-7-9.3V5.8z"/><path d="M8.8 12l2.2 2.2 4.2-4.4"/>"#
        }
        "download" => {
            r#"<path d="M12 3v11M7.5 9.5L12 14l4.5-4.5"/><path d="M4.5 17.5v2.5h15v-2.5"/>"#
        }
        "upload" => r#"<path d="M12 15V4M7.5 8.5L12 4l4.5 4.5"/><path d="M4.5 17.5v2.5h15v-2.5"/>"#,
        "backup" | "retry" | "restore" => {
            r#"<path d="M4 12a8 8 0 1 1 3 6.2"/><path d="M4 19v-6h6"/><path d="M12 8v4.2l2.6 1.6"/>"#
        }
        "tag" | "alias" => {
            r#"<path d="M3.5 11.5V5A1.5 1.5 0 0 1 5 3.5h6.5l9 9-8 8z"/><circle cx="8" cy="8" r="1.3"/>"#
        }
        "terminal" => {
            r#"<path d="M4 6.5l5 5-5 5M11 17h9"/><rect x="2.5" y="3.5" width="19" height="17" rx="2.5"/>"#
        }
        "template" | "notes" => {
            r#"<rect x="5" y="3" width="14" height="18" rx="2.4"/><path d="M8.5 8h7M8.5 12h7M8.5 16h4"/>"#
        }
        "web" | "globe" => {
            r#"<circle cx="12" cy="12" r="9"/><path d="M3 12h18M12 3c-2.5 2.5-3.7 5.6-3.7 9S9.5 18.5 12 21c2.5-2.5 3.7-5.6 3.7-9S14.5 5.5 12 3z"/>"#
        }
        "folder" => {
            r#"<path d="M3 7.5A2.5 2.5 0 0 1 5.5 5h4L12 8h6.5A2.5 2.5 0 0 1 21 10.5v7A2.5 2.5 0 0 1 18.5 20h-13A2.5 2.5 0 0 1 3 17.5z"/>"#
        }
        "search" => r#"<circle cx="10.5" cy="10.5" r="6.2"/><path d="M15.2 15.2L20 20"/>"#,
        "keyboard" => {
            r#"<rect x="2.5" y="6" width="19" height="12" rx="2.5"/><path d="M6 10h1M9.5 10h1M13 10h1M16.5 10h1M6 14h6M14 14h4"/>"#
        }
        "plus" => r#"<path d="M12 5v14M5 12h14"/>"#,
        "trash" => r#"<path d="M4 7h16M9 7V5h6v2M6.5 7l1 12.5h9L18 7M10 11v5M14 11v5"/>"#,
        "close" => r#"<path d="M6 6l12 12M18 6L6 18"/>"#,
        "arrow-left" | "back" => r#"<path d="M19 12H5M11 6l-6 6 6 6"/>"#,
        "check" => r#"<path d="M5 12.5l4.5 4.5L19 7.5"/>"#,
        "warning" => r#"<path d="M12 3.5L22 20H2z"/><path d="M12 9v5M12 17v.5"/>"#,
        "alert" => r#"<circle cx="12" cy="12" r="9"/><path d="M12 7.5v5.5M12 16.2v.6"/>"#,
        "info" => r#"<circle cx="12" cy="12" r="9"/><path d="M12 11v6M12 7.5v.5"/>"#,
        "power" => r##"<path d="M12 3v8"/><path d="M7.5 6.5a8 8 0 1 0 9 0"/>"##,
        "history" => {
            r#"<path d="M4 12a8 8 0 1 1 2.3 5.6"/><path d="M4 19v-6h6"/><path d="M12 8v4.5l3 1.8"/>"#
        }
        _ => return launcher_mono_svg(name),
    };
    format!(
        r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="#ffffff" stroke-width="1.7" stroke-linecap="round" stroke-linejoin="round">{custom}</svg>"##
    )
}

/// 绘制单色线性图标；颜色由主题 token 传入，未知图标回退 info。
pub fn mono_icon(name: &str, size: f32, color: Hsla) -> AnyElement {
    let svg_data = settings_icon_svg(name);
    svg()
        .data(svg_data.as_bytes())
        .w(px(size))
        .h(px(size))
        .flex_none()
        .text_color(color)
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 主题解析只消费显式系统亮暗输入，设置值应覆盖系统值。
    #[test]
    fn resolves_theme_settings_without_touching_system() {
        assert_eq!(resolve_theme(ThemeSetting::System, true), ThemeKind::Dark);
        assert_eq!(resolve_theme(ThemeSetting::System, false), ThemeKind::Light);
        assert_eq!(resolve_theme(ThemeSetting::Light, true), ThemeKind::Light);
        assert_eq!(resolve_theme(ThemeSetting::Dark, false), ThemeKind::Dark);
    }

    /// 所有设置页自定义图标都必须生成合法 SVG，未知名称回退不能为空。
    #[test]
    fn custom_icons_render_svg_and_fallback() {
        for name in [
            "settings",
            "sun",
            "moon",
            "command",
            "plugin",
            "app",
            "web",
            "template",
            "unknown-icon",
        ] {
            assert!(settings_icon_svg(name).starts_with("<svg"));
        }
    }
}
