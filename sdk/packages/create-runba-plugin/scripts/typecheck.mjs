// @author kongweiguang

//! 本包类型检查：使用仓库已有 TypeScript，不联网安装依赖。

import { spawnSync } from "node:child_process";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { findTsc } from "./tsc-location.mjs";

const here = dirname(fileURLToPath(import.meta.url));
const packageRoot = dirname(here);

const result = spawnSync(
  process.execPath,
  [findTsc(), "-p", join(packageRoot, "tsconfig.json"), ...process.argv.slice(2)],
  { cwd: packageRoot, stdio: "inherit" },
);
process.exit(process.exitCode = result.status ?? 1);
