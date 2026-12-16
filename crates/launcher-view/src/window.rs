// @author kongweiguang

//! GPUI 原生窗口的创建与尺寸工具。
//!
//! 演示、验收示例和 P05 适配器共用同一套窗口选项：无边框浮层、透明窗口底以便绘制
//! 16px 圆角、不显示任务栏入口；窗口显示与聚焦分别由参数控制，验收可在不激活、
//! 不打扰用户桌面的隐藏窗口里渲染和读回截图。所有选项只影响本进程创建的窗口。

use std::sync::mpsc::{self, TryRecvError};
use std::time::{Duration, Instant};

use gpui_kit::{
    App, AsyncApp, Bounds, Entity, Pixels, Render, Size, WindowBounds, WindowHandle, WindowKind,
    WindowOptions, point, px, size,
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
        // 由平台策略决定初始背景：启用 DWM 模糊时直接用 Blurred，禁用/不支持时用
        // Transparent 承载根视图的实色圆角裁切，避免首帧闪白或出现方形系统背景。
        window_background: crate::platform_glass::initial_background_appearance(),
        app_id: Some("runba".to_owned()),
        // 拖动由视图的空白区域命中与平台平移实现；保留可移动标志让 macOS/Linux
        // 原生移动路径和窗口菜单行为一致，不依赖系统标题栏。
        is_movable: true,
        app_owns_titlebar_drag: true,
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

/// 等待指定 GPUI 窗口完成最新一次状态渲染后再继续交互。
///
/// 自动化在视图调用 `cx.notify()` 后立即用 `dispatch_event` 派发鼠标点击时，如果窗口
/// 尚未绘制下一帧，GPUI 仍会按上一帧 hitbox 命中（例如确认弹层已从状态清除但其 occlude
/// 仍遮住顶栏返回按钮）。这里先强制标脏并安排连续两帧回调，第二帧回调在上一帧 draw
/// 完成后才触发，确保命中测试基于最新状态；不提高业务超时也不降低断言强度。
pub async fn wait_for_window_frame<T: 'static + Render>(
    cx: &mut AsyncApp,
    window: WindowHandle<T>,
    timeout: Duration,
) -> Result<(), String> {
    let (tx, rx) = mpsc::channel::<()>();
    cx.update(|app| {
        window
            .update(app, |_view, window, _cx| {
                window.refresh();
                window.on_next_frame(move |window, _cx| {
                    let done = tx.clone();
                    window.on_next_frame(move |_, _| {
                        let _ = done.send(());
                    });
                });
            })
            .map_err(|error| format!("等待窗口帧时更新窗口失败：{error}"))
    })?;
    let deadline = Instant::now() + timeout;
    loop {
        match rx.try_recv() {
            Ok(()) => return Ok(()),
            Err(TryRecvError::Empty) => {}
            Err(TryRecvError::Disconnected) => {
                return Err("等待窗口帧失败：帧回调通道提前关闭".to_owned());
            }
        }
        if Instant::now() >= deadline {
            return Err(format!("等待窗口渲染帧超时（{} ms）", timeout.as_millis()));
        }
        cx.background_executor()
            .timer(Duration::from_millis(4))
            .await;
    }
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

/// 将 Linux X11 启动器窗口显式设为 X 输入焦点。
///
/// P23l2 在 Openbox 上实测：`WindowKind::PopUp` 被 gpui-fast-linux 映射为
/// override-redirect 窗口，Window Manager 不管理它，`activate_window()` 发出的
/// `_NET_ACTIVE_WINDOW` 消息对这类窗口无效，导致唤起后键盘输入仍落在前置窗口。
/// 这里保留无边框悬浮窗口选项，通过 raw-window-handle 取得原生 XID 后用 x11rb
/// 直接抬升并 `SetInputFocus`；Wayland 句柄不做任何事，仍由合成器与 activation
/// token 决定焦点，避免改变 Windows/macOS 行为。
pub fn focus_launcher_window(window: &gpui_kit::Window) -> Result<(), String> {
    #[cfg(target_os = "linux")]
    {
        use raw_window_handle::{HasWindowHandle, RawWindowHandle};
        let handle = HasWindowHandle::window_handle(window)
            .map_err(|error| format!("读取窗口原生句柄失败：{error}"))?;
        match handle.as_raw() {
            RawWindowHandle::Xlib(handle) => {
                let window_id = u32::try_from(handle.window)
                    .map_err(|_| "X11 窗口句柄超出 32 位范围".to_owned())?;
                focus_x11_window(window_id)
            }
            RawWindowHandle::Xcb(handle) => focus_x11_window(handle.window.get()),
            RawWindowHandle::Wayland(_) => Ok(()),
            _ => Ok(()),
        }
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = window;
        Ok(())
    }
}

/// 在已连接的 X11 上等待目标窗口可见后抬升并设置输入焦点。
///
/// 窗口创建返回时刚映射的窗口可能尚未变为 IsViewable；此处只读属性并拒绝未映射
/// 窗口，由适配器短暂重试，避免把焦点设置到错误窗口。使用服务端当前时间并先置顶，
/// 使 override-redirect 悬浮窗在 Openbox 等 WM 下也能接收原始键入。
#[cfg(target_os = "linux")]
fn focus_x11_window(window: u32) -> Result<(), String> {
    use x11rb::connection::Connection;
    use x11rb::protocol::xproto::{self, ConfigureWindowAux, InputFocus, MapState, StackMode};

    let (connection, _screen) =
        x11rb::connect(None).map_err(|error| format!("连接 X11 失败：{error}"))?;
    let attributes = xproto::get_window_attributes(&connection, window)
        .map_err(|error| format!("读取 X11 窗口属性失败：{error}"))?
        .reply()
        .map_err(|error| format!("读取 X11 窗口属性回执失败：{error}"))?;
    if attributes.map_state != MapState::VIEWABLE {
        return Err("X11 窗口尚未映射可见".to_owned());
    }
    xproto::configure_window(
        &connection,
        window,
        &ConfigureWindowAux {
            stack_mode: Some(StackMode::ABOVE),
            ..Default::default()
        },
    )
    .map_err(|error| format!("抬升 X11 窗口失败：{error}"))?
    .check()
    .map_err(|error| format!("抬升 X11 窗口回执失败：{error}"))?;
    xproto::set_input_focus(
        &connection,
        InputFocus::POINTER_ROOT,
        window,
        x11rb::CURRENT_TIME,
    )
    .map_err(|error| format!("设置 X11 输入焦点失败：{error}"))?
    .check()
    .map_err(|error| format!("设置 X11 输入焦点回执失败：{error}"))?;
    connection
        .flush()
        .map_err(|error| format!("刷新 X11 连接失败：{error}"))
}
