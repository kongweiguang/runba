// @author kongweiguang

//! 独立设置窗口：原生可调整大小/最小化的普通窗口，支持后台不激活打开。
//!
//! 与插件中心一样使用 `WindowKind::Normal` 和原生标题栏；验收/截图通过
//! `show=true, focus=false` 在私有桌面打开而不抢当前桌面焦点。

use gpui_kit::{
    AsyncApp, Bounds, Entity, Pixels, WindowBackgroundAppearance, WindowBounds, WindowHandle,
    WindowKind, WindowOptions, px, size,
};

use crate::view::SettingsView;

/// 构造设置窗口标准选项：原生标题栏、可移动、可缩放、可最小化与最小尺寸约束。
pub fn settings_window_options(
    bounds: Bounds<Pixels>,
    show: bool,
    focus: bool,
    resizable: bool,
) -> WindowOptions {
    WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(bounds)),
        titlebar: Some(gpui_kit::TitlebarOptions {
            title: Some("Runba 设置".into()),
            appears_transparent: false,
            ..Default::default()
        }),
        focus,
        show,
        kind: WindowKind::Normal,
        window_background: WindowBackgroundAppearance::Opaque,
        app_id: Some("runba-settings".to_owned()),
        is_movable: true,
        is_resizable: resizable,
        is_minimizable: true,
        window_min_size: Some(size(px(900.0), px(620.0))),
        ..Default::default()
    }
}

/// 打开真实 GPUI 设置窗口并附着焦点/激活订阅；返回窗口句柄供宿主管理与验收。
pub async fn open_settings_window(
    cx: &mut AsyncApp,
    view: Entity<SettingsView>,
    bounds: Bounds<Pixels>,
    show: bool,
    focus: bool,
    resizable: bool,
) -> Result<WindowHandle<SettingsView>, String> {
    let options = settings_window_options(bounds, show, focus, resizable);
    let opening = cx.update(|app| {
        app.open_window(options, move |window, cx| {
            view.update(cx, |view, cx| view.attach_window(window, cx));
            view
        })
    });
    opening
        .await
        .map_err(|error| format!("打开设置窗口失败：{error}"))
}
