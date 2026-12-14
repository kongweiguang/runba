// @author kongweiguang

//! 独立插件中心窗口：原生可调整大小/最小化的普通窗口，支持后台不激活打开。
//!
//! 与启动器浮层不同，插件中心是独立可缩放工作窗口，因此使用 `WindowKind::Normal`
//! 和原生标题栏；验收/截图通过 `show=true, focus=false` 在隔离桌面打开而不抢桌面焦点。

use gpui_kit::{
    AsyncApp, Bounds, Entity, Pixels, WindowBackgroundAppearance, WindowBounds, WindowHandle,
    WindowKind, WindowOptions, px, size,
};

use crate::view::PluginCenterView;

/// 构造插件中心标准窗口选项：原生标题栏、可移动、可缩放、可最小化与最小尺寸约束。
pub fn plugin_center_window_options(
    bounds: Bounds<Pixels>,
    show: bool,
    focus: bool,
    resizable: bool,
) -> WindowOptions {
    WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(bounds)),
        titlebar: Some(gpui_kit::TitlebarOptions {
            title: Some("Runba 插件中心".into()),
            appears_transparent: false,
            ..Default::default()
        }),
        focus,
        show,
        kind: WindowKind::Normal,
        window_background: WindowBackgroundAppearance::Opaque,
        app_id: Some("runba-plugin-center".to_owned()),
        is_movable: true,
        is_resizable: resizable,
        is_minimizable: true,
        window_min_size: Some(size(px(860.0), px(560.0))),
        ..Default::default()
    }
}

/// 打开真实 GPUI 插件中心窗口并附着焦点/激活订阅；返回窗口句柄供宿主管理与验收。
pub async fn open_plugin_center_window(
    cx: &mut AsyncApp,
    view: Entity<PluginCenterView>,
    bounds: Bounds<Pixels>,
    show: bool,
    focus: bool,
    resizable: bool,
) -> Result<WindowHandle<PluginCenterView>, String> {
    let options = plugin_center_window_options(bounds, show, focus, resizable);
    let opening = cx.update(|app| {
        app.open_window(options, move |window, cx| {
            view.update(cx, |view, cx| view.attach_window(window, cx));
            view
        })
    });
    opening
        .await
        .map_err(|error| format!("打开插件中心窗口失败：{error}"))
}
