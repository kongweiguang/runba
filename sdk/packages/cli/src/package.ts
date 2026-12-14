// @author kongweiguang

//! `.runba` 打包、解包式检查与 P11 兼容布局校验。打包只收录白名单文件
//! （plugin.json、README.md、图标、dist 入口 JS、assets、locales），并在写盘前
//! 用同一套 ZIP 扫描器回读验证，保证不把源码、测试、映射或 `.nshc` 带入包内。

import { existsSync, readdirSync, statSync } from "node:fs";
import { basename, dirname, isAbsolute, join, relative, resolve } from "node:path";
import { validateManifest } from "./contracts.js";
import { CliError } from "./errors.js";
import {
  ensureDir,
  isDirectory,
  isRegularFile,
  readBytes,
  readText,
  sha256Hex,
  toPosixPath,
  walkFiles,
  writeFileAtomic,
} from "./fs-utils.js";
import { buildProject, verifyBuiltArtifacts } from "./build.js";
import { readProject } from "./project.js";
import type {
  InspectDirectorySummary,
  InspectPackageSummary,
  PackReport,
  ProjectInfo,
} from "./types.js";
import type { Manifest } from "./contracts.js";
import { comparePackagePaths, describeZipEntries, readZip, writeZip } from "./zip.js";
import type { ZipArchive, ZipInputEntry } from "./zip.js";

const FORBIDDEN_EXTENSIONS = [
  ".nshc",
  ".map",
  ".exe",
  ".dll",
  ".so",
  ".dylib",
  ".node",
  ".com",
  ".bat",
  ".cmd",
  ".ps1",
  ".sh",
  ".msi",
  ".scr",
  ".cpl",
  ".jar",
] as const;

/** 严格解码 UTF-8 文本；包内清单与 JS 入口含非法字节时直接拒绝。 */
function decodeUtf8Strict(data: Uint8Array, label: string): string {
  try {
    return new TextDecoder("utf-8", { fatal: true }).decode(data);
  } catch {
    throw new CliError("package-invalid", `${label} 不是合法 UTF-8 文本`);
  }
}

/** 查找 ZIP 中的文件条目；目录条目与文件同名已被 readZip 拒绝，这里只按文件查找。 */
function findEntry(archive: ZipArchive, path: string) {
  return archive.entries.find((entry) => !entry.isDir && entry.path === path);
}

/** 校验 JS 入口静态边界：非空、UTF-8、无 NUL、不能以 QuickJS 字节码前缀开头。 */
function validateEntryText(path: string, data: Buffer, warnings: string[], runtime: string): void {
  if (data.length === 0) {
    throw new CliError("package-invalid", `入口 ${path} 为空文件`);
  }
  if (data.includes(0) || data[0] === 0x1c) {
    throw new CliError("package-invalid", `入口 ${path} 含二进制或 QuickJS 字节码内容`);
  }
  const code = decodeUtf8Strict(data, `入口 ${path}`);
  if (runtime === "script" || runtime === "nsh") {
    if (/^\s*(?:import|export)\s/mu.test(code) && runtime === "script") {
      warnings.push(`script 入口 ${path} 含顶层 import/export；P12 只加载自包含全局脚本，请用 CLI 重新构建`);
    }
  }
  if (runtime === "nsh" && /\.nshc$/iu.test(path)) {
    throw new CliError("package-entry-type", `拒绝 NSH 字节码入口 ${path}`);
  }
}

/** 校验包内 manifest 与文件引用、大小和入口内容，并返回经契约校验的清单。 */
export function validatePackageArchive(
  archive: ZipArchive,
): { readonly manifest: Manifest; readonly warnings: readonly string[] } {
  const warnings: string[] = [];
  const manifestEntry = findEntry(archive, "plugin.json");
  if (manifestEntry === undefined) {
    throw new CliError("package-layout", "包根部缺少 plugin.json");
  }
  const manifestText = decodeUtf8Strict(manifestEntry.data, "plugin.json");
  let raw: unknown;
  try {
    raw = JSON.parse(manifestText);
  } catch (error) {
    throw new CliError(
      "manifest-invalid",
      `plugin.json 不是合法 JSON：${error instanceof Error ? error.message : String(error)}`,
    );
  }
  const validated = validateManifest(raw);
  if (!validated.ok) {
    const issue = validated.issues[0];
    throw new CliError(
      "manifest-invalid",
      `plugin.json 未通过 v1 契约校验：${issue ? `${issue.code} ${issue.path}: ${issue.message}` : "结构非法"}`,
      { details: validated.issues.slice(0, 20).map((item) => `${item.code} ${item.path}: ${item.message}`) },
    );
  }
  const manifest = validated.value;
  if (manifest.icon !== undefined) {
    const iconEntry = findEntry(archive, manifest.icon);
    if (iconEntry === undefined) {
      throw new CliError("entry-missing", `清单引用的图标文件不存在：${manifest.icon}`);
    }
  }
  if (manifest.runtime !== "action" && manifest.entry !== undefined) {
    const entry = findEntry(archive, manifest.entry);
    if (entry === undefined) {
      throw new CliError("entry-missing", `清单引用的入口不存在：${manifest.entry}`);
    }
    validateEntryText(manifest.entry, entry.data, warnings, manifest.runtime);
  }
  if (manifest.instantEntry !== undefined) {
    const entry = findEntry(archive, manifest.instantEntry);
    if (entry === undefined) {
      throw new CliError("entry-missing", `清单引用的即时入口不存在：${manifest.instantEntry}`);
    }
    validateEntryText(manifest.instantEntry, entry.data, warnings, "script");
  }
  if (manifest.icon === undefined && archive.entries.some((entry) => entry.path === "icon.png" || entry.path === "icon.webp")) {
    warnings.push("包内含 icon 文件但清单未声明 icon 字段");
  }
  return { manifest, warnings };
}

/** 收集发布包白名单条目：元数据、图标、入口 JS、assets 与 locales。 */
function collectPackageEntries(project: ProjectInfo, artifacts: readonly { output: string }[]): ZipInputEntry[] {
  const root = project.root;
  const manifest = project.manifest;
  const entries: ZipInputEntry[] = [];
  const add = (relativePath: string, data: Uint8Array): void => {
    if (entries.some((entry) => entry.path === relativePath)) return;
    entries.push({ path: relativePath, data });
  };
  add("plugin.json", readBytes(join(root, "plugin.json")));
  if (isRegularFile(join(root, "README.md"))) {
    add("README.md", readBytes(join(root, "README.md")));
  }
  const iconRelative = manifest.icon ?? (isRegularFile(join(root, "icon.png")) ? "icon.png" : isRegularFile(join(root, "icon.webp")) ? "icon.webp" : undefined);
  if (iconRelative !== undefined) {
    const iconPath = join(root, ...iconRelative.split("/"));
    if (!isRegularFile(iconPath)) {
      throw new CliError("missing-icon", `清单引用的图标不存在：${iconRelative}`);
    }
    add(iconRelative, readBytes(iconPath));
  }
  for (const directory of ["assets", "locales"]) {
    const full = join(root, directory);
    if (!isDirectory(full)) continue;
    for (const rel of walkFiles(full)) {
      const packagePath = `${directory}/${rel}`;
      const lower = packagePath.toLowerCase();
      if (FORBIDDEN_EXTENSIONS.some((extension) => lower.endsWith(extension))) {
        throw new CliError("package-entry-type", `目录 ${directory} 含禁止打包的文件：${packagePath}`);
      }
      add(packagePath, readBytes(join(full, ...rel.split("/"))));
    }
  }
  for (const artifact of artifacts) {
    const full = join(root, ...artifact.output.split("/"));
    if (!isRegularFile(full)) {
      throw new CliError("missing-artifact", `构建产物不存在：${artifact.output}`);
    }
    add(artifact.output, readBytes(full));
  }
  return entries.sort((left, right) => comparePackagePaths(left.path, right.path));
}

export interface PackOptions {
  readonly output?: string;
  readonly nshBin?: string;
}

/** 构建并打包 `.runba`；先写盘再回读校验，返回确定性摘要与条目明细。 */
export function packProject(project: ProjectInfo, options: PackOptions = {}): PackReport {
  const built = buildProject(project, {
    write: true,
    ...(options.nshBin === undefined ? {} : { nshBin: options.nshBin }),
  });
  verifyBuiltArtifacts(project, built);
  const entries = collectPackageEntries(project, built.artifacts);
  const zipBytes = writeZip(entries);
  const archive = readZip(zipBytes);
  const validated = validatePackageArchive(archive);
  if (
    validated.manifest.id !== project.manifest.id ||
    validated.manifest.version !== project.manifest.version
  ) {
    throw new CliError("invalid-correlation", "打包后的 manifest 与源项目不一致");
  }
  const defaultName = `${project.manifest.id}-${project.manifest.version}.runba`;
  const outputPath =
    options.output === undefined
      ? join(project.root, "dist", defaultName)
      : isAbsolute(options.output)
        ? options.output
        : resolve(process.cwd(), options.output);
  ensureDir(dirname(outputPath));
  writeFileAtomic(outputPath, zipBytes);
  const digest = sha256Hex(zipBytes);
  return {
    ok: true,
    command: "pack",
    file: outputPath,
    size: zipBytes.length,
    sha256: digest,
    plugin: {
      id: project.manifest.id,
      version: project.manifest.version,
      runtime: project.manifest.runtime,
      permissions: [...project.manifest.permissions],
    },
    entries: describeZipEntries(archive),
    artifacts: [...built.artifacts],
  };
}

/** 校验一个已存在的 `.runba` 文件并生成静态检查摘要；不执行包内任何代码。 */
export function inspectPackage(filePath: string): InspectPackageSummary {
  const bytes = readBytes(filePath, "io");
  const archive = readZip(bytes);
  const validated = validatePackageArchive(archive);
  return {
    kind: "package",
    file: resolve(filePath),
    size: bytes.length,
    sha256: sha256Hex(bytes),
    manifest: validated.manifest,
    files: describeZipEntries(archive),
    totalUnpacked: archive.totalUnpacked,
    permissions: [...validated.manifest.permissions],
    warnings: [...validated.warnings],
  };
}

/** 检查源项目目录并生成摘要，帮助在打包前确认源码与 dist 状态。 */
export function inspectDirectory(inputPath: string): InspectDirectorySummary {
  const project = readProject(inputPath);
  const warnings: string[] = [];
  const sourceFiles = walkFiles(project.root, {
    skipDirs: new Set(["node_modules", "dist", ".git", ".nsh", ".runba", ".runba-dev"]),
    skipFile: (_relativePath, name) => name.endsWith(".runba"),
  });
  const distDir = join(project.root, "dist");
  const distFiles = isDirectory(distDir)
    ? walkFiles(distDir).map((rel) => `dist/${rel}`)
    : [];
  const manifest = project.manifest;
  if (manifest.icon !== undefined && !isRegularFile(join(project.root, ...manifest.icon.split("/")))) {
    throw new CliError("missing-icon", `清单引用的图标不存在：${manifest.icon}`);
  }
  if (manifest.runtime !== "action" && manifest.entry !== undefined) {
    const entryPath = join(project.root, ...manifest.entry.split("/"));
    if (!isRegularFile(entryPath)) {
      warnings.push(`尚未生成构建产物 ${manifest.entry}；请先运行 runba build、test 或 pack`);
    } else {
      const bytes = readBytes(entryPath, "io");
      if (bytes.length === 0) warnings.push(`构建产物 ${manifest.entry} 为空`);
      if (bytes.includes(0) || bytes[0] === 0x1c) {
        warnings.push(`构建产物 ${manifest.entry} 含二进制或字节码内容`);
      }
    }
  }
  return {
    kind: "directory",
    root: project.root,
    manifest: project.manifest,
    sourceFiles: sourceFiles.filter((file) => file !== "plugin.json"),
    distFiles,
    warnings,
  };
}

/** 判断输入路径是否为 `.runba` 文件；inspect/install 用扩展名分流文件与项目目录。 */
export function isRunbaFile(inputPath: string): boolean {
  try {
    return statSync(inputPath).isFile() && inputPath.toLowerCase().endsWith(".runba");
  } catch {
    return false;
  }
}

/** 生成发布包默认文件名，仅供帮助文本与报告引用，不执行文件系统操作。 */
export function defaultPackageName(manifest: Manifest): string {
  return `${manifest.id}-${manifest.version}.runba`;
}

/** 解析并校验包内 plugin.json 文本，供隔离宿主桥复用同一份契约校验逻辑。 */
export function parseManifestBytes(bytes: Uint8Array): Manifest {
  const text = decodeUtf8Strict(bytes, "plugin.json");
  let raw: unknown;
  try {
    raw = JSON.parse(text);
  } catch (error) {
    throw new CliError(
      "manifest-invalid",
      `plugin.json 不是合法 JSON：${error instanceof Error ? error.message : String(error)}`,
    );
  }
  const validated = validateManifest(raw);
  if (!validated.ok) {
    const issue = validated.issues[0];
    throw new CliError(
      "manifest-invalid",
      `plugin.json 未通过 v1 契约校验：${issue ? `${issue.code} ${issue.path}: ${issue.message}` : "结构非法"}`,
    );
  }
  return validated.value;
}

/** 只保留展示用的相对文件名，避免把完整本地路径写入预检来源字段。 */
export function packageDisplayName(filePath: string): string {
  return basename(filePath);
}

/** 读取目录项辅助，避免 inspect 对不存在目录报错；仅用于兼容旧调用。 */
export function safeReaddir(directory: string): string[] {
  try {
    return readdirSync(directory);
  } catch {
    return [];
  }
}

/** 生成相对路径文本，供报告引用；输入不在根内时原样返回。 */
export function reportRelative(root: string, path: string): string {
  const rel = relative(root, path);
  return toPosixPath(rel);
}

/** 检查文件是否存在；供打包输出覆盖提示（当前实现原子替换）逻辑复用。 */
export function outputExists(path: string): boolean {
  return existsSync(path);
}
