// @author kongweiguang

//! P23 Linux 隔离签名市场安装辅助。
//!
//! 为什么需要这个独立小程序：真实桌面 `runba` 的正式插件中心尚未配置站点和公钥，
//! 而官方保留 ID 又禁止本地文件接管；因此用 P16 同一套 `PluginCenterBackend`、
//! `MarketConfig` 与 P11 安装事务，从本地临时签名目录（不访问网络）安装原始
//! `.runba` 包到系统临时隔离根，再由真实 `runba --isolated-root` 加载并执行。
//! 本程序只读主仓公开 crate，不修改注册表之外的文件，也不触碰正式用户目录。

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use runba_application::CancelToken;
use runba_market_signature::{KeyEntry, KeyRing};
use runba_plugin_center::{
    FetchError, FetchErrorKind, FetchOptions, MarketConfig, MarketTransport, PluginCenterBackend,
};
use runba_plugin_host::{PluginHostConfig, PluginHostEngine};
use runba_plugin_manager::InstallApproval;
use serde_json::json;

const MARKET_BASE_URL: &str = "https://market.runba.test";

/// 仅从指定本地目录读取测试市场文件的传输实现；不建立网络/TLS 连接，
/// 保留 URL 路径映射与大小/取消检查以复用 P16 的真实下载、摘要复核和预检路径。
struct LocalMarketTransport {
    root: PathBuf,
}

impl MarketTransport for LocalMarketTransport {
    /// 读取固定测试域名映射的本地文件并交给 P16 分块回调，同时执行大小与取消检查。
    fn fetch(
        &self,
        options: FetchOptions<'_>,
        sink: &mut dyn FnMut(&[u8]) -> Result<(), FetchError>,
    ) -> Result<(), FetchError> {
        if options.cancel.is_cancelled() {
            return Err(FetchError::new(FetchErrorKind::Cancelled, "请求已取消"));
        }
        // 目录入口来自 market.runba.test，包下载地址来自 cdn.runba.test；两者都只映射到
        // 同一隔离市场目录，避免为验收引入真实网络或 TLS 证书。
        let relative = options
            .url
            .strip_prefix(&format!("{MARKET_BASE_URL}/"))
            .or_else(|| options.url.strip_prefix("https://cdn.runba.test/"))
            .ok_or_else(|| {
                FetchError::new(FetchErrorKind::InvalidUrl, "本地测试市场只允许固定测试域名")
            })?;
        if relative.is_empty() || relative.contains("..") || relative.starts_with('/') {
            return Err(FetchError::new(
                FetchErrorKind::InvalidUrl,
                "市场资源路径非法",
            ));
        }
        let path = self.root.join(relative);
        let bytes = fs::read(&path).map_err(|error| {
            FetchError::new(
                FetchErrorKind::Network,
                format!("读取本地测试市场资源失败：{error}"),
            )
        })?;
        if bytes.len() as u64 > options.max_bytes {
            return Err(FetchError::new(
                FetchErrorKind::TooLarge,
                format!("本地测试市场资源超过上限 {}", options.max_bytes),
            ));
        }
        (options.on_progress)(bytes.len() as u64, Some(bytes.len() as u64));
        sink(&bytes)
    }
}

/// 解析固定顺序的调试参数；仅用于验收脚本，未知参数直接失败以避免误指向正式目录。
fn parse_args() -> Result<(PathBuf, PathBuf, PathBuf, String, String), String> {
    let values: Vec<String> = std::env::args().skip(1).collect();
    let mut market_dir = None;
    let mut isolated_root = None;
    let mut worker_bin = None;
    let mut plugin_id = None;
    let mut version = None;
    let mut index = 0;
    while index < values.len() {
        let key = values[index].as_str();
        let value = values
            .get(index + 1)
            .ok_or_else(|| format!("参数 {key} 缺少值"))?
            .clone();
        match key {
            "--market-dir" => market_dir = Some(PathBuf::from(value)),
            "--isolated-root" => isolated_root = Some(PathBuf::from(value)),
            "--worker-bin" => worker_bin = Some(PathBuf::from(value)),
            "--plugin-id" => plugin_id = Some(value),
            "--version" => version = Some(value),
            _ => return Err(format!("未知参数：{key}")),
        }
        index += 2;
    }
    Ok((
        market_dir.ok_or_else(|| "缺少 --market-dir".to_owned())?,
        isolated_root.ok_or_else(|| "缺少 --isolated-root".to_owned())?,
        worker_bin.ok_or_else(|| "缺少 --worker-bin".to_owned())?,
        plugin_id.ok_or_else(|| "缺少 --plugin-id".to_owned())?,
        version.ok_or_else(|| "缺少 --version".to_owned())?,
    ))
}

/// 执行目录刷新、市场预检与确认安装，并返回可供验收脚本核对的 JSON 摘要。
///
/// 安装引擎持有隔离根排他锁，因此在函数结束前显式 shutdown，保证随后启动的真实
/// `runba` 进程不会被残留锁或脚本工作进程阻塞。
fn run(
    market_dir: &Path,
    isolated_root: &Path,
    worker_bin: &Path,
    plugin_id: &str,
    version: &str,
) -> Result<serde_json::Value, String> {
    let public_key_text = fs::read_to_string(market_dir.join("public-key.txt"))
        .map_err(|error| format!("读取测试公钥失败：{error}"))?;
    let entry = KeyEntry::active(&public_key_text)
        .map_err(|error| format!("测试公钥非法：{}", error.message()))?;
    let keyring =
        KeyRing::new(vec![entry]).map_err(|error| format!("测试密钥环无效：{error}"))?;
    let transport = Arc::new(LocalMarketTransport {
        root: market_dir.to_path_buf(),
    });
    let mut config = PluginHostConfig::default();
    config.script.worker_program = Some(worker_bin.to_path_buf());
    let engine = PluginHostEngine::open_isolated_with_config(isolated_root, config)
        .map_err(|error| format!("打开隔离宿主引擎失败：{error}"))?;
    let cache_dir = isolated_root.join("plugin-center-cache");
    let market = MarketConfig::configured(
        cache_dir,
        MARKET_BASE_URL,
        keyring,
        transport as Arc<dyn MarketTransport>,
    );
    let backend = PluginCenterBackend::new(engine.manager().clone(), market)
        .map_err(|error| format!("打开插件中心后台失败：{} {}", error.code, error.message))?;
    let cancel = CancelToken::new();
    let refresh = backend
        .refresh_catalog(&cancel, &mut |_, _| {})
        .map_err(|error| format!("刷新签名目录失败：{} {}", error.code, error.message))?;
    let snapshot = backend
        .current_catalog()
        .ok_or_else(|| "刷新成功但没有已验证目录快照".to_owned())?;
    let prepared = backend
        .prepare_market_install(plugin_id, version, &cancel, &mut |_, _| {})
        .map_err(|error| format!("市场预检失败：{} {}", error.code, error.message))?;
    let report = prepared.report.clone();
    let approval = InstallApproval {
        approved_permissions: report.required_approval.clone(),
    };
    let confirmed = backend
        .confirm_preflight(&report.preflight_id, &approval, &cancel, &mut |_, _| {})
        .map_err(|error| format!("确认安装失败：{} {}", error.code, error.message))?;
    let receipt = confirmed.receipt;
    let result = json!({
        "ok": true,
        "market": {
            "sequence": refresh.sequence,
            "digest": snapshot.digest_hex(),
            "keyId": snapshot.key_id_hex(),
            "baseUrl": MARKET_BASE_URL,
        },
        "preflight": {
            "id": report.manifest.id.as_str(),
            "version": report.manifest.version.as_str(),
            "runtime": report.manifest.runtime.as_str(),
            "platforms": report.manifest.platforms,
            "packageSha256": report.package.sha256,
            "packageSize": report.package.size,
            "sourceKind": report.source.kind,
            "official": report.source.official,
            "publisherId": report.source.publisher_id,
            "catalogSequence": report.source.catalog_sequence,
            "requiredApproval": report.required_approval,
        },
        "receipt": {
            "pluginId": receipt.plugin_id,
            "version": receipt.version,
            "state": receipt.state.as_str(),
            "healthChecked": receipt.health_checked,
            "sourceKind": receipt.source.kind,
            "official": receipt.source.official,
            "source": receipt.source,
            "installDir": receipt.install_dir.display().to_string(),
            "dataDir": receipt.data_dir.display().to_string(),
        },
    });
    drop(backend);
    let cleanup = engine.shutdown();
    if !cleanup.is_clean() {
        return Err(format!("隔离引擎清理失败：{:?}", cleanup.failures));
    }
    Ok(result)
}

/// 进程入口：解析隔离参数、执行市场安装并输出 JSON；失败只把脱敏原因写到 stderr 并退出 1。
fn main() {
    let result = (|| -> Result<serde_json::Value, String> {
        let (market_dir, isolated_root, worker_bin, plugin_id, version) = parse_args()?;
        run(&market_dir, &isolated_root, &worker_bin, &plugin_id, &version)
    })();
    match result {
        Ok(value) => {
            println!(
                "{}",
                serde_json::to_string_pretty(&value).unwrap_or_else(|_| "{}".to_owned())
            );
        }
        Err(error) => {
            eprintln!("seed-market 错误：{error}");
            std::process::exit(1);
        }
    }
}
