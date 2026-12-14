// @author kongweiguang

use std::env;

/// 在 Windows 目标上嵌入 Common Controls v6 宿主清单，其余平台保持空操作。
///
/// GPUI Fast 以 `windows-manifest-provided-by-host` 构建，独立窗口示例与验收宿主
/// 仍需自带 v6 清单，否则进程会在进入 main 前因 `comctl32!TaskDialogIndirect` 缺失退出。
fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=resources/windows/runba-plugin-center.rc");
    println!("cargo:rerun-if-changed=resources/windows/runba-plugin-center.manifest.xml");

    if env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        embed_resource::compile_for_everything(
            "resources/windows/runba-plugin-center.rc",
            embed_resource::NONE,
        )
        .manifest_required()
        .expect("the plugin center host manifest must embed");
    }
}
