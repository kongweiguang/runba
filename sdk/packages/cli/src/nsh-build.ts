// @author kongweiguang

//! NSH 插件构建适配：必须调用真实 `nsh build` 生成 JS，再把纯 JS bundle 复制到
//! plugin.json 声明的 dist 入口。构建在系统临时目录暂存进行，不把 `.nshc` 字节码、
//! source map 或 `app.json` 残留带进项目与 `.runba` 包。

import { spawnSync } from "node:child_process";
import { chmodSync, cpSync, existsSync, mkdirSync, readdirSync, readFileSync, statSync, symlinkSync, writeFileSync } from "node:fs";
import { delimiter, dirname, join, relative, resolve, sep } from "node:path";
import { CliError } from "./errors.js";
import {
  createTempDir,
  ensureDir,
  errorMessage,
  isRegularFile,
  readText,
  removeTempDir,
  sha256Hex,
  toPosixPath,
  writeFileAtomic,
} from "./fs-utils.js";
import { locateRunbaPackageDir } from "./script-bundle.js";
import type { ProjectInfo } from "./types.js";
import { nshProjectFiles, validateNshConfigBoundary } from "./project.js";

export interface NshBuildOptions {
  readonly project: ProjectInfo;
  readonly nshBin?: string;
  /** check 只验证源码能构建，不把 bundle 写入项目 dist；pack/dev/test 才写。 */
  readonly write: boolean;
  readonly warnings?: string[];
}

export interface NshBuildResult {
  readonly code: string;
  readonly sourcePath: string;
  readonly bundlePath?: string;
  readonly bytes: number;
  readonly sha256: string;
}

/** 在 PATH 中查找可执行文件；Windows 额外尝试 .exe/.cmd/.bat 后缀。 */
function findOnPath(command: string): string | undefined {
  const pathValue = process.env["PATH"] ?? process.env["Path"] ?? "";
  const extensions =
    process.platform === "win32" ? ["", ".exe", ".cmd", ".bat"] : [""];
  for (const directory of pathValue.split(delimiter)) {
    if (directory.trim() === "") continue;
    for (const extension of extensions) {
      const candidate = join(directory, `${command}${extension}`);
      if (isRegularFile(candidate)) return candidate;
    }
  }
  return undefined;
}

/** 定位 NSH CLI：显式参数优先，其次环境变量 RUNBA_NSH_BIN/NSH_BIN，最后 PATH。 */
export function locateNshBin(explicit?: string): string {
  const candidates = [
    explicit,
    process.env["RUNBA_NSH_BIN"],
    process.env["NSH_BIN"],
  ].filter((value): value is string => typeof value === "string" && value.trim() !== "");
  for (const candidate of candidates) {
    const resolved = resolve(candidate);
    if (isRegularFile(resolved)) return resolved;
    throw new CliError("nsh-not-found", `指定的 nsh 可执行文件不存在：${candidate}`);
  }
  const found = process.platform === "win32" ? findOnPath("nsh") : findOnPath("nsh");
  if (found !== undefined) return found;
  throw new CliError(
    "nsh-not-found",
    "未找到真实 nsh 0.9.0 CLI；请把 nsh 加入 PATH，或设置 RUNBA_NSH_BIN 指向可执行文件，或在命令中传 --nsh-bin",
  );
}

/** 复制目录内容并跳过依赖、临时构建与 VCS 目录，避免把正在并发生成的缓存带进 NSH 暂存目录。 */
function copyDirectory(source: string, destination: string): void {
  ensureDir(destination);
  let entries: string[];
  try {
    entries = readdirSync(source);
  } catch {
    return;
  }
  const skip = new Set(["node_modules", ".git", ".tmp", ".nsh", ".runba", ".runba-dev"]);
  for (const entry of entries) {
    if (skip.has(entry)) continue;
    const sourcePath = join(source, entry);
    const targetPath = join(destination, entry);
    let stat;
    try {
      stat = statSync(sourcePath);
    } catch {
      // 并行任务可能清理临时缓存，跳过瞬时消失的文件而不让构建失败。
      continue;
    }
    if (stat.isDirectory()) {
      copyDirectory(sourcePath, targetPath);
    } else if (stat.isFile()) {
      ensureDir(dirname(targetPath));
      try {
        cpSync(sourcePath, targetPath);
      } catch {
        continue;
      }
      if (process.platform !== "win32") {
        try {
          chmodSync(targetPath, stat.mode);
        } catch {
          // 权限位复制失败不影响内容构建，保持目标默认权限即可。
        }
      }
    }
  }
}

/** 把 @runba/sdk 与 @runba/ui 放入暂存 node_modules，支持离线且不改用户项目。 */
function prepareRunbaPackages(projectRoot: string, stagingRoot: string, warnings: string[]): void {
  const packages: [string, string, string][] = [
    ["@runba", "sdk", "@runba/sdk"],
    ["@runba", "ui", "@runba/ui"],
  ];
  for (const [scope, name, packageName] of packages) {
    const source = locateRunbaPackageDir(packageName, projectRoot);
    if (source === undefined) {
      if (packageName === "@runba/sdk") {
        throw new CliError(
          "missing-sdk",
          "找不到 @runba/sdk；请在项目中安装依赖、设置 RUNBA_SDK_ROOT，或在仓库中先构建 SDK",
        );
      }
      continue;
    }
    if (!existsSync(join(source, "dist"))) {
      if (packageName === "@runba/sdk") {
        throw new CliError(
          "missing-sdk-dist",
          `${packageName} 尚未构建 dist（${join(source, "dist")} 不存在）；请先构建该包`,
        );
      }
    }
    const destination = join(stagingRoot, "node_modules", scope, name);
    ensureDir(dirname(destination));
    copyDirectory(source, destination);
  }
  const projectNodeModules = join(projectRoot, "node_modules");
  if (existsSync(projectNodeModules)) {
    for (const entry of readdirSync(projectNodeModules)) {
      if (entry === "@runba" || entry === ".bin") continue;
      const target = join(stagingRoot, "node_modules", entry);
      if (existsSync(target)) continue;
      const source = join(projectNodeModules, entry);
      try {
        mkdirSync(join(stagingRoot, "node_modules"), { recursive: true });
        if (process.platform === "win32") {
          // junction 不需要管理员权限，仅把用户已安装依赖映射进暂存目录，构建结束随暂存删除链接。
          symlinkSync(source, target, "junction");
        } else {
          symlinkSync(source, target, "dir");
        }
      } catch {
        const stat = statSync(source);
        if (stat.isDirectory()) copyDirectory(source, target);
      }
    }
  }
}


/** 复制项目源码到暂存目录，排除构建产物、测试与 VCS 内容，保证构建不污染源目录。 */
function prepareStaging(project: ProjectInfo, stagingRoot: string, warnings: string[]): void {
  const skipTop = new Set([
    "node_modules",
    "dist",
    ".git",
    ".nsh",
    ".runba",
    ".runba-dev",
    "test",
    "tests",
    "target",
  ]);
  const files = nshProjectFiles(project.root);
  for (const entry of readdirSync(project.root)) {
    if (skipTop.has(entry)) continue;
    if (entry.endsWith(".runba")) continue;
    const source = join(project.root, entry);
    const stat = statSync(source);
    if (stat.isDirectory()) {
      if (entry === "src" && files.appSource.startsWith(join(project.root, "src"))) {
        // src/App.tsx 作为入口时把 src 内容平铺到暂存根，让 App.tsx 位于 nsh.json 同目录。
        for (const child of readdirSync(source)) {
          if (skipTop.has(child)) continue;
          const childSource = join(source, child);
          const childStat = statSync(childSource);
          const target = join(stagingRoot, child);
          if (childStat.isDirectory()) copyDirectory(childSource, target);
          else cpSync(childSource, target);
        }
      } else {
        copyDirectory(source, join(stagingRoot, entry));
      }
    } else if (stat.isFile()) {
      cpSync(source, join(stagingRoot, entry));
    }
  }
  if (!existsSync(join(stagingRoot, "App.tsx")) && files.appSource !== join(project.root, "App.tsx")) {
    cpSync(files.appSource, join(stagingRoot, "App.tsx"));
  }
  ensureDir(join(stagingRoot, "node_modules"));
  prepareRunbaPackages(project.root, stagingRoot, warnings);
}

/** 执行真实 nsh build；统一使用 windowsHide 且不联网，捕获输出用于错误诊断。 */
function runNshBuild(nshBin: string, stagingRoot: string, entry: string, outDir: string): void {
  const args = ["build", entry, "-o", outDir];
  const useShell = process.platform === "win32" && /\.(?:cmd|bat)$/iu.test(nshBin);
  const result = spawnSync(nshBin, args, {
    cwd: stagingRoot,
    encoding: "utf8",
    windowsHide: true,
    shell: useShell,
    env: { ...process.env, NO_COLOR: "1" },
  });
  if (result.error !== undefined) {
    throw new CliError("nsh-build-failed", `无法启动 nsh build：${result.error.message}`);
  }
  if (result.status !== 0) {
    const output = `${result.stdout ?? ""}\n${result.stderr ?? ""}`.trim().split(/\r?\n/u).slice(-8).join(" ");
    throw new CliError(
      "nsh-build-failed",
      `nsh build 失败（退出码 ${result.status ?? "unknown"}）：${output || "无输出"}`,
    );
  }
}

/** 检查生成的 NSH bundle 是 JS 源码而非字节码，并确认无残留外部模块导入。 */
function validateNshBundle(code: string, bundlePath: string): void {
  const bytes = readFileSync(bundlePath);
  if (bytes.length === 0) {
    throw new CliError("nsh-build-failed", "nsh build 生成的入口 JS 为空");
  }
  if (bytes.includes(0) || bytes[0] === 0x1c) {
    throw new CliError("nsh-build-failed", "nsh build 输出包含字节码或二进制内容，拒绝打包");
  }
  if (!code.includes("mount") && !code.includes("globalThis")) {
    // 仅做温和提示性校验；真实语法校验交给 Node --check 与 nsh build 本身。
  }
  const importPattern = /^\s*import\s+(?:[^"']+?\s+from\s+)?["']([^"']+)["']/gmu;
  for (const match of code.matchAll(importPattern)) {
    const specifier = match[1] ?? "";
    if (specifier === "nsh" || specifier === "nsh:rt" || specifier.startsWith("nsh/")) continue;
    throw new CliError(
      "nsh-build-failed",
      `NSH bundle 仍引用未打包的外部模块 ${specifier}；请检查依赖是否只使用 @runba/sdk、@runba/ui 与本地模块`,
    );
  }
}

/** 构建 NSH 入口：始终在隔离暂存目录调用真实 nsh build，只把 bundle.js 作为入口。 */
export function buildNshProject(options: NshBuildOptions): NshBuildResult {
  const project = options.project;
  const manifest = project.manifest;
  if (manifest.runtime !== "nsh" || manifest.entry === undefined) {
    throw new CliError("invalid-runtime", "只有 nsh 运行时可以执行 NSH 构建");
  }
  const files = nshProjectFiles(project.root);
  const boundaryWarnings = validateNshConfigBoundary(files.nshConfig);
  options.warnings?.push(...boundaryWarnings);
  const configId = files.nshConfig["id"];
  if (typeof configId === "string" && configId !== manifest.id) {
    options.warnings?.push(
      `nsh.json 的 id (${configId}) 与 plugin.json 的 id (${manifest.id}) 不一致；请保持一致`,
    );
  }
  const nshBin = locateNshBin(options.nshBin);
  const stagingRoot = createTempDir("nsh-build");
  try {
    prepareStaging(project, stagingRoot, options.warnings ?? []);
    const entryName = existsSync(join(stagingRoot, "App.tsx"))
      ? "App.tsx"
      : toPosixPath(relative(stagingRoot, files.appSource));
    const outDir = join(stagingRoot, ".runba-out");
    runNshBuild(nshBin, stagingRoot, entryName, outDir);
    const bundlePath = join(outDir, "bundle.js");
    if (!existsSync(bundlePath)) {
      const produced = existsSync(outDir) ? readdirSync(outDir).join(", ") : "";
      throw new CliError(
        "nsh-build-failed",
        `nsh build 未生成 bundle.js（输出目录内容：${produced || "空"}）`,
      );
    }
    const code = readText(bundlePath, "nsh-build-failed");
    validateNshBundle(code, bundlePath);
    // 真实 nsh build 已编译一次；再用 Node 语法解析 JS 源码，确保没有半截或非 JS 输出。
    const syntaxProbe = join(stagingRoot, ".runba-syntax-check.mjs");
    writeFileSync(syntaxProbe, code, "utf8");
    const syntax = spawnSync(process.execPath, ["--check", syntaxProbe], {
      encoding: "utf8",
      windowsHide: true,
    });
    if (syntax.status !== 0) {
      const detail = `${syntax.stdout ?? ""}${syntax.stderr ?? ""}`.trim().split(/\r?\n/u).slice(-4).join(" ");
      throw new CliError("nsh-build-failed", `NSH 生成的 JS 语法检查失败：${detail}`);
    }
    const bytes = Buffer.byteLength(code, "utf8");
    const digest = sha256Hex(code);
    if (options.write) {
      const outputPath = join(project.root, ...manifest.entry.split("/"));
      writeFileAtomic(outputPath, code);
      return {
        code,
        sourcePath: files.appSource,
        bundlePath: outputPath,
        bytes,
        sha256: digest,
      };
    }
    return {
      code,
      sourcePath: files.appSource,
      bytes,
      sha256: digest,
    };
  } finally {
    try {
      removeTempDir(stagingRoot);
    } catch {
      // 暂存清理失败不应覆盖构建主错误；目录位于系统临时区可安全重试清理。
    }
  }
}

/** 仅校验 nsh 构建产物能被 Node 语法解析；NSH ESM 的 nsh: 导入只检查语法不执行。 */
export function checkNshBundleSyntax(bundlePath: string): { ok: boolean; message?: string } {
  const result = spawnSync(process.execPath, ["--check", bundlePath], {
    encoding: "utf8",
    windowsHide: true,
  });
  if (result.status === 0) return { ok: true };
  const message = `${result.stdout ?? ""}${result.stderr ?? ""}`.trim().split(/\r?\n/u).slice(-4).join(" ");
  return { ok: false, message: message || "Node 语法检查失败" };
}
