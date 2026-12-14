// @author kongweiguang

//! 构建 CLI 的 dist：先编译 vendored contracts，再编译 src，并把发布 JS 中的
//! `@runba/contracts` 引用改写为包内相对路径，确保 tarball 自包含且离线可运行。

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

/** 递归收集目录内的文件，供构建后改写与自检使用。 */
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

/** 把发布产物里的 `@runba/contracts` 引用改写为本地 vendor 路径，并确认无残留。 */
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
  const leftoverPattern = /["']@runba\/contracts["']/u;
  const all = [...files, ...walkFiles(join(distDir, "vendor", "contracts"), (f) => /\.(?:js|d\.ts)$/.test(f))];
  const leftovers = all.filter((file) => leftoverPattern.test(readFileSync(file, "utf8")));
  if (leftovers.length > 0) {
    throw new Error(`发布产物仍含未解析的 @runba/contracts 引用：${leftovers.join(", ")}`);
  }
  return rewritten;
}

rmSync(distDir, { recursive: true, force: true });
buildContracts();
const compile = spawnSync(
  process.execPath,
  [findTsc(), "-p", join(packageRoot, "tsconfig.build.json")],
  { cwd: packageRoot, stdio: "inherit" },
);
if (compile.status !== 0) {
  throw new Error(`编译 @runba/cli 失败，退出码 ${compile.status ?? "unknown"}`);
}
const rewritten = rewriteContractImports();
for (const required of ["cli.js", "index.js", "isolated-host-bridge.js"]) {
  if (!existsSync(join(distDir, required))) {
    throw new Error(`构建产物缺少 dist/${required}`);
  }
}
const files = walkFiles(distDir, () => true).length;
console.log(`@runba/cli 构建完成：${files} 个文件，改写 ${rewritten} 个 @runba/contracts 引用`);
