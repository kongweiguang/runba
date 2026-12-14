// @author kongweiguang

//! 正式市场构建期配置校验：只接受成对出现的 HTTPS 站点、Minisign 公钥与独立指纹固定值。
//!
//! 本模块只做纯函数校验，供 `build.rs` 与单元测试共用；运行时不会读取环境变量、
//! 网络响应或缓存文件来补充正式信任，避免测试公钥、保留测试域名或部署环境误配置
//! 进入正式发行包。

use runba_market_signature::{KeyEntry, KeyRing, PublicKey};
use url::Url;

/// P24u2 公开测试密钥指纹清单：Rust 与 Node 发行检查共用的唯一公开测试指纹源。
///
/// 清单包含所有仓内公开测试种子/材料派生的公钥指纹，构建期直接嵌入解析，不再在
/// plugin-center 维护第二份名单；新测试密钥必须先登记到该清单。
const SHARED_PUBLIC_TEST_FINGERPRINTS: &str =
    include_str!("../../../packaging/test-key-fingerprints.txt");

/// 解析并校验共享公开测试指纹清单，返回小写 64 位十六进制指纹列表。
///
/// 清单格式错误时失败关闭而不是忽略坏行，避免拼写错误导致某个公开测试密钥漏拒。
fn public_test_fingerprints() -> Result<Vec<&'static str>, String> {
    let mut fingerprints = Vec::new();
    for (index, raw_line) in SHARED_PUBLIC_TEST_FINGERPRINTS.lines().enumerate() {
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if line.len() != 64
            || !line
                .bytes()
                .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
        {
            return Err(format!(
                "共享公开测试密钥指纹清单第 {} 行格式非法",
                index + 1
            ));
        }
        fingerprints.push(line);
    }
    if fingerprints.is_empty() {
        return Err("共享公开测试密钥指纹清单为空".to_owned());
    }
    Ok(fingerprints)
}

/// 已通过构建期校验的正式市场配置；字段均为去除首尾空白后的原始文本与派生值。
#[derive(Debug)]
pub(crate) struct ValidatedProductionMarket {
    pub base_url: String,
    pub public_key: String,
    pub key_fingerprint_sha256: String,
}

/// 校验 `RUNBA_MARKET_URL`、`RUNBA_MARKET_PUBLIC_KEY` 与独立指纹固定值。
///
/// 设计约束：
/// - 三项同时缺失或全为空白 -> `Ok(None)`，支持未配置的正式构建；
/// - 只设置其中任意一部分 -> 拒绝，避免半配置状态或拿随包公钥自证正式信任；
/// - 同时设置 -> 站点必须是合法 HTTPS 公网地址且不是保留测试源；公钥必须是合法
///   Minisign Ed25519 公钥、不得是仓库已知测试公钥；显式指纹必须与原始 32 字节公钥
///   的 SHA-256 完全一致。任何非法值直接返回错误，由调用方阻止构建产物生成。
pub(crate) fn validate_production_market(
    base_url: Option<&str>,
    public_key: Option<&str>,
    pinned_fingerprint: Option<&str>,
) -> Result<Option<ValidatedProductionMarket>, String> {
    let base_url = non_empty_trimmed(base_url);
    let public_key = non_empty_trimmed(public_key);
    let pinned_fingerprint = non_empty_trimmed(pinned_fingerprint);
    let present = usize::from(base_url.is_some())
        + usize::from(public_key.is_some())
        + usize::from(pinned_fingerprint.is_some());
    if present == 0 {
        return Ok(None);
    }
    if present != 3 {
        return Err(
            "RUNBA_MARKET_URL、RUNBA_MARKET_PUBLIC_KEY 与 RUNBA_MARKET_PUBLIC_KEY_SHA256 必须同时配置或同时留空"
                .to_owned(),
        );
    }
    let base_url = base_url.expect("三项均已存在");
    let public_key = public_key.expect("三项均已存在");
    let pinned_fingerprint = pinned_fingerprint.expect("三项均已存在");
    validate_https_base_url(base_url)?;
    let entry = validate_minisign_public_key(public_key)?;
    let fingerprint = public_key_fingerprint_sha256(entry.public_key());
    let public_test_fingerprints = public_test_fingerprints()?;
    if public_test_fingerprints.contains(&fingerprint.as_str()) {
        return Err(
            "RUNBA_MARKET_PUBLIC_KEY 是仓库公开的测试公钥，正式构建拒绝使用测试密钥".to_owned(),
        );
    }
    let pinned = normalize_fingerprint(pinned_fingerprint)?;
    if pinned != fingerprint {
        return Err(format!(
            "RUNBA_MARKET_PUBLIC_KEY_SHA256 与内置公钥指纹不一致：期望 {pinned}，实际 {fingerprint}"
        ));
    }
    Ok(Some(ValidatedProductionMarket {
        base_url: base_url.to_owned(),
        public_key: public_key.to_owned(),
        key_fingerprint_sha256: fingerprint,
    }))
}

/// 去除首尾空白并把纯空白视为未设置。
///
/// 环境变量常被脚本写成空串；把纯空白当成未设置可保持“未配置”可用，同时若其余项已设置
/// 仍会在组合分支按“部分配置”拒绝，不会静默忽略半配置。
fn non_empty_trimmed(value: Option<&str>) -> Option<&str> {
    value.map(str::trim).filter(|value| !value.is_empty())
}

/// 校验正式市场基础地址为无凭据、无查询串、无片段的公网 HTTPS 地址。
///
/// 正式信任只走 HTTPS，且目录入口由基础地址拼接固定文件名，因此预先拒绝查询串、片段、
/// 内嵌凭据以及测试/保留/本地主机，避免测试站点被配置成正式来源。
fn validate_https_base_url(base_url: &str) -> Result<(), String> {
    if base_url.chars().count() > 2048 {
        return Err("RUNBA_MARKET_URL 超过 2048 字符上限".to_owned());
    }
    if base_url
        .chars()
        .any(|character| character.is_control() || character.is_whitespace())
    {
        return Err("RUNBA_MARKET_URL 不得包含控制字符或内部空白".to_owned());
    }
    let parsed =
        Url::parse(base_url).map_err(|error| format!("RUNBA_MARKET_URL 不是合法 URL：{error}"))?;
    if parsed.scheme() != "https" {
        return Err("RUNBA_MARKET_URL 必须使用 https 协议".to_owned());
    }
    let Some(host) = parsed.host() else {
        return Err("RUNBA_MARKET_URL 缺少主机名".to_owned());
    };
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return Err("RUNBA_MARKET_URL 不得内嵌用户名或密码".to_owned());
    }
    if parsed.query().is_some() || parsed.fragment().is_some() {
        return Err("RUNBA_MARKET_URL 不得包含查询串或片段".to_owned());
    }
    let non_public = match host {
        url::Host::Domain(domain) => domain.is_empty() || is_test_or_reserved_domain(domain),
        url::Host::Ipv4(v4) => is_non_public_ipv4(v4),
        url::Host::Ipv6(v6) => is_non_public_ipv6(v6),
    };
    if non_public {
        return Err(
            "RUNBA_MARKET_URL 不得指向测试、保留或本地主机（含回环/私有/链路本地 IP 与 IPv6 映射）"
                .to_owned(),
        );
    }
    Ok(())
}

/// 判断域名是否属于测试、文档保留域或本地域。
fn is_test_or_reserved_domain(domain: &str) -> bool {
    let normalized = domain.trim_end_matches('.').to_ascii_lowercase();
    normalized.is_empty()
        || normalized == "localhost"
        || normalized.ends_with(".localhost")
        || normalized.ends_with(".local")
        || normalized.ends_with(".test")
        || normalized.ends_with(".invalid")
        || normalized.ends_with(".example")
        || normalized == "example.com"
        || normalized.ends_with(".example.com")
        || normalized == "example.net"
        || normalized.ends_with(".example.net")
        || normalized == "example.org"
        || normalized.ends_with(".example.org")
}

/// 判断 IPv4 地址是否为本机、私网、链路本地、测试保留或非单播地址。
fn is_non_public_ipv4(v4: std::net::Ipv4Addr) -> bool {
    let octets = v4.octets();
    v4.is_loopback()
        || v4.is_private()
        || v4.is_link_local()
        || v4.is_unspecified()
        || v4.is_broadcast()
        || octets[0] == 0
        || (octets[0] == 100 && (64..=127).contains(&octets[1]))
        || (octets[0] == 192 && octets[1] == 0 && matches!(octets[2], 0 | 2))
        || (octets[0] == 198 && matches!(octets[1], 18 | 19))
        || (octets[0] == 198 && octets[1] == 51 && octets[2] == 100)
        || (octets[0] == 203 && octets[1] == 0 && octets[2] == 113)
        || octets[0] >= 224
}

/// 判断 IPv6 地址是否为本机、唯一本地、链路本地、组播、保留或 IPv4 映射/兼容本地地址。
fn is_non_public_ipv6(v6: std::net::Ipv6Addr) -> bool {
    if v6.is_loopback() || v6.is_unspecified() || v6.is_multicast() {
        return true;
    }
    let segments = v6.segments();
    let first = segments[0];
    if (first & 0xfe00) == 0xfc00 || (first & 0xffc0) == 0xfe80 || (first & 0xffc0) == 0xfec0 {
        return true;
    }
    if let Some(v4) = v6.to_ipv4_mapped() {
        return is_non_public_ipv4(v4);
    }
    // 兼容旧式 IPv4-compatible（::a.b.c.d）表示：前 6 段为 0 时也按内嵌 IPv4 判断。
    if segments[..6] == [0, 0, 0, 0, 0, 0] {
        let embedded = std::net::Ipv4Addr::new(
            (segments[6] >> 8) as u8,
            segments[6] as u8,
            (segments[7] >> 8) as u8,
            segments[7] as u8,
        );
        return is_non_public_ipv4(embedded);
    }
    false
}

/// 校验正式市场公钥为合法的 Minisign Ed25519 公钥块。
///
/// 复用 `runba-market-signature` 的严格解析和 key id 派生校验，避免在构建脚本里维护第二套
/// 公钥格式；构建期通过后，运行时仍由同一解析器加载并组成密钥环。
fn validate_minisign_public_key(public_key: &str) -> Result<KeyEntry, String> {
    let entry = KeyEntry::active(public_key).map_err(|error| {
        format!(
            "RUNBA_MARKET_PUBLIC_KEY 不是合法 Minisign Ed25519 公钥：{}",
            error.message()
        )
    })?;
    KeyRing::new(vec![entry.clone()]).map_err(|error| {
        format!(
            "RUNBA_MARKET_PUBLIC_KEY 无法组成有效密钥环：{}",
            error.message()
        )
    })?;
    Ok(entry)
}

/// 计算正式公钥指纹：对 Minisign 块中的原始 32 字节 Ed25519 公钥做 SHA-256，输出小写十六进制。
fn public_key_fingerprint_sha256(public_key: &PublicKey) -> String {
    sha256_hex_32(public_key.bytes())
}

/// 对恰好 32 字节输入计算 SHA-256 并输出小写十六进制。
///
/// 构建脚本不额外引入哈希构建依赖，因此这里只实现固定单块（32 字节 + 0x80 + 长度）的
/// 标准 SHA-256 压缩；公钥材料长度由协议固定为 32 字节，正确性由单元测试中的公开向量
/// 指纹逐字核对，避免为构建期校验改动根锁文件。
fn sha256_hex_32(input: &[u8; 32]) -> String {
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
    let mut block = [0u8; 64];
    block[..32].copy_from_slice(input);
    block[32] = 0x80;
    block[62] = 0x01;
    block[63] = 0x00;
    let mut w = [0u32; 64];
    let (chunks, _) = block.as_chunks::<4>();
    for (index, chunk) in chunks.iter().enumerate() {
        w[index] = u32::from_be_bytes(*chunk);
    }
    for index in 16..64 {
        let s0 =
            w[index - 15].rotate_right(7) ^ w[index - 15].rotate_right(18) ^ (w[index - 15] >> 3);
        let s1 =
            w[index - 2].rotate_right(17) ^ w[index - 2].rotate_right(19) ^ (w[index - 2] >> 10);
        w[index] = w[index - 16]
            .wrapping_add(s0)
            .wrapping_add(w[index - 7])
            .wrapping_add(s1);
    }
    let initial = [
        0x6a09e667u32,
        0xbb67ae85,
        0x3c6ef372,
        0xa54ff53a,
        0x510e527f,
        0x9b05688c,
        0x1f83d9ab,
        0x5be0cd19,
    ];
    let mut h = initial;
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
    for (word, base) in h.iter_mut().zip(initial.iter()) {
        *word = word.wrapping_add(*base);
    }
    let mut digest = [0u8; 32];
    for (index, word) in h.iter().enumerate() {
        digest[index * 4..index * 4 + 4].copy_from_slice(&word.to_be_bytes());
    }
    digest.iter().map(|byte| format!("{byte:02x}")).collect()
}

/// 规范化并校验 64 位十六进制指纹固定值，拒绝长度、非十六进制或前后空白残留。
fn normalize_fingerprint(value: &str) -> Result<String, String> {
    if value.len() != 64 || !value.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return Err("RUNBA_MARKET_PUBLIC_KEY_SHA256 必须是 64 位十六进制 SHA-256 指纹".to_owned());
    }
    Ok(value.to_ascii_lowercase())
}

#[cfg(test)]
mod tests {
    use super::*;
    use base64::Engine as _;
    use base64::engine::general_purpose::STANDARD;
    use ed25519_dalek::SigningKey;
    use runba_market_signature::derive_key_id;

    /// 只保留公钥材料、无私钥的正向夹具（私钥已丢弃）；用于验证正式配置合法路径。
    const VALID_KEY: &str = include_str!("../tests/fixtures/formal-config-public-only.pub");
    /// 正向夹具原始 32 字节公钥材料的 SHA-256 指纹。
    const VALID_FINGERPRINT: &str =
        include_str!("../tests/fixtures/formal-config-public-only.sha256");
    /// 曾被旧实现误当合法配置的 plugin-center 公开夹具公钥（已登记共享测试清单，必须拒绝）。
    const OLD_FIXTURE_KEY: &str = "untrusted comment: Runba production format test public key\nRWR6VcX0ZxgfsIQ2a6Ecm2x424LLF0dBL3TbAxo4v4ATOZDfzuG54bE7\n";
    /// 仓库公开测试公钥（种子 16），正式构建必须拒绝。
    const OFFICIAL_TEST_KEY: &str = "RWR5+zjvQU6+1VycbfJhycuEBHV3aq782US0BTKPqyj5s6le9ASQ096E";
    /// 合法生产域名样本（非保留测试域）。
    const VALID_URL: &str = "https://market.runba.dev";

    /// 由公开种子派生测试公钥文本与指纹，只用于负测确认共享清单与校验同步拒绝。
    fn seed_public_key(seed_byte: u8) -> (String, String) {
        let signing = SigningKey::from_bytes(&[seed_byte; 32]);
        let raw = signing.verifying_key().to_bytes();
        let key_id = derive_key_id(&raw);
        let mut blob = Vec::with_capacity(42);
        blob.extend_from_slice(b"Ed");
        blob.extend_from_slice(&key_id);
        blob.extend_from_slice(&raw);
        (
            format!(
                "untrusted comment: shared test seed\n{}\n",
                STANDARD.encode(blob)
            ),
            sha256_hex_32(&raw),
        )
    }

    /// 未配置、空白值应保持未配置；无私钥正向夹具可完成合法三项配置校验。
    #[test]
    fn production_market_accepts_unconfigured_or_complete_pinned_pair() {
        assert!(
            validate_production_market(None, None, None)
                .expect("未配置允许")
                .is_none()
        );
        assert!(
            validate_production_market(Some("  "), Some("\n\t"), Some(" "))
                .expect("纯空白按未配置")
                .is_none()
        );
        let valid_key = VALID_KEY.trim();
        let valid_fingerprint = VALID_FINGERPRINT.trim();
        assert!(
            !public_test_fingerprints()
                .expect("共享清单可解析")
                .contains(&valid_fingerprint),
            "正向夹具必须是独立无私钥材料，不能与公开测试指纹清单冲突"
        );
        let validated = validate_production_market(
            Some(&format!("  {VALID_URL}/  ")),
            Some(&format!("  {valid_key}  ")),
            Some(&format!("  {}  ", valid_fingerprint.to_uppercase())),
        )
        .expect("成对合法配置")
        .expect("应产生配置");
        assert_eq!(validated.base_url, format!("{VALID_URL}/"));
        assert_eq!(validated.public_key, valid_key);
        assert_eq!(validated.key_fingerprint_sha256, valid_fingerprint);
        assert_eq!(
            KeyEntry::active(&validated.public_key)
                .expect("公钥合法")
                .key_id_hex(),
            "0F58D00425CF4220"
        );
    }

    /// 缺少站点、公钥或独立指纹固定值的部分配置必须全部拒绝。
    #[test]
    fn production_market_rejects_partial_or_unpinned_configuration() {
        let valid_key = VALID_KEY.trim();
        let valid_fingerprint = VALID_FINGERPRINT.trim();
        for (url, key, fingerprint) in [
            (Some(VALID_URL), None, None),
            (None, Some(valid_key), None),
            (None, None, Some(valid_fingerprint)),
            (Some(VALID_URL), Some(valid_key), None),
            (Some(VALID_URL), None, Some(valid_fingerprint)),
            (None, Some(valid_key), Some(valid_fingerprint)),
            (Some(VALID_URL), Some("   "), Some(valid_fingerprint)),
        ] {
            let error = validate_production_market(url, key, fingerprint)
                .expect_err("部分配置或不完整固定必须拒绝");
            assert!(
                error.contains("RUNBA_MARKET_URL")
                    && error.contains("RUNBA_MARKET_PUBLIC_KEY")
                    && error.contains("RUNBA_MARKET_PUBLIC_KEY_SHA256"),
                "{error}"
            );
        }
    }

    /// 共享公开测试指纹清单中的全部种子公钥与该清单之外的旧夹具公钥都必须被拒绝。
    #[test]
    fn production_market_rejects_all_shared_public_test_keys() {
        let shared = public_test_fingerprints().expect("共享清单可解析");
        for seed in [
            1u8, 2, 4, 11, 12, 16, 21, 31, 0x11, 0x22, 0x24, 0x25, 0x41, 0x42, 0x43,
        ] {
            let (public_key, fingerprint) = seed_public_key(seed);
            assert!(
                shared.contains(&fingerprint.as_str()),
                "P24u2 共享清单必须登记种子 {seed:#x} 的指纹 {fingerprint}"
            );
            let error =
                validate_production_market(Some(VALID_URL), Some(&public_key), Some(&fingerprint))
                    .expect_err("公开测试种子公钥必须拒绝");
            assert!(error.contains("测试公钥"), "seed {seed:#x}: {error}");
        }
        let old_fingerprint = sha256_hex_32(
            KeyEntry::active(OLD_FIXTURE_KEY)
                .expect("旧夹具公钥可解析")
                .public_key()
                .bytes(),
        );
        assert!(
            shared.contains(&old_fingerprint.as_str()),
            "P24u2 共享清单必须包含旧 plugin-center 夹具指纹"
        );
        let error = validate_production_market(
            Some(VALID_URL),
            Some(OLD_FIXTURE_KEY),
            Some(&old_fingerprint),
        )
        .expect_err("旧夹具公钥必须拒绝");
        assert!(error.contains("测试公钥"), "{error}");
        let error = validate_production_market(
            Some(VALID_URL),
            Some(OFFICIAL_TEST_KEY),
            Some("79fb38ef414ebed57f2f3a5ba81799ed7a357623cdb1e363a724a4bb9d92bfc4"),
        )
        .expect_err("种子 16 官方验收公钥必须拒绝");
        assert!(error.contains("测试公钥"), "{error}");
    }

    /// 测试/保留/本地主机（含 IPv6 与 IPv4 映射）及非法地址/公钥/指纹都必须在构建期拒绝。
    #[test]
    fn production_market_rejects_test_key_test_source_and_invalid_values() {
        let valid_key = VALID_KEY.trim();
        let valid_fingerprint = VALID_FINGERPRINT.trim();
        for (url, key) in [
            ("https://market.runba.test", valid_key),
            ("https://cdn.runba.test", valid_key),
            ("https://snapshot.runba.invalid", valid_key),
            ("https://market.example.com", valid_key),
            ("https://localhost", valid_key),
            ("https://localhost.", valid_key),
            ("https://printer.local", valid_key),
            ("https://127.0.0.1", valid_key),
            ("https://169.254.169.254", valid_key),
            ("https://10.0.0.1", valid_key),
            ("https://192.168.1.1", valid_key),
            ("https://0.0.0.0", valid_key),
            ("https://100.64.0.1", valid_key),
            ("https://198.18.0.1", valid_key),
            ("https://[::1]", valid_key),
            ("https://[::]", valid_key),
            ("https://[fe80::1]", valid_key),
            ("https://[fc00::1]", valid_key),
            ("https://[fd12:3456::1]", valid_key),
            ("https://[ff02::1]", valid_key),
            ("https://[::ffff:127.0.0.1]", valid_key),
            ("https://[::ffff:10.0.0.1]", valid_key),
            ("https://[::ffff:192.168.1.1]", valid_key),
            ("https://[::ffff:169.254.1.1]", valid_key),
        ] {
            let error = validate_production_market(Some(url), Some(key), Some(valid_fingerprint))
                .expect_err("测试或保留主机必须拒绝");
            assert!(error.contains("RUNBA_MARKET_URL"), "{url}: {error}");
        }
        for invalid_url in [
            "http://market.runba.dev",
            "not a url",
            "https://user:pass@market.runba.dev",
            "https://market.runba.dev?token=1",
            "https://market.runba.dev#frag",
            "https://",
        ] {
            let error = validate_production_market(
                Some(invalid_url),
                Some(valid_key),
                Some(valid_fingerprint),
            )
            .expect_err("非法地址必须拒绝");
            assert!(error.contains("RUNBA_MARKET_URL"), "{invalid_url}: {error}");
        }
        for invalid_key in [
            "not-a-key",
            "untrusted comment: bad\nAAAA\n",
            "untrusted comment: bad\nRWR6VcX0ZxgfsIQ2a6Ecm2x424LLF0dBL3TbAxo4v4ATOZDfzuG54bE8\n",
        ] {
            let error = validate_production_market(
                Some(VALID_URL),
                Some(invalid_key),
                Some(valid_fingerprint),
            )
            .expect_err("非法公钥必须拒绝");
            assert!(
                error.contains("RUNBA_MARKET_PUBLIC_KEY"),
                "{invalid_key}: {error}"
            );
        }
        for pinned in [
            "",
            "not-a-fingerprint",
            "2042cf2504d0580fb832931c3c3a0a8a6268d8b5245870d419afa22e045179c",
            "0000000000000000000000000000000000000000000000000000000000000000",
        ] {
            let error = validate_production_market(Some(VALID_URL), Some(valid_key), Some(pinned))
                .expect_err("错误或缺失指纹必须拒绝");
            assert!(
                error.contains("RUNBA_MARKET_PUBLIC_KEY_SHA256") || error.contains("指纹不一致"),
                "{pinned}: {error}"
            );
        }
    }
}
