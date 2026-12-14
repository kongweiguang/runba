// @author kongweiguang

//! 测试侧定位仓库已有的 TypeScript；只用于把编译后 dist 转成 QuickJS 可执行
//! 的临时测试 bundle，不进入发布包，也不安装新依赖。

import { existsSync } from "node:fs";
import { createRequire } from "node:module";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";

const here = dirname(fileURLToPath(import.meta.url));
export const packageRoot = join(here, "..", "..");

const candidates = [
  join(packageRoot, "node_modules", "typescript"),
  join(packageRoot, "..", "..", "node_modules", "typescript"),
];

const require = createRequire(import.meta.url);

/** 加载仓库已有的 TypeScript 模块；找不到时给出可执行修复提示。 */
export function loadTypeScript() {
  for (const candidate of candidates) {
    if (existsSync(candidate)) {
      return require(candidate);
    }
  }
  throw new Error(`未找到 typescript，已检查：${candidates.join(", ")}`);
}
