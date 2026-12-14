// @author kongweiguang

use std::env;

/// 在 Windows 目标上嵌入 P01 已验证的 Common Controls v6 清单。
///
/// GPUI Fast 使用 `windows-manifest-provided-by-host`，宿主缺少 v6 清单会在进入
/// main 前因 comctl32 缺少入口点退出。P04 尚无窗口，但产品二进制先自带同一清单，
/// 避免 P09 接入 GPUI 时遗漏；其他平台没有资源编译步骤，保持空操作。
fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=resources/windows/runba.rc");
    println!("cargo:rerun-if-changed=resources/windows/runba.manifest.xml");

    if env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        embed_resource::compile_for_everything("resources/windows/runba.rc", embed_resource::NONE)
            .manifest_required()
            .expect("the runba host manifest must embed");
    }
}
