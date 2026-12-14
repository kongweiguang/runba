// @author kongweiguang
// 真实 NSH headless 测试入口：运行 tests/fixtures 下全部 *.test.tsx，支持透传 nsh test 参数（如 --filter）。
import path from "node:path";
import { fileURLToPath } from "node:url";
import { resolveNsh, runStep } from "./env.mjs";

const root = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");
const fixtures = path.join(root, "tests", "fixtures");

try {
  const nsh = resolveNsh();
  runStep("nsh test", nsh, ["test", ...process.argv.slice(2)], fixtures);
} catch (error) {
  console.error(error instanceof Error ? error.message : String(error));
  process.exit(1);
}
