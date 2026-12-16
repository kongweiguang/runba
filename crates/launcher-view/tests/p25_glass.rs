// @author kongweiguang

//! P25glass 独立私有桌面验收：真实 DWM 窗口圆角/模糊属性、透明色板、拖动命中与截图。
//!
//! 父测试创建唯一的 `RunbaP25Glass-*` Windows 私有桌面，子进程只在该桌面打开 GPUI
//! 真实窗口；不切换桌面、不读写系统配置/剪贴板/正式数据，也不启动真实应用。拖动通过
//! 向窗口投递真实 `WM_LBUTTONDOWN/WM_MOUSEMOVE/WM_LBUTTONUP` 消息触发，并读取窗口
//! 矩形核对位移；截图保存到 `target/p25-glass/` 供人工核对。

#![cfg(windows)]

use std::ffi::c_void;
use std::fs;
use std::mem::size_of;
use std::path::{Path, PathBuf};
use std::ptr;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use gpui_kit::{
    AppContext as _, Bounds, Context, IntoElement, ParentElement, Render, Styled, Window, div,
    point, px, size,
};
use runba_launcher_view::LauncherOptions;
use runba_launcher_view::platform_glass;
use runba_launcher_view::sample::{sample_data, sample_search};
use runba_launcher_view::theme::ThemeKind;
use runba_launcher_view::view::LauncherView;
use runba_launcher_view::window::open_view_window;

type Hwnd = isize;
type Hdesk = isize;

const DESKTOP_ACCESS: u32 = 0x1000_0000;
const CREATE_NO_WINDOW: u32 = 0x0800_0000;
const INFINITE: u32 = 0xFFFF_FFFF;
const WM_MOUSEMOVE: u32 = 0x0200;
const WM_LBUTTONDOWN: u32 = 0x0201;
const WM_LBUTTONUP: u32 = 0x0202;
const MK_LBUTTON: usize = 0x0001;
const DIB_RGB_COLORS: u32 = 0;

#[derive(Debug)]
#[repr(C)]
struct Rect {
    left: i32,
    top: i32,
    right: i32,
    bottom: i32,
}

#[repr(C)]
struct PointI {
    x: i32,
    y: i32,
}

#[repr(C)]
struct StartupInfoW {
    cb: u32,
    reserved: *mut u16,
    desktop: *mut u16,
    title: *mut u16,
    x: i32,
    y: i32,
    x_size: i32,
    y_size: i32,
    x_chars: i32,
    y_chars: i32,
    fill_attribute: i32,
    flags: u32,
    show_window: u16,
    reserved2: u16,
    reserved2_ptr: *mut u8,
    std_input: isize,
    std_output: isize,
    std_error: isize,
}

#[repr(C)]
struct ProcessInformation {
    process: isize,
    thread: isize,
    process_id: u32,
    thread_id: u32,
}

#[repr(C)]
struct BitmapInfoHeader {
    size: u32,
    width: i32,
    height: i32,
    planes: u16,
    bit_count: u16,
    compression: u32,
    size_image: u32,
    x_pels: i32,
    y_pels: i32,
    clr_used: u32,
    clr_important: u32,
}

#[link(name = "user32")]
unsafe extern "system" {
    fn CreateDesktopW(
        name: *const u16,
        device: *mut c_void,
        devmode: *mut c_void,
        flags: u32,
        access: u32,
        sa: *mut c_void,
    ) -> Hdesk;
    fn CloseDesktop(desktop: Hdesk) -> i32;
    fn GetThreadDesktop(thread_id: u32) -> Hdesk;
    fn GetUserObjectInformationW(
        object: isize,
        index: i32,
        info: *mut c_void,
        length: u32,
        needed: *mut u32,
    ) -> i32;
    fn EnumWindows(callback: unsafe extern "system" fn(Hwnd, isize) -> i32, lparam: isize) -> i32;
    fn GetWindowThreadProcessId(hwnd: Hwnd, pid: *mut u32) -> u32;
    fn GetWindowTextW(hwnd: Hwnd, buffer: *mut u16, max_count: i32) -> i32;
    fn GetWindowRect(hwnd: Hwnd, rect: *mut Rect) -> i32;
    fn GetClientRect(hwnd: Hwnd, rect: *mut Rect) -> i32;
    fn ClientToScreen(hwnd: Hwnd, point: *mut PointI) -> i32;
    fn PostMessageW(hwnd: Hwnd, msg: u32, wparam: usize, lparam: isize) -> i32;
    fn PrintWindow(hwnd: Hwnd, dc: isize, flags: u32) -> i32;
    fn GetDC(hwnd: Hwnd) -> isize;
    fn ReleaseDC(hwnd: Hwnd, dc: isize) -> i32;
    fn GetDpiForWindow(hwnd: Hwnd) -> u32;
}
#[link(name = "gdi32")]
unsafe extern "system" {
    fn CreateCompatibleDC(dc: isize) -> isize;
    fn CreateCompatibleBitmap(dc: isize, width: i32, height: i32) -> isize;
    fn SelectObject(dc: isize, object: isize) -> isize;
    fn DeleteObject(object: isize) -> i32;
    fn DeleteDC(dc: isize) -> i32;
    fn GetDIBits(
        dc: isize,
        bitmap: isize,
        start: u32,
        lines: u32,
        bits: *mut c_void,
        bitmap_info: *mut BitmapInfoHeader,
        usage: u32,
    ) -> i32;
}
#[link(name = "dwmapi")]
unsafe extern "system" {
    fn DwmGetWindowAttribute(hwnd: Hwnd, attribute: u32, value: *mut c_void, size: u32) -> i32;
}
#[link(name = "kernel32")]
unsafe extern "system" {
    fn GetCurrentProcessId() -> u32;
    fn GetCurrentThreadId() -> u32;
    fn CreateProcessW(
        app: *const u16,
        command_line: *mut u16,
        process_attributes: *mut c_void,
        thread_attributes: *mut c_void,
        inherit_handles: i32,
        flags: u32,
        environment: *mut c_void,
        cwd: *const u16,
        startup: *const StartupInfoW,
        process: *mut ProcessInformation,
    ) -> i32;
    fn WaitForSingleObject(handle: isize, milliseconds: u32) -> u32;
    fn GetExitCodeProcess(handle: isize, code: *mut u32) -> i32;
    fn CloseHandle(handle: isize) -> i32;
}

/// UTF-16 NUL 结尾缓冲区，供私有桌面与窗口标题等 W 接口使用。
fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(std::iter::once(0)).collect()
}

/// 读取当前线程桌面名，确认子进程确实运行在唯一私有桌面而非用户桌面。
fn current_desktop_name() -> String {
    // SAFETY: 只把当前线程桌面名读入自有缓冲，句柄不关闭（属于线程）。
    unsafe {
        let desktop = GetThreadDesktop(GetCurrentThreadId());
        let mut buffer = [0u16; 256];
        let mut needed = 0u32;
        let ok = GetUserObjectInformationW(
            desktop,
            2,
            buffer.as_mut_ptr() as *mut c_void,
            (buffer.len() * size_of::<u16>()) as u32,
            &mut needed,
        );
        if ok == 0 {
            return String::new();
        }
        let len = buffer
            .iter()
            .position(|&unit| unit == 0)
            .unwrap_or(buffer.len());
        String::from_utf16_lossy(&buffer[..len])
    }
}

/// 枚举当前进程标题为 Runba 的顶层窗口；仅用于私有桌面上的验收子进程。
fn find_runba_window() -> Option<Hwnd> {
    struct Context {
        pid: u32,
        found: Hwnd,
    }
    unsafe extern "system" fn callback(hwnd: Hwnd, lparam: isize) -> i32 {
        // SAFETY: lparam 指向同步枚举期间的栈上 Context。
        let context = unsafe { &mut *(lparam as *mut Context) };
        let mut pid = 0u32;
        // SAFETY: 只读取窗口所属进程与标题。
        unsafe { GetWindowThreadProcessId(hwnd, &mut pid) };
        if pid == context.pid {
            let mut buffer = [0u16; 64];
            // SAFETY: 输出缓冲区与长度匹配。
            let len = unsafe { GetWindowTextW(hwnd, buffer.as_mut_ptr(), buffer.len() as i32) };
            if len > 0 && String::from_utf16_lossy(&buffer[..len as usize]) == "Runba" {
                context.found = hwnd;
                return 0;
            }
        }
        1
    }
    let mut context = Context {
        pid: unsafe { GetCurrentProcessId() },
        found: 0,
    };
    // SAFETY: 回调与上下文只在本次同步调用期间有效。
    unsafe {
        EnumWindows(callback, &mut context as *mut Context as isize);
    }
    (context.found != 0).then_some(context.found)
}

/// 读取 DWM 整型属性；属性不支持时返回 Err(HRESULT)。
fn dwm_attr(hwnd: Hwnd, attribute: u32) -> Result<i32, i32> {
    let mut value = 0i32;
    // SAFETY: 输出缓冲为 4 字节整型，与属性约定一致。
    let hr = unsafe {
        DwmGetWindowAttribute(
            hwnd,
            attribute,
            &mut value as *mut i32 as *mut c_void,
            size_of::<i32>() as u32,
        )
    };
    if hr == 0 { Ok(value) } else { Err(hr) }
}

/// 读取当前窗口在屏幕坐标下的外矩形。
fn window_rect(hwnd: Hwnd) -> Rect {
    let mut rect = Rect {
        left: 0,
        top: 0,
        right: 0,
        bottom: 0,
    };
    // SAFETY: rect 可写且由系统填充。
    unsafe { GetWindowRect(hwnd, &mut rect) };
    rect
}

/// 组合鼠标消息的 lParam（客户区物理像素）。
fn mouse_lparam(x: i32, y: i32) -> isize {
    (((y as isize) & 0xFFFF) << 16) | ((x as isize) & 0xFFFF)
}

/// 把位图 BGRA 缓冲转换为 RGBA 图像；屏幕捕获使用自上而下 DIB。
fn bgra_to_rgba(buffer: &[u8], width: u32, height: u32) -> image::RgbaImage {
    let mut image = image::RgbaImage::new(width, height);
    for (index, pixel) in image.pixels_mut().enumerate() {
        let offset = index * 4;
        *pixel = image::Rgba([buffer[offset + 2], buffer[offset + 1], buffer[offset], 255]);
    }
    image
}

/// 通过 PrintWindow(PW_RENDERFULLCONTENT) 捕获窗口自身合成画面；不触碰其他桌面。
fn capture_window_print(hwnd: Hwnd) -> Result<image::RgbaImage, String> {
    let rect = window_rect(hwnd);
    let width = rect.right - rect.left;
    let height = rect.bottom - rect.top;
    if width <= 0 || height <= 0 {
        return Err(format!("窗口矩形为空：{width}x{height}"));
    }
    // SAFETY: 只读取本进程窗口句柄，PrintWindow 写入自有 DIB。
    unsafe {
        let screen = GetDC(0);
        let mem = CreateCompatibleDC(screen);
        let bmp = CreateCompatibleBitmap(screen, width, height);
        let old = SelectObject(mem, bmp);
        let printed = PrintWindow(hwnd, mem, 2);
        let mut info = BitmapInfoHeader {
            size: size_of::<BitmapInfoHeader>() as u32,
            width,
            height: -height,
            planes: 1,
            bit_count: 32,
            compression: 0,
            size_image: 0,
            x_pels: 0,
            y_pels: 0,
            clr_used: 0,
            clr_important: 0,
        };
        let mut pixels = vec![0u8; (width * height * 4) as usize];
        let lines = GetDIBits(
            mem,
            bmp,
            0,
            height as u32,
            pixels.as_mut_ptr() as *mut c_void,
            &mut info,
            DIB_RGB_COLORS,
        );
        SelectObject(mem, old);
        DeleteDC(mem);
        DeleteObject(bmp);
        ReleaseDC(0, screen);
        if printed == 0 || lines == 0 {
            return Err(format!(
                "PrintWindow 捕获失败 printed={printed} lines={lines}"
            ));
        }
        Ok(bgra_to_rgba(&pixels, width as u32, height as u32))
    }
}

/// 把预乘 RGBA 帧合成到纯色背景，便于核对圆角与透明边缘在明暗底色上的效果。
///
/// `render_to_image` 的 D3D 读回保持预乘 alpha（例如 75% 白色为 191/255）；
/// 这里按预乘公式 `src + dst * (1 - a)` 合成到不透明背景，输出标准直通 RGBA。
fn composite_over(foreground: &image::RgbaImage, background: [u8; 3]) -> image::RgbaImage {
    let mut out = image::RgbaImage::new(foreground.width(), foreground.height());
    for (x, y, pixel) in foreground.enumerate_pixels() {
        let alpha = f32::from(pixel[3]) / 255.0;
        let r = (f32::from(pixel[0]) + f32::from(background[0]) * (1.0 - alpha))
            .round()
            .clamp(0.0, 255.0) as u8;
        let g = (f32::from(pixel[1]) + f32::from(background[1]) * (1.0 - alpha))
            .round()
            .clamp(0.0, 255.0) as u8;
        let b = (f32::from(pixel[2]) + f32::from(background[2]) * (1.0 - alpha))
            .round()
            .clamp(0.0, 255.0) as u8;
        out.put_pixel(x, y, image::Rgba([r, g, b, 255]));
    }
    out
}

/// 把预乘 RGBA 帧转为标准直通 alpha PNG，避免图片查看器再次乘 alpha 变暗。
fn to_straight_rgba(foreground: &image::RgbaImage) -> image::RgbaImage {
    let mut out = image::RgbaImage::new(foreground.width(), foreground.height());
    for (x, y, pixel) in foreground.enumerate_pixels() {
        let alpha = pixel[3];
        if alpha == 0 {
            out.put_pixel(x, y, image::Rgba([0, 0, 0, 0]));
        } else {
            let scale = 255.0 / f32::from(alpha);
            let r = (f32::from(pixel[0]) * scale).round().clamp(0.0, 255.0) as u8;
            let g = (f32::from(pixel[1]) * scale).round().clamp(0.0, 255.0) as u8;
            let b = (f32::from(pixel[2]) * scale).round().clamp(0.0, 255.0) as u8;
            out.put_pixel(x, y, image::Rgba([r, g, b, alpha]));
        }
    }
    out
}

/// 等待若干异步 tick，让 GPUI 处理窗口消息、合成消息与重绘。
async fn pump(cx: &mut gpui_kit::AsyncApp, ticks: usize) {
    for _ in 0..ticks {
        cx.background_executor()
            .timer(Duration::from_millis(25))
            .await;
    }
}

/// 读取窗口客户区尺寸与屏幕原点（物理像素）。
fn client_screen_rect(hwnd: Hwnd) -> (i32, i32, i32, i32) {
    let mut rect = Rect {
        left: 0,
        top: 0,
        right: 0,
        bottom: 0,
    };
    // SAFETY: rect 为可写结构。
    unsafe { GetClientRect(hwnd, &mut rect) };
    let mut origin = PointI { x: 0, y: 0 };
    // SAFETY: ClientToScreen 把客户区 (0,0) 转为屏幕坐标。
    unsafe { ClientToScreen(hwnd, &mut origin) };
    (
        origin.x,
        origin.y,
        rect.right - rect.left,
        rect.bottom - rect.top,
    )
}

/// 面板验收用的最小内嵌视图：只显示一行内容，不读取系统能力或宿主数据。
struct PanelStub;

impl Render for PanelStub {
    /// 绘制纯占位面板内容；标题栏由 LauncherView 外壳负责。
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .size_full()
            .flex()
            .items_center()
            .justify_center()
            .child("插件内容")
    }
}

/// 向窗口投递一次真实鼠标左键按下/抬起，触发 GPUI 点击识别。
///
/// 仅用于当前测试进程在私有桌面创建的窗口，不移动系统光标、不注入系统输入。
fn post_click(hwnd: Hwnd, x: i32, y: i32) {
    // SAFETY: 只向本进程私有桌面窗口队列投递消息，坐标为客户端像素。
    unsafe {
        PostMessageW(hwnd, WM_LBUTTONDOWN, 0, mouse_lparam(x, y));
        PostMessageW(hwnd, WM_LBUTTONUP, 0, mouse_lparam(x, y));
    }
}

/// 子进程实际验收流程：真实窗口、DWM 属性、透明帧、拖动命中与私有桌面截图。
async fn run_child(cx: &mut gpui_kit::AsyncApp, out_dir: &Path) -> Result<(), String> {
    fs::create_dir_all(out_dir).map_err(|error| format!("创建输出目录失败：{error}"))?;
    let options = LauncherOptions {
        theme: ThemeKind::Dark,
        width: 800.0,
        ..Default::default()
    };
    let view = cx.update(|app| app.new(|cx| LauncherView::new(sample_data(), options, cx)));
    let bounds = Bounds::new(point(px(80.0), px(60.0)), size(px(800.0), px(450.0)));
    let window = open_view_window(cx, view.clone(), bounds, true, false, false)
        .await
        .map_err(|error| format!("打开真实窗口失败：{error}"))?;
    pump(cx, 12).await;
    let hwnd = find_runba_window().ok_or("私有桌面找不到 Runba 主窗口")?;
    let dpi = unsafe { GetDpiForWindow(hwnd) }.max(96);
    let scale = dpi as f32 / 96.0;
    let plan = platform_glass::detect_surface_plan();
    let mut report = format!(
        "desktop={} dpi={} scale={:.2} plan={} reason={} rounded={}",
        current_desktop_name(),
        dpi,
        scale,
        plan.mode_label(),
        plan.reason,
        plan.rounded
    );
    let corner = dwm_attr(hwnd, 33);
    let backdrop = dwm_attr(hwnd, 38);
    let dark_mode = dwm_attr(hwnd, 20);
    report.push_str(&format!(
        " corner={corner:?} backdrop={backdrop:?} dark={dark_mode:?}"
    ));
    println!("[p25glass] {report}");
    if plan.rounded
        && let Ok(value) = corner
        && value != 2
    {
        return Err(format!("DWM 圆角偏好不是 ROUND：{value}"));
    }
    if plan.is_glass() {
        match backdrop {
            Ok(3) => {}
            other => return Err(format!("DWM 背景不是 TRANSIENTWINDOW 亚克力：{other:?}")),
        }
        match dark_mode {
            Ok(1) => {}
            other => return Err(format!("DWM 深色模式未同步为 1：{other:?}")),
        }
    }

    // 1. 深色首页：真实帧读回、透明圆角与合成检查。
    let dark = cx
        .update(|app| window.update(app, |_, window, _| window.render_to_image()))
        .map_err(|error| format!("读取深色帧失败：{error}"))?
        .map_err(|error| format!("深色帧读回失败：{error}"))?;
    let corner_alpha = dark.get_pixel(0, 0)[3];
    if corner_alpha != 0 {
        return Err(format!("深色圆角外像素不是透明：alpha={corner_alpha}"));
    }
    let center = dark.get_pixel(dark.width() / 2, dark.height() / 2);
    if plan.is_glass() && !(center[3] > 0 && center[3] < 255) {
        return Err(format!("深色玻璃背景中心不是半透明：alpha={}", center[3]));
    }
    to_straight_rgba(&dark)
        .save(out_dir.join("dark-home.png"))
        .map_err(|error| format!("保存深色帧失败：{error}"))?;
    composite_over(&dark, [240, 242, 245])
        .save(out_dir.join("dark-on-light.png"))
        .map_err(|error| format!("保存浅底合成失败：{error}"))?;
    composite_over(&dark, [18, 18, 20])
        .save(out_dir.join("dark-on-dark.png"))
        .map_err(|error| format!("保存深底合成失败：{error}"))?;

    // 2. 真实私有桌面窗口合成截图：PrintWindow 读取 DWM 圆角亚克力与根视图最终画面；
    // 窗口外阴影与真实桌面内容由 DWM 合成，私有桌面不切桌面、不抓取实时桌面像素。
    let (client_x, client_y, client_w, client_h) = client_screen_rect(hwnd);
    let screen_capture = capture_window_print(hwnd)?;
    screen_capture
        .save(out_dir.join("desktop-dark-home.png"))
        .map_err(|error| format!("保存桌面截图失败：{error}"))?;

    // 3. 输入搜索与浅色主题：保持上沿稳定并保存对照截图。
    cx.update(|app| {
        window.update(app, |view, _, cx| {
            view.set_query_text("wx", cx);
            view.set_search_outcome(sample_search("wx"), cx);
        })
    })
    .map_err(|error| format!("设置查询失败：{error}"))?;
    // 留足帧让新出现的图标完成异步解码与图集上传，再读回搜索截图。
    pump(cx, 24).await;
    let dark_search = cx
        .update(|app| window.update(app, |_, window, _| window.render_to_image()))
        .map_err(|error| format!("读取深色搜索帧失败：{error}"))?
        .map_err(|error| format!("深色搜索帧读回失败：{error}"))?;
    to_straight_rgba(&dark_search)
        .save(out_dir.join("dark-search-wx.png"))
        .map_err(|error| format!("保存深色搜索帧失败：{error}"))?;
    composite_over(&dark_search, [240, 242, 245])
        .save(out_dir.join("dark-search-wx-on-light.png"))
        .map_err(|error| format!("保存深色搜索浅底合成失败：{error}"))?;
    cx.update(|app| {
        window.update(app, |view, _, cx| {
            view.set_theme(ThemeKind::Light, cx);
        })
    })
    .map_err(|error| format!("切换浅色失败：{error}"))?;
    pump(cx, 8).await;
    if let Ok(value) = dwm_attr(hwnd, 20)
        && plan.is_glass()
        && value != 0
    {
        return Err(format!("浅色主题未同步 DWM 暗色模式：{value}"));
    }
    let light = cx
        .update(|app| window.update(app, |_, window, _| window.render_to_image()))
        .map_err(|error| format!("读取浅色帧失败：{error}"))?
        .map_err(|error| format!("浅色帧读回失败：{error}"))?;
    if light.get_pixel(0, 0)[3] != 0 {
        return Err("浅色圆角外像素不是透明".to_owned());
    }
    to_straight_rgba(&light)
        .save(out_dir.join("light-search-wx.png"))
        .map_err(|error| format!("保存浅色帧失败：{error}"))?;
    composite_over(&light, [240, 242, 245])
        .save(out_dir.join("light-on-light.png"))
        .map_err(|error| format!("保存浅底合成失败：{error}"))?;
    composite_over(&light, [18, 18, 20])
        .save(out_dir.join("light-on-dark.png"))
        .map_err(|error| format!("保存深底合成失败：{error}"))?;
    let light_screen = capture_window_print(hwnd)?;
    light_screen
        .save(out_dir.join("desktop-light-search.png"))
        .map_err(|error| format!("保存浅色桌面截图失败：{error}"))?;

    // 4. 真实拖动：在空白输入栏按下并移动，窗口矩形必须按抓取位移平移。
    cx.update(|app| {
        window.update(app, |view, _, cx| {
            view.set_query_text("", cx);
            view.set_theme(ThemeKind::Dark, cx);
        })
    })
    .map_err(|error| format!("恢复深色首页失败：{error}"))?;
    pump(cx, 8).await;
    let before = window_rect(hwnd);
    let blank_x = (400.0 * scale) as i32;
    let blank_y = (30.0 * scale) as i32;
    let move_x = blank_x - (60.0 * scale) as i32;
    let move_y = blank_y + (30.0 * scale) as i32;
    unsafe {
        PostMessageW(hwnd, WM_MOUSEMOVE, 0, mouse_lparam(blank_x, blank_y));
        PostMessageW(
            hwnd,
            WM_LBUTTONDOWN,
            MK_LBUTTON,
            mouse_lparam(blank_x, blank_y),
        );
    }
    pump(cx, 4).await;
    unsafe {
        PostMessageW(hwnd, WM_MOUSEMOVE, MK_LBUTTON, mouse_lparam(move_x, move_y));
    }
    pump(cx, 4).await;
    // 连续第二次移动验证多步拖动不累积偏移；事件坐标按当前窗口为客户区坐标。
    let move2_x = move_x - (30.0 * scale) as i32;
    let move2_y = move_y + (15.0 * scale) as i32;
    unsafe {
        PostMessageW(
            hwnd,
            WM_MOUSEMOVE,
            MK_LBUTTON,
            mouse_lparam(move2_x, move2_y),
        );
        PostMessageW(hwnd, WM_LBUTTONUP, 0, mouse_lparam(move2_x, move2_y));
    }
    pump(cx, 4).await;
    let after = window_rect(hwnd);
    let dx = after.left - before.left;
    let dy = after.top - before.top;
    let delta1 = (move_x - blank_x, move_y - blank_y);
    let delta2 = (move2_x - blank_x, move2_y - blank_y);
    let expected_dx = delta1.0 + delta2.0;
    let expected_dy = delta1.1 + delta2.1;
    if (dx - expected_dx).abs() > 8 || (dy - expected_dy).abs() > 8 {
        return Err(format!(
            "空白输入栏连续拖动位移不符：before={before:?} after={after:?} dx={dx} dy={dy} expected={expected_dx},{expected_dy}"
        ));
    }

    // 4b. 顶栏留白同样可以拖动窗口，验证非交互区域底板生效。
    let before_pad = window_rect(hwnd);
    let pad_x = (300.0 * scale) as i32;
    let pad_y = (3.0 * scale) as i32;
    let pad_move_x = pad_x + (40.0 * scale) as i32;
    let pad_move_y = pad_y + (20.0 * scale) as i32;
    unsafe {
        PostMessageW(hwnd, WM_LBUTTONDOWN, MK_LBUTTON, mouse_lparam(pad_x, pad_y));
        PostMessageW(
            hwnd,
            WM_MOUSEMOVE,
            MK_LBUTTON,
            mouse_lparam(pad_move_x, pad_move_y),
        );
        PostMessageW(hwnd, WM_LBUTTONUP, 0, mouse_lparam(pad_move_x, pad_move_y));
    }
    pump(cx, 6).await;
    let after_pad = window_rect(hwnd);
    let pad_dx = after_pad.left - before_pad.left;
    let pad_dy = after_pad.top - before_pad.top;
    let pad_expected_dx = pad_move_x - pad_x;
    let pad_expected_dy = pad_move_y - pad_y;
    if (pad_dx - pad_expected_dx).abs() > 8 || (pad_dy - pad_expected_dy).abs() > 8 {
        return Err(format!(
            "顶栏留白拖动位移不符：before={before_pad:?} after={after_pad:?} delta=({pad_dx},{pad_dy}) expected=({pad_expected_dx},{pad_expected_dy})"
        ));
    }

    // 5. 输入正文与按钮不得被窗口拖动抢占：在正文与品牌按钮上按下移动，矩形保持不变；
    // 正文点击仍需更新光标位置，保留文本定位与选择路径。
    cx.update(|app| {
        window.update(app, |view, _, cx| {
            view.set_query_text("wx", cx);
            view.set_search_outcome(sample_search("wx"), cx);
        })
    })
    .map_err(|error| format!("设置查询失败：{error}"))?;
    pump(cx, 8).await;
    let caret_before = cx
        .update(|app| window.update(app, |view, _, _| view.controller().text_caret()))
        .map_err(|error| format!("读取光标失败：{error}"))?;
    let before_text = window_rect(hwnd);
    let text_x = (36.0 * scale) as i32;
    let text_y = (30.0 * scale) as i32;
    unsafe {
        PostMessageW(
            hwnd,
            WM_LBUTTONDOWN,
            MK_LBUTTON,
            mouse_lparam(text_x, text_y),
        );
        PostMessageW(
            hwnd,
            WM_MOUSEMOVE,
            MK_LBUTTON,
            mouse_lparam(text_x + 50, text_y + 30),
        );
        PostMessageW(
            hwnd,
            WM_LBUTTONUP,
            0,
            mouse_lparam(text_x + 50, text_y + 30),
        );
    }
    pump(cx, 6).await;
    let after_text = window_rect(hwnd);
    if before_text.left != after_text.left || before_text.top != after_text.top {
        return Err(format!(
            "输入正文按下拖动误移动窗口：before={before_text:?} after={after_text:?}"
        ));
    }
    let caret_after = cx
        .update(|app| window.update(app, |view, _, _| view.controller().text_caret()))
        .map_err(|error| format!("读取光标失败：{error}"))?;
    if caret_after == caret_before {
        return Err(format!("点击正文未更新光标位置：caret={caret_after}"));
    }
    let before_brand = window_rect(hwnd);
    let brand_x = ((800.0 - 35.0) * scale) as i32;
    let brand_y = (35.0 * scale) as i32;
    unsafe {
        PostMessageW(
            hwnd,
            WM_LBUTTONDOWN,
            MK_LBUTTON,
            mouse_lparam(brand_x, brand_y),
        );
        PostMessageW(
            hwnd,
            WM_MOUSEMOVE,
            MK_LBUTTON,
            mouse_lparam(brand_x - 60, brand_y + 30),
        );
        PostMessageW(
            hwnd,
            WM_LBUTTONUP,
            0,
            mouse_lparam(brand_x - 60, brand_y + 30),
        );
    }
    pump(cx, 6).await;
    let after_brand = window_rect(hwnd);
    if before_brand.left != after_brand.left || before_brand.top != after_brand.top {
        return Err(format!(
            "品牌按钮按下拖动误移动窗口：before={before_brand:?} after={after_brand:?}"
        ));
    }

    // 5b. 真实品牌菜单：点击打开后读回真实帧，再点击首项确认菜单可命中并关闭。
    post_click(hwnd, brand_x, brand_y);
    pump(cx, 8).await;
    let menu_open = cx.update(|app| view.read(app).controller().brand_menu().is_some());
    if !menu_open {
        return Err("品牌菜单未通过真实点击打开".to_owned());
    }
    let menu_shot = cx
        .update(|app| window.update(app, |_, window, _| window.render_to_image()))
        .map_err(|error| format!("读取菜单帧失败：{error}"))?
        .map_err(|error| format!("菜单帧读回失败：{error}"))?;
    to_straight_rgba(&menu_shot)
        .save(out_dir.join("menu-dark.png"))
        .map_err(|error| format!("保存菜单截图失败：{error}"))?;
    let placement = cx.update(|app| view.read(app).controller().brand_menu_placement());
    let item_x = ((placement.left + placement.width / 2.0) * scale).round() as i32;
    let item_y = ((placement.top + 6.0 + 24.0 + 17.0) * scale).round() as i32;
    post_click(hwnd, item_x, item_y);
    pump(cx, 8).await;
    let menu_closed = cx.update(|app| view.read(app).controller().brand_menu().is_none());
    if !menu_closed {
        return Err("品牌菜单首项真实点击后未关闭".to_owned());
    }

    // 5c. 内嵌面板：标题栏整条可拖动；返回/切页必须清理拖动状态。
    let panel_view = cx.update(|app| app.new(|_| PanelStub));
    cx.update(|app| {
        window.update(app, |view, _, cx| {
            view.set_query_text("wx", cx);
            view.set_search_outcome(sample_search("wx"), cx);
            view.show_panel(
                "计算稿纸",
                Some("计算稿纸 · 计算说明".to_owned()),
                panel_view.into(),
                cx,
            );
        })
    })
    .map_err(|error| format!("显示面板失败：{error}"))?;
    pump(cx, 14).await;
    let (panel_active, panel_title, panel_subtitle) = cx.update(|app| {
        let view = view.read(app);
        (
            view.panel_active(),
            view.panel_title().map(str::to_owned),
            view.panel_subtitle().map(str::to_owned),
        )
    });
    if !panel_active
        || panel_title.as_deref() != Some("计算稿纸")
        || panel_subtitle.as_deref() != Some("计算稿纸 · 计算说明")
    {
        return Err(format!(
            "内嵌面板状态不符：active={panel_active} title={panel_title:?} subtitle={panel_subtitle:?}"
        ));
    }
    let panel_shot = cx
        .update(|app| window.update(app, |_, window, _| window.render_to_image()))
        .map_err(|error| format!("读取面板帧失败：{error}"))?
        .map_err(|error| format!("面板帧读回失败：{error}"))?;
    to_straight_rgba(&panel_shot)
        .save(out_dir.join("panel-dark.png"))
        .map_err(|error| format!("保存面板截图失败：{error}"))?;

    let title_x = (300.0 * scale) as i32;
    let title_y = (24.0 * scale) as i32;
    let title_move_x = (340.0 * scale) as i32;
    let title_move_y = (44.0 * scale) as i32;
    let before_panel = window_rect(hwnd);
    // SAFETY: 仅向本进程私有桌面窗口投递真实鼠标拖动消息。
    unsafe {
        PostMessageW(
            hwnd,
            WM_LBUTTONDOWN,
            MK_LBUTTON,
            mouse_lparam(title_x, title_y),
        );
        PostMessageW(
            hwnd,
            WM_MOUSEMOVE,
            MK_LBUTTON,
            mouse_lparam(title_move_x, title_move_y),
        );
        PostMessageW(
            hwnd,
            WM_LBUTTONUP,
            0,
            mouse_lparam(title_move_x, title_move_y),
        );
    }
    pump(cx, 6).await;
    let after_panel = window_rect(hwnd);
    let panel_dx = after_panel.left - before_panel.left;
    let panel_dy = after_panel.top - before_panel.top;
    let expected_panel_dx = title_move_x - title_x;
    let expected_panel_dy = title_move_y - title_y;
    if (panel_dx - expected_panel_dx).abs() > 8 || (panel_dy - expected_panel_dy).abs() > 8 {
        return Err(format!(
            "内嵌面板标题栏拖动位移不符：before={before_panel:?} after={after_panel:?} delta=({panel_dx},{panel_dy}) expected=({expected_panel_dx},{expected_panel_dy})"
        ));
    }

    // 在面板标题栏按下但不抬起，模拟返回主窗口；返回后搜索正文按下移动不得沿旧抓取坐标拖动。
    // SAFETY: 只投递本进程私有桌面窗口鼠标消息。
    unsafe {
        PostMessageW(
            hwnd,
            WM_LBUTTONDOWN,
            MK_LBUTTON,
            mouse_lparam(title_x, title_y),
        );
    }
    pump(cx, 2).await;
    cx.update(|app| window.update(app, |view, _, cx| view.hide_panel(cx)))
        .map_err(|error| format!("关闭面板失败：{error}"))?;
    pump(cx, 14).await;
    let before_stale = window_rect(hwnd);
    let text_x = (30.0 * scale) as i32;
    let text_y = (30.0 * scale) as i32;
    // SAFETY: 只投递本进程私有桌面窗口鼠标消息。
    unsafe {
        PostMessageW(
            hwnd,
            WM_LBUTTONDOWN,
            MK_LBUTTON,
            mouse_lparam(text_x, text_y),
        );
        PostMessageW(
            hwnd,
            WM_MOUSEMOVE,
            MK_LBUTTON,
            mouse_lparam(text_x + 60, text_y + 30),
        );
        PostMessageW(
            hwnd,
            WM_LBUTTONUP,
            0,
            mouse_lparam(text_x + 60, text_y + 30),
        );
    }
    pump(cx, 6).await;
    let after_stale = window_rect(hwnd);
    if before_stale.left != after_stale.left || before_stale.top != after_stale.top {
        return Err(format!(
            "返回主窗口后残留面板拖动：before={before_stale:?} after={after_stale:?}"
        ));
    }

    // 再次打开面板并在标题栏按下不抬起，随后切到另一面板；旧候选同样不得移动窗口。
    let panel_a = cx.update(|app| app.new(|_| PanelStub));
    cx.update(|app| {
        window.update(app, |view, _, cx| {
            view.show_panel(
                "计算稿纸",
                Some("计算稿纸 · 计算说明".to_owned()),
                panel_a.into(),
                cx,
            );
        })
    })
    .map_err(|error| format!("再次显示面板失败：{error}"))?;
    pump(cx, 12).await;
    // SAFETY: 只投递本进程私有桌面窗口鼠标消息。
    unsafe {
        PostMessageW(
            hwnd,
            WM_LBUTTONDOWN,
            MK_LBUTTON,
            mouse_lparam(title_x, title_y),
        );
    }
    pump(cx, 2).await;
    let panel_b = cx.update(|app| app.new(|_| PanelStub));
    cx.update(|app| {
        window.update(app, |view, _, cx| {
            view.show_panel(
                "JSON 编辑器",
                Some("JSON 编辑器 · 格式说明".to_owned()),
                panel_b.into(),
                cx,
            );
        })
    })
    .map_err(|error| format!("切换面板失败：{error}"))?;
    pump(cx, 12).await;
    let before_switch = window_rect(hwnd);
    // SAFETY: 只投递本进程私有桌面窗口鼠标消息。
    unsafe {
        PostMessageW(
            hwnd,
            WM_MOUSEMOVE,
            MK_LBUTTON,
            mouse_lparam(title_x + 60, title_y + 30),
        );
        PostMessageW(
            hwnd,
            WM_LBUTTONUP,
            0,
            mouse_lparam(title_x + 60, title_y + 30),
        );
    }
    pump(cx, 6).await;
    let after_switch = window_rect(hwnd);
    if before_switch.left != after_switch.left || before_switch.top != after_switch.top {
        return Err(format!(
            "切换面板后残留拖动：before={before_switch:?} after={after_switch:?}"
        ));
    }
    cx.update(|app| window.update(app, |view, _, cx| view.hide_panel(cx)))
        .map_err(|error| format!("关闭切换后的面板失败：{error}"))?;
    pump(cx, 12).await;

    // 6. 保存拖动后的真实桌面画面，记录窗口矩形供报告核对。
    let final_rect = window_rect(hwnd);
    let final_screen = capture_window_print(hwnd)?;
    final_screen
        .save(out_dir.join("desktop-after-drag.png"))
        .map_err(|error| format!("保存拖动后截图失败：{error}"))?;
    println!(
        "[p25glass] client=({client_x},{client_y} {client_w}x{client_h}) rect={final_rect:?} drag=({dx},{dy})"
    );
    let _ = view;
    Ok(())
}

/// 父测试：创建私有桌面并在其中重启当前测试二进制运行子验收。
#[test]
fn p25_glass_private_desktop_surface_and_drag() {
    let suffix = format!("{}-{}", std::process::id(), 1);
    let desktop_name = format!("RunbaP25Glass-{suffix}");
    let desktop_wide = wide(&desktop_name);
    // SAFETY: 只创建新的私有桌面并持有句柄直到子进程退出。
    let desktop = unsafe {
        CreateDesktopW(
            desktop_wide.as_ptr(),
            ptr::null_mut(),
            ptr::null_mut(),
            0,
            DESKTOP_ACCESS,
            ptr::null_mut(),
        )
    };
    assert!(desktop != 0, "CreateDesktopW 失败");
    let out_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .join("target")
        .join("p25-glass");
    let _ = fs::create_dir_all(&out_dir);
    let exe = std::env::current_exe().expect("获取测试二进制路径");
    let command = format!(
        "\"{}\" --exact private_desktop_child --ignored --nocapture",
        exe.display()
    );
    let mut command_wide = wide(&command);
    unsafe {
        std::env::set_var("RUNBA_P25_GLASS_ON_PRIVATE_DESKTOP", "1");
        std::env::set_var("RUNBA_P25_GLASS_OUT", &out_dir);
    }
    let mut startup: StartupInfoW = unsafe { std::mem::zeroed() };
    startup.cb = size_of::<StartupInfoW>() as u32;
    startup.desktop = desktop_wide.as_ptr() as *mut u16;
    let mut process: ProcessInformation = unsafe { std::mem::zeroed() };
    // SAFETY: 命令行缓冲可写且 NUL 结尾，子进程只放到私有桌面。
    let created = unsafe {
        CreateProcessW(
            ptr::null(),
            command_wide.as_mut_ptr(),
            ptr::null_mut(),
            ptr::null_mut(),
            0,
            CREATE_NO_WINDOW,
            ptr::null_mut(),
            ptr::null(),
            &startup,
            &mut process,
        )
    };
    assert!(created != 0, "启动私有桌面子进程失败");
    let mut code = 1u32;
    // SAFETY: 等待子进程退出并关闭句柄；随后关闭私有桌面。
    unsafe {
        WaitForSingleObject(process.process, INFINITE);
        GetExitCodeProcess(process.process, &mut code);
        CloseHandle(process.thread);
        CloseHandle(process.process);
        CloseDesktop(desktop);
    }
    assert_eq!(code, 0, "私有桌面 P25glass 验收失败（退出码 {code}）");
}

/// 子进程入口：只在 RunbaP25Glass-* 私有桌面执行真实窗口验收。
#[test]
#[ignore]
fn private_desktop_child() {
    if std::env::var("RUNBA_P25_GLASS_ON_PRIVATE_DESKTOP")
        .ok()
        .as_deref()
        != Some("1")
    {
        return;
    }
    let desktop = current_desktop_name();
    assert!(
        desktop.starts_with("RunbaP25Glass-"),
        "P25glass 拒绝在非隔离桌面 `{desktop}` 运行"
    );
    let out_dir = std::env::var_os("RUNBA_P25_GLASS_OUT")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("target/p25-glass"));
    let outcome: Arc<Mutex<Option<Result<(), String>>>> = Arc::new(Mutex::new(None));
    let outcome_run = Arc::clone(&outcome);
    let out_dir_for_run = out_dir.clone();
    gpui_kit::application()
        .with_quit_mode(gpui_kit::QuitMode::Explicit)
        .run(move |cx: &mut gpui_kit::App| {
            let outcome = Arc::clone(&outcome_run);
            let out_dir = out_dir_for_run.clone();
            cx.spawn(async move |cx: &mut gpui_kit::AsyncApp| {
                let result = run_child(cx, &out_dir).await;
                *outcome
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(result);
                cx.update(|app| app.quit());
            })
            .detach();
        });
    let result = outcome
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .take()
        .unwrap_or_else(|| Err("GPUI 提前退出，未产生验收结果".to_owned()));
    if let Err(error) = result {
        let _ = fs::write(out_dir.join("error.txt"), &error);
        eprintln!("P25glass 私有桌面验收失败：{error}");
        std::process::exit(1);
    }
}
