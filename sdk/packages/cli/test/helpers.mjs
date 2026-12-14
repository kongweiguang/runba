// @author kongweiguang

//! CLI 测试公共工具：只在系统临时目录创建项目与隔离根，统一复制模板替换占位符，
//! 并通过 Node 子进程调用构建后的 CLI，避免依赖全局安装或真实用户目录。

import { spawnSync } from "node:child_process";
import {
  cpSync,
  existsSync,
  lstatSync,
  mkdirSync,
  mkdtempSync,
  readFileSync,
  readdirSync,
  rmSync,
  writeFileSync,
} from "node:fs";
import { tmpdir } from "node:os";
import { dirname, join, resolve } from "node:path";
import { fileURLToPath } from "node:url";

const here = dirname(fileURLToPath(import.meta.url));
export const packageRoot = dirname(here);
export const sdkRoot = dirname(dirname(packageRoot));
export const repoRoot = dirname(dirname(dirname(sdkRoot)));
export const cliPath = join(packageRoot, "dist", "cli.js");
export const templatesRoot = join(sdkRoot, "templates");

/** 在系统临时目录创建唯一测试根，调用方必须在清理函数中删除。 */
export function makeWorkspace(prefix) {
  return mkdtempSync(join(tmpdir(), `runba-cli-${prefix}-`));
}

/** 清理临时工作区，测试只允许清理系统临时目录内的自建路径。 */
export function cleanupWorkspace(path) {
  if (!path || !resolve(path).toLowerCase().startsWith(resolve(tmpdir()).toLowerCase())) {
    throw new Error(`拒绝清理非临时目录：${path}`);
  }
  rmSync(path, { recursive: true, force: true });
}

/** 递归列出普通文件，保持相对路径正斜杠且排序稳定。 */
export function listFiles(root, rel = "") {
  const result = [];
  for (const entry of readdirSync(join(root, ...rel.split("/").filter(Boolean)))) {
    const relPath = rel === "" ? entry : `${rel}/${entry}`;
    const full = join(root, ...relPath.split("/"));
    const stat = lstatSync(full);
    if (stat.isSymbolicLink()) continue;
    if (stat.isDirectory()) result.push(...listFiles(root, relPath));
    else if (stat.isFile()) result.push(relPath);
  }
  return result.sort();
}

/** 把模板复制到临时项目并替换脚手架占位符，模拟 create-runba-plugin 的产物。 */
export function copyTemplate(template, target, options = {}) {
  const pluginId = options.id ?? `dev.example.test-${template}`;
  const pluginName = options.name ?? `Test ${template}`;
  const tokens = {
    __PLUGIN_ID__: pluginId,
    __PLUGIN_NAME__: pluginName,
    __PLUGIN_DESCRIPTION__: options.description ?? "CLI 测试插件",
    __PLUGIN_AUTHOR__: options.author ?? "测试作者",
    __PROJECT_NAME__: options.projectName ?? `test-${template}`,
  };
  const source = join(templatesRoot, template);
  mkdirSync(target, { recursive: true });
  for (const rel of listFiles(source)) {
    const destination = join(target, ...rel.split("/"));
    mkdirSync(dirname(destination), { recursive: true });
    if (/\.(?:json|md|ts|tsx|mjs|js|cjs|txt|gitignore)$/u.test(rel) || rel.endsWith(".gitignore")) {
      let content = readFileSync(join(source, ...rel.split("/")), "utf8");
      for (const [key, value] of Object.entries(tokens)) content = content.split(key).join(value);
      writeFileSync(destination, content, "utf8");
    } else {
      cpSync(join(source, ...rel.split("/")), destination);
    }
  }
  return { root: target, pluginId, pluginName };
}

/** 同步执行 CLI 子进程并返回退出码与 stdout/stderr，供非交互断言使用。 */
export function runCli(args, options = {}) {
  const result = spawnSync(process.execPath, [cliPath, ...args], {
    cwd: options.cwd ?? packageRoot,
    encoding: "utf8",
    windowsHide: true,
    input: options.input ?? "",
    env: { ...process.env, ...(options.env ?? {}) },
  });
  if (result.error !== undefined) throw result.error;
  return {
    code: result.status ?? 1,
    stdout: result.stdout ?? "",
    stderr: result.stderr ?? "",
  };
}

/** 解析 JSON 输出并在失败时把 stderr 附带进错误，方便定位 CLI 构建问题。 */
export function parseJsonOutput(result) {
  try {
    return JSON.parse(result.stdout);
  } catch (error) {
    throw new Error(
      `无法解析 CLI JSON 输出：${error instanceof Error ? error.message : String(error)}\ncode=${result.code}\nstdout=${result.stdout}\nstderr=${result.stderr}`,
    );
  }
}

/** 在 PATH 中查找 nsh 可执行文件；环境设置 RUNBA_NSH_BIN 时优先使用它。 */
export function findNshBin() {
  const configured = process.env["RUNBA_NSH_BIN"];
  if (configured && existsSync(configured)) return configured;
  const pathValue = process.env["PATH"] ?? process.env["Path"] ?? "";
  const extensions = process.platform === "win32" ? ["", ".exe", ".cmd", ".bat"] : [""];
  for (const directory of pathValue.split(process.platform === "win32" ? ";" : ":")) {
    if (directory.trim() === "") continue;
    for (const extension of extensions) {
      const candidate = join(directory, `nsh${extension}`);
      if (existsSync(candidate)) return candidate;
    }
  }
  return undefined;
}

/** 轮询等待条件成立，主要用于异步 dev 子进程输出与退出事件。 */
export async function waitFor(predicate, timeoutMs, label) {
  const started = Date.now();
  while (Date.now() - started < timeoutMs) {
    if (predicate()) return;
    await new Promise((resolvePromise) => setTimeout(resolvePromise, 25));
  }
  throw new Error(`等待超时（${label ?? "condition"}，${timeoutMs}ms）`);
}
