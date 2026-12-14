// @author kongweiguang

//! 把 `@runba/contracts` 的现有生成类型、目录与校验器编译到本包 dist/vendor/contracts，
//! 让 @runba/sdk 的 npm pack 产物可以独立发放而不依赖工作区路径或外部安装。
//! 只读取 sdk/src，不修改 sdk/ 根清单、根 dist 或其它文件。

import { spawnSync } from "node:child_process";
import { existsSync, readdirSync, readFileSync, rmSync, statSync, writeFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { findTsc } from "./tsc-location.mjs";

const here = dirname(fileURLToPath(import.meta.url));
const packageRoot = dirname(here);

/** 调用 tsc 编译供应商契约声明与运行时代码到包内 dist/vendor/contracts。 */
export function buildContracts() {
  const vendorOut = join(packageRoot, "dist", "vendor", "contracts");
  rmSync(vendorOut, { recursive: true, force: true });
  const tsc = findTsc();
  const result = spawnSync(
    process.execPath,
    [tsc, "-p", join(packageRoot, "tsconfig.vendor.json")],
    { cwd: packageRoot, stdio: "inherit" },
  );
  if (result.status !== 0) {
    throw new Error(`编译 @runba/contracts 供应商产物失败，退出码 ${result.status ?? "unknown"}`);
  }
  const expected = [
    join(vendorOut, "index.js"),
    join(vendorOut, "index.d.ts"),
    join(vendorOut, "generated", "catalogs.js"),
    join(vendorOut, "generated", "types.d.ts"),
  ];
  const missing = expected.filter((file) => !existsSync(file));
  if (missing.length > 0) {
    throw new Error(`供应商契约产物缺失：${missing.join(", ")}`);
  }
  // TypeScript 5.9 的声明发射保留了源码 `.ts` 说明符；对外发布必须改成 `.js`，
  // 否则消费方在未开启 allowImportingTsExtensions 的 NodeNext 项目中无法解析类型。
  /** 递归把供应商 .d.ts 内的 .ts 导入说明符改为 .js，保证消费方 NodeNext 解析。 */
  const rewriteDeclarations = (dir) => {
    for (const entry of readdirSync(dir)) {
      const full = join(dir, entry);
      if (statSync(full).isDirectory()) {
        rewriteDeclarations(full);
      } else if (full.endsWith(".d.ts")) {
        const source = readFileSync(full, "utf8");
        const next = source.replace(/(from\s+["'][^"']+)\.ts(["'])/g, "$1.js$2");
        if (next !== source) writeFileSync(full, next, "utf8");
      }
    }
  };
  rewriteDeclarations(vendorOut);
}

if (process.argv[1] !== undefined && fileURLToPath(import.meta.url) === process.argv[1]) {
  buildContracts();
}
