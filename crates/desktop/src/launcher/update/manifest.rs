// @author kongweiguang

//! P24 主程序更新清单 v1 的信任、格式与序号校验。
//!
//! 清单签名沿用 P03m 的 Minisign 兼容纯 Ed25519（`Ed`）字节布局，复用
//! `runba-market-signature` 的公钥/密钥环/签名文件解析原语；更新清单使用独立的
//! trusted comment 前缀 `runba-update manifest sequence=<n>`，与插件市场目录签名做
//! 语义隔离，避免一份签名文件在两个协议间被复用。所有清单与制品 URL 必须是公网 HTTPS，
//! 清单自身限制大小、字段严格已知，制品必须限定当前平台允许的扩展名，避免把任意文件
//! 交给用户点击的安装程序。

use std::collections::BTreeMap;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::sync::LazyLock;

use ed25519_dalek::{Signature, VerifyingKey};
use runba_market_signature::{KeyEntry, KeyRing, MAX_SEQUENCE, PublicKey, SignatureFile};
use semver::Version;
use serde::Deserialize;
use sha2::{Digest, Sha256};
use url::Url;

/// 清单固定文件名；发布侧与宿主侧共用，不在界面输入或运行时环境变量里覆盖。
pub(crate) const MANIFEST_FILE_NAME: &str = "update-manifest.json";
/// 清单分离签名固定文件名，四行 minisign 兼容文本。
pub(crate) const SIGNATURE_FILE_NAME: &str = "update-manifest.json.minisig";
/// 更新清单 trusted comment 固定前缀，后接规范十进制序号。
pub(crate) const TRUSTED_COMMENT_PREFIX: &str = "runba-update manifest sequence=";
/// 清单原始字节上限，避免恶意大响应拖垮后台线程与内存。
pub(crate) const MAX_MANIFEST_BYTES: usize = 256 * 1024;
/// 签名文件上限；正常四行签名不足 400 字节。
pub(crate) const MAX_SIGNATURE_BYTES: usize = 16 * 1024;
/// 单个平台安装包上限；与发行安装包规模相比留有充足余量，同时防止无界下载。
pub(crate) const MAX_ARTIFACT_BYTES: u64 = 512 * 1024 * 1024;
/// 清单最多描述的制品数量，防止构造大量平台键消耗解析资源。
const MAX_ARTIFACTS: usize = 16;
/// 发布说明单语言字符上限，避免超长文案撑爆原生对话框。
pub(crate) const MAX_NOTES_CHARS: usize = 2000;
/// URL 长度上限，与正式发行配置预检保持一致。
const MAX_URL_CHARS: usize = 2048;

/// 共用公开测试密钥指纹源：生产 Rust 与 Node 发布工具读取同一份清单。
const TEST_KEY_FINGERPRINTS_TEXT: &str =
    include_str!("../../../../../packaging/test-key-fingerprints.txt");

/// 解析共用测试指纹清单：每行一个小写 SHA-256，`#` 开头为注释，拒绝格式错误、重复与空清单。
///
/// 生产校验懒解析该文件并失败关闭；集中维护可以避免某一套测试新增公开种子密钥后，其它
/// 入口仍接受它为正式信任。
fn parse_test_key_fingerprints(text: &str) -> Result<Vec<String>, String> {
    let mut fingerprints = Vec::new();
    for (index, raw) in text.lines().enumerate() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if line.len() != 64
            || !line
                .bytes()
                .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
        {
            return Err(format!(
                "packaging/test-key-fingerprints.txt 第 {} 行必须是 64 位小写 SHA-256",
                index + 1
            ));
        }
        if fingerprints.iter().any(|existing| existing == line) {
            return Err(format!(
                "packaging/test-key-fingerprints.txt 第 {} 行重复：{line}",
                index + 1
            ));
        }
        fingerprints.push(line.to_owned());
    }
    if fingerprints.is_empty() {
        return Err("packaging/test-key-fingerprints.txt 不能为空".to_owned());
    }
    Ok(fingerprints)
}

/// 延迟解析内嵌的公开测试公钥指纹；文件格式异常时返回错误，让正式配置失败关闭。
static KNOWN_TEST_PUBLIC_KEY_FINGERPRINTS: LazyLock<Result<Vec<String>, String>> =
    LazyLock::new(|| parse_test_key_fingerprints(TEST_KEY_FINGERPRINTS_TEXT));

/// 返回已解析的公开测试公钥指纹列表；清单损坏时返回错误。
fn known_test_key_fingerprints() -> Result<&'static [String], String> {
    match &*KNOWN_TEST_PUBLIC_KEY_FINGERPRINTS {
        Ok(fingerprints) => Ok(fingerprints.as_slice()),
        Err(error) => Err(error.clone()),
    }
}

/// 更新制品所属操作系统；独立枚举让非当前平台组合也能在单元测试中验证匹配逻辑。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum TargetOs {
    Windows,
    MacOs,
    Linux,
}

/// 更新制品 CPU 架构，与发行脚本的 `x64` / `arm64` 命名保持一致。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum TargetArch {
    X64,
    Arm64,
}

/// 当前安装包目标平台；只从编译目标推断，运行时不接受用户或清单覆盖本机架构。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct TargetPlatform {
    os: TargetOs,
    arch: TargetArch,
}

impl TargetPlatform {
    /// 构造目标平台；字段私有但供本模块测试枚举六种发行组合。
    pub(crate) const fn new(os: TargetOs, arch: TargetArch) -> Self {
        Self { os, arch }
    }

    /// 按当前编译目标选择平台与架构；未知系统/架构返回 `None`，调用方必须明确提示手动升级。
    ///
    /// 不从 `RUNBA_UPDATE_URL` 或清单声明的平台猜测兼容包：x64 主机不能误装 arm64 包，
    /// 未知平台也不应静默安装。
    pub(crate) fn current() -> Option<Self> {
        let os = match std::env::consts::OS {
            "windows" => TargetOs::Windows,
            "macos" => TargetOs::MacOs,
            "linux" => TargetOs::Linux,
            _ => return None,
        };
        let arch = match std::env::consts::ARCH {
            "x86_64" => TargetArch::X64,
            "aarch64" => TargetArch::Arm64,
            _ => return None,
        };
        Some(Self { os, arch })
    }

    /// 清单 `artifacts` 键使用的稳定目标 ID，例如 `windows-x64`。
    pub(crate) fn id(self) -> &'static str {
        match (self.os, self.arch) {
            (TargetOs::Windows, TargetArch::X64) => "windows-x64",
            (TargetOs::Windows, TargetArch::Arm64) => "windows-arm64",
            (TargetOs::MacOs, TargetArch::X64) => "macos-x64",
            (TargetOs::MacOs, TargetArch::Arm64) => "macos-arm64",
            (TargetOs::Linux, TargetArch::X64) => "linux-x64",
            (TargetOs::Linux, TargetArch::Arm64) => "linux-arm64",
        }
    }

    /// 解析清单目标 ID；未知键直接拒绝，避免清单通过别名把错误架构塞进当前平台。
    pub(crate) fn parse_id(value: &str) -> Option<Self> {
        match value {
            "windows-x64" => Some(Self::new(TargetOs::Windows, TargetArch::X64)),
            "windows-arm64" => Some(Self::new(TargetOs::Windows, TargetArch::Arm64)),
            "macos-x64" => Some(Self::new(TargetOs::MacOs, TargetArch::X64)),
            "macos-arm64" => Some(Self::new(TargetOs::MacOs, TargetArch::Arm64)),
            "linux-x64" => Some(Self::new(TargetOs::Linux, TargetArch::X64)),
            "linux-arm64" => Some(Self::new(TargetOs::Linux, TargetArch::Arm64)),
            _ => None,
        }
    }

    /// 面向用户的双语平台名称，用于未配置/不支持自动更新时的手动升级说明；
    /// 系统品牌名在两种语言中保持原文，架构统一用 x64/ARM64。
    pub(crate) fn display_name(self, _zh: bool) -> String {
        let arch = match self.arch {
            TargetArch::X64 => "x64",
            TargetArch::Arm64 => "ARM64",
        };
        let os = match self.os {
            TargetOs::Windows => "Windows",
            TargetOs::MacOs => "macOS",
            TargetOs::Linux => "Linux",
        };
        format!("{os} {arch}")
    }

    /// 判断制品文件名是否属于该平台允许的安装包类型，并满足路径穿越安全约束。
    ///
    /// 生产仅安装版：Windows setup.exe（.exe）、macOS DMG（.dmg）、Linux DEB（.deb）；
    /// 与 Node 发布侧 TARGETS 及内部交接后缀白名单保持同一张表，拒绝 .msi、.pkg、.appimage
    /// 等历史或非安装格式，避免被篡改或误配置的清单把脚本/压缩包/二进制落到暂存目录后诱导运行；
    /// 下载后仍必须通过签名清单的 SHA-256 与长度校验。
    pub(crate) fn allows_file_name(self, name: &str) -> bool {
        if !is_safe_artifact_file_name(name) {
            return false;
        }
        let lower = name.to_ascii_lowercase();
        match self.os {
            TargetOs::Windows => lower.ends_with(".exe"),
            TargetOs::MacOs => lower.ends_with(".dmg"),
            TargetOs::Linux => lower.ends_with(".deb"),
        }
    }
}

/// 清单校验失败的稳定分类与诊断细节。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ManifestErrorKind {
    /// 字节、JSON 结构或字段不满足 v1 契约。
    InvalidInput,
    /// 四行签名文件格式或算法标签错误。
    SignatureFormat,
    /// 签名使用的 key id 不在预信任密钥环中。
    UnknownKey,
    /// 清单原始字节与文件签名不匹配。
    InvalidSignature,
    /// trusted comment 与全局签名不匹配。
    InvalidGlobalSignature,
    /// trusted comment 序号非规范十进制或越界。
    InvalidTrustedComment,
    /// 密钥已撤销或 retired 上界不足。
    KeyUnusable,
    /// trusted comment 序号与清单 `sequence` 不一致。
    SequenceMismatch,
    /// 清单序号低于已保存序号，属于回退。
    SequenceRollback,
    /// 同序号出现不同清单字节，属于替换或发布事故。
    SequenceConflict,
    /// URL 不是公网 HTTPS 或含凭据/查询/片段。
    UnsafeUrl,
    /// 制品大小、摘要或文件名不满足目标平台约束。
    InvalidArtifact,
}

/// 带稳定分类的清单错误；`detail` 仅用于诊断与本地化文案选择，不直接渲染未清理的网络内容。
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ManifestError {
    pub(crate) kind: ManifestErrorKind,
    pub(crate) detail: String,
}

impl ManifestError {
    /// 构造稳定分类错误，统一清理换行避免污染对话框或日志行。
    pub(crate) fn new(kind: ManifestErrorKind, detail: impl Into<String>) -> Self {
        let detail = detail
            .into()
            .chars()
            .map(|ch| if ch.is_control() { ' ' } else { ch })
            .take(240)
            .collect();
        Self { kind, detail }
    }
}

/// 构建期更新源状态：未配置与配置无效都不得访问网络，但都要明确说明手动升级方法。
#[derive(Clone, Debug)]
pub(crate) enum UpdateSource {
    Unconfigured,
    Invalid(String),
    Configured { base_url: String, keyring: KeyRing },
}

impl UpdateSource {
    /// 读取正式构建期环境变量生成信任配置；绝不读取同名运行时环境变量。
    ///
    /// 没有 `build.rs` 写入常量时使用 `option_env!` 保持同一“编译期注入”语义；URL、公钥与
    /// 独立指纹三项必须同时存在或同时留空，部分配置、非 HTTPS、测试域名或公开测试公钥都
    /// 失败关闭并转为可见配置错误。
    pub(crate) fn from_build() -> Self {
        Self::from_build_values(
            option_env!("RUNBA_UPDATE_URL"),
            option_env!("RUNBA_UPDATE_PUBLIC_KEY"),
            option_env!("RUNBA_UPDATE_PUBLIC_KEY_SHA256"),
        )
    }

    /// 纯函数校验配置，供正式构建与单元测试共用，不访问进程环境或文件系统。
    pub(crate) fn from_build_values(
        url: Option<&str>,
        public_key: Option<&str>,
        public_key_sha256: Option<&str>,
    ) -> Self {
        let url = url.map(str::trim).filter(|value| !value.is_empty());
        let key = public_key.map(str::trim).filter(|value| !value.is_empty());
        let pinned = public_key_sha256
            .map(str::trim)
            .filter(|value| !value.is_empty());
        match (url, key, pinned) {
            (None, None, None) => Self::Unconfigured,
            (Some(url), Some(key), Some(pinned)) => {
                if let Err(error) = validate_https_public_url(url, "RUNBA_UPDATE_URL") {
                    return Self::Invalid(error);
                }
                let (keyring, computed_fingerprint) = match parse_update_public_key(key) {
                    Ok(parsed) => parsed,
                    Err(error) => return Self::Invalid(error),
                };
                let pinned = match normalize_update_fingerprint(pinned) {
                    Ok(pinned) => pinned,
                    Err(error) => return Self::Invalid(error),
                };
                if pinned != computed_fingerprint {
                    return Self::Invalid(format!(
                        "RUNBA_UPDATE_PUBLIC_KEY_SHA256 与内置公钥指纹不一致：期望 {pinned}，实际 {computed_fingerprint}"
                    ));
                }
                Self::Configured {
                    base_url: url.trim_end_matches('/').to_owned(),
                    keyring,
                }
            }
            _ => Self::Invalid(
                "RUNBA_UPDATE_URL、RUNBA_UPDATE_PUBLIC_KEY 与 RUNBA_UPDATE_PUBLIC_KEY_SHA256 必须同时配置或同时留空"
                    .to_owned(),
            ),
        }
    }

    /// 配置完成时返回基础地址与预信任密钥环；未配置或无效返回 `None`。
    pub(crate) fn configured_parts(&self) -> Option<(&str, &KeyRing)> {
        match self {
            Self::Configured { base_url, keyring } => Some((base_url, keyring)),
            Self::Unconfigured | Self::Invalid(_) => None,
        }
    }
}

/// 清单中单个平台制品的受信任元数据。
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Artifact {
    pub(crate) url: String,
    pub(crate) file_name: String,
    pub(crate) size: u64,
    pub(crate) sha256: String,
}

/// 已通过结构校验的更新清单 v1；字段已经过严格范围检查，调用方可直接比较版本与下载。
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Manifest {
    pub(crate) sequence: u64,
    pub(crate) version: Version,
    pub(crate) notes_zh: Option<String>,
    pub(crate) notes_en: Option<String>,
    pub(crate) artifacts: BTreeMap<String, Artifact>,
}

impl Manifest {
    /// 按当前目标平台取安装包；缺失意味着该平台没有可用更新，不得回退到其他架构。
    pub(crate) fn artifact_for(&self, target: TargetPlatform) -> Option<&Artifact> {
        self.artifacts.get(target.id())
    }

    /// 按语言选择发布说明；缺失首选语言时回退另一语言，保证空说明不会出现空行。
    pub(crate) fn notes_for(&self, zh: bool) -> Option<&str> {
        if zh {
            self.notes_zh.as_deref().or(self.notes_en.as_deref())
        } else {
            self.notes_en.as_deref().or(self.notes_zh.as_deref())
        }
    }
}

/// 通过签名、密钥环、序号与结构校验的清单结果。
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct VerifiedManifest {
    pub(crate) manifest: Manifest,
    pub(crate) manifest_sha256: String,
    pub(crate) key_id_hex: String,
    pub(crate) trusted_comment: String,
}

/// 与本地已保存状态比较后的序号结论。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SequenceDecision {
    Idempotent,
    Ahead,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct RawManifest {
    schema_version: u32,
    sequence: u64,
    version: String,
    #[serde(default)]
    notes: Option<RawNotes>,
    artifacts: BTreeMap<String, RawArtifact>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawNotes {
    #[serde(rename = "zh-CN")]
    zh_cn: Option<String>,
    #[serde(rename = "en-US")]
    en_us: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct RawArtifact {
    url: String,
    size: u64,
    sha256: String,
}

/// 校验更新公钥文本为合法 active Minisign Ed25519 公钥，计算原始 32 字节公钥指纹并拒绝公开测试密钥。
fn parse_update_public_key(text: &str) -> Result<(KeyRing, String), String> {
    let entry = KeyEntry::active(text).map_err(|error| {
        format!(
            "RUNBA_UPDATE_PUBLIC_KEY 不是合法 Minisign Ed25519 公钥：{}",
            error.message()
        )
    })?;
    let digest: [u8; 32] = Sha256::digest(entry.public_key().bytes()).into();
    let fingerprint = hex_lower(&digest);
    let known = known_test_key_fingerprints()
        .map_err(|error| format!("公开测试公钥指纹清单不可用：{error}"))?;
    if known.iter().any(|existing| existing == &fingerprint) {
        return Err(
            "RUNBA_UPDATE_PUBLIC_KEY 是仓库公开的测试公钥，正式构建拒绝使用测试密钥".to_owned(),
        );
    }
    let keyring = KeyRing::new(vec![entry]).map_err(|error| {
        format!(
            "RUNBA_UPDATE_PUBLIC_KEY 无法组成有效密钥环：{}",
            error.message()
        )
    })?;
    Ok((keyring, fingerprint))
}

/// 校验并规范化独立公钥指纹固定值：口径同市场，接受 64 位十六进制并规范为小写比较。
fn normalize_update_fingerprint(value: &str) -> Result<String, String> {
    if value.len() != 64 || !value.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return Err("RUNBA_UPDATE_PUBLIC_KEY_SHA256 必须是 64 位十六进制 SHA-256 指纹".to_owned());
    }
    Ok(value.to_ascii_lowercase())
}

/// 校验正式更新 URL：只接受无凭据、无查询串、无片段的公网 HTTPS 地址。
///
/// 与市场配置保持相同信任口径，额外拒绝私有/回环/链路本地地址与单标签内网主机名，避免正式
/// 更新被指向测试站点或本机服务；路径前缀允许保留，便于发布站点挂载在子路径下。
pub(crate) fn validate_https_public_url(raw: &str, label: &str) -> Result<(), String> {
    if raw.is_empty() || raw.len() > MAX_URL_CHARS {
        return Err(format!("{label} 长度必须在 1-{MAX_URL_CHARS} 字节之间"));
    }
    if raw.trim() != raw
        || raw
            .chars()
            .any(|character| character.is_control() || character.is_whitespace())
    {
        return Err(format!("{label} 不得包含控制字符、空白或首尾空白"));
    }
    let parsed = Url::parse(raw).map_err(|error| format!("{label} 不是合法 URL：{error}"))?;
    if parsed.scheme() != "https" {
        return Err(format!("{label} 必须使用 https 协议"));
    }
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return Err(format!("{label} 不得内嵌用户名或密码"));
    }
    if parsed.query().is_some() || parsed.fragment().is_some() {
        return Err(format!("{label} 不得包含查询串或片段"));
    }
    let host = parsed
        .host_str()
        .filter(|host| !host.is_empty())
        .ok_or_else(|| format!("{label} 缺少主机名"))?;
    validate_public_host(host).map_err(|reason| format!("{label} {reason}"))
}

/// 判断主机名不是测试/保留域名、回环、私有网络或单标签内网名。
fn validate_public_host(host: &str) -> Result<(), String> {
    let normalized = host.trim_end_matches('.').to_ascii_lowercase();
    if normalized == "localhost"
        || normalized.ends_with(".localhost")
        || normalized.ends_with(".test")
        || normalized.ends_with(".invalid")
        || normalized.ends_with(".example")
        || normalized.ends_with(".example.com")
        || normalized.ends_with(".example.net")
        || normalized.ends_with(".example.org")
    {
        return Err("不得指向测试、保留或本地主机".to_owned());
    }
    let bare = normalized.trim_start_matches('[').trim_end_matches(']');
    if let Ok(ip) = bare.parse::<IpAddr>() {
        return if is_forbidden_ip(ip) {
            Err("不得指向回环、私有、链路本地、映射或未指定地址".to_owned())
        } else {
            Ok(())
        };
    }
    if !normalized.contains('.') || normalized.len() > 253 {
        return Err("主机名必须是公网域名".to_owned());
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
            return Err("主机名格式非法".to_owned());
        }
    }
    Ok(())
}

/// 判断 IP 是否属于禁止的本地/私有/保留范围（IPv4 与 IPv6 分开处理）。
fn is_forbidden_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => is_forbidden_ipv4(v4),
        IpAddr::V6(v6) => is_forbidden_ipv6(v6),
    }
}

/// 判断 IPv4 是否属于回环、私有、链路本地、保留、基准测试或组播范围。
fn is_forbidden_ipv4(v4: Ipv4Addr) -> bool {
    let octets = v4.octets();
    v4 == Ipv4Addr::UNSPECIFIED
        || v4.is_loopback()
        || v4.is_private()
        || v4.is_link_local()
        || v4.is_broadcast()
        || v4.is_documentation()
        || v4.is_multicast()
        || (octets[0] == 100 && (64..=127).contains(&octets[1]))
        || (octets[0] == 192 && octets[1] == 0)
        || (octets[0] == 198 && matches!(octets[1], 18 | 19))
}

/// 判断 IPv6 是否属于回环、私有/ULA、链路本地、站点本地、组播或 IPv4 映射/转换形态。
///
/// 映射形态（`::ffff:127.0.0.1` 等）与 IPv4 兼容/NAT64/6to4 内嵌私网地址可能绕过简单
/// 前缀判断，统一按禁止地址处理；公网 IPv6 仍可通过。
fn is_forbidden_ipv6(v6: Ipv6Addr) -> bool {
    if v6 == Ipv6Addr::UNSPECIFIED
        || v6.is_loopback()
        || v6.is_unique_local()
        || v6.is_unicast_link_local()
        || v6.is_multicast()
    {
        return true;
    }
    let segments = v6.segments();
    if segments[0] & 0xffc0 == 0xfec0 {
        return true;
    }
    if v6.to_ipv4().is_some() || v6.to_ipv4_mapped().is_some() {
        return true;
    }
    if segments[0] == 0x0064
        && segments[1] == 0xff9b
        && segments[2..6].iter().all(|segment| *segment == 0)
    {
        return true;
    }
    if segments[0] == 0x2002 {
        let embedded = Ipv4Addr::new(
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

/// 校验签名文件格式、公钥选择、文件签名、全局签名、密钥状态与清单结构，并返回可信结果。
///
/// 验证顺序与市场签名契约一致：序号只读自两种签名均通过后的 trusted comment；清单 JSON
/// 也只在签名通过后解析，避免让未认证数据影响错误分支或产生解析器差异。
pub(crate) fn verify_update_signature(
    manifest_bytes: &[u8],
    signature_text: &str,
    keyring: &KeyRing,
) -> Result<VerifiedManifest, ManifestError> {
    if manifest_bytes.is_empty() || manifest_bytes.len() > MAX_MANIFEST_BYTES {
        return Err(ManifestError::new(
            ManifestErrorKind::InvalidInput,
            format!("更新清单长度必须在 1-{MAX_MANIFEST_BYTES} 字节之间"),
        ));
    }
    let file = SignatureFile::parse(signature_text)
        .map_err(|error| ManifestError::new(ManifestErrorKind::SignatureFormat, error.message()))?;
    let entry = keyring
        .find(&file.key_id)
        .map_err(|error| ManifestError::new(ManifestErrorKind::UnknownKey, error.message()))?;
    let public_key = entry.public_key();
    if !verify_ed25519(public_key, manifest_bytes, &file.signature) {
        return Err(ManifestError::new(
            ManifestErrorKind::InvalidSignature,
            "更新清单字节与文件签名不匹配",
        ));
    }
    let mut global_message = Vec::with_capacity(file.signature.len() + file.trusted_comment.len());
    global_message.extend_from_slice(&file.signature);
    global_message.extend_from_slice(file.trusted_comment.as_bytes());
    if !verify_ed25519(public_key, &global_message, &file.global_signature) {
        return Err(ManifestError::new(
            ManifestErrorKind::InvalidGlobalSignature,
            "更新 trusted comment 与全局签名不匹配",
        ));
    }
    let sequence = parse_trusted_sequence(&file.trusted_comment)?;
    entry
        .assert_usable(sequence)
        .map_err(|error| ManifestError::new(ManifestErrorKind::KeyUnusable, error.message()))?;
    let manifest = parse_manifest_bytes(manifest_bytes)?;
    if manifest.sequence != sequence {
        return Err(ManifestError::new(
            ManifestErrorKind::SequenceMismatch,
            format!(
                "trusted comment 序号 {sequence} 与清单序号 {} 不一致",
                manifest.sequence
            ),
        ));
    }
    let digest: [u8; 32] = Sha256::digest(manifest_bytes).into();
    Ok(VerifiedManifest {
        manifest,
        manifest_sha256: hex_lower(&digest),
        key_id_hex: entry.key_id_hex(),
        trusted_comment: file.trusted_comment,
    })
}

/// 使用 ed25519-dalek 严格校验 Ed25519 签名；拒绝非规范编码与小阶公钥。
fn verify_ed25519(public_key: &PublicKey, message: &[u8], signature: &[u8; 64]) -> bool {
    let Ok(verifying_key) = VerifyingKey::from_bytes(public_key.bytes()) else {
        return false;
    };
    verifying_key
        .verify_strict(message, &Signature::from_bytes(signature))
        .is_ok()
}

/// 解析并校验更新 trusted comment 的规范十进制序号。
fn parse_trusted_sequence(trusted_comment: &str) -> Result<u64, ManifestError> {
    let text = trusted_comment
        .strip_prefix(TRUSTED_COMMENT_PREFIX)
        .ok_or_else(|| {
            ManifestError::new(
                ManifestErrorKind::InvalidTrustedComment,
                "trusted comment 缺少更新清单序号前缀",
            )
        })?;
    let canonical = !text.is_empty()
        && text.len() <= 16
        && !text.starts_with('0')
        && text.bytes().all(|byte| byte.is_ascii_digit());
    if !canonical {
        return Err(ManifestError::new(
            ManifestErrorKind::InvalidTrustedComment,
            "更新清单 trusted comment 序号必须是规范十进制",
        ));
    }
    let sequence = text.parse::<u64>().map_err(|_| {
        ManifestError::new(
            ManifestErrorKind::InvalidTrustedComment,
            "更新清单 trusted comment 序号超出 u64 范围",
        )
    })?;
    if sequence == 0 || sequence > MAX_SEQUENCE {
        return Err(ManifestError::new(
            ManifestErrorKind::InvalidTrustedComment,
            "更新清单 trusted comment 序号超出安全范围",
        ));
    }
    Ok(sequence)
}

/// 解析已验签的清单 JSON 并校验 v1 字段契约。
///
/// 使用 `serde` 强类型与 `deny_unknown_fields` 保持与发布侧生成器一致；`sequence` 与 `size`
/// 必须是 JSON 无符号整数字面量，`8.0`/`8e0`/字符串等写法会直接拒绝。
pub(crate) fn parse_manifest_bytes(manifest_bytes: &[u8]) -> Result<Manifest, ManifestError> {
    if manifest_bytes.is_empty() || manifest_bytes.len() > MAX_MANIFEST_BYTES {
        return Err(ManifestError::new(
            ManifestErrorKind::InvalidInput,
            format!("更新清单长度必须在 1-{MAX_MANIFEST_BYTES} 字节之间"),
        ));
    }
    if manifest_bytes.starts_with(&[0xef, 0xbb, 0xbf]) {
        return Err(ManifestError::new(
            ManifestErrorKind::InvalidInput,
            "更新清单不得包含 BOM",
        ));
    }
    let text = std::str::from_utf8(manifest_bytes).map_err(|_| {
        ManifestError::new(ManifestErrorKind::InvalidInput, "更新清单不是合法 UTF-8")
    })?;
    let raw: RawManifest = serde_json::from_str(text).map_err(|error| {
        ManifestError::new(
            ManifestErrorKind::InvalidInput,
            format!("更新清单不是合法 v1 JSON：{error}"),
        )
    })?;
    if raw.schema_version != 1 {
        return Err(ManifestError::new(
            ManifestErrorKind::InvalidInput,
            format!("不支持的更新清单版本 {}", raw.schema_version),
        ));
    }
    if raw.sequence == 0 || raw.sequence > MAX_SEQUENCE {
        return Err(ManifestError::new(
            ManifestErrorKind::InvalidInput,
            "更新清单 sequence 必须在安全正整数范围内",
        ));
    }
    if raw.version.trim() != raw.version {
        return Err(ManifestError::new(
            ManifestErrorKind::InvalidInput,
            "更新清单 version 不得包含首尾空白",
        ));
    }
    let version = Version::parse(&raw.version).map_err(|error| {
        ManifestError::new(
            ManifestErrorKind::InvalidInput,
            format!("更新清单 version 不是合法 SemVer：{error}"),
        )
    })?;
    if version.to_string() != raw.version {
        return Err(ManifestError::new(
            ManifestErrorKind::InvalidInput,
            "更新清单 version 必须是规范 SemVer 文本",
        ));
    }
    let (notes_zh, notes_en) = match raw.notes {
        Some(notes) => (
            validate_note(notes.zh_cn, "zh-CN")?,
            validate_note(notes.en_us, "en-US")?,
        ),
        None => (None, None),
    };
    if raw.artifacts.is_empty() || raw.artifacts.len() > MAX_ARTIFACTS {
        return Err(ManifestError::new(
            ManifestErrorKind::InvalidInput,
            format!("更新清单 artifacts 数量必须在 1-{MAX_ARTIFACTS} 之间"),
        ));
    }
    let mut artifacts = BTreeMap::new();
    for (target_id, artifact) in raw.artifacts {
        let target = TargetPlatform::parse_id(&target_id).ok_or_else(|| {
            ManifestError::new(
                ManifestErrorKind::InvalidArtifact,
                format!("更新清单包含未知目标平台 {target_id}"),
            )
        })?;
        validate_https_public_url(&artifact.url, "更新制品 URL")
            .map_err(|detail| ManifestError::new(ManifestErrorKind::UnsafeUrl, detail))?;
        if artifact.size == 0 || artifact.size > MAX_ARTIFACT_BYTES {
            return Err(ManifestError::new(
                ManifestErrorKind::InvalidArtifact,
                format!("制品 {target_id} 大小必须在 1-{MAX_ARTIFACT_BYTES} 字节之间"),
            ));
        }
        if artifact.sha256.len() != 64
            || !artifact
                .sha256
                .bytes()
                .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
        {
            return Err(ManifestError::new(
                ManifestErrorKind::InvalidArtifact,
                format!("制品 {target_id} sha256 必须是 64 位小写十六进制"),
            ));
        }
        let parsed = Url::parse(&artifact.url).map_err(|error| {
            ManifestError::new(
                ManifestErrorKind::UnsafeUrl,
                format!("更新制品 URL 非法：{error}"),
            )
        })?;
        let file_name = parsed
            .path_segments()
            .and_then(|mut segments| segments.rfind(|segment| !segment.is_empty()))
            .filter(|segment| target.allows_file_name(segment))
            .ok_or_else(|| {
                ManifestError::new(
                    ManifestErrorKind::InvalidArtifact,
                    format!("制品 {target_id} 文件名或扩展名不被当前平台允许"),
                )
            })?
            .to_owned();
        artifacts.insert(
            target_id,
            Artifact {
                url: artifact.url,
                file_name,
                size: artifact.size,
                sha256: artifact.sha256,
            },
        );
    }
    Ok(Manifest {
        sequence: raw.sequence,
        version,
        notes_zh,
        notes_en,
        artifacts,
    })
}

/// 校验发布说明字符串：去除纯空白为空，限制长度并拒绝除换行/制表符外的控制字符。
fn validate_note(value: Option<String>, label: &str) -> Result<Option<String>, ManifestError> {
    let Some(text) = value else {
        return Ok(None);
    };
    if text.trim().is_empty() {
        return Ok(None);
    }
    if text.chars().count() > MAX_NOTES_CHARS {
        return Err(ManifestError::new(
            ManifestErrorKind::InvalidInput,
            format!("更新说明 {label} 超过 {MAX_NOTES_CHARS} 字符上限"),
        ));
    }
    if text
        .chars()
        .any(|ch| ch.is_control() && ch != '\n' && ch != '\t')
    {
        return Err(ManifestError::new(
            ManifestErrorKind::InvalidInput,
            format!("更新说明 {label} 包含非法控制字符"),
        ));
    }
    Ok(Some(text))
}

/// 校验制品文件名为单路径组件且仅含安全 ASCII 字符，拒绝盘符、分隔符与 `..`。
fn is_safe_artifact_file_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 128
        && !name.contains("..")
        && name
            .bytes()
            .next()
            .is_some_and(|byte| byte.is_ascii_alphanumeric())
        && name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-'))
}

/// 比较已验签清单与本地保存的序号状态，落实防回滚与同序冲突检测。
pub(crate) fn compare_sequence(
    sequence: u64,
    manifest_sha256: &str,
    last_sequence: u64,
    last_manifest_sha256: &str,
) -> Result<SequenceDecision, ManifestError> {
    if sequence < last_sequence {
        return Err(ManifestError::new(
            ManifestErrorKind::SequenceRollback,
            format!("更新清单序号 {sequence} 低于已保存序号 {last_sequence}"),
        ));
    }
    if sequence == last_sequence {
        if manifest_sha256 != last_manifest_sha256 {
            return Err(ManifestError::new(
                ManifestErrorKind::SequenceConflict,
                format!("同一更新序号 {sequence} 出现了不同的清单字节"),
            ));
        }
        return Ok(SequenceDecision::Idempotent);
    }
    Ok(SequenceDecision::Ahead)
}

/// 输出小写十六进制摘要，与清单 sha256 字段、状态文件和发布工具统一。
pub(crate) fn hex_lower(bytes: &[u8]) -> String {
    let mut text = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        use std::fmt::Write as _;
        let _ = write!(&mut text, "{byte:02x}");
    }
    text
}

#[cfg(test)]
mod tests {
    use base64::Engine as _;
    use base64::engine::general_purpose::STANDARD;
    use ed25519_dalek::{Signer, SigningKey};
    use runba_market_signature::{KeyEntry, KeyRing};

    use super::*;

    /// 按完整种子字节派生公开测试密钥与公钥环，仅用于隔离单元测试与跨语言夹具。
    fn test_key_seed(seed: [u8; 32]) -> (SigningKey, KeyRing, String) {
        let signing = SigningKey::from_bytes(&seed);
        let public_bytes = signing.verifying_key().to_bytes();
        let key_id = runba_market_signature::derive_key_id(&public_bytes);
        let mut blob = Vec::new();
        blob.extend_from_slice(b"Ed");
        blob.extend_from_slice(&key_id);
        blob.extend_from_slice(&public_bytes);
        let public_text = format!(
            "untrusted comment: runba update test key\n{}\n",
            STANDARD.encode(blob)
        );
        let keyring = KeyRing::new(vec![
            KeyEntry::active(&public_text).expect("测试更新公钥必须合法"),
        ])
        .expect("测试更新密钥环必须非空");
        (signing, keyring, public_text)
    }

    /// 构造固定公开测试种子对应的签名密钥与公钥环。
    pub(crate) fn test_key(seed_byte: u8) -> (SigningKey, KeyRing, String) {
        test_key_seed([seed_byte; 32])
    }

    /// 计算公钥文本的原始 32 字节公钥 SHA-256 指纹，与生产校验和共享清单同口径。
    fn public_key_fingerprint(public_text: &str) -> String {
        let entry = KeyEntry::active(public_text).expect("测试公钥必须合法");
        let digest: [u8; 32] = Sha256::digest(entry.public_key().bytes()).into();
        hex_lower(&digest)
    }

    /// 构造仅含公钥、无私钥的正式格式夹具；它不由任何公开测试种子派生，用于正向配置路径。
    fn production_format_fixture() -> (String, String) {
        let raw: [u8; 32] =
            Sha256::digest(b"runba-update production format fixture public key only").into();
        let key_id = runba_market_signature::derive_key_id(&raw);
        let mut blob = Vec::new();
        blob.extend_from_slice(b"Ed");
        blob.extend_from_slice(&key_id);
        blob.extend_from_slice(&raw);
        let text = format!(
            "untrusted comment: Runba update production format fixture\n{}\n",
            STANDARD.encode(blob)
        );
        let fingerprint = hex_lower(&Sha256::digest(raw));
        (text, fingerprint)
    }

    /// 仓内全部公开测试种子（按字节种子、市场向量和工具新增种子分组）的完整列表。
    fn known_public_test_seeds() -> Vec<(String, [u8; 32])> {
        let mut seeds = Vec::new();
        for byte in [
            1u8, 2, 4, 11, 12, 16, 21, 31, 0x11, 0x22, 0x24, 0x25, 0x41, 0x42, 0x43,
        ] {
            seeds.push((format!("seed-{byte:#04x}"), [byte; 32]));
        }
        let mut seed_a = [0u8; 32];
        let mut seed_b = [0u8; 32];
        let mut seed_c = [0u8; 32];
        for index in 0..32u8 {
            seed_a[index as usize] = index;
            seed_b[index as usize] = 0x20 + index;
            seed_c[index as usize] = 0x40 + index;
        }
        seeds.push(("market-vector-a".to_owned(), seed_a));
        seeds.push(("market-vector-b".to_owned(), seed_b));
        seeds.push(("market-vector-c".to_owned(), seed_c));
        seeds
    }

    /// 生成四行更新清单签名；测试与夹具共用，字节布局必须与发布侧脚本一致。
    pub(crate) fn sign_manifest(signing: &SigningKey, bytes: &[u8], sequence: u64) -> String {
        let public_bytes = signing.verifying_key().to_bytes();
        let key_id = runba_market_signature::derive_key_id(&public_bytes);
        let signature = signing.sign(bytes).to_bytes();
        let mut blob = Vec::new();
        blob.extend_from_slice(b"Ed");
        blob.extend_from_slice(&key_id);
        blob.extend_from_slice(&signature);
        let trusted_comment = format!("{TRUSTED_COMMENT_PREFIX}{sequence}");
        let mut global_message = Vec::new();
        global_message.extend_from_slice(&signature);
        global_message.extend_from_slice(trusted_comment.as_bytes());
        let global = signing.sign(&global_message).to_bytes();
        format!(
            "untrusted comment: Runba update manifest signature\n{}\ntrusted comment: {}\n{}\n",
            STANDARD.encode(blob),
            trusted_comment,
            STANDARD.encode(global)
        )
    }

    /// 生成测试用合法清单 JSON，允许按需替换字段以覆盖负向场景。
    fn sample_manifest(version: &str, sequence: u64, url_base: &str) -> Vec<u8> {
        let body = serde_json::json!({
            "schemaVersion": 1,
            "sequence": sequence,
            "version": version,
            "notes": {
                "zh-CN": "修复问题",
                "en-US": "Bug fixes"
            },
            "artifacts": {
                "windows-x64": {
                    "url": format!("{url_base}/Runba-{version}-windows-x64-setup.exe"),
                    "size": 12u64,
                    "sha256": "a".repeat(64)
                },
                "macos-arm64": {
                    "url": format!("{url_base}/Runba-{version}-macos-arm64.dmg"),
                    "size": 34u64,
                    "sha256": "b".repeat(64)
                }
            }
        });
        serde_json::to_vec_pretty(&body).expect("序列化测试清单")
    }

    /// 共用测试指纹文件必须只含规范小写 SHA-256，并拒绝非法十六进制、重复与空清单。
    #[test]
    fn shared_test_fingerprint_file_parses_and_rejects_malformed_lines() {
        let valid = format!("# comment\n\n  # indented comment\n{}\n", "a".repeat(64));
        assert_eq!(
            parse_test_key_fingerprints(&valid).expect("含注释的合法清单"),
            vec!["a".repeat(64)]
        );
        for bad in [
            format!("{}\n", "A".repeat(64)),
            format!("{}\n", "a".repeat(63)),
            format!("{}\n", "g".repeat(64)),
            format!("{}\n{}\n", "a".repeat(64), "a".repeat(64)),
            "# only comments\n".to_owned(),
        ] {
            assert!(
                parse_test_key_fingerprints(&bad).is_err(),
                "非法测试指纹清单应拒绝：{bad}"
            );
        }
        let shared = parse_test_key_fingerprints(TEST_KEY_FINGERPRINTS_TEXT)
            .expect("仓内共用测试指纹清单必须合法");
        assert!(shared.len() >= 26);
        assert!(shared.iter().all(|line| {
            line.len() == 64
                && line
                    .bytes()
                    .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
        }));
    }

    /// URL、公钥与独立指纹必须三项成组；正向配置使用无私钥的格式夹具，不以已知测试种子冒充正式。
    #[test]
    fn build_source_requires_pinned_three_way_config() {
        let (fixture_key, fixture_fingerprint) = production_format_fixture();
        let shared = parse_test_key_fingerprints(TEST_KEY_FINGERPRINTS_TEXT).expect("共享清单");
        assert!(
            !shared.contains(&fixture_fingerprint),
            "正向格式夹具不得是公开测试种子密钥"
        );
        assert!(matches!(
            UpdateSource::from_build_values(None, None, None),
            UpdateSource::Unconfigured
        ));
        assert!(matches!(
            UpdateSource::from_build_values(Some("  "), Some("\n"), Some(" ")),
            UpdateSource::Unconfigured
        ));
        for (url, key, fingerprint) in [
            (Some("https://updates.runba.dev"), None, None),
            (None, Some(fixture_key.as_str()), None),
            (None, None, Some(fixture_fingerprint.as_str())),
            (
                Some("https://updates.runba.dev"),
                Some(fixture_key.as_str()),
                None,
            ),
            (
                Some("https://updates.runba.dev"),
                None,
                Some(fixture_fingerprint.as_str()),
            ),
            (
                None,
                Some(fixture_key.as_str()),
                Some(fixture_fingerprint.as_str()),
            ),
        ] {
            match UpdateSource::from_build_values(url, key, fingerprint) {
                UpdateSource::Invalid(message) => assert!(
                    message.contains("RUNBA_UPDATE_URL")
                        && message.contains("RUNBA_UPDATE_PUBLIC_KEY")
                        && message.contains("RUNBA_UPDATE_PUBLIC_KEY_SHA256"),
                    "部分配置错误需列明三项变量：{message}"
                ),
                other => panic!("部分配置必须失败关闭：{other:?}"),
            }
        }
        let configured = UpdateSource::from_build_values(
            Some(" https://updates.runba.dev/base/ "),
            Some(&format!(" {fixture_key} ")),
            Some(&format!(" {} ", fixture_fingerprint.to_uppercase())),
        );
        match configured {
            UpdateSource::Configured { base_url, .. } => {
                assert_eq!(base_url, "https://updates.runba.dev/base");
            }
            other => panic!("三项合法配置应通过：{other:?}"),
        }
        for bad_fingerprint in [
            "a".repeat(63),
            "a".repeat(65),
            "g".repeat(64),
            "0".repeat(64),
        ] {
            match UpdateSource::from_build_values(
                Some("https://updates.runba.dev"),
                Some(&fixture_key),
                Some(&bad_fingerprint),
            ) {
                UpdateSource::Invalid(message) => assert!(
                    message.contains("RUNBA_UPDATE_PUBLIC_KEY_SHA256"),
                    "指纹错误需指明变量：{message}"
                ),
                other => panic!("错误指纹必须拒绝：{other:?}"),
            }
        }
        assert!(matches!(
            UpdateSource::from_build_values(
                Some("https://updates.runba.dev"),
                Some("not-a-key"),
                Some(&fixture_fingerprint),
            ),
            UpdateSource::Invalid(_)
        ));
    }

    /// 所有仓内公开测试种子（含市场向量、xtask、发行检查与更新测试新增种子）必须登记并被正式配置拒绝。
    #[test]
    fn build_source_rejects_all_public_test_seed_keys() {
        let shared = parse_test_key_fingerprints(TEST_KEY_FINGERPRINTS_TEXT).expect("共享清单");
        for (name, seed) in known_public_test_seeds() {
            let (_, _, public_text) = test_key_seed(seed);
            let fingerprint = public_key_fingerprint(&public_text);
            assert!(
                shared.iter().any(|existing| existing == &fingerprint),
                "{name} 的公钥指纹 {fingerprint} 未登记到共用清单"
            );
            match UpdateSource::from_build_values(
                Some("https://updates.runba.dev"),
                Some(&public_text),
                Some(&fingerprint),
            ) {
                UpdateSource::Invalid(message) => {
                    assert!(message.contains("测试公钥"), "{name}: {message}")
                }
                other => panic!("公开测试种子 {name} 必须被拒绝：{other:?}"),
            }
        }
        // 测试直接把重复字节当 32 字节公钥材料的夹具（xtask/发行检查）也按原始字节指纹拒绝。
        for byte in [1u8, 2, 4, 0x11, 0x22, 0x41, 0x42] {
            let raw = [byte; 32];
            let fingerprint = hex_lower(&Sha256::digest(raw));
            assert!(
                shared.iter().any(|existing| existing == &fingerprint),
                "原始公钥材料夹具指纹 {fingerprint} 未登记到共用清单"
            );
            let key_id = runba_market_signature::derive_key_id(&raw);
            let mut blob = Vec::new();
            blob.extend_from_slice(b"Ed");
            blob.extend_from_slice(&key_id);
            blob.extend_from_slice(&raw);
            let public_text = format!(
                "untrusted comment: runba raw test fixture\n{}\n",
                STANDARD.encode(blob)
            );
            match UpdateSource::from_build_values(
                Some("https://updates.runba.dev"),
                Some(&public_text),
                Some(&fingerprint),
            ) {
                UpdateSource::Invalid(message) => {
                    assert!(message.contains("测试公钥"), "raw-{byte:#x}: {message}")
                }
                other => panic!("原始测试公钥材料必须被拒绝：{other:?}"),
            }
        }
        // plugin-center 生产配置格式夹具公钥虽无私钥，仍作为已知测试材料拒绝正式信任。
        let valid_test_key = "untrusted comment: Runba production format test public key\nRWR6VcX0ZxgfsIQ2a6Ecm2x424LLF0dBL3TbAxo4v4ATOZDfzuG54bE7\n";
        let valid_test_fingerprint =
            "7a55c5f467181fb08daf85cba6cbde8c1f78df7eb9d1bf7ad73056f8e82bbb44";
        assert!(shared.iter().any(|line| line == valid_test_fingerprint));
        match UpdateSource::from_build_values(
            Some("https://updates.runba.dev"),
            Some(valid_test_key),
            Some(valid_test_fingerprint),
        ) {
            UpdateSource::Invalid(message) => {
                assert!(message.contains("测试公钥"), "valid-format-key: {message}")
            }
            other => panic!("格式夹具测试公钥必须被拒绝：{other:?}"),
        }
    }

    /// 公网 HTTPS 约束覆盖测试域名、凭据、IPv4/IPv6 私有与映射地址，同时接受正常公网 IPv6。
    #[test]
    fn build_source_validates_public_https_and_ipv6() {
        let (public_key, fingerprint) = production_format_fixture();
        for url in [
            "http://updates.runba.dev",
            "https://localhost",
            "https://updates.runba.test",
            "https://127.0.0.1",
            "https://10.0.0.8",
            "https://169.254.1.1",
            "https://[::1]",
            "https://[::]",
            "https://[::ffff:127.0.0.1]",
            "https://[::ffff:10.0.0.1]",
            "https://[::ffff:192.168.1.1]",
            "https://[::ffff:169.254.1.1]",
            "https://[fe80::1]",
            "https://[fc00::1]",
            "https://[fd12:3456::1]",
            "https://[fec0::1]",
            "https://[ff02::1]",
            "https://[64:ff9b::127.0.0.1]",
            "https://user:pass@updates.runba.dev",
            "https://updates.runba.dev?token=1",
            "https://updates.runba.dev#frag",
            "https://intranet",
        ] {
            match UpdateSource::from_build_values(Some(url), Some(&public_key), Some(&fingerprint))
            {
                UpdateSource::Invalid(_) => {}
                other => panic!("非法更新源应拒绝 {url}：{other:?}"),
            }
        }
        for url in [
            "https://[2606:4700:4700::1111]",
            "https://[2001:4860:4860::8888]/updates",
        ] {
            assert!(
                matches!(
                    UpdateSource::from_build_values(
                        Some(url),
                        Some(&public_key),
                        Some(&fingerprint)
                    ),
                    UpdateSource::Configured { .. }
                ),
                "公网 IPv6 更新源应通过：{url}"
            );
        }
    }

    /// 正常签名清单应通过，并保留清单字节摘要、序号与发布说明。
    #[test]
    fn signed_manifest_verifies_and_matches_sequence() {
        let (signing, keyring, _) = test_key(0x42);
        let bytes = sample_manifest("2.0.0", 7, "https://updates.runba.dev");
        let signature = sign_manifest(&signing, &bytes, 7);
        let verified = verify_update_signature(&bytes, &signature, &keyring).expect("验签应通过");
        assert_eq!(verified.manifest.sequence, 7);
        assert_eq!(verified.manifest.version, Version::new(2, 0, 0));
        assert_eq!(verified.manifest.notes_zh.as_deref(), Some("修复问题"));
        assert_eq!(verified.manifest.notes_en.as_deref(), Some("Bug fixes"));
        assert_eq!(verified.manifest_sha256, hex_lower(&Sha256::digest(&bytes)));
        let artifact = verified
            .manifest
            .artifact_for(TargetPlatform::new(TargetOs::Windows, TargetArch::X64))
            .expect("windows-x64 制品存在");
        assert_eq!(artifact.file_name, "Runba-2.0.0-windows-x64-setup.exe");
        assert_eq!(artifact.size, 12);
        assert_eq!(artifact.sha256, "a".repeat(64));
    }

    /// 篡改清单/注释、错误密钥、序号不一致与非法 trusted comment 都必须失败关闭。
    #[test]
    fn signature_and_comment_tampering_are_rejected() {
        let (signing, keyring, _) = test_key(0x42);
        let bytes = sample_manifest("2.0.0", 7, "https://updates.runba.dev");
        let signature = sign_manifest(&signing, &bytes, 7);
        let mut tampered = bytes.clone();
        tampered[0] ^= b' ';
        assert_eq!(
            verify_update_signature(&tampered, &signature, &keyring)
                .expect_err("清单篡改")
                .kind,
            ManifestErrorKind::InvalidSignature
        );
        let bad_comment = signature.replace("sequence=7", "sequence=8");
        assert_eq!(
            verify_update_signature(&bytes, &bad_comment, &keyring)
                .expect_err("注释篡改")
                .kind,
            ManifestErrorKind::InvalidGlobalSignature
        );
        let (_, other_ring, _) = test_key(0x43);
        assert_eq!(
            verify_update_signature(&bytes, &signature, &other_ring)
                .expect_err("错误密钥")
                .kind,
            ManifestErrorKind::UnknownKey
        );
        let mismatched = sign_manifest(&signing, &bytes, 8);
        assert_eq!(
            verify_update_signature(&bytes, &mismatched, &keyring)
                .expect_err("序号不一致")
                .kind,
            ManifestErrorKind::SequenceMismatch
        );
        let leading_zero = signature.replace("sequence=7", "sequence=07");
        assert_eq!(
            verify_update_signature(&bytes, &leading_zero, &keyring)
                .expect_err("篡改注释")
                .kind,
            ManifestErrorKind::InvalidGlobalSignature
        );
        for bad_comment in [
            "runba-update manifest sequence=0",
            "runba-update manifest sequence=07",
            "runba-update manifest sequence=7.0",
            "runba-update manifest sequence=9007199254740992",
            "runba-market catalog sequence=7",
        ] {
            assert_eq!(
                parse_trusted_sequence(bad_comment)
                    .expect_err("非规范 trusted comment 序号必须拒绝")
                    .kind,
                ManifestErrorKind::InvalidTrustedComment,
                "{bad_comment}"
            );
        }
    }

    /// 生产仅安装版扩展名契约必须与 Node 发布侧一致：只接受 .exe/.dmg/.deb 并拒绝历史格式。
    #[test]
    fn installer_only_extension_contract_rejects_legacy_formats() {
        let cases = [
            (
                TargetPlatform::new(TargetOs::Windows, TargetArch::X64),
                "Runba-2.0.0-windows-x64-setup.exe",
                [
                    "Runba-2.0.0-windows-x64.msi",
                    "Runba-2.0.0-windows-x64.zip",
                    "Runba-2.0.0-windows-x64.sh",
                ],
            ),
            (
                TargetPlatform::new(TargetOs::MacOs, TargetArch::Arm64),
                "Runba-2.0.0-macos-arm64.dmg",
                [
                    "Runba-2.0.0-macos-arm64.pkg",
                    "Runba-2.0.0-macos-arm64.zip",
                    "Runba-2.0.0-macos-arm64.sh",
                ],
            ),
            (
                TargetPlatform::new(TargetOs::Linux, TargetArch::X64),
                "Runba-2.0.0-linux-x64.deb",
                [
                    "Runba-2.0.0-linux-x64.AppImage",
                    "Runba-2.0.0-linux-x64.appimage",
                    "Runba-2.0.0-linux-x64.rpm",
                ],
            ),
        ];
        for (target, allowed, rejected) in cases {
            assert!(
                target.allows_file_name(allowed),
                "应允许生产安装版：{allowed}"
            );
            for bad in rejected {
                assert!(!target.allows_file_name(bad), "应拒绝非安装版格式：{bad}");
            }
        }
    }

    /// 清单字段约束必须严格：浮点序号/大小、未知字段、非 HTTPS、错误扩展名和越界大小都拒绝。
    #[test]
    fn manifest_schema_rejects_unsafe_or_noncanonical_values() {
        let valid = sample_manifest("2.0.0", 7, "https://updates.runba.dev");
        let manifest = parse_manifest_bytes(&valid).expect("合法清单");
        assert_eq!(manifest.sequence, 7);
        let cases: Vec<(&str, Vec<u8>, ManifestErrorKind)> = vec![
            (
                "浮点序号",
                br#"{"schemaVersion":1,"sequence":7.0,"version":"2.0.0","artifacts":{}}"#.to_vec(),
                ManifestErrorKind::InvalidInput,
            ),
            (
                "未知字段",
                br#"{"schemaVersion":1,"sequence":7,"version":"2.0.0","extra":true,"artifacts":{}}"#.to_vec(),
                ManifestErrorKind::InvalidInput,
            ),
            (
                "旧版本号",
                br#"{"schemaVersion":2,"sequence":7,"version":"2.0.0","artifacts":{}}"#.to_vec(),
                ManifestErrorKind::InvalidInput,
            ),
            (
                "非 SemVer",
                br#"{"schemaVersion":1,"sequence":7,"version":"v2.0","artifacts":{}}"#.to_vec(),
                ManifestErrorKind::InvalidInput,
            ),
            (
                "空制品",
                br#"{"schemaVersion":1,"sequence":7,"version":"2.0.0","artifacts":{}}"#.to_vec(),
                ManifestErrorKind::InvalidInput,
            ),
            (
                "浮点大小",
                format!(
                    r#"{{"schemaVersion":1,"sequence":7,"version":"2.0.0","artifacts":{{"windows-x64":{{"url":"https://updates.runba.dev/a.exe","size":12.0,"sha256":"{}"}}}}}}"#,
                    "a".repeat(64)
                )
                .into_bytes(),
                ManifestErrorKind::InvalidInput,
            ),
            (
                "非 HTTPS 制品",
                format!(
                    r#"{{"schemaVersion":1,"sequence":7,"version":"2.0.0","artifacts":{{"windows-x64":{{"url":"http://updates.runba.dev/a.exe","size":12,"sha256":"{}"}}}}}}"#,
                    "a".repeat(64)
                )
                .into_bytes(),
                ManifestErrorKind::UnsafeUrl,
            ),
            (
                "IPv4 映射 IPv6 制品地址",
                format!(
                    r#"{{"schemaVersion":1,"sequence":7,"version":"2.0.0","artifacts":{{"windows-x64":{{"url":"https://[::ffff:127.0.0.1]/a.exe","size":12,"sha256":"{}"}}}}}}"#,
                    "a".repeat(64)
                )
                .into_bytes(),
                ManifestErrorKind::UnsafeUrl,
            ),
            (
                "链路本地 IPv6 制品地址",
                format!(
                    r#"{{"schemaVersion":1,"sequence":7,"version":"2.0.0","artifacts":{{"windows-x64":{{"url":"https://[fe80::1]/a.exe","size":12,"sha256":"{}"}}}}}}"#,
                    "a".repeat(64)
                )
                .into_bytes(),
                ManifestErrorKind::UnsafeUrl,
            ),
            (
                "错误扩展名",
                format!(
                    r#"{{"schemaVersion":1,"sequence":7,"version":"2.0.0","artifacts":{{"windows-x64":{{"url":"https://updates.runba.dev/a.sh","size":12,"sha256":"{}"}}}}}}"#,
                    "a".repeat(64)
                )
                .into_bytes(),
                ManifestErrorKind::InvalidArtifact,
            ),
            (
                "历史 Windows MSI 扩展名",
                format!(
                    r#"{{"schemaVersion":1,"sequence":7,"version":"2.0.0","artifacts":{{"windows-x64":{{"url":"https://updates.runba.dev/a.msi","size":12,"sha256":"{}"}}}}}}"#,
                    "a".repeat(64)
                )
                .into_bytes(),
                ManifestErrorKind::InvalidArtifact,
            ),
            (
                "历史 macOS PKG 扩展名",
                format!(
                    r#"{{"schemaVersion":1,"sequence":7,"version":"2.0.0","artifacts":{{"macos-x64":{{"url":"https://updates.runba.dev/a.pkg","size":12,"sha256":"{}"}}}}}}"#,
                    "a".repeat(64)
                )
                .into_bytes(),
                ManifestErrorKind::InvalidArtifact,
            ),
            (
                "历史 Linux AppImage 扩展名",
                format!(
                    r#"{{"schemaVersion":1,"sequence":7,"version":"2.0.0","artifacts":{{"linux-x64":{{"url":"https://updates.runba.dev/a.AppImage","size":12,"sha256":"{}"}}}}}}"#,
                    "a".repeat(64)
                )
                .into_bytes(),
                ManifestErrorKind::InvalidArtifact,
            ),
            (
                "路径穿越文件名",
                format!(
                    r#"{{"schemaVersion":1,"sequence":7,"version":"2.0.0","artifacts":{{"windows-x64":{{"url":"https://updates.runba.dev/..%2fa.exe","size":12,"sha256":"{}"}}}}}}"#,
                    "a".repeat(64)
                )
                .into_bytes(),
                ManifestErrorKind::InvalidArtifact,
            ),
            (
                "超大制品",
                format!(
                    r#"{{"schemaVersion":1,"sequence":7,"version":"2.0.0","artifacts":{{"windows-x64":{{"url":"https://updates.runba.dev/a.exe","size":{},"sha256":"{}"}}}}}}"#,
                    MAX_ARTIFACT_BYTES + 1,
                    "a".repeat(64)
                )
                .into_bytes(),
                ManifestErrorKind::InvalidArtifact,
            ),
            (
                "大写摘要",
                format!(
                    r#"{{"schemaVersion":1,"sequence":7,"version":"2.0.0","artifacts":{{"windows-x64":{{"url":"https://updates.runba.dev/a.exe","size":12,"sha256":"{}"}}}}}}"#,
                    "A".repeat(64)
                )
                .into_bytes(),
                ManifestErrorKind::InvalidArtifact,
            ),
        ];
        for (label, bytes, kind) in cases {
            let error = parse_manifest_bytes(&bytes).expect_err(label);
            assert_eq!(error.kind, kind, "{label}: {error:?}");
        }
    }

    /// 防回滚、同序冲突与同序幂等必须按契约区分，供状态持久化选择是否推进。
    #[test]
    fn sequence_comparison_detects_rollback_and_conflict() {
        assert_eq!(
            compare_sequence(7, "aa", 6, "bb").expect("前进"),
            SequenceDecision::Ahead
        );
        assert_eq!(
            compare_sequence(7, "aa", 7, "aa").expect("幂等"),
            SequenceDecision::Idempotent
        );
        assert_eq!(
            compare_sequence(6, "aa", 7, "bb").expect_err("回退").kind,
            ManifestErrorKind::SequenceRollback
        );
        assert_eq!(
            compare_sequence(7, "aa", 7, "bb").expect_err("冲突").kind,
            ManifestErrorKind::SequenceConflict
        );
    }

    /// 与发布工具共享的夹具必须能被宿主侧独立解析和验签，避免两种实现出现字节偏差。
    #[test]
    fn shared_release_fixture_verifies() {
        let manifest =
            include_bytes!("../../../../../packaging/update/tests/fixtures/update-manifest.json");
        let signature = include_str!(
            "../../../../../packaging/update/tests/fixtures/update-manifest.json.minisig"
        );
        let public_key =
            include_str!("../../../../../packaging/update/tests/fixtures/public-key.txt");
        let keyring = KeyRing::new(vec![
            KeyEntry::active(public_key).expect("夹具公钥必须合法"),
        ])
        .expect("夹具密钥环");
        let verified =
            verify_update_signature(manifest, signature, &keyring).expect("夹具清单必须验签通过");
        assert_eq!(verified.manifest.sequence, 1);
        assert_eq!(verified.manifest.version, Version::new(2, 0, 0));
        assert!(verified.manifest.notes_zh.is_some());
        assert!(verified.manifest.notes_en.is_some());
        let target = TargetPlatform::new(TargetOs::Windows, TargetArch::X64);
        assert_eq!(
            verified
                .manifest
                .artifact_for(target)
                .expect("夹具包含 windows-x64 制品")
                .file_name,
            "Runba-2.0.0-windows-x64-setup.exe"
        );
    }
}
