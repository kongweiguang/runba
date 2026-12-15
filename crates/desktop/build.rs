// @author kongweiguang

use std::env;
use std::fs;
use std::path::PathBuf;

/// 从 Cargo 版本环境生成 Windows VERSIONINFO 资源内容。
///
/// 资源字符串保留完整的 `CARGO_PKG_VERSION`，确保与 `runba --version` 一致；
/// 数值字段只接受 16 位主/次/修订号，预发布标识不会塞进数值字段，避免 RC 编译失败。
fn render_version_resource(version: &str, major: u16, minor: u16, patch: u16) -> String {
    let escaped = version.replace('\\', "\\\\").replace('"', "\\\"");
    format!(
        "// @author kongweiguang\r\n\
         // 本文件由 build.rs 按 CARGO_PKG_VERSION 生成，避免清单、图标或版本号漂移。\r\n\
         1 VERSIONINFO\r\n\
          FILEVERSION {major},{minor},{patch},0\r\n\
          PRODUCTVERSION {major},{minor},{patch},0\r\n\
          FILEFLAGSMASK 0x3fL\r\n\
          FILEFLAGS 0x0L\r\n\
          FILEOS 0x40004L\r\n\
          FILETYPE 0x1L\r\n\
          FILESUBTYPE 0x0L\r\n\
         BEGIN\r\n\
           BLOCK \"StringFileInfo\"\r\n\
           BEGIN\r\n\
             BLOCK \"040904b0\"\r\n\
             BEGIN\r\n\
               VALUE \"CompanyName\", \"Runba\"\r\n\
               VALUE \"FileDescription\", \"Runba\"\r\n\
               VALUE \"FileVersion\", \"{escaped}\"\r\n\
               VALUE \"InternalName\", \"runba\"\r\n\
               VALUE \"OriginalFilename\", \"runba.exe\"\r\n\
               VALUE \"ProductName\", \"Runba\"\r\n\
               VALUE \"ProductVersion\", \"{escaped}\"\r\n\
             END\r\n\
           END\r\n\
           BLOCK \"VarFileInfo\"\r\n\
           BEGIN\r\n\
             VALUE \"Translation\", 0x409, 1200\r\n\
           END\r\n\
         END\r\n"
    )
}

/// 解析 Cargo 提供的版本号分量；缺失或超出 Windows 16 位范围时回退 0。
///
/// SemVer 保证正常版本分量在 u16 范围内，回退只用于极端自定义构建，避免构建脚本因
/// 意外环境值直接崩溃；字符串版本仍保留原始值供排查。
fn parse_version_component(name: &str) -> u16 {
    env::var(name)
        .ok()
        .and_then(|value| value.parse::<u16>().ok())
        .unwrap_or(0)
}

/// 在 Windows 目标上嵌入图标、版本资源与 P01 已验证的 Common Controls v6 清单。
///
/// GPUI Fast 使用 `windows-manifest-provided-by-host`，宿主缺少 v6 清单会在进入
/// main 前因 comctl32 缺少入口点退出；图标与 VERSIONINFO 复用同一份资源编译，
/// 版本号由 Cargo 包版本生成，避免写死导致升级后资源与 `--version` 不一致。
/// 其他平台没有资源编译步骤，保持空操作。
fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=resources/windows/runba.rc");
    println!("cargo:rerun-if-changed=resources/windows/runba.manifest.xml");
    println!("cargo:rerun-if-changed=resources/windows/runba.ico");
    println!("cargo:rerun-if-env-changed=CARGO_PKG_VERSION");
    println!("cargo:rerun-if-env-changed=CARGO_PKG_VERSION_MAJOR");
    println!("cargo:rerun-if-env-changed=CARGO_PKG_VERSION_MINOR");
    println!("cargo:rerun-if-env-changed=CARGO_PKG_VERSION_PATCH");

    if env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        let version = env::var("CARGO_PKG_VERSION").expect("Cargo 必须提供包版本");
        let major = parse_version_component("CARGO_PKG_VERSION_MAJOR");
        let minor = parse_version_component("CARGO_PKG_VERSION_MINOR");
        let patch = parse_version_component("CARGO_PKG_VERSION_PATCH");
        let out_dir = PathBuf::from(env::var("OUT_DIR").expect("Cargo 必须提供 OUT_DIR"));
        let version_rc = out_dir.join("runba_version.gen.rc");
        fs::write(
            &version_rc,
            render_version_resource(&version, major, minor, patch),
        )
        .expect("必须能写入生成的版本资源文件");

        embed_resource::compile_for_everything("resources/windows/runba.rc", embed_resource::NONE)
            .manifest_required()
            .expect("the runba host manifest, icon and version must embed");
    }
}
