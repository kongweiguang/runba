// @author kongweiguang

//! 插件项目读取与清单校验：统一复用 @runba/contracts 的 validateManifest，
//! 并约定脚本/NSH 源码入口到 dist 入口的映射，避免 CLI 与运行时各自猜测文件名。

import { dirname, join } from "node:path";
import { validateManifest } from "./contracts.js";
import { CliError } from "./errors.js";
import {
  isRegularFile,
  parseJsonText,
  pathExists,
  readText,
  resolveProjectRoot,
} from "./fs-utils.js";
import type { ProjectInfo } from "./types.js";
import type { Manifest, ManifestCommand } from "./contracts.js";

/** 从契约校验问题生成简短错误明细，保证文本输出能指出具体字段路径。 */
function manifestIssuesText(issues: readonly { code: string; path: string; message: string }[]): string[] {
  return issues.map((item) => `${item.code} ${item.path}: ${item.message}`);
}

/** 读取并校验 plugin.json；清单是单一路由依据，任何结构错误在构建前直接拒绝。 */
export function readProject(inputPath: string | undefined): ProjectInfo {
  const root = resolveProjectRoot(inputPath);
  const manifestPath = join(root, "plugin.json");
  if (!isRegularFile(manifestPath)) {
    throw new CliError("manifest-missing", `在 ${root} 中未找到 plugin.json`);
  }
  const rawText = readText(manifestPath, "manifest-invalid");
  const rawManifest = parseJsonText(rawText, "manifest-invalid", "plugin.json");
  const validated = validateManifest(rawManifest);
  if (!validated.ok) {
    const details = manifestIssuesText(validated.issues);
    throw new CliError(
      "manifest-invalid",
      `plugin.json 未通过 v1 契约校验：${details[0] ?? "结构非法"}`,
      { details },
    );
  }
  return {
    root,
    manifestPath,
    rawManifest,
    manifest: validated.value,
  };
}

/** 按 dist 入口文件名推导脚本源码候选，保持 src 与 dist 同名映射且不依赖额外配置。 */
export function scriptSourceForEntry(root: string, entry: string): string {
  const base = entry.slice("dist/".length).replace(/\.js$/u, "");
  const candidates = [
    join(root, "src", `${base}.ts`),
    join(root, "src", `${base}.mjs`),
    join(root, "src", `${base}.js`),
  ];
  if (base === "main" || base === "index") {
    candidates.push(join(root, "src", "main.js"), join(root, "src", "main.ts"));
  }
  for (const candidate of candidates) {
    if (isRegularFile(candidate)) return candidate;
  }
  throw new CliError(
    "missing-entry-source",
    `找不到 ${entry} 对应的脚本源码，已检查：${candidates.join(", ")}`,
  );
}

/** 推导 script 运行时入口与可选 nsh instantEntry 的脚本源码位置。 */
export function scriptBuildPlan(project: ProjectInfo): {
  readonly entrySource: string;
  readonly instantSource?: string;
} {
  const manifest = project.manifest;
  if (manifest.runtime === "action" || manifest.entry === undefined) {
    return { entrySource: "" };
  }
  const entrySource = scriptSourceForEntry(project.root, manifest.entry);
  if (manifest.instantEntry !== undefined) {
    return {
      entrySource,
      instantSource: scriptSourceForEntry(project.root, manifest.instantEntry),
    };
  }
  return { entrySource };
}

/** 查找 NSH 工程入口与 nsh.json，并读取其配置用于能力边界检查。 */
export function nshProjectFiles(root: string): {
  readonly appSource: string;
  readonly nshConfigPath: string;
  readonly nshConfig: Record<string, unknown>;
} {
  const candidates = [join(root, "App.tsx"), join(root, "src", "App.tsx"), join(root, "src", "main.tsx")];
  const appSource = candidates.find((candidate) => isRegularFile(candidate));
  if (appSource === undefined) {
    throw new CliError(
      "missing-entry-source",
      `找不到 NSH 入口 App.tsx，已检查：${candidates.join(", ")}`,
    );
  }
  const nshConfigPath = join(root, "nsh.json");
  if (!isRegularFile(nshConfigPath)) {
    throw new CliError("missing-nsh-config", `NSH 插件需要根目录 nsh.json：${nshConfigPath}`);
  }
  const parsed = parseJsonText(readText(nshConfigPath, "invalid-nsh-config"), "invalid-nsh-config", "nsh.json");
  if (typeof parsed !== "object" || parsed === null || Array.isArray(parsed)) {
    throw new CliError("invalid-nsh-config", "nsh.json 必须是 JSON 对象");
  }
  return { appSource, nshConfigPath, nshConfig: parsed as Record<string, unknown> };
}

/** 检查 nsh.json 只开放 runba.host 且不启用 NSH 原生危险能力，提前避免运行时被拒。 */
export function validateNshConfigBoundary(nshConfig: Record<string, unknown>): string[] {
  const warnings: string[] = [];
  const capabilities = nshConfig["capabilities"];
  if (typeof capabilities !== "object" || capabilities === null || Array.isArray(capabilities)) {
    throw new CliError("invalid-nsh-config", "nsh.json 缺少 capabilities.host 配置");
  }
  const record = capabilities as Record<string, unknown>;
  const host = record["host"];
  if (!Array.isArray(host) || host.length !== 1 || host[0] !== "runba.host") {
    throw new CliError(
      "invalid-nsh-config",
      "nsh.json 的 capabilities.host 必须且只能为 [\"runba.host\"]",
    );
  }
  const dangerous = [
    "clipboard",
    "network",
    "fs",
    "process",
    "picker",
    "share",
    "speech",
    "notifications",
    "audio",
    "application",
    "home_dir",
    "open_url",
    "windows",
    "webview",
  ];
  for (const key of dangerous) {
    const value = record[key];
    if (value === true || (Array.isArray(value) && value.length > 0) || (typeof value === "object" && value !== null && Object.keys(value).length > 0)) {
      warnings.push(`nsh.json 声明了原生能力 ${key}；Runba 运行时只会授予 runba.host，该声明不会生效`);
    }
  }
  return warnings;
}

/** 返回命令级实际权限集合：命令未声明 permissions 时继承清单权限。 */
export function commandPermissions(
  manifest: Manifest,
  command: ManifestCommand,
): readonly string[] {
  return command.permissions ?? manifest.permissions;
}

/** 为源码位置生成相对项目根的展示路径，确保错误信息不暴露临时绝对前缀之外的多余细节。 */
export function displayPath(root: string, path: string): string {
  const normalizedRoot = root.replace(/[\\/]+$/u, "");
  if (path === normalizedRoot) return ".";
  if (path.startsWith(normalizedRoot)) {
    return path.slice(normalizedRoot.length).replace(/^[\\/]+/u, "");
  }
  return path;
}

/** 读取项目内可选的 runba.json 配置文件；当前只支持覆盖测试惯例配置并严格校验形状。 */
export function readOptionalProjectConfig(root: string): Record<string, unknown> {
  const configPath = join(root, "runba.json");
  if (!pathExists(configPath)) return {};
  const parsed = parseJsonText(readText(configPath, "invalid-config"), "invalid-config", "runba.json");
  if (typeof parsed !== "object" || parsed === null || Array.isArray(parsed)) {
    throw new CliError("invalid-config", "runba.json 必须是 JSON 对象");
  }
  return parsed as Record<string, unknown>;
}

/** 返回插件根目录下的 dist 父目录，构建输出统一在此，不写到插件目录之外。 */
export function inProject(root: string, relativePath: string): string {
  return join(root, ...relativePath.split("/"));
}

/** 校验清单引用的包内文件路径并转换为实际项目路径，拒绝目录逃逸。 */
export function projectRelativePath(root: string, relativePath: string): string {
  if (relativePath.includes("\\") || relativePath.startsWith("/") || relativePath.includes("..")) {
    throw new CliError("package-path-invalid", `清单路径非法：${relativePath}`);
  }
  return join(root, ...relativePath.split("/"));
}

/** 读取父目录的展示名，供 manifest 缺失时的错误提示定位项目。 */
export function projectDisplayName(root: string): string {
  return dirname(root) === root ? root : root.split(/[\\/]/u).filter(Boolean).pop() ?? root;
}
