// @author kongweiguang

//! 构建脚手架包：编译 TypeScript 并把 sdk/templates 的源模板复制到 dist/templates，
//! 使 npm pack 产物自包含。模板只在 sdk/templates 维护一份，避免双份漂移。

import { spawnSync } from "node:child_process";
import { cpSync, existsSync, mkdirSync, readdirSync, rmSync, statSync } from "node:fs";
import { dirname, join, relative } from "node:path";
import { fileURLToPath } from "node:url";
import { findTsc } from "./tsc-location.mjs";

const here = dirname(fileURLToPath(import.meta.url));
const packageRoot = dirname(here);
const sdkRoot = dirname(dirname(packageRoot));
const templatesSource = join(sdkRoot, "templates");
const distDir = join(packageRoot, "dist");
const templatesTarget = join(distDir, "templates");

/** 递归复制模板源文件，排除依赖与本地构建产物，保留二进制图标原样字节。 */
function copyTemplates(source, target) {
  const copied = [];
  const skip = new Set(["node_modules", "dist", ".runba", ".runba-dev", ".nsh"]);
  const visit = (from, to, rel) => {
    mkdirSync(to, { recursive: true });
    for (const entry of readdirSync(from)) {
      if (skip.has(entry) || entry.endsWith(".runba")) continue;
      const fromPath = join(from, entry);
      const toPath = join(to, entry);
      const relPath = rel === "" ? entry : `${rel}/${entry}`;
      const stat = statSync(fromPath);
      if (stat.isDirectory()) {
        visit(fromPath, toPath, relPath);
      } else if (stat.isFile()) {
        cpSync(fromPath, toPath);
        copied.push(relPath);
      }
    }
  };
  visit(source, target, "");
  return copied.sort();
}

if (!existsSync(templatesSource)) {
  throw new Error(`找不到模板目录：${templatesSource}`);
}
rmSync(distDir, { recursive: true, force: true });
const compile = spawnSync(
  process.execPath,
  [findTsc(), "-p", join(packageRoot, "tsconfig.build.json")],
  { cwd: packageRoot, stdio: "inherit" },
);
if (compile.status !== 0) {
  throw new Error(`编译 create-runba-plugin 失败，退出码 ${compile.status ?? "unknown"}`);
}
mkdirSync(templatesTarget, { recursive: true });
const copied = copyTemplates(templatesSource, templatesTarget);
for (const template of ["action", "script", "nsh"]) {
  if (!existsSync(join(templatesTarget, template, "plugin.json"))) {
    throw new Error(`模板 ${template} 缺少 plugin.json`);
  }
}
console.log(
  `create-runba-plugin 构建完成：模板 ${relative(packageRoot, templatesTarget)}（${copied.length} 个文件）`,
);
