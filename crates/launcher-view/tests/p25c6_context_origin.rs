// @author kongweiguang

//! P25c6 独立回归：从外部 crate 验证拖入与剪贴板文件路径上下文的来源区分，
//! 并固定 `LauncherContext` 既有结构体字面量字段布局不被破坏。

use runba_launcher_view::model::LauncherContextOrigin;
use runba_launcher_view::{ContextKind, LauncherContext};

/// 外部构造保持原有字段布局；来源方法对未标记上下文保守返回 Drop。
#[test]
fn legacy_context_struct_literal_stays_compatible_and_defaults_to_drop() {
    let legacy = LauncherContext {
        kind: ContextKind::File,
        label: "notes.txt".to_owned(),
        input: "notes.txt".to_owned(),
        handle: None,
        origin_paths: vec![if cfg!(windows) {
            r"C:\demo\notes.txt".to_owned()
        } else {
            "/demo/notes.txt".to_owned()
        }],
        icon: "file",
    };
    assert_eq!(legacy.path_origin(), LauncherContextOrigin::Drop);
    assert_eq!(
        LauncherContext::from_text("hello").path_origin(),
        LauncherContextOrigin::Drop
    );
    assert_eq!(
        LauncherContext::image_handle("stage-token", None).path_origin(),
        LauncherContextOrigin::Drop
    );
}

/// 拖入路径默认 Drop；剪贴板显式文件/多文件/图片文件构造只改来源标记，
/// 保留相同标签、输入顺序与原始路径，克隆后来源不丢失。
#[test]
fn dragged_and_clipboard_paths_keep_distinct_identity_without_label_leak() {
    let base = if cfg!(windows) { r"C:\demo" } else { "/demo" };
    let sep = std::path::MAIN_SEPARATOR;
    let file = format!("{base}{sep}报告.pdf");
    let second = format!("{base}{sep}第二份.txt");
    let image = format!("{base}{sep}截图.PNG");

    let drag = LauncherContext::from_paths(&[file.as_str()]).expect("拖入单文件");
    let clipboard = LauncherContext::from_clipboard_paths(&[file.as_str()]).expect("剪贴板单文件");
    assert_eq!(drag.kind, ContextKind::File);
    assert_eq!(clipboard.kind, ContextKind::File);
    assert_eq!(clipboard.label, drag.label);
    assert_eq!(clipboard.label, "报告.pdf");
    assert_eq!(clipboard.input, drag.input);
    assert_eq!(clipboard.origin_paths, drag.origin_paths);
    assert_eq!(drag.path_origin(), LauncherContextOrigin::Drop);
    assert_eq!(clipboard.path_origin(), LauncherContextOrigin::Clipboard);
    assert!(!clipboard.label.contains("demo"));
    assert!(!clipboard.label.contains(sep));
    assert_eq!(
        clipboard.clone().path_origin(),
        LauncherContextOrigin::Clipboard
    );

    let drag_files =
        LauncherContext::from_paths(&[file.as_str(), second.as_str()]).expect("拖入多文件");
    let clipboard_files = LauncherContext::from_clipboard_paths(&[file.as_str(), second.as_str()])
        .expect("剪贴板多文件");
    assert_eq!(clipboard_files.kind, ContextKind::Files);
    assert_eq!(clipboard_files.label, "报告.pdf 等 2 个文件");
    assert_eq!(clipboard_files.label, drag_files.label);
    assert_eq!(clipboard_files.origin_paths, drag_files.origin_paths);
    assert_eq!(drag_files.path_origin(), LauncherContextOrigin::Drop);
    assert_eq!(
        clipboard_files.path_origin(),
        LauncherContextOrigin::Clipboard
    );

    let clipboard_image =
        LauncherContext::from_clipboard_paths(&[image.as_str()]).expect("剪贴板图片文件");
    assert_eq!(clipboard_image.kind, ContextKind::Image);
    assert_eq!(
        clipboard_image.path_origin(),
        LauncherContextOrigin::Clipboard
    );
    assert!(
        LauncherContext::from_clipboard_paths::<&str>(&[]).is_none(),
        "空路径列表必须拒绝"
    );
}
