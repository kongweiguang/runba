// @author kongweiguang
// 离线严格类型检查入口：先用已安装的 NSH 0.9 CLI 在忽略目录生成声明，再用本地 TypeScript 5.9 检查。
import path from "node:path";
import { fileURLToPath } from "node:url";
import { ensureNshTypes, resolveNsh, resolveTsc, runStep } from "./env.mjs";

const root = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");

try {
  const tsc = resolveTsc(root);
  const nsh = resolveNsh();
  ensureNshTypes(root, nsh);
  runStep("typecheck", process.execPath, [
    tsc,
    "-p",
    path.join(root, "tsconfig.json"),
  ], root);
} catch (error) {
  console.error(error instanceof Error ? error.message : String(error));
  process.exit(1);
}
