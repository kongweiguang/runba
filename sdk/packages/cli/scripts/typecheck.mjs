// @author kongweiguang

//! 本包类型检查：先生成供应商契约声明，再用严格配置检查 src。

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
