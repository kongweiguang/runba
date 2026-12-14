// @author kongweiguang

use std::env;

/// 在 Windows 目标上嵌入 Common Controls v6 宿主清单，其余平台保持空操作。
///
/// GPUI Fast 以 `windows-manifest-provided-by-host` 构建，缺少 v6 清单时进程会在进入
/// main 前因 `comctl32!TaskDialogIndirect` 缺失而退出；本包的演示窗口与验收示例都
/// 直接运行 GPUI，因此清单随包自带，不依赖桌面组合根代嵌入。
fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=resources/windows/runba-launcher.rc");
    println!("cargo:rerun-if-changed=resources/windows/runba-launcher.manifest.xml");

    if env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        embed_resource::compile_for_everything(
            "resources/windows/runba-launcher.rc",
            embed_resource::NONE,
        )
        .manifest_required()
        .expect("the launcher host manifest must embed");
    }
}
