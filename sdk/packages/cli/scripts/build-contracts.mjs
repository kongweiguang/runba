// @author kongweiguang

//! 把 `@runba/contracts` 的现有源码编译到本包 dist/vendor/contracts，
//! 让 CLI 的 npm pack 产物可以独立运行而不依赖工作区路径。
//! 只读取 sdk/src，不重写 schema 或校验规则。

import { spawnSync } from "node:child_process";
import { existsSync, rmSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { findTsc } from "./tsc-location.mjs";

const here = dirname(fileURLToPath(import.meta.url));
const packageRoot = dirname(here);

/** 编译供应商契约声明与运行时代码到 package 内 dist/vendor/contracts。 */
export function buildContracts() {
  const vendorOut = join(packageRoot, "dist", "vendor", "contracts");
  rmSync(vendorOut, { recursive: true, force: true });
  const result = spawnSync(
    process.execPath,
    [findTsc(), "-p", join(packageRoot, "tsconfig.vendor.json")],
    { cwd: packageRoot, stdio: "inherit" },
  );
  if (result.status !== 0) {
    throw new Error(`编译 @runba/contracts 供应商产物失败，退出码 ${result.status ?? "unknown"}`);
  }
  const expected = [
    join(vendorOut, "index.js"),
    join(vendorOut, "index.d.ts"),
    join(vendorOut, "generated", "catalogs.js"),
    join(vendorOut, "validate", "manifest.js"),
  ];
  const missing = expected.filter((file) => !existsSync(file));
  if (missing.length > 0) {
    throw new Error(`供应商契约产物缺失：${missing.join(", ")}`);
  }
}

if (process.argv[1] !== undefined && fileURLToPath(import.meta.url) === process.argv[1]) {
  buildContracts();
}
