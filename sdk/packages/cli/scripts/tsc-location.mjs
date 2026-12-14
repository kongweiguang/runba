// @author kongweiguang

//! 运行仓库内已有的 TypeScript CLI，避免本包在离线环境安装新依赖。
//! 优先使用包自身 node_modules，其次回溯到 sdk/node_modules；找不到时明确报错。

import { existsSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";

const here = dirname(fileURLToPath(import.meta.url));
const packageRoot = dirname(here);

/** 定位可用于当前仓库的 tsc 入口；保持离线且不改动仓库根依赖。 */
export function findTsc() {
  const candidates = [
    join(packageRoot, "node_modules", "typescript", "bin", "tsc"),
    join(packageRoot, "..", "..", "node_modules", "typescript", "bin", "tsc"),
  ];
  for (const candidate of candidates) {
    if (existsSync(candidate)) {
      return candidate;
    }
  }
  throw new Error(
    `未找到 TypeScript 编译器。请安装本包 devDependencies 或在 sdk/ 下执行 npm ci。已检查：${candidates.join(", ")}`,
  );
}
