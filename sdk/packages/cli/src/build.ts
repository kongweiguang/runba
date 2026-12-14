// @author kongweiguang

//! 构建与检查编排：script 走自包含 JS 打包，nsh 视图走真实 nsh build，
//! action 不执行代码；所有产物在写盘前先探测加载与契约，check 不落盘。

import { existsSync, readdirSync, statSync } from "node:fs";
import { join, relative } from "node:path";
import { validateNshConfigBoundary, nshProjectFiles, scriptBuildPlan, scriptSourceForEntry } from "./project.js";
import { CliError } from "./errors.js";
import { isRegularFile, readText, sha256Hex, toPosixPath, writeFileAtomic } from "./fs-utils.js";
import { buildNshProject } from "./nsh-build.js";
import { assertSelfContainedScript, bundleScript } from "./script-bundle.js";
import { probeScriptLoad } from "./sandbox.js";
import type { BuildArtifact, BuildResult, CheckReport, ProjectInfo } from "./types.js";

export interface BuildOptions {
  readonly write: boolean;
  readonly nshBin?: string;
}

interface ScriptBuildOutcome {
  readonly code: string;
  readonly artifact: BuildArtifact;
}

/** 打包单个脚本入口并做 VM 加载探测；写盘与否由调用方决定，避免 check 改项目。 */
function buildScriptEntry(
  project: ProjectInfo,
  role: "entry" | "instantEntry",
  sourcePath: string,
  outputRelative: string,
  write: boolean,
): ScriptBuildOutcome {
  const bundled = bundleScript({ root: project.root, entryPath: sourcePath });
  assertSelfContainedScript(bundled.code);
  const probe = probeScriptLoad(bundled.code);
  if (!probe.ok) {
    throw new CliError(
      "script-load-failed",
      `脚本入口加载探测失败：${probe.message ?? "未安装 globalThis.runbaMain"}`,
    );
  }
  const digest = sha256Hex(bundled.code);
  if (write) {
    const outputPath = join(project.root, ...outputRelative.split("/"));
    writeFileAtomic(outputPath, bundled.code);
  }
  return {
    code: bundled.code,
    artifact: {
      role,
      kind: "script",
      source: toPosixPath(relative(project.root, sourcePath)),
      output: outputRelative,
      bytes: Buffer.byteLength(bundled.code, "utf8"),
      sha256: digest,
    },
  };
}

/** 检查清单引用的图标与 NSH 配置边界，提前发现必然导致打包或运行时失败的问题。 */
function validateSourceFiles(project: ProjectInfo, warnings: string[]): void {
  const manifest = project.manifest;
  if (manifest.icon !== undefined) {
    const iconPath = join(project.root, ...manifest.icon.split("/"));
    if (!isRegularFile(iconPath)) {
      throw new CliError("missing-icon", `清单引用的图标不存在：${manifest.icon}`);
    }
  }
  if (manifest.runtime === "nsh") {
    const files = nshProjectFiles(project.root);
    warnings.push(...validateNshConfigBoundary(files.nshConfig));
  }
}

/** 警告 dist 中存在的禁止文件；它们不会被包入 .runba，但提前提示清理避免误解。 */
function scanDistWarnings(project: ProjectInfo, warnings: string[]): void {
  const distDir = join(project.root, "dist");
  if (!existsSync(distDir)) return;
  const forbidden = [".nshc", ".map", ".node", ".exe", ".dll", ".so", ".dylib"];
  const stack = [distDir];
  while (stack.length > 0) {
    const directory = stack.pop() as string;
    let entries: string[];
    try {
      entries = readdirSync(directory);
    } catch {
      continue;
    }
    for (const entry of entries) {
      const full = join(directory, entry);
      let isDir = false;
      try {
        isDir = statSync(full).isDirectory();
      } catch {
        isDir = false;
      }
      if (isDir) {
        stack.push(full);
      } else if (forbidden.some((extension) => full.toLowerCase().endsWith(extension))) {
        warnings.push(
          `dist 中存在禁止打包的文件 ${toPosixPath(relative(project.root, full))}，打包时将被忽略`,
        );
      }
    }
  }
}

/** 构建插件：script 生成自包含入口 JS，nsh 调用真实 nsh build，action 无产物。 */
export function buildProject(project: ProjectInfo, options: BuildOptions): BuildResult {
  const manifest = project.manifest;
  const warnings: string[] = [];
  const checks: string[] = ["manifest"];
  const artifacts: BuildArtifact[] = [];
  validateSourceFiles(project, warnings);
  scanDistWarnings(project, warnings);
  if (manifest.runtime === "action") {
    checks.push("action-declarative");
    return { project, artifacts, checks, warnings };
  }
  if (manifest.runtime === "script") {
    const plan = scriptBuildPlan(project);
    if (manifest.entry === undefined) {
      throw new CliError("manifest-invalid", "script 运行时缺少 entry");
    }
    const outcome = buildScriptEntry(project, "entry", plan.entrySource, manifest.entry, options.write);
    artifacts.push(outcome.artifact);
    checks.push("script-self-contained", "script-load");
    return { project, artifacts, checks, warnings };
  }
  if (manifest.runtime === "nsh") {
    if (manifest.entry === undefined) {
      throw new CliError("manifest-invalid", "nsh 运行时缺少 entry");
    }
    const nshResult = buildNshProject({
      project,
      ...(options.nshBin === undefined ? {} : { nshBin: options.nshBin }),
      write: options.write,
      warnings,
    });
    artifacts.push({
      role: "entry",
      kind: "nsh",
      source: toPosixPath(relative(project.root, nshResult.sourcePath)),
      output: manifest.entry,
      bytes: nshResult.bytes,
      sha256: nshResult.sha256,
    });
    checks.push("nsh-build");
    if (manifest.instantEntry !== undefined) {
      const instantSource = scriptSourceForEntry(project.root, manifest.instantEntry);
      const instant = buildScriptEntry(
        project,
        "instantEntry",
        instantSource,
        manifest.instantEntry,
        options.write,
      );
      artifacts.push(instant.artifact);
      checks.push("instant-self-contained", "instant-load");
    }
    return { project, artifacts, checks, warnings };
  }
  throw new CliError("invalid-runtime", `未知运行时：${String(manifest.runtime)}`);
}

/** 执行 check：完整构建到内存/临时目录并校验加载，但不改项目 dist 与源文件。 */
export function checkProject(project: ProjectInfo, options: BuildOptions): CheckReport {
  const built = buildProject(project, { ...options, write: false });
  const manifest = project.manifest;
  const source: { entry?: string; instantEntry?: string } = {};
  if (manifest.runtime === "script") {
    const plan = scriptBuildPlan(project);
    source.entry = toPosixPath(relative(project.root, plan.entrySource));
    if (plan.instantSource !== undefined) {
      source.instantEntry = toPosixPath(relative(project.root, plan.instantSource));
    }
  } else if (manifest.runtime === "nsh") {
    source.entry = toPosixPath(relative(project.root, nshProjectFiles(project.root).appSource));
    if (manifest.instantEntry !== undefined) {
      const instantSource = scriptSourceForEntry(project.root, manifest.instantEntry);
      source.instantEntry = toPosixPath(relative(project.root, instantSource));
    }
  }
  return {
    ok: true,
    command: "check",
    plugin: {
      id: manifest.id,
      name: manifest.name,
      version: manifest.version,
      runtime: manifest.runtime,
    },
    source,
    artifacts: built.artifacts,
    warnings: built.warnings,
    checks: built.checks,
  };
}

/** 核对写盘后的构建产物与内存构建摘要一致，供 pack 在压缩前发现构建漂移。 */
export function verifyBuiltArtifacts(
  project: ProjectInfo,
  built: BuildResult,
): { readonly path: string; readonly size: number; readonly sha256: string }[] {
  const files: { path: string; size: number; sha256: string }[] = [];
  for (const artifact of built.artifacts) {
    const full = join(project.root, ...artifact.output.split("/"));
    if (!isRegularFile(full)) {
      throw new CliError("missing-artifact", `构建产物不存在：${artifact.output}`);
    }
    const content = readText(full, "io");
    const digest = sha256Hex(content);
    if (digest !== artifact.sha256) {
      throw new CliError("stale-artifact", `构建产物 ${artifact.output} 与本次构建摘要不一致`);
    }
    files.push({
      path: artifact.output,
      size: Buffer.byteLength(content, "utf8"),
      sha256: digest,
    });
  }
  return files;
}
