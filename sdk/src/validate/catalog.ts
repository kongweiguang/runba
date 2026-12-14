// @author kongweiguang

//! 市场目录：排序、版本不可替换、下载地址/摘要、平台标签与权限。

import type {
  Catalog,
  CatalogPlugin,
  CatalogVersion,
  HttpsUrl,
  Manifest,
} from "../generated/types.ts";
import type { ValidationIssue, ValidationResult } from "../issue.ts";
import {
  checkUrl,
  compareVersion,
  isValidDateTime,
  parseSemver,
  type Version,
} from "../rules.ts";
import { push } from "./common.ts";
import { validateDocument } from "./document.ts";
import { checkPermissions } from "./manifest.ts";

export function validateCatalog(input: unknown) {
  return validateDocument<Catalog>("Catalog", input, (catalog, issues) => {
    checkCatalog(catalog, "$", issues);
  });
}

/** 目录版本与包内清单必须指向同一 ID、版本、API、运行时、宿主下限、平台和权限集合。 */
export function validateCatalogVersionManifest(
  plugin: CatalogPlugin,
  version: CatalogVersion,
  manifest: Manifest,
): ValidationResult<Manifest> {
  const issues: ValidationIssue[] = [];
  if (plugin.id !== manifest.id) {
    push(issues, "invalid-correlation", "plugin.id", "catalog plugin id does not match the package manifest");
  }
  if (version.version !== manifest.version) {
    push(issues, "invalid-correlation", "version.version", "catalog version does not match the package manifest");
  }
  if (version.apiVersion !== manifest.apiVersion) {
    push(issues, "invalid-correlation", "version.apiVersion", "catalog apiVersion does not match the package manifest");
  }
  if (version.minHostVersion !== manifest.minHostVersion) {
    push(issues, "invalid-correlation", "version.minHostVersion", "catalog minHostVersion does not match the package manifest");
  }
  if (version.runtime !== manifest.runtime) {
    push(issues, "invalid-correlation", "version.runtime", "catalog runtime does not match the package manifest");
  }
  if (!(version.platforms.length === 1 && version.platforms[0] === "any")) {
    if (version.platforms.includes("any")) {
      push(issues, "invalid-combination", "version.platforms", "any must be the only catalog platform label");
    } else {
      const catalogPlatforms = [...version.platforms].sort().join("\u0000");
      const manifestPlatforms = [...manifest.platforms].sort().join("\u0000");
      if (catalogPlatforms !== manifestPlatforms) {
        push(issues, "invalid-correlation", "version.platforms", "catalog platforms must exactly match the package manifest");
      }
    }
  }
  const catalogPermissions = [...version.permissions].sort().join("\u0000");
  const manifestPermissions = [...manifest.permissions].sort().join("\u0000");
  if (catalogPermissions !== manifestPermissions) {
    push(issues, "invalid-permission", "version.permissions", "catalog permissions must exactly match the package manifest");
  }
  return issues.length > 0 ? { ok: false, issues } : { ok: true, value: manifest };
}

export function checkCatalog(catalog: Catalog, path: string, issues: ValidationIssue[]): void {
  let previousId: string | undefined;
  catalog.plugins.forEach((plugin, index) => {
    const pluginPath = `${path}.plugins[${index}]`;
    if (previousId !== undefined) {
      if (plugin.id < previousId) {
        push(issues, "invalid-order", `${pluginPath}.id`, "catalog plugins must be sorted by id ascending");
      } else if (plugin.id === previousId) {
        push(issues, "duplicate-id", `${pluginPath}.id`, "duplicate plugin id in catalog");
      }
    }
    previousId = plugin.id;
    checkCatalogPlugin(plugin, pluginPath, issues);
  });
}

function checkCatalogPlugin(plugin: CatalogPlugin, path: string, issues: ValidationIssue[]): void {
  checkDisplay(plugin.name, `${path}.name`, issues);
  checkDisplay(plugin.summary, `${path}.summary`, issues);
  checkDisplay(plugin.publisher.name, `${path}.publisher.name`, issues);

  let previousLocale: string | undefined;
  const locales = new Set<string>();
  (plugin.localized ?? []).forEach((localized, index) => {
    const localizedPath = `${path}.localized[${index}]`;
    if (previousLocale !== undefined && localized.locale <= previousLocale) {
      push(
        issues,
        localized.locale === previousLocale ? "duplicate-id" : "invalid-order",
        `${localizedPath}.locale`,
        "localized entries must be sorted by locale and unique",
      );
    }
    previousLocale = localized.locale;
    if (locales.has(localized.locale)) {
      push(issues, "duplicate-id", `${localizedPath}.locale`, "duplicate locale");
    }
    locales.add(localized.locale);
    checkDisplay(localized.name, `${localizedPath}.name`, issues);
    checkDisplay(localized.summary, `${localizedPath}.summary`, issues);
  });

  let previousCategory: string | undefined;
  const categories = new Set<string>();
  plugin.categories.forEach((category, index) => {
    const categoryPath = `${path}.categories[${index}]`;
    if (previousCategory !== undefined && category <= previousCategory) {
      push(
        issues,
        category === previousCategory ? "duplicate-id" : "invalid-order",
        categoryPath,
        "categories must be sorted ascending and unique",
      );
    }
    previousCategory = category;
    if (categories.has(category)) {
      push(issues, "duplicate-id", categoryPath, "duplicate category");
    }
    categories.add(category);
  });

  checkCatalogUrl(plugin.icon, `${path}.icon`, issues);
  if (plugin.repository !== undefined) checkCatalogUrl(plugin.repository, `${path}.repository`, issues);
  if (plugin.docs !== undefined) checkCatalogUrl(plugin.docs, `${path}.docs`, issues);

  const versionStrings = new Set<string>();
  let previousVersion: Version | undefined;
  plugin.versions.forEach((version, index) => {
    const versionPath = `${path}.versions[${index}]`;
    const parsed = parseSemver(version.version);
    if (parsed === undefined) {
      push(issues, "invalid-version", `${versionPath}.version`, "version is not a valid semantic version");
    }
    if (versionStrings.has(version.version)) {
      push(issues, "duplicate-id", `${versionPath}.version`, "duplicate version in plugin");
    }
    versionStrings.add(version.version);
    if (previousVersion !== undefined && parsed !== undefined) {
      const ordering = compareVersion(parsed, previousVersion);
      if (ordering > 0) {
        push(issues, "invalid-order", `${versionPath}.version`, "versions must be sorted descending");
      } else if (ordering === 0) {
        push(issues, "duplicate-id", `${versionPath}.version`, "duplicate version precedence");
      }
    }
    previousVersion = parsed ?? previousVersion;

    if (parseSemver(version.minHostVersion) === undefined) {
      push(issues, "invalid-version", `${versionPath}.minHostVersion`, "minHostVersion is not a valid semantic version");
    }
    if (version.platforms.includes("any") && version.platforms.length !== 1) {
      push(issues, "invalid-combination", `${versionPath}.platforms`, "any must be the only platform label");
    }
    if (!isValidDateTime(version.publishedAt)) {
      push(issues, "invalid-content", `${versionPath}.publishedAt`, "publishedAt must be a valid UTC timestamp");
    }
    checkCatalogDownloadUrl(version, `${versionPath}.download.url`, issues);
    checkPermissions(version.permissions, version.runtime, `${versionPath}.permissions`, undefined, issues);
  });
}

function checkCatalogDownloadUrl(version: CatalogVersion, path: string, issues: ValidationIssue[]): void {
  const reason = checkUrl(version.download.url, "download");
  if (reason) push(issues, "invalid-url", path, reason);
}

function checkCatalogUrl(url: HttpsUrl, path: string, issues: ValidationIssue[]): void {
  const reason = checkUrl(url, "catalog-page");
  if (reason) push(issues, "invalid-url", path, reason);
}

function checkDisplay(value: string, path: string, issues: ValidationIssue[]): void {
  if (value.trim() !== value) {
    push(issues, "invalid-content", path, "text must not start or end with whitespace");
  }
  if (hasControlCharacters(value)) {
    push(issues, "invalid-content", path, "text contains control characters");
  }
}

function hasControlCharacters(value: string): boolean {
  for (const character of value) {
    const code = character.codePointAt(0) ?? 0;
    if (code <= 0x1f || (code >= 0x7f && code <= 0x9f)) return true;
  }
  return false;
}
