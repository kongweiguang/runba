// @author kongweiguang

//! 市场目录校验：确定性排序、版本不可替换、下载地址与摘要、平台标签和权限。

use crate::generated::types::*;
use crate::issue::{IssueCode, Issues, Result};
use crate::rules::{UrlUse, check_url, is_valid_date_time, parse_semver};
use std::cmp::Ordering;
use std::collections::BTreeSet;

use super::check_display_text;
use super::finish;
use super::manifest::check_permissions;

pub fn validate_catalog(catalog: &Catalog) -> Result<()> {
    let mut issues = Issues::new();
    check_catalog(catalog, "$", &mut issues);
    finish("Catalog", issues)
}

/// 目录版本与包内清单的交叉一致性。市场展示、安装提示和实际包必须指向同一个
/// ID、版本、API、运行时、最低宿主、平台与权限集合；权限只允许完全一致，
/// 避免目录少报权限造成静默提权。
pub fn validate_catalog_version_manifest(
    plugin: &CatalogPlugin,
    version: &CatalogVersion,
    manifest: &Manifest,
) -> Result<()> {
    let mut issues = Issues::new();
    if plugin.id != manifest.id {
        issues.push(
            IssueCode::InvalidCorrelation,
            "plugin.id",
            "catalog plugin id does not match the package manifest",
        );
    }
    if version.version != manifest.version {
        issues.push(
            IssueCode::InvalidCorrelation,
            "version.version",
            "catalog version does not match the package manifest",
        );
    }
    if version.api_version != manifest.api_version {
        issues.push(
            IssueCode::InvalidCorrelation,
            "version.apiVersion",
            "catalog apiVersion does not match the package manifest",
        );
    }
    if version.min_host_version != manifest.min_host_version {
        issues.push(
            IssueCode::InvalidCorrelation,
            "version.minHostVersion",
            "catalog minHostVersion does not match the package manifest",
        );
    }
    if version.runtime != manifest.runtime {
        issues.push(
            IssueCode::InvalidCorrelation,
            "version.runtime",
            "catalog runtime does not match the package manifest",
        );
    }
    check_catalog_manifest_platforms(version, manifest, &mut issues);
    let catalog_permissions: BTreeSet<&str> =
        version.permissions.iter().map(Permission::as_str).collect();
    let manifest_permissions: BTreeSet<&str> = manifest
        .permissions
        .iter()
        .map(Permission::as_str)
        .collect();
    if catalog_permissions != manifest_permissions {
        issues.push(
            IssueCode::InvalidPermission,
            "version.permissions",
            "catalog permissions must exactly match the package manifest",
        );
    }
    finish("CatalogManifest", issues)
}

fn check_catalog_manifest_platforms(
    version: &CatalogVersion,
    manifest: &Manifest,
    issues: &mut Issues,
) {
    if version.platforms.len() == 1 && version.platforms[0] == CatalogPlatform::Any {
        return;
    }
    if version.platforms.contains(&CatalogPlatform::Any) {
        issues.push(
            IssueCode::InvalidCombination,
            "version.platforms",
            "any must be the only catalog platform label",
        );
        return;
    }
    let catalog_platforms: BTreeSet<&str> = version
        .platforms
        .iter()
        .map(|platform| platform.as_str())
        .collect();
    let manifest_platforms: BTreeSet<&str> = manifest
        .platforms
        .iter()
        .map(|platform| platform.as_str())
        .collect();
    if catalog_platforms != manifest_platforms {
        issues.push(
            IssueCode::InvalidCorrelation,
            "version.platforms",
            "catalog platforms must exactly match the package manifest",
        );
    }
}

pub(crate) fn check_catalog(catalog: &Catalog, path: &str, issues: &mut Issues) {
    let mut previous_id: Option<&str> = None;
    for (index, plugin) in catalog.plugins.iter().enumerate() {
        let plugin_path = format!("{path}.plugins[{index}]");
        if let Some(previous) = previous_id {
            match plugin.id.as_str().cmp(previous) {
                Ordering::Less => issues.push(
                    IssueCode::InvalidOrder,
                    format!("{plugin_path}.id"),
                    "catalog plugins must be sorted by id ascending",
                ),
                Ordering::Equal => issues.push(
                    IssueCode::DuplicateId,
                    format!("{plugin_path}.id"),
                    "duplicate plugin id in catalog",
                ),
                Ordering::Greater => {}
            }
        }
        previous_id = Some(plugin.id.as_str());
        check_catalog_plugin(plugin, &plugin_path, issues);
    }
}

fn check_catalog_plugin(plugin: &CatalogPlugin, path: &str, issues: &mut Issues) {
    check_display_text(&plugin.name, &format!("{path}.name"), issues, false);
    check_display_text(&plugin.summary, &format!("{path}.summary"), issues, false);
    check_display_text(
        &plugin.publisher.name,
        &format!("{path}.publisher.name"),
        issues,
        false,
    );

    let mut previous_locale: Option<&str> = None;
    let mut locales = BTreeSet::new();
    for (index, localized) in plugin.localized.iter().flatten().enumerate() {
        let localized_path = format!("{path}.localized[{index}]");
        if let Some(previous) = previous_locale
            && localized.locale.as_str() <= previous
        {
            issues.push(
                if localized.locale.as_str() == previous {
                    IssueCode::DuplicateId
                } else {
                    IssueCode::InvalidOrder
                },
                format!("{localized_path}.locale"),
                "localized entries must be sorted by locale and unique",
            );
        }
        previous_locale = Some(localized.locale.as_str());
        if !locales.insert(localized.locale.as_str().to_owned()) {
            issues.push(
                IssueCode::DuplicateId,
                format!("{localized_path}.locale"),
                "duplicate locale",
            );
        }
        check_display_text(
            &localized.name,
            &format!("{localized_path}.name"),
            issues,
            false,
        );
        check_display_text(
            &localized.summary,
            &format!("{localized_path}.summary"),
            issues,
            false,
        );
    }

    let mut previous_category: Option<&str> = None;
    let mut categories = BTreeSet::new();
    for (index, category) in plugin.categories.iter().enumerate() {
        if let Some(previous) = previous_category
            && category.as_str() <= previous
        {
            issues.push(
                if category.as_str() == previous {
                    IssueCode::DuplicateId
                } else {
                    IssueCode::InvalidOrder
                },
                format!("{path}.categories[{index}]"),
                "categories must be sorted ascending and unique",
            );
        }
        previous_category = Some(category.as_str());
        if !categories.insert(category.as_str().to_owned()) {
            issues.push(
                IssueCode::DuplicateId,
                format!("{path}.categories[{index}]"),
                "duplicate category",
            );
        }
    }

    check_catalog_url(&plugin.icon, &format!("{path}.icon"), issues);
    if let Some(repository) = &plugin.repository {
        check_catalog_url(repository, &format!("{path}.repository"), issues);
    }
    if let Some(docs) = &plugin.docs {
        check_catalog_url(docs, &format!("{path}.docs"), issues);
    }

    let mut version_strings = BTreeSet::new();
    let mut previous_version: Option<crate::rules::Version> = None;
    for (index, version) in plugin.versions.iter().enumerate() {
        let version_path = format!("{path}.versions[{index}]");
        let parsed = parse_semver(version.version.as_str());
        if parsed.is_none() {
            issues.push(
                IssueCode::InvalidVersion,
                format!("{version_path}.version"),
                "version is not a valid semantic version",
            );
        }
        if !version_strings.insert(version.version.as_str().to_owned()) {
            issues.push(
                IssueCode::DuplicateId,
                format!("{version_path}.version"),
                "duplicate version in plugin",
            );
        }
        if let (Some(previous), Some(current)) = (&previous_version, &parsed) {
            match current.cmp(previous) {
                Ordering::Greater => issues.push(
                    IssueCode::InvalidOrder,
                    format!("{version_path}.version"),
                    "versions must be sorted descending",
                ),
                Ordering::Equal => issues.push(
                    IssueCode::DuplicateId,
                    format!("{version_path}.version"),
                    "duplicate version precedence",
                ),
                Ordering::Less => {}
            }
        }
        previous_version = parsed;

        if parse_semver(version.min_host_version.as_str()).is_none() {
            issues.push(
                IssueCode::InvalidVersion,
                format!("{version_path}.minHostVersion"),
                "minHostVersion is not a valid semantic version",
            );
        }
        if version.platforms.contains(&CatalogPlatform::Any) && version.platforms.len() != 1 {
            issues.push(
                IssueCode::InvalidCombination,
                format!("{version_path}.platforms"),
                "any must be the only platform label",
            );
        }
        if !is_valid_date_time(version.published_at.as_str()) {
            issues.push(
                IssueCode::InvalidContent,
                format!("{version_path}.publishedAt"),
                "publishedAt must be a valid UTC timestamp",
            );
        }
        if let Err(reason) = check_url(version.download.url.as_str(), UrlUse::Download) {
            issues.push(
                IssueCode::InvalidUrl,
                format!("{version_path}.download.url"),
                reason,
            );
        }
        check_permissions(
            &version.permissions,
            version.runtime,
            &format!("{version_path}.permissions"),
            None,
            issues,
        );
    }
}

fn check_catalog_url(url: &HttpsUrl, path: &str, issues: &mut Issues) {
    if let Err(reason) = check_url(url.as_str(), UrlUse::CatalogPage) {
        issues.push(IssueCode::InvalidUrl, path, reason);
    }
}
