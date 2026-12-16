// @author kongweiguang

//! 内嵌图标资产与 GPUI 单色图标数据。
//!
//! 应用图标来自 P02 已验收原型与后续品牌更新的原创 SVG，经离线栅格化为 PNG 后随 crate 嵌入；
//! 运行时只读内存字节，不访问网络、系统图标缓存或设计目录。界面线性图标沿用
//! 原型 24px 网格，直接作为 SVG 字节交给 GPUI 的单色 alpha-mask 渲染，双主题通过
//! `text_color` 着色；卡片底色与选中底仍由 GPUI 原生样式绘制。

use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock, Weak};

use gpui_kit::{Image, ImageFormat};

/// 注册全部应用图标 PNG；名称与原型 `APP_ICON_DEFS` 一致，新增需重新生成资产。
macro_rules! icon_assets {
    ($($name:ident),* $(,)?) => {
        /// 按注册名返回图标 PNG 字节；未注册名称返回 `None` 由调用方回退。
        pub fn icon_png(name: &str) -> Option<&'static [u8]> {
            match name {
                $(stringify!($name) => Some(include_bytes!(concat!("../assets/icons/", stringify!($name), ".png")) as &'static [u8]),)*
                _ => None,
            }
        }

        /// 已注册图标名列表，供资产清单和测试核对每个文件都可嵌入。
        pub const ICON_NAMES: &[&str] = &[$(stringify!($name)),*];
    };
}

icon_assets!(
    zed, kerminal, vscode, chrome, obsidian, wechat, dbx, nndesk, cockpit, ego, v2ray, settings,
    control, features, network, startup, assistant, quark, photos, disk, keyboard, krita, kimi,
    keepass, k8s, monitor, console, devtools, notes, market, calculator, codehelper, password,
    json, qrcode, clipboard, screenshot, folder, file, terminal, music, mail, calendar, weather,
    store, update, taskmgr, devices, security, translate, floating, url, power,
);

/// 内置空态插画（暗色 354×276，3× 输出），对应原型 `emptyArt()`；按逻辑尺寸 118×92 绘制。
pub fn empty_art_png(dark: bool) -> &'static [u8] {
    if dark {
        include_bytes!("../assets/icons/empty-dark.png") as &'static [u8]
    } else {
        include_bytes!("../assets/icons/empty-light.png") as &'static [u8]
    }
}

/// 把未注册图标名回退到中性文件图标，避免网格出现空格或字母占位。
pub fn resolve_icon_name(name: &str) -> &str {
    if icon_png(name).is_some() {
        name
    } else {
        "file"
    }
}

/// 按名称缓存 GPUI `Image`，避免每帧重新构造图片对象导致资产缓存抖动。
///
/// `Image::from_bytes` 以字节哈希作为稳定 ID，缓存后同一图标在重绘与缩放时复用
/// 同一份 RGBA 解码结果；未知名称回退到 `file`。
pub fn cached_icon_image(name: &str) -> Arc<Image> {
    static CACHE: OnceLock<Mutex<HashMap<String, Arc<Image>>>> = OnceLock::new();
    let name = resolve_icon_name(name);
    let cache = CACHE.get_or_init(|| Mutex::new(HashMap::new()));
    let mut guard = cache
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    guard
        .entry(name.to_owned())
        .or_insert_with(|| {
            Arc::new(Image::from_bytes(
                ImageFormat::Png,
                icon_png(name).unwrap_or_default().to_vec(),
            ))
        })
        .clone()
}

/// 缓存空态插画图片；`dark=true` 取暗色版本，亮色版本单独解码。
pub fn cached_empty_art(dark: bool) -> Arc<Image> {
    static CACHE: OnceLock<Mutex<HashMap<bool, Arc<Image>>>> = OnceLock::new();
    let cache = CACHE.get_or_init(|| Mutex::new(HashMap::new()));
    let mut guard = cache
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    guard
        .entry(dark)
        .or_insert_with(|| {
            Arc::new(Image::from_bytes(
                ImageFormat::Png,
                empty_art_png(dark).to_vec(),
            ))
        })
        .clone()
}

/// 由宿主提供的 PNG 字节构造 GPUI 图片，并按字节 Arc 标识复用 `Image`。
///
/// 视图每帧重建元素时若重复克隆/哈希整张 PNG，会在长图标列表下放大 UI 线程开销；
/// 这里用 Weak 绑定原字节生命周期，只在同一份宿主字节仍存活时命中，避免指针复用误用，
/// 并在规模超限时清理已失效条目，不长期持有已卸载应用的图标字节。
pub fn custom_png_image(bytes: &Arc<[u8]>) -> Arc<Image> {
    type CustomImageCache = HashMap<usize, (Weak<[u8]>, Arc<Image>)>;
    static CACHE: OnceLock<Mutex<CustomImageCache>> = OnceLock::new();
    let cache = CACHE.get_or_init(|| Mutex::new(HashMap::new()));
    let key = bytes.as_ptr() as usize;
    let mut guard = cache
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    // 每次调用都按原字节 Weak 回收已失效条目，避免应用被移除/刷新替换图标后仍长期
    // 强持有对应解码 Image；条目数等于当前仍存活的宿主图标字节数，不再依赖 512 阈值。
    guard.retain(|_, (weak, _)| weak.strong_count() > 0);
    if let Some((existing, image)) = guard.get(&key)
        && let Some(existing) = existing.upgrade()
        && Arc::ptr_eq(&existing, bytes)
    {
        return image.clone();
    }
    let image = Arc::new(Image::from_bytes(ImageFormat::Png, bytes.as_ref().to_vec()));
    guard.insert(key, (Arc::downgrade(bytes), image.clone()));
    image
}

/// 生成带统一描边属性的 24px 线性界面 SVG，供 GPUI `svg().data()` 渲染。
///
/// GPUI 把 SVG 渲染为 alpha mask 并用 `text_color` 着色，因此这里固定白色描边，
/// 主题色由元素样式决定；未知名称回退到 `info`，与原型 `uiIcon` 的兜底一致。
pub fn mono_svg(name: &str) -> String {
    let body = match name {
        "search" => r#"<circle cx="10.5" cy="10.5" r="6.2"/><path d="M15.2 15.2L20 20"/>"#,
        "close" => r#"<path d="M6 6l12 12M18 6L6 18"/>"#,
        "chevron-right" => r#"<path d="M9 5l7 7-7 7"/>"#,
        "back" => r#"<path d="M19 12H5M11 6l-6 6 6 6"/>"#,
        "chevron-down" => r#"<path d="M5 9l7 7 7-7"/>"#,
        "gear" => {
            r#"<circle cx="12" cy="12" r="3.1"/><path d="M12 2.8v2.6M12 18.6v2.6M2.8 12h2.6M18.6 12h2.6M5.5 5.5l1.9 1.9M16.6 16.6l1.9 1.9M18.5 5.5l-1.9 1.9M7.4 16.6l-1.9 1.9"/>"#
        }
        "sparkle" => {
            r#"<path d="M12 3l1.9 5.6L19.5 10l-5.6 1.9L12 17.5l-1.9-5.6L4.5 10l5.6-1.4z"/><path d="M18.5 16.5l.8 2.2 2.2.8-2.2.8-.8 2.2-.8-2.2-2.2-.8 2.2-.8z"/>"#
        }
        "update" => r#"<path d="M20 11a8 8 0 1 0-1 5.5"/><path d="M20 4.5V11h-6.5"/>"#,
        "eye-off" => {
            r#"<path d="M4 4l16 16M10.5 6.1A11.4 11.4 0 0 1 12 6c6.5 0 10 6 10 6a17 17 0 0 1-2.7 3.4M6.3 8.2A17.5 17.5 0 0 0 2 12s3.5 6 10 6a10 10 0 0 0 4.2-.9"/><path d="M9.9 9.9a3 3 0 0 0 4.2 4.2"/>"#
        }
        "power" => r##"<path d="M12 3v8"/><path d="M7.5 6.5a8 8 0 1 0 9 0"/>"##,
        "external" => {
            r#"<path d="M14 4h6v6M20 4l-9 9"/><path d="M18 14v5a1 1 0 0 1-1 1H5a1 1 0 0 1-1-1V7a1 1 0 0 1 1-1h5"/>"#
        }
        "copy" => {
            r#"<rect x="8" y="8" width="12" height="12" rx="2"/><path d="M16 8V6a2 2 0 0 0-2-2H6a2 2 0 0 0-2 2v8a2 2 0 0 0 2 2h2"/>"#
        }
        "pin" => r#"<path d="M9 4h6l-1 5 3 3v2H7v-2l3-3z"/><path d="M12 14v6"/>"#,
        "tag" => r#"<path d="M4 12l8-8h7v7l-8 8z"/><circle cx="15.5" cy="8.5" r="1.3"/>"#,
        "keyboard" => {
            r#"<rect x="2.5" y="6" width="19" height="12" rx="2.5"/><path d="M6 10h1M9.5 10h1M13 10h1M16.5 10h1M6 14h6M14 14h4"/>"#
        }
        "folder" => {
            r#"<path d="M3 7.5A2.5 2.5 0 0 1 5.5 5h4L12 8h6.5A2.5 2.5 0 0 1 21 10.5v7A2.5 2.5 0 0 1 18.5 20h-13A2.5 2.5 0 0 1 3 17.5z"/>"#
        }
        "trash" => r#"<path d="M4 7h16M9 7V5h6v2M6.5 7l1 12.5h9L18 7M10 11v5M14 11v5"/>"#,
        "warning" => r#"<path d="M12 3.5L22 20H2z"/><path d="M12 9v5M12 17v.5"/>"#,
        "bug" => {
            r#"<path d="M8 8a4 4 0 0 1 8 0v1h1a2 2 0 0 1 2 2v6a5 5 0 0 1-10 0v-6a2 2 0 0 1 2-2z"/><path d="M8 12H4M20 12h-4M8 17H5M19 17h-3M9 6L7 3M15 6l2-3M12 4v5"/>"#
        }
        "retry" => r#"<path d="M4 12a8 8 0 1 1 3 6.2"/><path d="M4 19v-6h6"/>"#,
        "arrow-right" => r#"<path d="M5 12h14M13 6l6 6-6 6"/>"#,
        "check" => r#"<path d="M5 12.5l4.5 4.5L19 7.5"/>"#,
        "info" => r#"<circle cx="12" cy="12" r="9"/><path d="M12 11v6M12 7.5v.5"/>"#,
        "plus" => r#"<path d="M12 5v14M5 12h14"/>"#,
        "notes" => {
            r#"<rect x="5" y="3" width="14" height="18" rx="2.4"/><path d="M8.5 8h7M8.5 12h7M8.5 16h4"/>"#
        }
        "braces" => {
            r#"<path d="M9 3.5C6.5 3.5 6 5 6 7v2.5c0 1.8-.8 2.7-2.5 3 1.7.3 2.5 1.2 2.5 3V18c0 2 .5 3.5 3 3.5M15 3.5c2.5 0 3 1.5 3 3.5v2.5c0 1.8.8 2.7 2.5 3-1.7.3-2.5 1.2-2.5 3V18c0 2-.5 3.5-3 3.5"/>"#
        }
        "globe" => {
            r#"<circle cx="12" cy="12" r="9"/><path d="M3 12h18M12 3c-2.5 2.5-3.7 5.6-3.7 9S9.5 18.5 12 21c2.5-2.5 3.7-5.6 3.7-9S14.5 5.5 12 3z"/>"#
        }
        "file" => r#"<path d="M6 3h7l5 5v13H6z"/><path d="M13 3v5h5"/>"#,
        "photos" => {
            r#"<rect x="3" y="4.5" width="18" height="15" rx="2.5"/><circle cx="8.5" cy="9.5" r="1.5"/><path d="M4.5 17l5-5 3.5 3.5 3-3 3.5 4.5"/>"#
        }
        _ => r#"<circle cx="12" cy="12" r="9"/><path d="M12 11v6M12 7.5v.5"/>"#,
    };
    format!(
        r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="#ffffff" stroke-width="1.7" stroke-linecap="round" stroke-linejoin="round">{body}</svg>"##
    )
}

/// 品牌标记：与主应用图标一致的 24px 几何箭头与胶囊单色版本，负空间分离两块，
/// 填充色由 GPUI `text_color` 统一提供，避免在 SVG 内写死主题色。
pub const BRAND_LOGO_SVG: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="#ffffff"><path d="M 6.58 3.20 L 11.87 8.48 A 3.55 3.55 0 0 0 11.87 15.52 L 6.58 20.80 A 2.69 2.69 0 1 1 2.79 17.01 L 6.57 13.22 A 1.73 1.73 0 0 0 6.57 10.78 L 2.79 6.99 A 2.69 2.69 0 1 1 6.58 3.20 Z"/><rect x="9.66" y="9.31" width="12.34" height="5.37" rx="2.69"/></svg>"##;

#[cfg(test)]
mod tests {
    use super::*;

    /// 每个注册名都必须嵌入非空 PNG 数据，且未知名回退到中性文件图标而不是空白。
    #[test]
    fn embedded_icons_are_present_and_fallback_is_stable() {
        assert!(ICON_NAMES.len() >= 40);
        for name in ICON_NAMES {
            let bytes = icon_png(name).unwrap_or_else(|| panic!("缺少图标 {name}"));
            assert!(
                bytes.starts_with(&[0x89, b'P', b'N', b'G']),
                "图标 {name} 不是 PNG"
            );
        }
        assert_eq!(resolve_icon_name("not-a-real-icon"), "file");
        assert_eq!(resolve_icon_name("zed"), "zed");
        let image = cached_icon_image("calculator");
        let again = cached_icon_image("calculator");
        assert_eq!(image.id(), again.id());
        let bytes: Arc<[u8]> = Arc::from(icon_png("calculator").unwrap_or_default());
        let custom = custom_png_image(&bytes);
        let custom_again = custom_png_image(&bytes);
        assert!(Arc::ptr_eq(&custom, &custom_again));
        assert!(mono_svg("close").starts_with("<svg"));
    }
}
