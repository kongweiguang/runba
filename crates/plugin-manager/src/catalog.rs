// @author kongweiguang

//! 可信市场目录快照的验签与来源绑定。
//!
//! 复用 P03 的目录契约校验与 P15/P03m 的签名验证：只有验签、序号单调性和目录语义
//! 全部通过后，才把目录条目里的下载摘要、大小、权限和发布者身份用于包预检；本地
//! 文件不能伪造市场来源，官方 ID 也只能由可信目录中的官方发布者提供。

use runba_contracts::{
    Catalog, CatalogPlugin, CatalogVersion, Manifest, decode_catalog,
    validate_catalog_version_manifest,
};
use runba_market_signature::{AcceptRequest, CatalogState, KeyRing, accept_catalog_snapshot};

use crate::error::{ManagerError, ManagerErrorKind, sanitize_single_line};
use crate::model::{SourceKind, SourceRecord};

/// 已通过签名与契约校验的市场目录快照；字段私有以保证只能由验签入口构造。
#[derive(Debug, Clone)]
pub struct VerifiedCatalogSnapshot {
    sequence: u64,
    digest_hex: String,
    key_id_hex: String,
    catalog: Catalog,
}

/// 验签接受结果：除快照本身外返回幂等标记与应持久化的最后有效状态，供 P15/P16 回写。
#[derive(Debug, Clone)]
pub struct CatalogAcceptance {
    pub snapshot: VerifiedCatalogSnapshot,
    pub idempotent: bool,
    pub next_state: CatalogState,
}

impl VerifiedCatalogSnapshot {
    /// 目录序号；与 trusted comment 中的序号已交叉核对。
    pub fn sequence(&self) -> u64 {
        self.sequence
    }

    /// 签名实际覆盖的目录字节 SHA-256 小写十六进制。
    pub fn digest_hex(&self) -> &str {
        &self.digest_hex
    }

    /// 签发快照的 key id 展示串，仅用于诊断与来源记录。
    pub fn key_id_hex(&self) -> &str {
        &self.key_id_hex
    }

    /// 反序列化后的完整目录；调用方可只读消费，不能据此修改绑定关系。
    pub fn catalog(&self) -> &Catalog {
        &self.catalog
    }

    /// 查找指定插件与版本，供 P16 在选择版本时取得展示条目。
    pub fn find_version(
        &self,
        plugin_id: &str,
        version: &str,
    ) -> Option<(&CatalogPlugin, &CatalogVersion)> {
        let plugin = self
            .catalog
            .plugins
            .iter()
            .find(|plugin| plugin.id.as_str() == plugin_id)?;
        let version = plugin
            .versions
            .iter()
            .find(|item| item.version.as_str() == version)?;
        Some((plugin, version))
    }

    /// 把包清单与可信目录条目绑定成持久化来源记录。
    ///
    /// 必须同时核对插件 ID、版本、API、运行时、平台与权限集合，以及下载摘要和大小；
    /// 任一项不一致都拒绝，避免目录少报权限或摘要不符的包被标成市场来源。
    pub(crate) fn bind_market_source(
        &self,
        manifest: &Manifest,
        package_sha256: &str,
        package_size: u64,
        official_publisher_id: &str,
        source_kind: SourceKind,
    ) -> Result<SourceRecord, ManagerError> {
        let plugin = self
            .catalog
            .plugins
            .iter()
            .find(|plugin| plugin.id == manifest.id)
            .ok_or_else(|| {
                ManagerError::new(
                    ManagerErrorKind::CatalogMismatch,
                    "bind-market-source",
                    "可信目录中没有该插件 ID",
                )
            })?;
        let version = plugin
            .versions
            .iter()
            .find(|version| version.version == manifest.version)
            .ok_or_else(|| {
                ManagerError::new(
                    ManagerErrorKind::CatalogMismatch,
                    "bind-market-source",
                    "可信目录中没有该插件版本",
                )
            })?;
        if version.yanked == Some(true) {
            return Err(ManagerError::new(
                ManagerErrorKind::VersionYanked,
                "bind-market-source",
                "该版本已在可信目录中撤回，不能用于新装或更新",
            ));
        }
        validate_catalog_version_manifest(plugin, version, manifest).map_err(|error| {
            let detail = error
                .issues()
                .first()
                .map(|issue| format!("{} {}: {}", issue.code, issue.path, issue.message))
                .unwrap_or_else(|| error.to_string());
            ManagerError::new(
                ManagerErrorKind::CatalogMismatch,
                "bind-market-source",
                format!(
                    "清单与可信目录条目不一致：{}",
                    sanitize_single_line(&detail)
                ),
            )
        })?;
        if u64::from(version.download.size) != package_size {
            return Err(ManagerError::new(
                ManagerErrorKind::PackageDigestMismatch,
                "bind-market-source",
                "包体大小与可信目录下载大小不一致",
            ));
        }
        if version.download.sha256.as_str() != package_sha256 {
            return Err(ManagerError::new(
                ManagerErrorKind::PackageDigestMismatch,
                "bind-market-source",
                "包体 SHA-256 与可信目录下载摘要不一致",
            ));
        }
        // 隔离测试快照即使声明官方发布者 ID 也必须持久化为非官方测试来源，避免重启后冒充已发布来源。
        let official = source_kind == SourceKind::Market
            && plugin.publisher.id.as_str() == official_publisher_id;
        Ok(SourceRecord {
            kind: source_kind,
            origin: format!("{}@{}", manifest.id.as_str(), manifest.version.as_str()),
            official,
            publisher_id: Some(plugin.publisher.id.as_str().to_owned()),
            publisher_name: Some(plugin.publisher.name.clone()),
            catalog_sequence: Some(self.sequence),
            catalog_digest: Some(self.digest_hex.clone()),
            download_sha256: Some(version.download.sha256.as_str().to_owned()),
            download_size: Some(u64::from(version.download.size)),
        })
    }
}

/// 验证市场目录字节与签名并完成契约解码。
///
/// 顺序固定为先走 P03m 的完整验签/序号/密钥状态检查，再用 P03 的 decode_catalog
/// 严格校验目录语义；两层都通过才返回可控快照。任何错误只暴露稳定码与单行原因。
pub fn verify_catalog_snapshot(
    catalog_bytes: &[u8],
    signature_text: &str,
    key_ring: &KeyRing,
    state: Option<&CatalogState>,
) -> Result<CatalogAcceptance, ManagerError> {
    let accepted = accept_catalog_snapshot(AcceptRequest {
        catalog_bytes,
        signature_text,
        key_ring,
        state,
    })
    .map_err(|error| {
        ManagerError::new(
            ManagerErrorKind::CatalogInvalid,
            "verify-catalog",
            format!(
                "目录验签失败 {}：{}",
                error.code().as_str(),
                sanitize_single_line(error.message())
            ),
        )
    })?;
    let catalog = decode_catalog(catalog_bytes).map_err(|error| {
        let detail = error
            .issues()
            .first()
            .map(|issue| format!("{} {}: {}", issue.code, issue.path, issue.message))
            .unwrap_or_else(|| error.to_string());
        ManagerError::new(
            ManagerErrorKind::CatalogInvalid,
            "verify-catalog",
            format!("目录未通过契约校验：{}", sanitize_single_line(&detail)),
        )
    })?;
    let sequence = accepted.snapshot.sequence();
    if catalog.sequence != sequence {
        return Err(ManagerError::new(
            ManagerErrorKind::CatalogInvalid,
            "verify-catalog",
            "目录序号与签名注释序号不一致",
        ));
    }
    let snapshot = VerifiedCatalogSnapshot {
        sequence,
        digest_hex: accepted.snapshot.digest_hex(),
        key_id_hex: accepted.snapshot.key_id_hex(),
        catalog,
    };
    Ok(CatalogAcceptance {
        snapshot,
        idempotent: accepted.idempotent,
        next_state: accepted.next_state,
    })
}
