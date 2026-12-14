// @author kongweiguang

use std::{env, process::Command};

/// 把实际编译器版本写进二进制，并在 Windows 上嵌入宿主清单。
///
/// GPUI Fast 使用 `windows-manifest-provided-by-host`，宿主若不提供 Common Controls v6，
/// 进程会在进入 main 前因 comctl32 缺少 `TaskDialogIndirect` 而退出（0xc0000139）。
/// 构建脚本只调用 Cargo 已选定的 `RUSTC` 和项目内的 `.rc`，不修改系统配置。
fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=../../Cargo.lock");
    println!("cargo:rerun-if-changed=resources/windows/runba-p01.rc");
    println!("cargo:rerun-if-changed=resources/windows/runba-p01.manifest.xml");

    if env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        embed_resource::compile_for_everything(
            "resources/windows/runba-p01.rc",
            embed_resource::NONE,
        )
        .manifest_required()
        .expect("the P01 host manifest must embed");
    }

    let rustc = env::var("RUSTC").unwrap_or_else(|_| "rustc".to_owned());
    let version = Command::new(rustc)
        .arg("--version")
        .output()
        .ok()
        .filter(|output| output.status.success())
        .map(|output| String::from_utf8_lossy(&output.stdout).trim().to_owned())
        .filter(|version| !version.is_empty())
        .unwrap_or_else(|| "rustc unknown".to_owned());
    println!("cargo:rustc-env=RUSTC_VERSION={version}");

    for (env_name, package) in [
        ("P01_GPUI_KIT_VERSION", "gpui-kit"),
        ("P01_GPUI_FAST_VERSION", "gpui-fast"),
        ("P01_NSH_PLATFORM_GPUI_VERSION", "nsh-platform-gpui"),
        ("P01_NSH_ENGINE_VERSION", "nsh-engine"),
        ("P01_NSH_BASE_VERSION", "nsh-base"),
        ("P01_QUICKJS_VERSION", "quickjs-jit"),
    ] {
        let version = lock_version(package).unwrap_or_else(|| "unknown".to_owned());
        println!("cargo:rustc-env={env_name}={version}");
    }
}

/// 从 workspace 的 Cargo.lock 读实际锁定版本。
///
/// 报告不能用代码里写死的版本号：这里只读构建时真正参与链接的锁文件，
/// 包名找不到时返回 `None`，由调用方标记为 unknown 而不是伪造版本。
fn lock_version(package: &str) -> Option<String> {
    let manifest_dir = env::var("CARGO_MANIFEST_DIR").ok()?;
    let lock =
        std::fs::read_to_string(std::path::Path::new(&manifest_dir).join("../../Cargo.lock"))
            .ok()?;
    let mut lines = lock.lines();
    while let Some(line) = lines.next() {
        if line != "[[package]]" {
            continue;
        }
        let mut name = None;
        let mut version = None;
        for line in lines.by_ref() {
            if line.is_empty() {
                break;
            }
            if let Some(value) = line.strip_prefix("name = \"") {
                name = value.strip_suffix('"');
            } else if let Some(value) = line.strip_prefix("version = \"") {
                version = value.strip_suffix('"');
            }
        }
        if name == Some(package) {
            return version.map(str::to_owned);
        }
    }
    None
}
