// @author kongweiguang

//! GPUI 原生窗口的创建与尺寸工具。
//!
//! 演示、验收示例和 P05 适配器共用同一套窗口选项：无边框浮层、透明窗口底以便绘制
//! 16px 圆角、不显示任务栏入口；窗口显示与聚焦分别由参数控制，验收可在不激活、
//! 不打扰用户桌面的隐藏窗口里渲染和读回截图。所有选项只影响本进程创建的窗口。

use gpui_kit::{
    App, AsyncApp, Bounds, Entity, Pixels, Size, WindowBackgroundAppearance, WindowBounds,
    WindowHandle, WindowKind, WindowOptions, point, px, size,
};

use crate::view::LauncherView;

/// 构造启动器的标准 GPUI 窗口选项。
///
/// 使用无标题栏的 `WindowKind::PopUp` 工具窗口：不出现在任务栏，带置顶与工具窗口扩展样式，
/// 适合全局快捷键唤起的悬浮启动器。`focus=false` 创建时使用 `SW_SHOWNOACTIVATE`，
/// 验收与私有桌面上不会抢走用户焦点；透明窗口底配合根视图圆角，原生透明不可用时
/// 根视图仍以实色底完整覆盖内容区域，不影响可读性。
pub fn launcher_window_options(
    bounds: Bounds<Pixels>,
    show: bool,
    focus: bool,
    resizable: bool,
) -> WindowOptions {
    WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(bounds)),
        titlebar: Some(gpui_kit::TitlebarOptions {
            title: Some("Runba".into()),
            appears_transparent: true,
            ..Default::default()
        }),
        focus,
        show,
        kind: WindowKind::PopUp,
        window_background: WindowBackgroundAppearance::Transparent,
        app_id: Some("runba".to_owned()),
        is_movable: false,
        is_resizable: resizable,
        is_minimizable: false,
        inactive_frame_interval: None,
        ..Default::default()
    }
}

/// 打开一个真实 GPUI 窗口承载已有视图实体并返回窗口句柄。
///
/// 复用传入的 `Entity<LauncherView>`，因此隐藏窗口后再次打开时查询、选中、展开与滚动状态
/// 仍保留在同一实体中；打开完成后把输入焦点交给启动器并订阅窗口激活事件。
pub async fn open_view_window(
    cx: &mut AsyncApp,
    view: Entity<LauncherView>,
    bounds: Bounds<Pixels>,
    show: bool,
    focus: bool,
    resizable: bool,
) -> Result<WindowHandle<LauncherView>, String> {
    let options = launcher_window_options(bounds, show, focus, resizable);
    let opening = cx.update(|app: &mut App| {
        app.open_window(options, move |window, cx| {
            view.update(cx, |view, cx| view.attach_window(window, cx));
            view
        })
    });
    opening
        .await
        .map_err(|error| format!("打开启动器窗口失败：{error}"))
}

/// 计算逻辑窗口尺寸：宽度沿用调用方，高度取自视图当前内容布局。
pub fn desired_logical_size(view: &LauncherView) -> Size<Pixels> {
    size(
        px(view.desired_window_width()),
        px(view.desired_window_height()),
    )
}

/// 以物理屏幕坐标与 DPI 构造逻辑窗口边界，供适配器把 P05 `WindowPlacement` 映射为 GPUI 坐标。
///
/// GPUI 的窗口边界使用逻辑像素并按目标显示器缩放因子放大；这里用 `placement.dpi / 96`
/// 还原逻辑坐标与尺寸，使窗口左上角锚定在平台计算出的物理位置上。
pub fn logical_bounds_from_physical(
    x: i32,
    y: i32,
    width: i32,
    logical_height: f32,
    dpi: u32,
) -> Bounds<Pixels> {
    let scale = (dpi.max(96) as f32) / 96.0;
    Bounds::new(
        point(px(x as f32 / scale), px(y as f32 / scale)),
        size(px(width as f32 / scale), px(logical_height)),
    )
}
