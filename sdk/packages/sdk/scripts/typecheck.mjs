// @author kongweiguang

//! 本包类型检查：先生成供应商契约声明，再以 ES2020 无 DOM/Node 的 lib 检查 src
//! 与类型测试，确保 SDK 自身类型不意外依赖浏览器或 Node 全局。

import { spawnSync } from "node:child_process";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { buildContracts } from "./build-contracts.mjs";
import { findTsc } from "./tsc-location.mjs";

const here = dirname(fileURLToPath(import.meta.url));
const packageRoot = dirname(here);

buildContracts();
const result = spawnSync(
  process.execPath,
  [findTsc(), "-p", join(packageRoot, "tsconfig.json"), ...process.argv.slice(2)],
  { cwd: packageRoot, stdio: "inherit" },
);
process.exit(result.status ?? 1);
