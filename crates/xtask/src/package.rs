// @author kongweiguang

//! P24 发行入口：按本机平台与架构受控构建三件 Release，核对同一构建源与版本后
//! 转交 `packaging/{windows,linux,macos}/package.*` 发行接口 v1，并回读产物校验和。
//!
//! 设计约束：
//! - 只做本机原生目标，不做跨平台交叉打包；未知平台/架构或缺少平台正式路径时明确非零。
//! - 默认仅本地/CI 测试模式；正式模式必须同时具备显式授权环境变量与成组的正式市场/
//!   更新站点公钥配置，任何正式变量出现在默认模式下都直接拒绝，避免误把测试包当正式包。
//! - 不读取或打印任何私钥；平台签名与公证仍由各平台脚本或独立门禁负责。
//! - 纯 std 实现，不引入 Cargo 依赖，因而不改 `Cargo.lock`。

use std::env;
use std::ffi::OsString;
use std::fs::{self, File};
use std::io::{Read, Seek, SeekFrom};
use std::path::{Component, Path, PathBuf};
use std::process::Command;

use crate::{Step, StepFailure, error_line, log_line, run_step};

/// 当前发行 v1 需要一起构建和打包的三件 Release 可执行文件名（Windows 追加 `.exe`）。
const PRODUCT_BINARIES: [&str; 3] = ["runba", "runba-script-worker", "runba-plugin-host"];

/// 正式构建期会改变嵌入配置/签名路径的环境变量；默认测试模式遇到任意一项都拒绝执行。
const FORMAL_ENV_KEYS: [&str; 21] = [
    "RUNBA_FORMAL_RELEASE_AUTHORIZATION",
    "RUNBA_MARKET_URL",
    "RUNBA_MARKET_PUBLIC_KEY",
    "RUNBA_MARKET_PUBLIC_KEY_SHA256",
    "RUNBA_UPDATE_URL",
    "RUNBA_UPDATE_PUBLIC_KEY",
    "RUNBA_UPDATE_PUBLIC_KEY_SHA256",
    "RUNBA_UPDATE_PRIVATE_KEY_PATH",
    "RUNBA_UPDATE_SEQUENCE",
    "RUNBA_WINDOWS_SIGN_SUBJECT",
    "RUNBA_WINDOWS_SIGN_THUMBPRINT",
    "RUNBA_WINDOWS_TIMESTAMP_URL",
    "RUNBA_WINDOWS_SIGN_TOOL",
    "RUNBA_WINDOWS_SIGN_MACHINE_STORE",
    "RUNBA_MACOS_RELEASE",
    "RUNBA_MACOS_SIGN_IDENTITY",
    "RUNBA_MACOS_NOTARY_PROFILE",
    "RUNBA_MACOS_NOTARY_KEY_PATH",
    "RUNBA_MACOS_NOTARY_KEY_ID",
    "RUNBA_MACOS_NOTARY_ISSUER_ID",
    "RUNBA_MACOS_ENTITLEMENTS",
];

/// 共享仓库公开测试材料指纹清单；正式市场/更新预检与 P24u2、P24k2 共用同一文件并拒绝其中全部材料。
const SHARED_TEST_KEY_FINGERPRINTS_TEXT: &str =
    include_str!("../../../packaging/test-key-fingerprints.txt");

/// 支持的桌面平台；枚举只覆盖发行 v1 原生六目标，其他平台在入口处报缺口。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Platform {
    Windows,
    Linux,
    Macos,
}

impl Platform {
    /// 返回 dist 目录、文件名和 CI 元数据统一使用的平台标识。
    fn id(self) -> &'static str {
        match self {
            Self::Windows => "windows",
            Self::Linux => "linux",
            Self::Macos => "macos",
        }
    }

    /// 返回三件可执行文件的平台后缀；Windows 必须带 `.exe`，Unix 保持无后缀。
    fn executable_name(self, stem: &str) -> String {
        if self == Self::Windows {
            format!("{stem}.exe")
        } else {
            stem.to_owned()
        }
    }

    /// 映射到各平台维护者冻结的发行接口 v1 脚本路径。
    fn packaging_script(self) -> &'static str {
        match self {
            Self::Windows => "packaging/windows/package.ps1",
            Self::Linux => "packaging/linux/package.sh",
            Self::Macos => "packaging/macos/package.sh",
        }
    }
}

/// 发行 v1 的本机架构标识；与打包脚本位置参数及 `dist/<platform>-<arch>` 一致。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Arch {
    X64,
    Arm64,
}

impl Arch {
    /// 返回发行目录与脚本参数使用的架构名。
    fn id(self) -> &'static str {
        match self {
            Self::X64 => "x64",
            Self::Arm64 => "arm64",
        }
    }
}

/// 本机原生平台与架构组合。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PackageTarget {
    pub platform: Platform,
    pub arch: Arch,
}

impl PackageTarget {
    /// 计算固定输出目录 `dist/<platform>-<arch>`，不跟随环境变量改写，便于 CI 和回读脚本定位。
    pub fn output_dir(self, root: &Path) -> PathBuf {
        root.join("dist")
            .join(format!("{}-{}", self.platform.id(), self.arch.id()))
    }

    /// 仅使用工作区内默认 `target/release`（由 `--target-dir` 固定）避免 CARGO_TARGET_DIR
    /// 指向其他任务或 `target/soak`。
    pub fn build_dir(self, root: &Path) -> PathBuf {
        let _ = self;
        root.join("target").join("release")
    }
}

/// 打包运行模式；默认本地/CI 测试，正式模式必须显式启用并通过授权与公钥配置预检。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PackageMode {
    LocalTest,
    FormalRelease,
}

/// `cargo xtask package` 的解析后参数。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PackageOptions {
    pub mode: PackageMode,
    pub prebuilt: Option<PathBuf>,
    pub verify_only: bool,
    pub build_only: bool,
}

impl Default for PackageOptions {
    /// 默认只走本地/CI 测试模式，不触碰正式签名或正式站点配置。
    fn default() -> Self {
        Self {
            mode: PackageMode::LocalTest,
            prebuilt: None,
            verify_only: false,
            build_only: false,
        }
    }
}

/// 可携带退出码的打包失败；用法/平台缺口固定 2，外部命令失败透传退出码。
#[derive(Debug)]
pub struct PackageFailure {
    code: i32,
    message: String,
}

impl PackageFailure {
    /// 构造带明确非零退出码的失败，避免各分支无意返回 0。
    fn new(code: i32, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
        }
    }
}

/// 解析 package 子命令参数：拒绝未知项、缺值、重复项和互斥组合，保证调用意图单一。
pub fn parse_options(rest: &[OsString]) -> Result<PackageOptions, String> {
    let mut options = PackageOptions::default();
    let mut saw_formal = false;
    let mut saw_build_only = false;
    let mut index = 0;
    while index < rest.len() {
        let raw = &rest[index];
        let Some(flag) = raw.to_str() else {
            return Err(format!(
                "package 参数不是有效的 UTF-8 文本: {}",
                raw.to_string_lossy()
            ));
        };
        match flag {
            "--formal-release" => {
                if saw_formal {
                    return Err("package 重复指定 `--formal-release`".to_owned());
                }
                saw_formal = true;
                options.mode = PackageMode::FormalRelease;
                index += 1;
            }
            "--build-only" => {
                if saw_build_only {
                    return Err("package 重复指定 `--build-only`".to_owned());
                }
                saw_build_only = true;
                options.build_only = true;
                index += 1;
            }
            "--prebuilt" | "--verify-prebuilt" => {
                if options.prebuilt.is_some() {
                    return Err(
                        "package 的 `--prebuilt` 与 `--verify-prebuilt` 只能指定一次".to_owned(),
                    );
                }
                let Some(value) = rest.get(index + 1) else {
                    return Err(format!("package `{flag}` 缺少目录参数"));
                };
                if value.is_empty() {
                    return Err(format!("package `{flag}` 目录参数不能为空"));
                }
                options.prebuilt = Some(PathBuf::from(value));
                options.verify_only = flag == "--verify-prebuilt";
                index += 2;
            }
            other => {
                return Err(format!(
                    "package 不接受参数 `{other}`；可用 `--formal-release`、`--build-only`、`--prebuilt <目录>`、`--verify-prebuilt <目录>`"
                ));
            }
        }
    }
    if options.build_only && options.prebuilt.is_some() {
        return Err(
            "package 的 `--build-only` 不能与 `--prebuilt`/`--verify-prebuilt` 同时使用".to_owned(),
        );
    }
    Ok(options)
}

/// 把 Rust 主机三元组映射到发行 v1 的六目标；不支持组合返回明确平台缺口，不尝试交叉构建。
pub fn target_from_host(os: &str, arch: &str) -> Result<PackageTarget, String> {
    let platform = match os {
        "windows" => Platform::Windows,
        "linux" => Platform::Linux,
        "macos" => Platform::Macos,
        other => {
            return Err(format!(
                "平台缺口：当前系统 `{other}` 不在发行 v1 六目标（windows/linux/macos × x64/arm64）内，未执行构建或打包。"
            ));
        }
    };
    let arch = match arch {
        "x86_64" => Arch::X64,
        "aarch64" => Arch::Arm64,
        other => {
            return Err(format!(
                "平台缺口：当前架构 `{other}` 不在发行 v1 六目标（windows/linux/macos × x64/arm64）内，未执行构建或打包。"
            ));
        }
    };
    Ok(PackageTarget { platform, arch })
}

/// 纯函数读取 `crates/desktop/Cargo.toml` 的 `[package] version`，拒绝 workspace 继承，
/// 避免打包版本与二进制 `--version` 或文件名漂移。
pub fn parse_desktop_version(manifest_text: &str) -> Result<String, String> {
    let mut in_package = false;
    let mut found: Option<String> = None;
    for raw_line in manifest_text.lines() {
        let line = raw_line.split('#').next().unwrap_or("").trim();
        if line.is_empty() {
            continue;
        }
        if line.starts_with('[') && line.ends_with(']') {
            in_package = line == "[package]";
            continue;
        }
        if !in_package {
            continue;
        }
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        if key.trim() != "version" {
            continue;
        }
        let value = value.trim();
        if value.contains("workspace") {
            return Err("crates/desktop/Cargo.toml 的 version 不能继承 workspace".to_owned());
        }
        let unquoted = value
            .strip_prefix('"')
            .and_then(|rest| rest.strip_suffix('"'))
            .ok_or_else(|| {
                format!("crates/desktop/Cargo.toml 的 version 必须是双引号字符串: {value}")
            })?;
        if found.replace(unquoted.to_owned()).is_some() {
            return Err("crates/desktop/Cargo.toml 重复声明 version".to_owned());
        }
    }
    let version =
        found.ok_or_else(|| "crates/desktop/Cargo.toml 缺少 [package] version".to_owned())?;
    validate_release_version(&version)?;
    Ok(version)
}

/// 校验纯数字 `X.Y.Z` 版本；三个平台脚本共同子集是 macOS 的纯数字格式，Windows 还要求
/// 各段在 0..=65535，提前拒绝可避免构建后才发现打包脚本接口不兼容。
pub fn validate_release_version(version: &str) -> Result<(), String> {
    let parts: Vec<&str> = version.split('.').collect();
    if parts.len() != 3 {
        return Err(format!(
            "发行版本必须是纯数字 X.Y.Z（当前 `{version}`）；发行 v1 不接受预发布或构建后缀"
        ));
    }
    for part in parts {
        if part.is_empty() || !part.bytes().all(|byte| byte.is_ascii_digit()) {
            return Err(format!("发行版本段必须是十进制数字: `{version}`"));
        }
        if part.len() > 1 && part.starts_with('0') {
            return Err(format!("发行版本段不能有前导零: `{version}`"));
        }
        let value: u32 = part
            .parse()
            .map_err(|_| format!("发行版本段超出整数范围: `{version}`"))?;
        if value > 65535 {
            return Err(format!("发行版本段必须在 0..=65535: `{version}`"));
        }
    }
    Ok(())
}

/// 读取桌面 crate 清单版本；这是三件二进制共同的产品版本来源。
fn read_desktop_version(root: &Path) -> Result<String, PackageFailure> {
    let manifest = root.join("crates").join("desktop").join("Cargo.toml");
    let text = fs::read_to_string(&manifest).map_err(|error| {
        PackageFailure::new(
            1,
            format!("无法读取桌面清单 {}: {error}", manifest.display()),
        )
    })?;
    parse_desktop_version(&text).map_err(|message| PackageFailure::new(2, message))
}

/// 把相对路径解析到工作区根并做词法归一，不跟随符号链接；同时拒绝 `target/soak` 与
/// `target/debug`，防止用户误把预构建目录指向常驻长测或调试产物。
fn resolve_checked_dir(root: &Path, path: &Path, label: &str) -> Result<PathBuf, String> {
    let joined = if path.is_absolute() {
        path.to_path_buf()
    } else {
        root.join(path)
    };
    let mut normalized = PathBuf::new();
    for component in joined.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                normalized.pop();
            }
            other => normalized.push(other.as_os_str()),
        }
    }
    let lowered = normalized
        .to_string_lossy()
        .to_ascii_lowercase()
        .replace('\\', "/");
    if lowered.contains("/target/soak/") || lowered.ends_with("/target/soak") {
        return Err(format!(
            "{label} 禁止指向 target/soak：{}",
            normalized.display()
        ));
    }
    if lowered.contains("/target/debug/") || lowered.ends_with("/target/debug") {
        return Err(format!(
            "{label} 只接受 Release 路径，拒绝 target/debug：{}",
            normalized.display()
        ));
    }
    if !normalized.is_absolute() {
        return Err(format!(
            "{label} 必须解析为绝对路径：{}",
            normalized.display()
        ));
    }
    Ok(normalized)
}

/// 发布公网主机校验与 P24u 更新契约保持同一口径：拒绝私有/保留/文档地址、单标签内网主机
/// 和非法域名标签，避免市场或更新 URL 只在构建脚本与发布预检之间出现口径差异。
/// 发布公网主机校验与 P24u 更新契约保持同一口径：拒绝私有/保留/文档/基准/组播地址、
/// 单标签内网主机、非法域名标签以及 IPv4 映射/兼容、NAT64、6to4 私网等 IPv6 绕过形态。
fn validate_public_host(host: &str, variable: &str) -> Result<(), String> {
    let normalized = host.trim_end_matches('.').to_ascii_lowercase();
    if normalized.is_empty() {
        return Err(format!("{variable} 缺少主机名"));
    }
    if normalized == "localhost"
        || normalized.ends_with(".localhost")
        || normalized.ends_with(".test")
        || normalized.ends_with(".invalid")
        || normalized.ends_with(".example")
        || normalized.ends_with(".example.com")
        || normalized.ends_with(".example.net")
        || normalized.ends_with(".example.org")
    {
        return Err(format!("{variable} 不得指向测试、保留或本地主机"));
    }
    let bare = normalized
        .strip_prefix('[')
        .and_then(|rest| rest.strip_suffix(']'))
        .unwrap_or(&normalized);
    if let Ok(ip) = bare.parse::<std::net::IpAddr>() {
        return match ip {
            std::net::IpAddr::V4(v4) if is_forbidden_ipv4(v4) => Err(format!(
                "{variable} 不得指向回环、私有、链路本地或保留 IPv4 地址"
            )),
            std::net::IpAddr::V6(v6) if is_forbidden_ipv6(v6) => Err(format!(
                "{variable} 不得指向回环、私有、链路本地、映射或保留 IPv6 地址"
            )),
            _ => Ok(()),
        };
    }
    if !normalized.contains('.') || normalized.len() > 253 {
        return Err(format!("{variable} 主机名必须是公网域名"));
    }
    for label in normalized.split('.') {
        if label.is_empty()
            || label.len() > 63
            || label.starts_with('-')
            || label.ends_with('-')
            || !label
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
        {
            return Err(format!("{variable} 主机名格式非法"));
        }
    }
    Ok(())
}

/// 判断 IPv4 是否属于回环、私有、链路本地、CGNAT、文档/基准/保留或组播范围，与 P24u2 同口径。
fn is_forbidden_ipv4(v4: std::net::Ipv4Addr) -> bool {
    let octets = v4.octets();
    v4.is_unspecified()
        || v4.is_loopback()
        || v4.is_private()
        || v4.is_link_local()
        || v4.is_broadcast()
        || v4.is_documentation()
        || v4.is_multicast()
        || (octets[0] == 100 && (64..=127).contains(&octets[1]))
        || (octets[0] == 192 && octets[1] == 0)
        || (octets[0] == 198 && matches!(octets[1], 18 | 19))
        || octets[0] >= 224
}

/// 判断 IPv6 是否为回环、ULA、链路本地、站点本地、组播、IPv4 映射/兼容、NAT64 或 6to4 私网形态。
/// 这些映射/内嵌形态可能绕过简单前缀判断，统一失败关闭；公网 IPv6 仍允许。
fn is_forbidden_ipv6(v6: std::net::Ipv6Addr) -> bool {
    if v6.is_unspecified()
        || v6.is_loopback()
        || v6.is_unique_local()
        || v6.is_unicast_link_local()
        || v6.is_multicast()
        || v6.to_ipv4().is_some()
        || v6.to_ipv4_mapped().is_some()
    {
        return true;
    }
    let segments = v6.segments();
    if segments[0] & 0xffc0 == 0xfec0 {
        return true;
    }
    if segments[0..6].iter().all(|segment| *segment == 0) {
        return true;
    }
    if segments[0] == 0x0064
        && segments[1] == 0xff9b
        && segments[2..6].iter().all(|segment| *segment == 0)
    {
        return true;
    }
    if segments[0] == 0x2002 {
        let embedded = std::net::Ipv4Addr::new(
            (segments[1] >> 8) as u8,
            segments[1] as u8,
            (segments[2] >> 8) as u8,
            segments[2] as u8,
        );
        if is_forbidden_ipv4(embedded) {
            return true;
        }
    }
    false
}

/// 构造受控三件 Release 构建步骤：固定三包、`--release --locked --bins`、工作区 `target`
/// 目录，并在执行时移除 `CARGO_BUILD_TARGET` 以确保按本机架构生成到 `target/release`。
fn build_step(root: &Path, target: PackageTarget) -> Step {
    let _ = target;
    let target_dir = root.join("target");
    let target_dir_text = target_dir.to_string_lossy().into_owned();
    let args: Vec<String> = vec![
        "build".to_owned(),
        "--release".to_owned(),
        "--locked".to_owned(),
        "--target-dir".to_owned(),
        target_dir_text,
        "-p".to_owned(),
        "runba-desktop".to_owned(),
        "-p".to_owned(),
        "runba-plugin-host".to_owned(),
        "-p".to_owned(),
        "runba-script-runtime".to_owned(),
        "--bins".to_owned(),
    ];
    let mut step = Step::new_owned(root, "cargo", args);
    step.remove_env.push("CARGO_BUILD_TARGET".to_owned());
    step
}

/// 构造平台发行接口 v1 打包命令；Windows 使用 `pwsh -NoProfile -File` 命名参数，
/// Linux/macOS 使用位置参数，路径一律传绝对路径以满足脚本契约。正式模式额外把
/// `formal-release` 传给 Windows（-ReleaseMode）与 Linux（第五个位置参数），本地测试保持旧参数。
fn package_step(
    root: &Path,
    target: PackageTarget,
    bin_dir: &Path,
    out_dir: &Path,
    version: &str,
    mode: PackageMode,
) -> Step {
    let script = root.join(target.platform.packaging_script());
    let script_text = script.to_string_lossy().into_owned();
    let bin_text = bin_dir.to_string_lossy().into_owned();
    let out_text = out_dir.to_string_lossy().into_owned();
    match target.platform {
        Platform::Windows => {
            let mut args = vec![
                "-NoProfile".to_owned(),
                "-File".to_owned(),
                script_text,
                "-BinDir".to_owned(),
                bin_text,
                "-OutDir".to_owned(),
                out_text,
                "-Version".to_owned(),
                version.to_owned(),
                "-Arch".to_owned(),
                target.arch.id().to_owned(),
            ];
            if mode == PackageMode::FormalRelease {
                args.push("-ReleaseMode".to_owned());
                args.push("formal-release".to_owned());
            }
            Step::new_owned(root, "pwsh", args)
        }
        Platform::Linux => {
            let mut args = vec![
                script_text,
                bin_text,
                out_text,
                version.to_owned(),
                target.arch.id().to_owned(),
            ];
            if mode == PackageMode::FormalRelease {
                args.push("formal-release".to_owned());
            }
            Step::new_owned(root, "bash", args)
        }
        Platform::Macos => {
            let args = vec![
                script_text,
                bin_text,
                out_text,
                version.to_owned(),
                target.arch.id().to_owned(),
            ];
            Step::new_owned(root, "bash", args)
        }
    }
}

/// 从文件头验证三件可执行格式与本机目标架构一致；在打包脚本前提前暴露错架构/通用二进制，
/// 同时为 `--verify-prebuilt` 提供不启动重型工具的快速负测能力。
pub fn validate_binary_format(
    path: &Path,
    target: PackageTarget,
    label: &str,
) -> Result<(), String> {
    let metadata = fs::symlink_metadata(path)
        .map_err(|error| format!("{label} 无法读取元数据 {}: {error}", path.display()))?;
    if metadata.file_type().is_symlink() {
        return Err(format!("{label} 不能是符号链接：{}", path.display()));
    }
    if !metadata.file_type().is_file() {
        return Err(format!("{label} 不是普通文件：{}", path.display()));
    }
    if metadata.len() == 0 {
        return Err(format!("{label} 为空文件：{}", path.display()));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if metadata.permissions().mode() & 0o111 == 0 {
            return Err(format!(
                "{label} 不可执行（缺少执行位）：{}",
                path.display()
            ));
        }
    }
    match target.platform {
        Platform::Windows => validate_pe(path, target.arch, label),
        Platform::Linux => validate_elf(path, target.arch, label),
        Platform::Macos => validate_macho(path, target.arch, label),
    }
}

/// 解析 PE32+ 头并核对 machine 与可执行标志，拒绝 DLL、32 位或错架构文件。
fn validate_pe(path: &Path, arch: Arch, label: &str) -> Result<(), String> {
    let mut file = File::open(path)
        .map_err(|error| format!("{label} 无法打开 {}: {error}", path.display()))?;
    let mut dos = [0u8; 0x40];
    file.read_exact(&mut dos)
        .map_err(|_| format!("{label} 文件过小，不是有效 PE：{}", path.display()))?;
    if &dos[0..2] != b"MZ" {
        return Err(format!("{label} 缺少 MZ 头：{}", path.display()));
    }
    let pe_offset = u32::from_le_bytes([dos[0x3c], dos[0x3d], dos[0x3e], dos[0x3f]]) as u64;
    file.seek(SeekFrom::Start(pe_offset))
        .map_err(|error| format!("{label} 无法定位 PE 头: {error}"))?;
    let mut header = [0u8; 26];
    file.read_exact(&mut header)
        .map_err(|_| format!("{label} PE 头截断：{}", path.display()))?;
    if &header[0..4] != b"PE\0\0" {
        return Err(format!("{label} 缺少 PE 签名：{}", path.display()));
    }
    let machine = u16::from_le_bytes([header[4], header[5]]);
    let expected = match arch {
        Arch::X64 => 0x8664,
        Arch::Arm64 => 0xAA64,
    };
    if machine != expected {
        return Err(format!(
            "{label} PE 架构不匹配：期望 0x{expected:04X}（{}），实际 0x{machine:04X}：{}",
            arch.id(),
            path.display()
        ));
    }
    let characteristics = u16::from_le_bytes([header[22], header[23]]);
    if characteristics & 0x2000 != 0 {
        return Err(format!(
            "{label} 是 DLL 而不是可执行文件：{}",
            path.display()
        ));
    }
    let magic = u16::from_le_bytes([header[24], header[25]]);
    if magic != 0x20B {
        return Err(format!(
            "{label} 不是 PE32+ 64 位可执行文件：{}",
            path.display()
        ));
    }
    Ok(())
}

/// 解析 ELF64 小端头并核对 e_type 与 e_machine，拒绝 32 位、错端序或错架构。
fn validate_elf(path: &Path, arch: Arch, label: &str) -> Result<(), String> {
    let mut file = File::open(path)
        .map_err(|error| format!("{label} 无法打开 {}: {error}", path.display()))?;
    let mut header = [0u8; 64];
    file.read_exact(&mut header)
        .map_err(|_| format!("{label} 文件过小，不是有效 ELF64：{}", path.display()))?;
    if &header[0..4] != b"\x7fELF" {
        return Err(format!("{label} 缺少 ELF 魔数：{}", path.display()));
    }
    if header[4] != 2 || header[5] != 1 {
        return Err(format!("{label} 必须是 ELF64 小端文件：{}", path.display()));
    }
    let e_type = u16::from_le_bytes([header[16], header[17]]);
    if e_type != 2 && e_type != 3 {
        return Err(format!(
            "{label} 不是可执行 ELF（e_type={e_type}）：{}",
            path.display()
        ));
    }
    let e_machine = u16::from_le_bytes([header[18], header[19]]);
    let expected = match arch {
        Arch::X64 => 62,
        Arch::Arm64 => 183,
    };
    if e_machine != expected {
        return Err(format!(
            "{label} ELF 架构不匹配：期望 {expected}（{}），实际 {e_machine}：{}",
            arch.id(),
            path.display()
        ));
    }
    Ok(())
}

/// 解析 64 位 Mach-O 头并核对 cputype/filetype，拒绝 fat 通用二进制、错架构与 arm64e。
fn validate_macho(path: &Path, arch: Arch, label: &str) -> Result<(), String> {
    let mut file = File::open(path)
        .map_err(|error| format!("{label} 无法打开 {}: {error}", path.display()))?;
    let mut header = [0u8; 32];
    file.read_exact(&mut header)
        .map_err(|_| format!("{label} 文件过小，不是有效 Mach-O：{}", path.display()))?;
    let magic = u32::from_le_bytes([header[0], header[1], header[2], header[3]]);
    if magic == 0xCAFEBABE || magic == 0xBEBAFECA {
        return Err(format!(
            "{label} 拒绝通用 fat Mach-O，必须是单一架构：{}",
            path.display()
        ));
    }
    if magic != 0xFEEDFACF {
        return Err(format!("{label} 不是 64 位小端 Mach-O：{}", path.display()));
    }
    let cpu_type = u32::from_le_bytes([header[4], header[5], header[6], header[7]]);
    let cpu_subtype = u32::from_le_bytes([header[8], header[9], header[10], header[11]]);
    let expected = match arch {
        Arch::X64 => 0x0100_0007,
        Arch::Arm64 => 0x0100_000C,
    };
    if cpu_type != expected {
        return Err(format!(
            "{label} Mach-O 架构不匹配：期望 0x{expected:08X}（{}），实际 0x{cpu_type:08X}：{}",
            arch.id(),
            path.display()
        ));
    }
    if arch == Arch::Arm64 && cpu_subtype & 0x00FF_FFFF == 2 {
        return Err(format!(
            "{label} 拒绝 arm64e，必须是 arm64：{}",
            path.display()
        ));
    }
    let file_type = u32::from_le_bytes([header[12], header[13], header[14], header[15]]);
    if file_type != 2 {
        return Err(format!(
            "{label} 不是 Mach-O 可执行文件（filetype={file_type}）：{}",
            path.display()
        ));
    }
    Ok(())
}

/// 生产环境探测主二进制 `--version` 输出；只执行无参数副作用的自查命令并读取标准输出。
fn probe_version_with_process(runba: &Path) -> Result<String, String> {
    let output = Command::new(runba)
        .arg("--version")
        .output()
        .map_err(|error| format!("无法启动 `{} --version`: {error}", runba.display()))?;
    if !output.status.success() {
        return Err(format!(
            "`{} --version` 失败（退出码 {:?}）：{}",
            runba.display(),
            output.status.code(),
            String::from_utf8_lossy(&output.stderr).trim()
        ));
    }
    let stdout = String::from_utf8(output.stdout)
        .map_err(|_| format!("`{} --version` 输出不是 UTF-8", runba.display()))?;
    Ok(stdout.trim().to_owned())
}

/// 验证同一目录三件可执行文件：格式/架构、普通非链接文件、产品版本与桌面清单一致。
/// 测试注入 `probe` 以在不启动真实构建产物的情况下覆盖版本不匹配与缺件分支。
fn validate_three_binaries(
    target: PackageTarget,
    bin_dir: &Path,
    version: &str,
    probe: &mut dyn FnMut(&Path) -> Result<String, String>,
) -> Result<(), String> {
    let metadata = fs::symlink_metadata(bin_dir).map_err(|error| {
        format!(
            "Release 二进制目录不存在或不可读 {}: {error}",
            bin_dir.display()
        )
    })?;
    if !metadata.is_dir() {
        return Err(format!("Release 二进制路径不是目录：{}", bin_dir.display()));
    }
    for stem in PRODUCT_BINARIES {
        let name = target.platform.executable_name(stem);
        let path = bin_dir.join(&name);
        validate_binary_format(&path, target, &name)?;
    }
    let runba_name = target.platform.executable_name("runba");
    let runba_path = bin_dir.join(&runba_name);
    let output = probe(&runba_path)?;
    let expected = format!("runba {version}");
    if output != expected {
        return Err(format!(
            "主程序版本不匹配：期望 `{expected}`，实际 `{output}`（{}）",
            runba_path.display()
        ));
    }
    Ok(())
}

/// 正式市场与更新站点配置预检结果；不保存/打印原始公钥或授权令牌，只保留公开标识。
#[derive(Debug, PartialEq, Eq)]
struct FormalConfigSummary {
    market_fingerprint: String,
    market_key_id: String,
    update_fingerprint: String,
    update_key_id: String,
}

/// 解析 Minisign 兼容公钥文本（两行 `.pub` 或单行 Base64），核对 42 字节布局、key id 派生
/// 与已知测试公钥拒绝；返回小写 SHA-256 指纹与展示序 key id。
fn parse_minisign_public_key(text: &str, variable: &str) -> Result<(String, String), String> {
    let trimmed = text.trim();
    if trimmed.is_empty() || trimmed.len() > 4096 {
        return Err(format!(
            "{variable} 必须是非空且不超过 4096 字节的 Minisign 公钥文本"
        ));
    }
    if trimmed.contains('\0') || trimmed.starts_with('\u{feff}') {
        return Err(format!("{variable} 含 NUL 或 BOM"));
    }
    let normalized = trimmed.replace("\r\n", "\n");
    let lines: Vec<&str> = normalized.lines().collect();
    let encoded = match lines.as_slice() {
        [encoded] => *encoded,
        [comment, encoded] => {
            let Some(body) = comment.strip_prefix("untrusted comment: ") else {
                return Err(format!(
                    "{variable} 公钥首行缺少 `untrusted comment: ` 前缀"
                ));
            };
            if body.is_empty() || !body.bytes().all(|byte| (0x20..=0x7E).contains(&byte)) {
                return Err(format!("{variable} untrusted comment 只能包含可打印 ASCII"));
            }
            *encoded
        }
        _ => return Err(format!("{variable} 必须是单行 Base64 或两行 .pub 文本")),
    };
    let blob = decode_base64_strict(encoded, variable)?;
    if blob.len() != 42 {
        return Err(format!(
            "{variable} 公钥块必须是 42 字节，实际 {} 字节",
            blob.len()
        ));
    }
    if &blob[0..2] != b"Ed" {
        return Err(format!("{variable} 公钥算法标签必须是 Ed"));
    }
    let declared_key_id = &blob[2..10];
    let public_key: [u8; 32] = blob[10..42]
        .try_into()
        .map_err(|_| format!("{variable} 公钥材料长度非法"))?;
    let digest = sha256(&public_key);
    let derived_key_id = &digest[0..8];
    if declared_key_id != derived_key_id {
        return Err(format!("{variable} 公钥块 key id 与公钥摘要不一致"));
    }
    let fingerprint = hex_lower(&digest);
    let known = parse_shared_test_key_fingerprints(SHARED_TEST_KEY_FINGERPRINTS_TEXT)
        .map_err(|error| format!("{variable} 共用测试指纹清单非法：{error}"))?;
    if known.iter().any(|entry| entry == &fingerprint) {
        return Err(format!(
            "{variable} 是仓库公开测试材料（packaging/test-key-fingerprints.txt），正式构建拒绝使用测试密钥"
        ));
    }
    let mut key_id_le = [0u8; 8];
    key_id_le.copy_from_slice(declared_key_id);
    let key_id = format!("{:016X}", u64::from_le_bytes(key_id_le));
    Ok((fingerprint, key_id))
}

/// 严格 Base64 解码（校验字符集、长度、补位与规范重编码），避免宽松解码接受非法公钥。
fn decode_base64_strict(input: &str, label: &str) -> Result<Vec<u8>, String> {
    let bytes = input.as_bytes();
    if bytes.is_empty() || !bytes.len().is_multiple_of(4) {
        return Err(format!(
            "{label} 不是规范 Base64（长度必须为非零 4 的倍数）"
        ));
    }
    let mut output = Vec::with_capacity(bytes.len() / 4 * 3);
    let mut padding = 0usize;
    let (chunks, _) = bytes.as_chunks::<4>();
    let total_chunks = chunks.len();
    for (index, chunk) in chunks.iter().enumerate() {
        let last = index + 1 == total_chunks;
        let mut values = [0u8; 4];
        for (position, &byte) in chunk.iter().enumerate() {
            if byte == b'=' {
                if !last || position < 2 {
                    return Err(format!("{label} 的 Base64 补位位置非法"));
                }
                padding += 1;
                values[position] = 0;
                continue;
            }
            if padding > 0 {
                return Err(format!("{label} 的 Base64 补位后仍有数据"));
            }
            values[position] = match byte {
                b'A'..=b'Z' => byte - b'A',
                b'a'..=b'z' => byte - b'a' + 26,
                b'0'..=b'9' => byte - b'0' + 52,
                b'+' => 62,
                b'/' => 63,
                _ => return Err(format!("{label} 含非 Base64 字符")),
            };
        }
        if padding > 2 {
            return Err(format!("{label} 的 Base64 补位超过 2 个"));
        }
        let combined = ((values[0] as u32) << 18)
            | ((values[1] as u32) << 12)
            | ((values[2] as u32) << 6)
            | values[3] as u32;
        output.push((combined >> 16) as u8);
        if padding < 2 {
            output.push((combined >> 8) as u8);
        }
        if padding == 0 {
            output.push(combined as u8);
        }
    }
    let reencoded = encode_base64(&output);
    if reencoded != input {
        return Err(format!("{label} 的 Base64 非规范（含非零补位或错误编码）"));
    }
    Ok(output)
}

/// 规范 Base64 编码，仅用于严格解码后的往返校验与测试夹具。
fn encode_base64(input: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut output = String::with_capacity(input.len().div_ceil(3) * 4);
    for chunk in input.chunks(3) {
        let b0 = chunk[0] as u32;
        let b1 = chunk.get(1).copied().unwrap_or(0) as u32;
        let b2 = chunk.get(2).copied().unwrap_or(0) as u32;
        let combined = (b0 << 16) | (b1 << 8) | b2;
        output.push(TABLE[((combined >> 18) & 0x3F) as usize] as char);
        output.push(TABLE[((combined >> 12) & 0x3F) as usize] as char);
        if chunk.len() > 1 {
            output.push(TABLE[((combined >> 6) & 0x3F) as usize] as char);
        } else {
            output.push('=');
        }
        if chunk.len() > 2 {
            output.push(TABLE[(combined & 0x3F) as usize] as char);
        } else {
            output.push('=');
        }
    }
    output
}

/// 把字节数组格式化为小写十六进制字符串，供公钥指纹与测试断言共用。
fn hex_lower(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

/// 校验正式市场/更新站点 HTTPS 基础地址：必须公网 HTTPS，无凭据/查询/片段，且不能是
/// 测试/保留域或本地/私有地址；与插件中心构建期规则保持同一安全边界。
fn validate_public_https_url(variable: &str, value: &str) -> Result<(), String> {
    let trimmed = value.trim();
    if trimmed.chars().count() > 2048 {
        return Err(format!("{variable} 超过 2048 字符上限"));
    }
    if trimmed
        .chars()
        .any(|character| character.is_control() || character.is_whitespace())
    {
        return Err(format!("{variable} 不得包含控制字符或内部空白"));
    }
    let Some(rest) = trimmed
        .get(..8)
        .filter(|prefix| prefix.eq_ignore_ascii_case("https://"))
        .map(|_| &trimmed[8..])
    else {
        return Err(format!("{variable} 必须使用 https 协议"));
    };
    if rest.is_empty() {
        return Err(format!("{variable} 缺少主机名"));
    }
    if rest.contains('?') || rest.contains('#') {
        return Err(format!("{variable} 不得包含查询串或片段"));
    }
    let authority = rest.split('/').next().unwrap_or("");
    if authority.is_empty() {
        return Err(format!("{variable} 缺少主机名"));
    }
    if authority.contains('@') {
        return Err(format!("{variable} 不得内嵌用户名或密码"));
    }
    let (host, port) = if let Some(after_bracket) = authority.strip_prefix('[') {
        let Some(end) = after_bracket.find(']') else {
            return Err(format!("{variable} IPv6 主机缺少右括号"));
        };
        let host = &after_bracket[..end];
        let remainder = &after_bracket[end + 1..];
        let port = if remainder.is_empty() {
            None
        } else if let Some(port) = remainder.strip_prefix(':') {
            Some(port)
        } else {
            return Err(format!("{variable} 主机格式非法"));
        };
        (host, port)
    } else if let Some((host, port)) = authority.split_once(':') {
        if port.is_empty() || !port.bytes().all(|byte| byte.is_ascii_digit()) {
            return Err(format!("{variable} 端口必须是数字"));
        }
        (host, Some(port))
    } else {
        (authority, None)
    };
    if let Some(port) = port {
        let parsed: u16 = port
            .parse()
            .map_err(|_| format!("{variable} 端口超出 1..=65535"))?;
        if parsed == 0 {
            return Err(format!("{variable} 端口超出 1..=65535"));
        }
    }
    validate_public_host(host, variable)
}

/// 读取并去除空白的可选环境变量，纯空白视为未设置，与插件中心构建期配置一致。
fn non_empty_trimmed(value: Option<String>) -> Option<String> {
    value
        .map(|text| text.trim().to_owned())
        .filter(|text| !text.is_empty())
}

/// 正式发行配置预检：要求独立授权标记、成组且合法的正式市场配置（含独立指纹）、
/// 以及预留的 `RUNBA_UPDATE_URL` + `RUNBA_UPDATE_PUBLIC_KEY` 成对更新配置。
fn validate_formal_config(
    env_lookup: &dyn Fn(&str) -> Option<String>,
) -> Result<FormalConfigSummary, String> {
    if non_empty_trimmed(env_lookup("RUNBA_FORMAL_RELEASE_AUTHORIZATION")).is_none() {
        return Err(
            "缺少 RUNBA_FORMAL_RELEASE_AUTHORIZATION；正式发行必须由受保护环境和独立显式授权提供，默认仅本地/CI测试"
                .to_owned(),
        );
    }

    let market_url = non_empty_trimmed(env_lookup("RUNBA_MARKET_URL"));
    let market_key = non_empty_trimmed(env_lookup("RUNBA_MARKET_PUBLIC_KEY"));
    let market_fingerprint_env = non_empty_trimmed(env_lookup("RUNBA_MARKET_PUBLIC_KEY_SHA256"));
    let market_present = usize::from(market_url.is_some())
        + usize::from(market_key.is_some())
        + usize::from(market_fingerprint_env.is_some());
    if market_present != 3 {
        return Err(
            "RUNBA_MARKET_URL、RUNBA_MARKET_PUBLIC_KEY 与 RUNBA_MARKET_PUBLIC_KEY_SHA256 必须同时配置或同时留空"
                .to_owned(),
        );
    }
    let market_url = market_url.expect("已确认三项存在");
    let market_key = market_key.expect("已确认三项存在");
    let market_fingerprint_env = market_fingerprint_env.expect("已确认三项存在");
    validate_public_https_url("RUNBA_MARKET_URL", &market_url)?;
    let (market_fingerprint, market_key_id) =
        parse_minisign_public_key(&market_key, "RUNBA_MARKET_PUBLIC_KEY")?;
    if market_fingerprint_env.len() != 64
        || !market_fingerprint_env
            .bytes()
            .all(|byte| byte.is_ascii_hexdigit())
    {
        return Err("RUNBA_MARKET_PUBLIC_KEY_SHA256 必须是 64 位十六进制 SHA-256 指纹".to_owned());
    }
    if market_fingerprint_env.to_ascii_lowercase() != market_fingerprint {
        return Err(
            "RUNBA_MARKET_PUBLIC_KEY_SHA256 与内置公钥指纹不一致；拒绝半可信配置".to_owned(),
        );
    }

    let Some(update_url) = non_empty_trimmed(env_lookup("RUNBA_UPDATE_URL")) else {
        return Err(
            "正式发行缺少 RUNBA_UPDATE_URL（与 RUNBA_UPDATE_PUBLIC_KEY、RUNBA_UPDATE_PUBLIC_KEY_SHA256 必须同时配置）"
                .to_owned(),
        );
    };
    let Some(update_key) = non_empty_trimmed(env_lookup("RUNBA_UPDATE_PUBLIC_KEY")) else {
        return Err(
            "正式发行缺少 RUNBA_UPDATE_PUBLIC_KEY（与 RUNBA_UPDATE_URL、RUNBA_UPDATE_PUBLIC_KEY_SHA256 必须同时配置）"
                .to_owned(),
        );
    };
    let Some(update_fingerprint_env) =
        non_empty_trimmed(env_lookup("RUNBA_UPDATE_PUBLIC_KEY_SHA256"))
    else {
        return Err(
            "正式发行缺少 RUNBA_UPDATE_PUBLIC_KEY_SHA256（与 RUNBA_UPDATE_URL、RUNBA_UPDATE_PUBLIC_KEY 必须同时配置）"
                .to_owned(),
        );
    };
    validate_public_https_url("RUNBA_UPDATE_URL", &update_url)?;
    let (update_fingerprint, update_key_id) =
        parse_minisign_public_key(&update_key, "RUNBA_UPDATE_PUBLIC_KEY")?;
    if update_fingerprint_env.len() != 64
        || !update_fingerprint_env
            .bytes()
            .all(|byte| byte.is_ascii_hexdigit())
    {
        return Err("RUNBA_UPDATE_PUBLIC_KEY_SHA256 必须是 64 位十六进制 SHA-256 指纹".to_owned());
    }
    if update_fingerprint_env.to_ascii_lowercase() != update_fingerprint {
        return Err(format!(
            "RUNBA_UPDATE_PUBLIC_KEY_SHA256 与内置公钥指纹不一致：期望 {}，实际 {}",
            update_fingerprint_env.to_ascii_lowercase(),
            update_fingerprint
        ));
    }

    Ok(FormalConfigSummary {
        market_fingerprint,
        market_key_id,
        update_fingerprint,
        update_key_id,
    })
}

/// 校验 macOS 正式发行配置是否足以让平台脚本进入 formal-release，避免 `--formal-release`
/// 在缺证书/公证凭据时仍产出 local-test 却返回成功。
fn validate_macos_formal_env(env_lookup: &dyn Fn(&str) -> Option<String>) -> Result<(), String> {
    let release = non_empty_trimmed(env_lookup("RUNBA_MACOS_RELEASE"));
    if release.as_deref() != Some("1") {
        return Err("正式 macOS 发行要求 RUNBA_MACOS_RELEASE=1，不能回退 local-test".to_owned());
    }
    let identity = non_empty_trimmed(env_lookup("RUNBA_MACOS_SIGN_IDENTITY")).ok_or_else(|| {
        "正式 macOS 发行缺少 RUNBA_MACOS_SIGN_IDENTITY（Developer ID Application）".to_owned()
    })?;
    if !identity.contains("Developer ID Application") {
        return Err(
            "RUNBA_MACOS_SIGN_IDENTITY 必须包含 Developer ID Application，拒绝 ad-hoc 或 Apple Development"
                .to_owned(),
        );
    }
    let profile = non_empty_trimmed(env_lookup("RUNBA_MACOS_NOTARY_PROFILE"));
    let key_path = non_empty_trimmed(env_lookup("RUNBA_MACOS_NOTARY_KEY_PATH"));
    let key_id = non_empty_trimmed(env_lookup("RUNBA_MACOS_NOTARY_KEY_ID"));
    let issuer_id = non_empty_trimmed(env_lookup("RUNBA_MACOS_NOTARY_ISSUER_ID"));
    let api_any = key_path.is_some() || key_id.is_some() || issuer_id.is_some();
    if profile.is_some() && api_any {
        return Err("RUNBA_MACOS_NOTARY_PROFILE 与 API 密钥三件套只能二选一".to_owned());
    }
    if profile.is_none() {
        if !api_any {
            return Err(
                "正式 macOS 发行缺少公证凭据：需要 RUNBA_MACOS_NOTARY_PROFILE 或成组 API 三件套"
                    .to_owned(),
            );
        }
        if key_path.is_none() || key_id.is_none() || issuer_id.is_none() {
            return Err("RUNBA_MACOS_NOTARY_KEY_PATH/KEY_ID/ISSUER_ID 必须同时配置".to_owned());
        }
        let path = Path::new(key_path.as_deref().unwrap_or(""));
        if !path.is_absolute() || !path.is_file() {
            return Err(
                "RUNBA_MACOS_NOTARY_KEY_PATH 必须是已存在密钥文件的绝对路径（不读取内容）"
                    .to_owned(),
            );
        }
    }
    if let Some(entitlements) = non_empty_trimmed(env_lookup("RUNBA_MACOS_ENTITLEMENTS")) {
        let path = PathBuf::from(&entitlements);
        if !path.is_absolute() || !path.is_file() {
            return Err("RUNBA_MACOS_ENTITLEMENTS 必须是存在的绝对文件路径".to_owned());
        }
    }
    Ok(())
}

/// 校验 Windows 正式发行所需的外部签名身份标识与证书指纹；本入口不接触私钥，
/// 只核对公开标识供独立 signing-gate 使用。
fn validate_windows_formal_env(env_lookup: &dyn Fn(&str) -> Option<String>) -> Result<(), String> {
    if non_empty_trimmed(env_lookup("RUNBA_WINDOWS_SIGN_SUBJECT")).is_none() {
        return Err(
            "正式 Windows 发行缺少 RUNBA_WINDOWS_SIGN_SUBJECT；外部签名身份须在独立授权环境配置"
                .to_owned(),
        );
    }
    let raw = non_empty_trimmed(env_lookup("RUNBA_WINDOWS_SIGN_THUMBPRINT"))
        .ok_or_else(|| "正式 Windows 发行缺少 RUNBA_WINDOWS_SIGN_THUMBPRINT".to_owned())?;
    let normalized: String = raw
        .chars()
        .filter(|character| character.is_ascii_hexdigit())
        .collect::<String>()
        .to_ascii_uppercase();
    if normalized.len() < 40 || normalized.len() > 64 || !normalized.len().is_multiple_of(2) {
        return Err("RUNBA_WINDOWS_SIGN_THUMBPRINT 必须是 40–64 位十六进制证书指纹".to_owned());
    }
    let timestamp_url =
        non_empty_trimmed(env_lookup("RUNBA_WINDOWS_TIMESTAMP_URL")).ok_or_else(|| {
            "正式 Windows 发行缺少 RUNBA_WINDOWS_TIMESTAMP_URL；时间戳服务只能由受控执行器显式配置"
                .to_owned()
        })?;
    validate_public_https_url("RUNBA_WINDOWS_TIMESTAMP_URL", &timestamp_url)?;
    Ok(())
}

/// 按模式和平台校验环境：默认本地测试禁止出现任何正式配置，正式模式先验授权/公钥配置，
/// 再核对平台正式路径；Linux v1 无签名实现时明确返回平台缺口。
fn validate_mode_environment(
    target: PackageTarget,
    mode: PackageMode,
    env_lookup: &dyn Fn(&str) -> Option<String>,
) -> Result<Option<FormalConfigSummary>, PackageFailure> {
    match mode {
        PackageMode::LocalTest => {
            if let Some(key) = FORMAL_ENV_KEYS
                .iter()
                .find(|key| non_empty_trimmed(env_lookup(key)).is_some())
            {
                return Err(PackageFailure::new(
                    2,
                    format!(
                        "检测到正式发行环境变量 `{key}`；默认仅本地/CI测试，必须显式传 `--formal-release` 并具备独立授权，拒绝把正式配置混入测试包。"
                    ),
                ));
            }
            Ok(None)
        }
        PackageMode::FormalRelease => {
            let summary = validate_formal_config(env_lookup).map_err(|message| {
                PackageFailure::new(2, format!("正式发行预检失败：{message}"))
            })?;
            match target.platform {
                Platform::Linux => {
                    // Linux v1 无平台包内签名能力，正式交付通过受控执行器外部签名并生成
                    // P24u 更新清单（含 Linux 制品摘要）实现可验证分发；构建/打包预检不拦截。
                }
                Platform::Windows => {
                    validate_windows_formal_env(env_lookup).map_err(|message| {
                        PackageFailure::new(2, format!("正式发行预检失败：{message}"))
                    })?
                }
                Platform::Macos => validate_macos_formal_env(env_lookup).map_err(|message| {
                    PackageFailure::new(2, format!("正式发行预检失败：{message}"))
                })?,
            }
            let watermark = format!(
                "正式发行预检通过（市场公钥 key={} 指纹={}，更新公钥 key={} 指纹={}）；平台签名/公证与可验证分发由对应脚本、受控执行器或独立门禁继续验证。",
                summary.market_key_id,
                summary.market_fingerprint,
                summary.update_key_id,
                summary.update_fingerprint
            );
            log_line(&format!("[xtask] {watermark}"));
            Ok(Some(summary))
        }
    }
}

/// 返回平台发行 v1 应产出的固定文件名清单，用于打包后回读：正式仅为安装版
/// （Windows setup.exe、Linux DEB、macOS DMG 与必要校验/清单），本地测试保留便携 ZIP/AppImage。
fn expected_output_files(target: PackageTarget, version: &str, mode: PackageMode) -> Vec<String> {
    let platform = target.platform.id();
    let arch = target.arch.id();
    match target.platform {
        Platform::Windows => {
            if mode == PackageMode::FormalRelease {
                vec![
                    format!("Runba-{version}-{platform}-{arch}-setup.exe"),
                    format!("Runba-{version}-{platform}-{arch}-manifest.json"),
                    "SHA256SUMS.txt".to_owned(),
                ]
            } else {
                vec![
                    format!("Runba-{version}-{platform}-{arch}-setup.exe"),
                    format!("Runba-{version}-{platform}-{arch}-portable.zip"),
                    format!("Runba-{version}-{platform}-{arch}-manifest.json"),
                    "SHA256SUMS.txt".to_owned(),
                ]
            }
        }
        Platform::Linux => {
            if mode == PackageMode::FormalRelease {
                vec![
                    format!("Runba-{version}-{platform}-{arch}.deb"),
                    format!("Runba-{version}-{platform}-{arch}.deb.sha256"),
                    "SHA256SUMS".to_owned(),
                ]
            } else {
                vec![
                    format!("Runba-{version}-{platform}-{arch}.AppImage"),
                    format!("Runba-{version}-{platform}-{arch}.deb"),
                    format!("Runba-{version}-{platform}-{arch}.AppImage.sha256"),
                    format!("Runba-{version}-{platform}-{arch}.deb.sha256"),
                    "SHA256SUMS".to_owned(),
                ]
            }
        }
        Platform::Macos => vec![
            format!("Runba-{version}-{platform}-{arch}.dmg"),
            format!("Runba-{version}-{platform}-{arch}.dmg.sha256"),
            format!("Runba-{version}-{platform}-{arch}.manifest.json"),
        ],
    }
}

/// 正式模式下拒绝输出目录残留便携 ZIP、AppImage 或单独 app 压缩包，防止只在下载页过滤。
fn ensure_formal_installer_only_outputs(
    target: PackageTarget,
    out_dir: &Path,
) -> Result<(), String> {
    let entries = fs::read_dir(out_dir)
        .map_err(|error| format!("无法读取输出目录 {}: {error}", out_dir.display()))?;
    for entry in entries {
        let entry = entry.map_err(|error| format!("遍历输出目录失败: {error}"))?;
        let name = entry.file_name().to_string_lossy().to_ascii_lowercase();
        let forbidden = match target.platform {
            Platform::Windows => name.ends_with("-portable.zip"),
            Platform::Linux => name.ends_with(".appimage") || name.ends_with(".appimage.sha256"),
            Platform::Macos => name.ends_with(".app.zip"),
        };
        if forbidden {
            return Err(format!(
                "正式安装版输出不得包含非安装版产物：{}",
                entry.path().display()
            ));
        }
    }
    Ok(())
}

/// 解析标准 `sha256sum`/`shasum -a 256` 校验文件并回读实际文件摘要；拒绝绝对路径、分隔符、
/// 父目录穿越与重复条目，确保校验文件本身不能把读取引向输出目录之外。
fn verify_checksum_file(out_dir: &Path, checksum_name: &str) -> Result<usize, String> {
    let checksum_path = out_dir.join(checksum_name);
    let metadata = fs::symlink_metadata(&checksum_path)
        .map_err(|error| format!("缺少校验文件 {checksum_name}: {error}"))?;
    if metadata.file_type().is_symlink() || !metadata.file_type().is_file() {
        return Err(format!("校验文件不是普通文件：{}", checksum_path.display()));
    }
    let text = fs::read_to_string(&checksum_path)
        .map_err(|error| format!("无法读取校验文件 {}: {error}", checksum_path.display()))?;
    let mut seen = Vec::new();
    let mut count = 0usize;
    for (line_number, raw_line) in text.lines().enumerate() {
        let line = raw_line.trim_end_matches('\r').trim();
        if line.is_empty() {
            continue;
        }
        let Some((hash_part, name_part)) = line.split_once(char::is_whitespace) else {
            return Err(format!(
                "校验文件 {checksum_name} 第 {} 行格式非法：缺少文件名",
                line_number + 1
            ));
        };
        if hash_part.len() != 64 || !hash_part.bytes().all(|byte| byte.is_ascii_hexdigit()) {
            return Err(format!(
                "校验文件 {checksum_name} 第 {} 行不是 64 位 SHA-256",
                line_number + 1
            ));
        }
        let name = name_part
            .trim()
            .strip_prefix('*')
            .unwrap_or(name_part.trim());
        if name.is_empty()
            || name.contains('/')
            || name.contains('\\')
            || name.contains(':')
            || name == "."
            || name == ".."
        {
            return Err(format!(
                "校验文件 {checksum_name} 第 {} 行文件名必须是输出目录内单个文件名：`{name}`",
                line_number + 1
            ));
        }
        if seen.iter().any(|existing| existing == name) {
            return Err(format!("校验文件 {checksum_name} 重复列出 `{name}`"));
        }
        seen.push(name.to_owned());
        let file_path = out_dir.join(name);
        let file_meta = fs::symlink_metadata(&file_path).map_err(|error| {
            format!("校验文件 {checksum_name} 指向的文件缺失 `{name}`: {error}")
        })?;
        if file_meta.file_type().is_symlink() || !file_meta.file_type().is_file() {
            return Err(format!("校验目标不是普通文件：{}", file_path.display()));
        }
        let actual = sha256_file(&file_path)?;
        let expected = hash_part.to_ascii_lowercase();
        if actual != expected {
            return Err(format!(
                "校验和不匹配：{name} 期望 {expected}，实际 {actual}"
            ));
        }
        count += 1;
    }
    if count == 0 {
        return Err(format!("校验文件 {checksum_name} 为空"));
    }
    Ok(count)
}

/// 递归检查输出目录不含 `.runba` 或 `plugins` 目录（不跟随符号链接）；各平台打包脚本
/// 还会在包内部做更深的首装零插件断言，这里作为发行入口的第二道可见防线。
fn ensure_no_loose_plugin_payload(root: &Path) -> Result<(), String> {
    let entries = fs::read_dir(root)
        .map_err(|error| format!("无法读取输出目录 {}: {error}", root.display()))?;
    for entry in entries {
        let entry = entry.map_err(|error| format!("遍历输出目录失败: {error}"))?;
        let path = entry.path();
        let file_type = entry
            .file_type()
            .map_err(|error| format!("读取输出条目类型失败 {}: {error}", path.display()))?;
        if file_type.is_symlink() {
            return Err(format!("输出目录拒绝符号链接：{}", path.display()));
        }
        if file_type.is_dir() {
            if entry
                .file_name()
                .to_string_lossy()
                .eq_ignore_ascii_case("plugins")
            {
                return Err(format!("输出目录不应包含 plugins 目录：{}", path.display()));
            }
            ensure_no_loose_plugin_payload(&path)?;
        } else if path
            .extension()
            .and_then(|extension| extension.to_str())
            .is_some_and(|extension| extension.eq_ignore_ascii_case("runba"))
        {
            return Err(format!(
                "输出目录不应预装 .runba 插件包：{}",
                path.display()
            ));
        }
    }
    Ok(())
}

/// 打包后回读：核对固定产物与校验文件均存在、回读所有校验行并确认无插件载荷残留。
fn verify_packaged_outputs(
    target: PackageTarget,
    out_dir: &Path,
    version: &str,
    mode: PackageMode,
) -> Result<(), String> {
    let metadata = fs::symlink_metadata(out_dir)
        .map_err(|error| format!("打包脚本未产出输出目录 {}: {error}", out_dir.display()))?;
    if metadata.file_type().is_symlink() || !metadata.file_type().is_dir() {
        return Err(format!("输出目录不是普通目录：{}", out_dir.display()));
    }
    for name in expected_output_files(target, version, mode) {
        let path = out_dir.join(&name);
        let meta = fs::symlink_metadata(&path)
            .map_err(|error| format!("缺少预期发行产物 {name}: {error}"))?;
        if meta.file_type().is_symlink() || !meta.file_type().is_file() || meta.len() == 0 {
            return Err(format!("预期发行产物不是非空普通文件：{}", path.display()));
        }
    }
    ensure_no_loose_plugin_payload(out_dir)?;
    if mode == PackageMode::FormalRelease {
        ensure_formal_installer_only_outputs(target, out_dir)?;
    }
    match target.platform {
        Platform::Windows => {
            verify_checksum_file(out_dir, "SHA256SUMS.txt")?;
        }
        Platform::Linux => {
            verify_checksum_file(out_dir, "SHA256SUMS")?;
            verify_checksum_file(
                out_dir,
                &format!("Runba-{version}-linux-{}.deb.sha256", target.arch.id()),
            )?;
            if mode == PackageMode::LocalTest {
                verify_checksum_file(
                    out_dir,
                    &format!("Runba-{version}-linux-{}.AppImage.sha256", target.arch.id()),
                )?;
            }
        }
        Platform::Macos => {
            verify_checksum_file(
                out_dir,
                &format!("Runba-{version}-macos-{}.dmg.sha256", target.arch.id()),
            )?;
        }
    }
    Ok(())
}

/// 读取文件并计算 SHA-256，用于打包后回读校验；流式读取避免一次性把大包读入内存。
fn sha256_file(path: &Path) -> Result<String, String> {
    let mut file =
        File::open(path).map_err(|error| format!("无法打开文件 {}: {error}", path.display()))?;
    let mut hasher = Sha256::new();
    let mut buffer = [0u8; 64 * 1024];
    loop {
        let read = file
            .read(&mut buffer)
            .map_err(|error| format!("读取文件失败 {}: {error}", path.display()))?;
        if read == 0 {
            break;
        }
        hasher.update(&buffer[..read]);
    }
    Ok(hex_lower(&hasher.finalize()))
}

/// 纯 std SHA-256 实现：只用于配置公钥指纹（32 字节）与打包后校验文件回读，避免为
/// 单一哈希能力新增依赖并改动 Cargo.lock。
struct Sha256 {
    state: [u32; 8],
    pending: [u8; 64],
    pending_len: usize,
    total_len: u64,
}

impl Sha256 {
    /// 初始化 SHA-256 常量状态。
    fn new() -> Self {
        Self {
            state: [
                0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab,
                0x5be0cd19,
            ],
            pending: [0u8; 64],
            pending_len: 0,
            total_len: 0,
        }
    }

    /// 追加任意长度消息；块缓存与总长度用于最终补位，保持流式文件校验与一次性摘要一致。
    fn update(&mut self, mut data: &[u8]) {
        self.total_len = self.total_len.wrapping_add(data.len() as u64);
        if self.pending_len > 0 {
            let need = 64 - self.pending_len;
            let take = need.min(data.len());
            self.pending[self.pending_len..self.pending_len + take].copy_from_slice(&data[..take]);
            self.pending_len += take;
            data = &data[take..];
            if self.pending_len == 64 {
                let block = self.pending;
                self.compress(&block);
                self.pending_len = 0;
            }
        }
        while data.len() >= 64 {
            let mut block = [0u8; 64];
            block.copy_from_slice(&data[..64]);
            self.compress(&block);
            data = &data[64..];
        }
        if !data.is_empty() {
            self.pending[..data.len()].copy_from_slice(data);
            self.pending_len = data.len();
        }
    }

    /// 完成补位并输出 32 字节摘要，调用后实例不可继续复用。
    fn finalize(mut self) -> [u8; 32] {
        let bit_len = self.total_len.wrapping_mul(8);
        self.pending[self.pending_len] = 0x80;
        self.pending_len += 1;
        if self.pending_len > 56 {
            for byte in &mut self.pending[self.pending_len..64] {
                *byte = 0;
            }
            let block = self.pending;
            self.compress(&block);
            self.pending = [0u8; 64];
            self.pending_len = 0;
        }
        for byte in &mut self.pending[self.pending_len..56] {
            *byte = 0;
        }
        self.pending[56..64].copy_from_slice(&bit_len.to_be_bytes());
        let block = self.pending;
        self.compress(&block);
        let mut digest = [0u8; 32];
        for (index, word) in self.state.iter().enumerate() {
            digest[index * 4..index * 4 + 4].copy_from_slice(&word.to_be_bytes());
        }
        digest
    }

    /// 单块压缩：按 FIPS 180-4 常量与消息扩展更新 8 个链变量。
    fn compress(&mut self, block: &[u8; 64]) {
        const K: [u32; 64] = [
            0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4,
            0xab1c5ed5, 0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe,
            0x9bdc06a7, 0xc19bf174, 0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f,
            0x4a7484aa, 0x5cb0a9dc, 0x76f988da, 0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7,
            0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967, 0x27b70a85, 0x2e1b2138, 0x4d2c6dfc,
            0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85, 0xa2bfe8a1, 0xa81a664b,
            0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070, 0x19a4c116,
            0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
            0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7,
            0xc67178f2,
        ];
        let (chunks, _) = block.as_chunks::<4>();
        let mut w = [0u32; 64];
        for (index, chunk) in chunks.iter().enumerate() {
            w[index] = u32::from_be_bytes(*chunk);
        }
        for index in 16..64 {
            let s0 = w[index - 15].rotate_right(7)
                ^ w[index - 15].rotate_right(18)
                ^ (w[index - 15] >> 3);
            let s1 = w[index - 2].rotate_right(17)
                ^ w[index - 2].rotate_right(19)
                ^ (w[index - 2] >> 10);
            w[index] = w[index - 16]
                .wrapping_add(s0)
                .wrapping_add(w[index - 7])
                .wrapping_add(s1);
        }
        let mut h = self.state;
        for index in 0..64 {
            let s1 = h[4].rotate_right(6) ^ h[4].rotate_right(11) ^ h[4].rotate_right(25);
            let ch = (h[4] & h[5]) ^ (!h[4] & h[6]);
            let temp1 = h[7]
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(K[index])
                .wrapping_add(w[index]);
            let s0 = h[0].rotate_right(2) ^ h[0].rotate_right(13) ^ h[0].rotate_right(22);
            let maj = (h[0] & h[1]) ^ (h[0] & h[2]) ^ (h[1] & h[2]);
            let temp2 = s0.wrapping_add(maj);
            h[7] = h[6];
            h[6] = h[5];
            h[5] = h[4];
            h[4] = h[3].wrapping_add(temp1);
            h[3] = h[2];
            h[2] = h[1];
            h[1] = h[0];
            h[0] = temp1.wrapping_add(temp2);
        }
        for (word, base) in self.state.iter_mut().zip(h.iter()) {
            *word = word.wrapping_add(*base);
        }
    }
}

/// 解析共用公开测试指纹清单：忽略空行与 `#` 注释，只接受 64 位小写 SHA-256，拒绝重复/空清单。
fn parse_shared_test_key_fingerprints(text: &str) -> Result<Vec<String>, String> {
    let mut fingerprints = Vec::new();
    for (index, raw_line) in text.lines().enumerate() {
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if line.len() != 64
            || !line
                .bytes()
                .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
        {
            return Err(format!("第 {} 行必须是 64 位小写 SHA-256 指纹", index + 1));
        }
        if fingerprints.iter().any(|existing| existing == line) {
            return Err(format!("第 {} 行重复：{line}", index + 1));
        }
        fingerprints.push(line.to_owned());
    }
    if fingerprints.is_empty() {
        return Err("清单不能为空".to_owned());
    }
    Ok(fingerprints)
}

/// 一次性 SHA-256 摘要，供公钥 key id/指纹派生和单元测试使用。
fn sha256(data: &[u8]) -> [u8; 32] {
    let mut hasher = Sha256::new();
    hasher.update(data);
    hasher.finalize()
}

/// 把步骤失败映射为保留子命令退出码的 PackageFailure，失败上下文由调用方补充。
fn map_step_failure(context: &str, failure: StepFailure) -> PackageFailure {
    PackageFailure::new(
        if failure.exit_code == 0 {
            1
        } else {
            failure.exit_code
        },
        format!("{context}失败: {}", failure.message),
    )
}

/// 主执行流程：按目标解析版本与脚本，执行受控构建或预构建验证，再调用平台打包并回读。
fn execute_package(
    root: &Path,
    target: PackageTarget,
    options: &PackageOptions,
    env_lookup: &dyn Fn(&str) -> Option<String>,
    probe: &mut dyn FnMut(&Path) -> Result<String, String>,
) -> Result<(), PackageFailure> {
    validate_mode_environment(target, options.mode, env_lookup)?;
    let version = read_desktop_version(root)?;
    let script = root.join(target.platform.packaging_script());
    let script_meta = fs::symlink_metadata(&script).map_err(|error| {
        PackageFailure::new(
            2,
            format!(
                "平台缺口：缺少 {} 打包脚本 {}（{error}），未执行构建或打包。",
                target.platform.id(),
                script.display()
            ),
        )
    })?;
    if script_meta.file_type().is_symlink() || !script_meta.file_type().is_file() {
        return Err(PackageFailure::new(
            2,
            format!("打包脚本不是普通文件：{}", script.display()),
        ));
    }

    let (bin_dir, built_from_source) = match &options.prebuilt {
        Some(path) => {
            let resolved = resolve_checked_dir(root, path, "预构建目录")
                .map_err(|message| PackageFailure::new(2, message))?;
            if options.verify_only {
                validate_three_binaries(target, &resolved, &version, probe)
                    .map_err(|message| PackageFailure::new(1, message))?;
                log_line(&format!(
                    "[xtask] 预构建三件验证通过：平台={} 架构={} 版本={} 目录={}",
                    target.platform.id(),
                    target.arch.id(),
                    version,
                    resolved.display()
                ));
                return Ok(());
            }
            validate_three_binaries(target, &resolved, &version, probe)
                .map_err(|message| PackageFailure::new(1, message))?;
            (resolved, false)
        }
        None => {
            let build_dir = target.build_dir(root);
            let step = build_step(root, target);
            log_line(&format!(
                "[xtask] 受控构建三件 Release（--locked，本机 {} {}）：{}",
                target.platform.id(),
                target.arch.id(),
                step.display
            ));
            run_step(&step).map_err(|failure| map_step_failure("受控 Release 构建", failure))?;
            validate_three_binaries(target, &build_dir, &version, probe)
                .map_err(|message| PackageFailure::new(1, message))?;
            if options.build_only {
                log_line(&format!(
                    "[xtask] build-only 完成：平台={} 架构={} 版本={} 目录={}；等待受控执行器签名后再用 --prebuilt 打包",
                    target.platform.id(),
                    target.arch.id(),
                    version,
                    build_dir.display()
                ));
                return Ok(());
            }
            (build_dir, true)
        }
    };

    let out_dir = target.output_dir(root);
    if resolve_checked_dir(root, &out_dir, "输出目录")
        .map_err(|message| PackageFailure::new(2, message))?
        != out_dir
    {
        return Err(PackageFailure::new(2, "输出目录解析异常".to_owned()));
    }
    let step = package_step(root, target, &bin_dir, &out_dir, &version, options.mode);
    log_line(&format!(
        "[xtask] 调用发行接口 v1 打包（{}）：{}",
        if built_from_source {
            "本次受控构建产物"
        } else {
            "已核对预构建产物"
        },
        step.display
    ));
    run_step(&step).map_err(|failure| map_step_failure("平台打包入口", failure))?;
    verify_packaged_outputs(target, &out_dir, &version, options.mode)
        .map_err(|message| PackageFailure::new(1, format!("发行产物回读失败：{message}")))?;

    match (options.mode, target.platform) {
        (PackageMode::FormalRelease, Platform::Windows) => {
            log_line(
                "[xtask] 警告：Windows 打包脚本不执行签名；正式发行仍须由独立授权环境完成三件与安装包的 Authenticode 签名，并运行 packaging/windows/signing-gate.ps1 -SealAfterExternalSigning 通过认证后才可发布。",
            );
        }
        (PackageMode::FormalRelease, Platform::Macos) => {
            log_line(
                "[xtask] macOS 正式模式由 packaging/macos/package.sh 实际执行 Developer ID 签名、公证、staple 与 Gatekeeper 检查。",
            );
        }
        _ => {}
    }
    log_line(&format!(
        "[xtask] package 完成：平台={} 架构={} 版本={} 模式={} 输出={} 校验和回读=通过",
        target.platform.id(),
        target.arch.id(),
        version,
        match options.mode {
            PackageMode::LocalTest => "local-test",
            PackageMode::FormalRelease => "formal-preflight",
        },
        out_dir.display()
    ));
    Ok(())
}

/// 对外 CLI 入口：解析本机平台/架构，失败统一输出到 stderr 并保留非零退出码。
pub fn run_cli(root: &Path, options: PackageOptions) -> i32 {
    let target = match target_from_host(env::consts::OS, env::consts::ARCH) {
        Ok(target) => target,
        Err(gap) => {
            error_line(&format!("[xtask] 平台缺口: {gap}"));
            return 2;
        }
    };
    let env_lookup = |name: &str| env::var(name).ok();
    let mut probe = probe_version_with_process;
    match execute_package(root, target, &options, &env_lookup, &mut probe) {
        Ok(()) => 0,
        Err(failure) => {
            error_line(&format!("[xtask] 错误: {}", failure.message));
            if failure.code == 0 { 1 } else { failure.code }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    static TEMP_COUNTER: AtomicUsize = AtomicUsize::new(0);

    /// 创建唯一临时目录并返回包装守卫，Drop 时递归清理，避免测试遗留文件或触碰仓库 target。
    struct TempDir {
        path: PathBuf,
    }

    impl TempDir {
        /// 在系统临时目录下创建本次测试专用目录。
        fn new(label: &str) -> Self {
            let id = TEMP_COUNTER.fetch_add(1, Ordering::SeqCst);
            let path = env::temp_dir().join(format!(
                "runba-xtask-package-test-{}-{}-{}",
                std::process::id(),
                id,
                label
            ));
            let _ = fs::remove_dir_all(&path);
            fs::create_dir_all(&path).expect("创建测试临时目录");
            Self { path }
        }

        /// 返回临时目录根路径引用。
        fn path(&self) -> &Path {
            &self.path
        }
    }

    impl Drop for TempDir {
        /// 测试结束清理本测试创建的目录，避免影响后续运行。
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.path);
        }
    }

    /// 用固定环境表构造查询闭包；每次调用重新借用，避免测试中修改表时持有旧闭包。
    fn lookup_from(
        env: &std::collections::HashMap<String, String>,
    ) -> impl Fn(&str) -> Option<String> + '_ {
        move |name: &str| env.get(name).cloned()
    }

    /// 构造平台无关的绝对测试根路径，避免 Windows 上 `/repo` 缺少盘符导致误判。
    fn repo_root_for_test() -> PathBuf {
        if cfg!(windows) {
            PathBuf::from(r"C:\repo")
        } else {
            PathBuf::from("/repo")
        }
    }

    /// 构造使用随机公钥材料的合法正式配置环境表，供模式门禁与平台正式预检测试复用。
    fn insert_valid_formal_env(env: &mut std::collections::HashMap<String, String>) {
        env.insert(
            "RUNBA_FORMAL_RELEASE_AUTHORIZATION".into(),
            "approved".into(),
        );
        let market_raw = [0x5Cu8; 32];
        let market_digest = sha256(&market_raw);
        let mut market_blob = Vec::new();
        market_blob.extend_from_slice(b"Ed");
        market_blob.extend_from_slice(&market_digest[..8]);
        market_blob.extend_from_slice(&market_raw);
        env.insert(
            "RUNBA_MARKET_URL".into(),
            "https://market.fixture.local".into(),
        );
        env.insert(
            "RUNBA_MARKET_PUBLIC_KEY".into(),
            encode_base64(&market_blob),
        );
        env.insert(
            "RUNBA_MARKET_PUBLIC_KEY_SHA256".into(),
            hex_lower(&market_digest),
        );
        let update_raw = [0x5Du8; 32];
        let update_digest = sha256(&update_raw);
        let mut update_blob = Vec::new();
        update_blob.extend_from_slice(b"Ed");
        update_blob.extend_from_slice(&update_digest[..8]);
        update_blob.extend_from_slice(&update_raw);
        env.insert(
            "RUNBA_UPDATE_URL".into(),
            "https://update.fixture.local".into(),
        );
        env.insert(
            "RUNBA_UPDATE_PUBLIC_KEY".into(),
            encode_base64(&update_blob),
        );
        env.insert(
            "RUNBA_UPDATE_PUBLIC_KEY_SHA256".into(),
            hex_lower(&update_digest),
        );
    }

    /// 六种原生组合必须映射到固定 dist 目录，未知组合给出带“平台缺口”的错误。
    #[test]
    fn host_mapping_covers_six_native_targets_and_rejects_others() {
        for (os, arch, platform, arch_id, expected_arch) in [
            ("windows", "x86_64", Platform::Windows, "x64", Arch::X64),
            (
                "windows",
                "aarch64",
                Platform::Windows,
                "arm64",
                Arch::Arm64,
            ),
            ("linux", "x86_64", Platform::Linux, "x64", Arch::X64),
            ("linux", "aarch64", Platform::Linux, "arm64", Arch::Arm64),
            ("macos", "x86_64", Platform::Macos, "x64", Arch::X64),
            ("macos", "aarch64", Platform::Macos, "arm64", Arch::Arm64),
        ] {
            let target = target_from_host(os, arch).expect("支持的六目标");
            assert_eq!(target.platform, platform);
            assert_eq!(target.arch, expected_arch);
            assert_eq!(
                target.output_dir(Path::new("/repo")),
                PathBuf::from("/repo")
                    .join("dist")
                    .join(format!("{}-{}", platform.id(), arch_id))
            );
        }
        for (os, arch) in [
            ("freebsd", "x86_64"),
            ("windows", "x86"),
            ("linux", "riscv64"),
        ] {
            let error = target_from_host(os, arch).expect_err("不支持的平台/架构必须拒绝");
            assert!(error.contains("平台缺口"), "{error}");
        }
    }

    /// 桌面清单版本只接受纯数字 X.Y.Z，拒绝 workspace 继承、预发布后缀与超范围字段。
    #[test]
    fn desktop_version_parser_is_strict() {
        assert_eq!(
            parse_desktop_version("[package]\nname = \"runba-desktop\"\nversion = \"1.2.3\"\n")
                .unwrap(),
            "1.2.3"
        );
        assert!(parse_desktop_version("[package]\nversion.workspace = true\n").is_err());
        assert!(parse_desktop_version("[package]\nversion = \"1.2.3-rc1\"\n").is_err());
        assert!(parse_desktop_version("[package]\nversion = \"01.2.3\"\n").is_err());
        assert!(parse_desktop_version("[package]\nversion = \"1.2.65536\"\n").is_err());
        assert!(parse_desktop_version("[dependencies]\nversion = \"1.0.0\"\n").is_err());
    }

    /// 合成最小 PE/ELF/Mach-O 头，覆盖正向与错架构/通用二进制拒绝分支。
    #[test]
    fn binary_format_validation_checks_arch_and_rejects_wrong_files() {
        let work = TempDir::new("formats");
        let target_dir = work.path();
        let mut pe = vec![0u8; 0x90];
        pe[0..2].copy_from_slice(b"MZ");
        pe[0x3c..0x40].copy_from_slice(&0x40u32.to_le_bytes());
        pe[0x40..0x44].copy_from_slice(b"PE\0\0");
        pe[0x44..0x46].copy_from_slice(&0x8664u16.to_le_bytes());
        pe[0x56..0x58].copy_from_slice(&0x0022u16.to_le_bytes());
        pe[0x58..0x5a].copy_from_slice(&0x20Bu16.to_le_bytes());
        let pe_path = target_dir.join("runba.exe");
        fs::write(&pe_path, &pe).unwrap();
        validate_binary_format(
            &pe_path,
            PackageTarget {
                platform: Platform::Windows,
                arch: Arch::X64,
            },
            "runba.exe",
        )
        .unwrap();
        assert!(
            validate_binary_format(
                &pe_path,
                PackageTarget {
                    platform: Platform::Windows,
                    arch: Arch::Arm64
                },
                "runba.exe"
            )
            .unwrap_err()
            .contains("架构不匹配")
        );

        let mut elf = vec![0u8; 64];
        elf[0..4].copy_from_slice(b"\x7fELF");
        elf[4] = 2;
        elf[5] = 1;
        elf[16..18].copy_from_slice(&2u16.to_le_bytes());
        elf[18..20].copy_from_slice(&183u16.to_le_bytes());
        let elf_path = target_dir.join("runba");
        fs::write(&elf_path, &elf).unwrap();
        validate_binary_format(
            &elf_path,
            PackageTarget {
                platform: Platform::Linux,
                arch: Arch::Arm64,
            },
            "runba",
        )
        .unwrap();
        assert!(
            validate_binary_format(
                &elf_path,
                PackageTarget {
                    platform: Platform::Linux,
                    arch: Arch::X64
                },
                "runba"
            )
            .is_err()
        );

        let mut macho = vec![0u8; 32];
        macho[0..4].copy_from_slice(&0xFEEDFACFu32.to_le_bytes());
        macho[4..8].copy_from_slice(&0x0100_000Cu32.to_le_bytes());
        macho[12..16].copy_from_slice(&2u32.to_le_bytes());
        let macho_path = target_dir.join("runba-mac");
        fs::write(&macho_path, &macho).unwrap();
        validate_binary_format(
            &macho_path,
            PackageTarget {
                platform: Platform::Macos,
                arch: Arch::Arm64,
            },
            "runba",
        )
        .unwrap();
        let mut fat = macho.clone();
        fat[0..4].copy_from_slice(&0xCAFEBABEu32.to_le_bytes());
        fs::write(&macho_path, &fat).unwrap();
        assert!(
            validate_binary_format(
                &macho_path,
                PackageTarget {
                    platform: Platform::Macos,
                    arch: Arch::Arm64
                },
                "runba"
            )
            .unwrap_err()
            .contains("fat")
        );
    }

    /// 预构建验证要求同目录三件齐全、格式匹配且主程序版本与清单一致，注入探测避免启动真实二进制。
    #[test]
    fn prebuilt_three_binaries_require_same_dir_arch_and_version() {
        let work = TempDir::new("prebuilt");
        let bin_dir = work.path().join("bin");
        fs::create_dir_all(&bin_dir).unwrap();
        let mut elf = vec![0u8; 64];
        elf[0..4].copy_from_slice(b"\x7fELF");
        elf[4] = 2;
        elf[5] = 1;
        elf[16..18].copy_from_slice(&2u16.to_le_bytes());
        elf[18..20].copy_from_slice(&62u16.to_le_bytes());
        for name in PRODUCT_BINARIES {
            fs::write(bin_dir.join(name), &elf).unwrap();
        }
        let target = PackageTarget {
            platform: Platform::Linux,
            arch: Arch::X64,
        };
        let mut good_probe = |_path: &Path| Ok("runba 1.0.0".to_owned());
        validate_three_binaries(target, &bin_dir, "1.0.0", &mut good_probe).unwrap();
        let mut wrong_probe = |_path: &Path| Ok("runba 0.9.0".to_owned());
        assert!(
            validate_three_binaries(target, &bin_dir, "1.0.0", &mut wrong_probe)
                .unwrap_err()
                .contains("版本不匹配")
        );
        fs::remove_file(bin_dir.join("runba-script-worker")).unwrap();
        let mut good_probe = |_path: &Path| Ok("runba 1.0.0".to_owned());
        assert!(validate_three_binaries(target, &bin_dir, "1.0.0", &mut good_probe).is_err());
    }

    /// 构建与平台打包步骤必须精确匹配三包、--locked/--release、固定 target 与发行接口 v1 参数。
    #[test]
    fn build_and_package_steps_match_release_interface_v1() {
        let root_buf = repo_root_for_test();
        let root = root_buf.as_path();
        let target = PackageTarget {
            platform: Platform::Linux,
            arch: Arch::X64,
        };
        let build = build_step(root, target);
        assert_eq!(build.program, "cargo");
        assert_eq!(
            build.args,
            vec![
                "build",
                "--release",
                "--locked",
                "--target-dir",
                root.join("target").to_string_lossy().as_ref(),
                "-p",
                "runba-desktop",
                "-p",
                "runba-plugin-host",
                "-p",
                "runba-script-runtime",
                "--bins"
            ]
        );
        assert_eq!(build.cwd, root);
        assert!(build.remove_env.contains(&"CARGO_BUILD_TARGET".to_owned()));

        let bin_dir = root.join("target").join("release");
        let out_linux = root.join("dist").join("linux-x64");
        let linux = package_step(
            root,
            target,
            &bin_dir,
            &out_linux,
            "1.0.0",
            PackageMode::LocalTest,
        );
        assert_eq!(linux.program, "bash");
        assert_eq!(
            linux.args,
            vec![
                root.join("packaging/linux/package.sh")
                    .to_string_lossy()
                    .into_owned(),
                bin_dir.to_string_lossy().into_owned(),
                out_linux.to_string_lossy().into_owned(),
                "1.0.0".to_owned(),
                "x64".to_owned()
            ]
        );

        let out_windows = root.join("dist").join("windows-arm64");
        let windows = package_step(
            root,
            PackageTarget {
                platform: Platform::Windows,
                arch: Arch::Arm64,
            },
            &bin_dir,
            &out_windows,
            "1.0.0",
            PackageMode::LocalTest,
        );
        assert_eq!(windows.program, "pwsh");
        assert_eq!(
            windows.args,
            vec![
                "-NoProfile".to_owned(),
                "-File".to_owned(),
                root.join("packaging/windows/package.ps1")
                    .to_string_lossy()
                    .into_owned(),
                "-BinDir".to_owned(),
                bin_dir.to_string_lossy().into_owned(),
                "-OutDir".to_owned(),
                out_windows.to_string_lossy().into_owned(),
                "-Version".to_owned(),
                "1.0.0".to_owned(),
                "-Arch".to_owned(),
                "arm64".to_owned()
            ]
        );

        let out_macos = root.join("dist").join("macos-x64");
        let macos = package_step(
            root,
            PackageTarget {
                platform: Platform::Macos,
                arch: Arch::X64,
            },
            &bin_dir,
            &out_macos,
            "1.0.0",
            PackageMode::LocalTest,
        );
        assert_eq!(macos.program, "bash");
        assert_eq!(
            macos.args,
            vec![
                root.join("packaging/macos/package.sh")
                    .to_string_lossy()
                    .into_owned(),
                bin_dir.to_string_lossy().into_owned(),
                out_macos.to_string_lossy().into_owned(),
                "1.0.0".to_owned(),
                "x64".to_owned()
            ]
        );

        let linux_formal = package_step(
            root,
            target,
            &bin_dir,
            &out_linux,
            "1.0.0",
            PackageMode::FormalRelease,
        );
        assert_eq!(
            linux_formal.args.last().map(String::as_str),
            Some("formal-release")
        );
        let windows_formal = package_step(
            root,
            PackageTarget {
                platform: Platform::Windows,
                arch: Arch::Arm64,
            },
            &bin_dir,
            &out_windows,
            "1.0.0",
            PackageMode::FormalRelease,
        );
        assert_eq!(
            windows_formal.args.last().map(String::as_str),
            Some("formal-release")
        );
        assert_eq!(
            windows_formal
                .args
                .get(windows_formal.args.len() - 2)
                .map(String::as_str),
            Some("-ReleaseMode")
        );
    }

    /// 正式配置校验覆盖授权、市场三项成组、指纹匹配、更新站点成对与测试公钥/保留域名拒绝。
    #[test]
    fn formal_config_validation_rejects_missing_or_test_credentials() {
        let key = [0x5Au8; 32];
        let digest = sha256(&key);
        let mut blob = Vec::new();
        blob.extend_from_slice(b"Ed");
        blob.extend_from_slice(&digest[..8]);
        blob.extend_from_slice(&key);
        let key_text = encode_base64(&blob);
        let fingerprint = hex_lower(&digest);
        let update_key = [0x5Bu8; 32];
        let update_digest = sha256(&update_key);
        let mut update_blob = Vec::new();
        update_blob.extend_from_slice(b"Ed");
        update_blob.extend_from_slice(&update_digest[..8]);
        update_blob.extend_from_slice(&update_key);
        let update_text = encode_base64(&update_blob);

        let mut env = std::collections::HashMap::<String, String>::new();
        env.insert(
            "RUNBA_FORMAL_RELEASE_AUTHORIZATION".into(),
            "env-approved".into(),
        );
        env.insert(
            "RUNBA_MARKET_URL".into(),
            "https://market.fixture.local".into(),
        );
        env.insert(
            "RUNBA_MARKET_PUBLIC_KEY".into(),
            format!("untrusted comment: test\n{key_text}"),
        );
        env.insert("RUNBA_MARKET_PUBLIC_KEY_SHA256".into(), fingerprint.clone());
        env.insert(
            "RUNBA_UPDATE_URL".into(),
            "https://update.fixture.local".into(),
        );
        env.insert("RUNBA_UPDATE_PUBLIC_KEY".into(), update_text.clone());
        env.insert(
            "RUNBA_UPDATE_PUBLIC_KEY_SHA256".into(),
            hex_lower(&update_digest),
        );
        {
            let summary = validate_formal_config(&lookup_from(&env)).unwrap();
            assert_eq!(summary.market_fingerprint, fingerprint);
            assert_eq!(summary.update_fingerprint, hex_lower(&update_digest));
            assert_eq!(summary.market_key_id.len(), 16);
        }

        env.remove("RUNBA_UPDATE_PUBLIC_KEY");
        assert!(
            validate_formal_config(&lookup_from(&env))
                .unwrap_err()
                .contains("RUNBA_UPDATE_PUBLIC_KEY")
        );
        env.insert("RUNBA_UPDATE_PUBLIC_KEY".into(), update_text.clone());
        env.remove("RUNBA_UPDATE_PUBLIC_KEY_SHA256");
        assert!(
            validate_formal_config(&lookup_from(&env))
                .unwrap_err()
                .contains("RUNBA_UPDATE_PUBLIC_KEY_SHA256")
        );
        env.insert("RUNBA_UPDATE_PUBLIC_KEY_SHA256".into(), "0".repeat(64));
        assert!(
            validate_formal_config(&lookup_from(&env))
                .unwrap_err()
                .contains("指纹不一致")
        );
        env.insert(
            "RUNBA_UPDATE_PUBLIC_KEY_SHA256".into(),
            hex_lower(&update_digest),
        );
        env.insert(
            "RUNBA_MARKET_PUBLIC_KEY_SHA256".into(),
            "79fb38ef414ebed57f2f3a5ba81799ed7a357623cdb1e363a724a4bb9d92bfc4".into(),
        );
        assert!(
            validate_formal_config(&lookup_from(&env))
                .unwrap_err()
                .contains("指纹不一致")
        );
        env.insert("RUNBA_MARKET_PUBLIC_KEY_SHA256".into(), fingerprint);
        env.insert(
            "RUNBA_MARKET_URL".into(),
            "https://market.runba.test".into(),
        );
        assert!(
            validate_formal_config(&lookup_from(&env))
                .unwrap_err()
                .contains("测试")
        );
        for forbidden_url in [
            "https://[::ffff:127.0.0.1]",
            "https://[::ffff:8.8.8.8]",
            "https://[64:ff9b::127.0.0.1]",
            "https://[2002:7f00:1::]",
            "https://[fe80::1]",
            "https://[fc00::1]",
        ] {
            env.insert("RUNBA_MARKET_URL".into(), forbidden_url.into());
            assert!(
                validate_formal_config(&lookup_from(&env)).is_err(),
                "必须拒绝私网/映射 URL：{forbidden_url}"
            );
        }
        env.insert(
            "RUNBA_MARKET_URL".into(),
            "http://market.fixture.local".into(),
        );
        assert!(
            validate_formal_config(&lookup_from(&env))
                .unwrap_err()
                .contains("https")
        );
        let shared_known = parse_shared_test_key_fingerprints(SHARED_TEST_KEY_FINGERPRINTS_TEXT)
            .expect("共用测试指纹清单可解析");
        assert!(shared_known.len() >= 26, "应包含全部公开测试材料");
        let known_raw = [0x42u8; 32];
        let known_digest = sha256(&known_raw);
        let mut known_blob = Vec::new();
        known_blob.extend_from_slice(b"Ed");
        known_blob.extend_from_slice(&known_digest[..8]);
        known_blob.extend_from_slice(&known_raw);
        env.insert(
            "RUNBA_MARKET_URL".into(),
            "https://market.fixture.local".into(),
        );
        env.insert(
            "RUNBA_MARKET_PUBLIC_KEY".into(),
            format!("untrusted comment: test\n{}", encode_base64(&known_blob)),
        );
        env.insert(
            "RUNBA_MARKET_PUBLIC_KEY_SHA256".into(),
            hex_lower(&known_digest),
        );
        assert!(
            validate_formal_config(&lookup_from(&env))
                .unwrap_err()
                .contains("公开测试材料")
        );
        env.remove("RUNBA_FORMAL_RELEASE_AUTHORIZATION");
        assert!(
            validate_formal_config(&lookup_from(&env))
                .unwrap_err()
                .contains("授权")
        );
    }

    /// 默认测试模式遇到正式变量必须非零；正式模式 Linux 通过预检（外部更新清单签名），
    /// Windows/macOS 缺少平台凭据或 Windows 时间戳 URL 时拒绝。
    #[test]
    fn mode_environment_gates_default_test_and_platform_formal_paths() {
        let linux = PackageTarget {
            platform: Platform::Linux,
            arch: Arch::X64,
        };
        let mut env = std::collections::HashMap::<String, String>::new();
        env.insert(
            "RUNBA_MACOS_SIGN_IDENTITY".into(),
            "Developer ID Application: X".into(),
        );
        let failure = validate_mode_environment(linux, PackageMode::LocalTest, &lookup_from(&env))
            .unwrap_err();
        assert_eq!(failure.code, 2);
        assert!(failure.message.contains("默认仅本地/CI测试"));

        env.clear();
        insert_valid_formal_env(&mut env);
        assert!(
            validate_mode_environment(linux, PackageMode::FormalRelease, &lookup_from(&env))
                .is_ok(),
            "Linux 正式构建不再无条件失败，外部签名与更新清单校验在发布交接阶段完成"
        );

        let windows = PackageTarget {
            platform: Platform::Windows,
            arch: Arch::X64,
        };
        assert!(
            validate_mode_environment(windows, PackageMode::FormalRelease, &lookup_from(&env))
                .unwrap_err()
                .message
                .contains("RUNBA_WINDOWS_SIGN_SUBJECT")
        );
        env.insert("RUNBA_WINDOWS_SIGN_SUBJECT".into(), "CN=Runba".into());
        env.insert(
            "RUNBA_WINDOWS_SIGN_THUMBPRINT".into(),
            "0123456789ABCDEF0123456789ABCDEF01234567".into(),
        );
        assert!(
            validate_mode_environment(windows, PackageMode::FormalRelease, &lookup_from(&env))
                .unwrap_err()
                .message
                .contains("RUNBA_WINDOWS_TIMESTAMP_URL")
        );
        env.insert(
            "RUNBA_WINDOWS_TIMESTAMP_URL".into(),
            "https://timestamp.fixture.local".into(),
        );
        assert!(
            validate_mode_environment(windows, PackageMode::FormalRelease, &lookup_from(&env))
                .is_ok()
        );

        let macos = PackageTarget {
            platform: Platform::Macos,
            arch: Arch::Arm64,
        };
        env.clear();
        insert_valid_formal_env(&mut env);
        env.insert("RUNBA_MACOS_RELEASE".into(), "1".into());
        assert!(validate_macos_formal_env(&lookup_from(&env)).is_err());
        env.insert(
            "RUNBA_MACOS_SIGN_IDENTITY".into(),
            "Developer ID Application: X".into(),
        );
        env.insert("RUNBA_MACOS_NOTARY_PROFILE".into(), "profile".into());
        assert!(validate_macos_formal_env(&lookup_from(&env)).is_ok());
        assert!(
            validate_mode_environment(macos, PackageMode::FormalRelease, &lookup_from(&env))
                .is_ok()
        );
    }

    /// 校验和回读必须发现篡改，并拒绝穿越路径；通过时统计校验条目数。
    #[test]
    fn checksum_readback_detects_tampering_and_traversal() {
        let work = TempDir::new("checksums");
        let dir = work.path();
        fs::write(dir.join("artifact.bin"), b"hello").unwrap();
        let digest = hex_lower(&sha256(b"hello"));
        fs::write(dir.join("SHA256SUMS"), format!("{digest}  artifact.bin\n")).unwrap();
        assert_eq!(verify_checksum_file(dir, "SHA256SUMS").unwrap(), 1);
        fs::write(dir.join("artifact.bin"), b"tampered").unwrap();
        assert!(
            verify_checksum_file(dir, "SHA256SUMS")
                .unwrap_err()
                .contains("不匹配")
        );
        fs::write(dir.join("SHA256SUMS"), format!("{digest}  ../escape.bin\n")).unwrap();
        assert!(
            verify_checksum_file(dir, "SHA256SUMS")
                .unwrap_err()
                .contains("单个文件名")
        );
    }

    /// SHA-256 实现需通过公开向量，保证公钥指纹与文件校验和可被独立工具核对。
    #[test]
    fn sha256_matches_known_vectors() {
        assert_eq!(
            hex_lower(&sha256(b"abc")),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        assert_eq!(
            hex_lower(&sha256(b"")),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
        let long = vec![b'a'; 1000];
        let mut hasher = Sha256::new();
        for chunk in long.chunks(7) {
            hasher.update(chunk);
        }
        assert_eq!(
            hex_lower(&hasher.finalize()),
            "41edece42d63e8d9bf515a9ba6932e1c20cbc9f5a5d134645adb5db1b9737ea3"
        );
    }

    /// package 参数解析覆盖默认、预构建、仅验证、正式标志，并拒绝缺值/冲突/未知项。
    #[test]
    fn package_options_parse_and_reject_invalid_combinations() {
        assert_eq!(parse_options(&[]).unwrap(), PackageOptions::default());
        let os = |items: &[&str]| items.iter().map(OsString::from).collect::<Vec<_>>();
        let prebuilt = parse_options(&os(&["--prebuilt", "/tmp/bin"])).unwrap();
        assert_eq!(prebuilt.prebuilt.as_deref(), Some(Path::new("/tmp/bin")));
        assert!(!prebuilt.verify_only);
        let verify = parse_options(&os(&["--verify-prebuilt", "/tmp/bin"])).unwrap();
        assert!(verify.verify_only);
        let build_only = parse_options(&os(&["--formal-release", "--build-only"])).unwrap();
        assert_eq!(build_only.mode, PackageMode::FormalRelease);
        assert!(build_only.build_only && build_only.prebuilt.is_none());
        assert!(
            parse_options(&os(&["--build-only", "--prebuilt", "/tmp/bin"]))
                .unwrap_err()
                .contains("不能与")
        );
        let formal = parse_options(&os(&["--formal-release", "--prebuilt", "/tmp/bin"])).unwrap();
        assert_eq!(formal.mode, PackageMode::FormalRelease);
        assert!(
            parse_options(&os(&["--prebuilt"]))
                .unwrap_err()
                .contains("缺少目录参数")
        );
        assert!(
            parse_options(&os(&["--prebuilt", "/a", "--verify-prebuilt", "/b"]))
                .unwrap_err()
                .contains("只能指定一次")
        );
        assert!(
            parse_options(&os(&["--unknown"]))
                .unwrap_err()
                .contains("不接受参数")
        );
        assert!(
            parse_options(&os(&["--formal-release", "--formal-release"]))
                .unwrap_err()
                .contains("重复")
        );
    }

    /// 预构建目录解析拒绝 target/soak 与 target/debug，避免只读验证误入禁止目录。
    #[test]
    fn checked_dir_rejects_soak_and_debug_paths() {
        let root_buf = repo_root_for_test();
        let root = root_buf.as_path();
        assert!(resolve_checked_dir(root, &root.join("target").join("release"), "BinDir").is_ok());
        assert!(
            resolve_checked_dir(root, &root.join("target").join("soak").join("x"), "BinDir")
                .unwrap_err()
                .contains("target/soak")
        );
        assert!(
            resolve_checked_dir(root, &root.join("target").join("debug"), "BinDir")
                .unwrap_err()
                .contains("target/debug")
        );
    }
}
