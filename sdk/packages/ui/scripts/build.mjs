// @author kongweiguang
// 构建入口：生成 dist 类型声明，并用真实 NSH 编译器构建画廊示例与“按包名消费”的临时工程。
import fs from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { ensureNshTypes, linkPackage, resolveNsh, resolveTsc, runStep, writeConsumerManifest } from "./env.mjs";

const root = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");
const dist = path.join(root, "dist");
const tmp = path.join(root, ".tmp");

try {
  const tsc = resolveTsc(root);
  const nsh = resolveNsh();
  ensureNshTypes(root, nsh);

  // 先清理旧 dist，避免过期的示例输出或声明混入 tarball。
  fs.rmSync(dist, { recursive: true, force: true });

  runStep("emit declarations", process.execPath, [
    tsc,
    "-p",
    path.join(root, "tsconfig.build.json"),
  ], root);

  // 画廊示例通过 nsh.json 的 resolve.alias 指向包源码，覆盖全部公开组件的 TSX 真实编译。
  runStep("nsh build gallery", nsh, [
    "build",
    "App.tsx",
    "-o",
    path.join("..", "..", "dist", "examples", "gallery"),
  ], path.join(root, "examples", "gallery"));

  // 真实包消费：在 .tmp 下建立 node_modules/@runba/ui，验证 exports 默认入口与 nsh build 解析。
  const consumerDir = path.join(tmp, "consumer");
  fs.rmSync(consumerDir, { recursive: true, force: true });
  writeConsumerManifest(consumerDir, "runba-ui-consumer", "dev.runba.ui.consumer");
  // 把发布用 theme.json 注入临时消费工程，让 NSH 编译器实际校验主题令牌声明。
  const manifestPath = path.join(consumerDir, "nsh.json");
  const consumerManifest = JSON.parse(fs.readFileSync(manifestPath, "utf8"));
  consumerManifest.theme = JSON.parse(
    fs.readFileSync(path.join(root, "theme.json"), "utf8"),
  );
  fs.writeFileSync(manifestPath, `${JSON.stringify(consumerManifest, null, 2)}\n`, "utf8");
  fs.copyFileSync(
    path.join(root, "examples", "consumer", "App.tsx"),
    path.join(consumerDir, "App.tsx"),
  );
  linkPackage(root, path.join(consumerDir, "node_modules", "@runba", "ui"));
  runStep("nsh build consumer", nsh, ["build", "App.tsx", "-o", "dist"], consumerDir);

  const galleryBundle = path.join(dist, "examples", "gallery", "bundle.js");
  const consumerBundle = path.join(consumerDir, "dist", "bundle.js");
  for (const [label, file] of [
    ["declarations", path.join(dist, "index.d.ts")],
    ["gallery bundle", galleryBundle],
    ["consumer bundle", consumerBundle],
  ]) {
    if (!fs.existsSync(file)) throw new Error(`构建缺少产物 ${label}: ${file}`);
    console.log(`✓ ${label}: ${path.relative(root, file)} (${fs.statSync(file).size} bytes)`);
  }
  fs.rmSync(consumerDir, { recursive: true, force: true });
  console.log("\n构建完成：声明、画廊示例与真实包消费工程均通过 NSH 0.9 真实编译。");
} catch (error) {
  console.error(error instanceof Error ? error.message : String(error));
  process.exit(1);
}
