// @author kongweiguang

//! 构建公开 SDK 的 dist：编译 @runba/contracts 到包内 vendor 目录、编译 src、
//! 把发布 JS/声明中的包引用改写为相对 vendor 路径，保证 tarball 自包含。
//! 为什么不直接保留 `@runba/contracts` 依赖：P14s 只允许写本包目录，
//! 独立发放时必须无需额外安装或工作区映射即可被 script/NSH 消费。

import { spawnSync } from "node:child_process";
import { existsSync, readdirSync, readFileSync, rmSync, statSync, writeFileSync } from "node:fs";
import { dirname, join, relative, sep } from "node:path";
import { fileURLToPath } from "node:url";
import { buildContracts } from "./build-contracts.mjs";
import { findTsc } from "./tsc-location.mjs";

const here = dirname(fileURLToPath(import.meta.url));
const packageRoot = dirname(here);
const distDir = join(packageRoot, "dist");
const vendorIndex = join(distDir, "vendor", "contracts", "index.js");

/** 递归列出目录下指定扩展名文件，供构建后重写与自检使用。 */
function walkFiles(dir, predicate, out = []) {
  for (const entry of readdirSync(dir)) {
    const full = join(dir, entry);
    const stat = statSync(full);
    if (stat.isDirectory()) {
      walkFiles(full, predicate, out);
    } else if (predicate(full)) {
      out.push(full);
    }
  }
  return out;
}

/** 计算从当前产物文件到供应商入口的相对 ESM 路径。 */
function vendorSpecifier(file) {
  let relativePath = relative(dirname(file), vendorIndex).split(sep).join("/");
  if (!relativePath.startsWith(".")) relativePath = `./${relativePath}`;
  return relativePath;
}

/** 把发布产物里的 `@runba/contracts` 引用改写为本地 vendor 路径，并校验无残留。 */
function rewriteContractImports() {
  const files = walkFiles(
    distDir,
    (file) => /\.(?:js|d\.ts)$/.test(file) && !file.includes(`${sep}vendor${sep}contracts${sep}`),
  );
  let rewritten = 0;
  for (const file of files) {
    const source = readFileSync(file, "utf8");
    const target = vendorSpecifier(file);
    const replaced = source.replace(/(["'])@runba\/contracts\1/g, JSON.stringify(target));
    if (replaced !== source) {
      writeFileSync(file, replaced, "utf8");
      rewritten += 1;
    }
  }
  const leftoverPattern = /(?:from\s+|import\s*\(?\s*)["']@runba\/contracts["']/;
  const leftovers = [];
  for (const file of [...files, ...walkFiles(join(distDir, "vendor", "contracts"), (f) => /\.(?:js|d\.ts)$/.test(f))]) {
    if (leftoverPattern.test(readFileSync(file, "utf8"))) {
      leftovers.push(relative(packageRoot, file));
    }
  }
  if (leftovers.length > 0) {
    throw new Error(`发布产物仍含未解析的 @runba/contracts 引用：${leftovers.join(", ")}`);
  }
  return rewritten;
}

/** 校验根入口不含 nsh 依赖、nsh 子入口确实从 nsh 引入 host 的门槛。 */
function verifyEntryBoundaries() {
  const indexJs = readFileSync(join(distDir, "index.js"), "utf8");
  const nshJs = readFileSync(join(distDir, "nsh.js"), "utf8");
  if (/from\s*["']nsh["']|import\s*\(\s*["']nsh["']/.test(indexJs)) {
    throw new Error("script 根入口禁止引用 nsh");
  }
  if (!/from\s*["']nsh["']/.test(nshJs)) {
    throw new Error("nsh 子入口必须从 nsh 引入 host");
  }
}

rmSync(distDir, { recursive: true, force: true });
buildContracts();
const compile = spawnSync(
  process.execPath,
  [findTsc(), "-p", join(packageRoot, "tsconfig.build.json")],
  { cwd: packageRoot, stdio: "inherit" },
);
if (compile.status !== 0) {
  throw new Error(`编译 @runba/sdk 失败，退出码 ${compile.status ?? "unknown"}`);
}
const rewritten = rewriteContractImports();
verifyEntryBoundaries();
if (!existsSync(join(distDir, "index.js")) || !existsSync(join(distDir, "nsh.js"))) {
  throw new Error("构建产物缺少 dist/index.js 或 dist/nsh.js");
}
const files = walkFiles(distDir, () => true).map((file) => relative(packageRoot, file).split(sep).join("/"));
console.log(`@runba/sdk 构建完成：${files.length} 个文件，改写 ${rewritten} 个 @runba/contracts 引用`);
