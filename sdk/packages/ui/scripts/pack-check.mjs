// @author kongweiguang
// 打包验证：生成真实 npm tarball，核对文件清单，再解包到临时消费者工程执行 NSH 构建。
import { spawnSync } from "node:child_process";
import fs from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { ensureNshTypes, resolveNsh, resolveTsc, runStep, writeConsumerManifest } from "./env.mjs";

const root = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");
const tmp = path.join(root, ".tmp", "pack");
const extracted = path.join(tmp, "consumer", "node_modules", "@runba", "ui");

/**
 * 解析 npm 命令行调用方式。
 * 优先用当前 Node 执行 npm-cli.js，避免 Windows 上直接 spawn .cmd 失败或触发 shell 参数拼接警告；
 * 只有找不到内置 npm 时才回退到 shell 调用 npm。
 */
function npmInvocation() {
  const candidates = [
    path.resolve(path.dirname(process.execPath), "node_modules", "npm", "bin", "npm-cli.js"),
    path.resolve(
      path.dirname(process.execPath),
      "..",
      "lib",
      "node_modules",
      "npm",
      "bin",
      "npm-cli.js",
    ),
  ];
  for (const candidate of candidates) {
    if (fs.existsSync(candidate)) {
      return { command: process.execPath, prefixArgs: [candidate], shell: false };
    }
  }
  return {
    command: process.platform === "win32" ? "npm.cmd" : "npm",
    prefixArgs: [],
    shell: process.platform === "win32",
  };
}

/** 确保 dist 声明存在；独立执行 pack 时若尚未构建，先调用 build 脚本生成完整产物。 */
function ensureBuilt() {
  const dts = path.join(root, "dist", "index.d.ts");
  const src = path.join(root, "src", "index.tsx");
  const dtsExists = fs.existsSync(dts);
  const newer = dtsExists && fs.statSync(dts).mtimeMs >= fs.statSync(src).mtimeMs;
  if (!dtsExists || !newer) {
    runStep("build before pack", process.execPath, [path.join(root, "scripts", "build.mjs")], root);
  }
}

/**
 * 校验 tarball 文件清单。
 * 必须包含可消费入口、声明、主题 JSON 与文档；不得夹带测试、示例、脚本或生成的 NSH 声明，
 * 避免包体膨胀和内部开发文件泄露到发布物。
 */
function verifyFileList(files) {
  const names = new Set(files.map((entry) => entry.path.replaceAll("\\", "/")));
  const required = [
    "package.json",
    "README.md",
    "theme.json",
    "src/index.tsx",
    "dist/index.d.ts",
  ];
  for (const item of required) {
    if (!names.has(item)) throw new Error(`tarball 缺少必需文件：${item}`);
  }
  for (const name of names) {
    if (
      name.startsWith("tests/") ||
      name.startsWith("examples/") ||
      name.startsWith("scripts/") ||
      name.startsWith(".tmp/") ||
      name.startsWith("dist/examples/")
    ) {
      throw new Error(`tarball 不应包含开发文件：${name}`);
    }
  }
  console.log(`✓ tarball 文件清单 ${names.size} 项，必需入口齐全且无开发夹具`);
}

try {
  ensureBuilt();
  const nsh = resolveNsh();
  const nshTypesDir = ensureNshTypes(root, nsh);
  fs.rmSync(tmp, { recursive: true, force: true });
  fs.mkdirSync(tmp, { recursive: true });

  const npm = npmInvocation();
  const packResult = spawnSync(
    npm.command,
    [...npm.prefixArgs, "pack", "--pack-destination", tmp, "--json"],
    { cwd: root, encoding: "utf8", shell: npm.shell },
  );
  if (packResult.error) throw packResult.error;
  if (packResult.status !== 0) {
    throw new Error(`npm pack 失败：\n${packResult.stderr || packResult.stdout}`);
  }
  let packInfo;
  try {
    packInfo = JSON.parse(packResult.stdout);
  } catch {
    throw new Error(`无法解析 npm pack --json 输出：\n${packResult.stdout}`);
  }
  const info = Array.isArray(packInfo) ? packInfo[0] : packInfo;
  if (!info || !info.filename) throw new Error("npm pack 未返回 tarball 信息");
  verifyFileList(info.files ?? []);
  console.log(`✓ 生成 ${info.filename} (${info.size} bytes)`);

  // 解包真实 tarball 到消费者 node_modules，验证发布物而非工作区源码可被 NSH 构建。
  const consumerDir = path.join(tmp, "consumer");
  const extractDir = path.join(consumerDir, "node_modules", "@runba", "ui");
  fs.mkdirSync(extractDir, { recursive: true });
  const tarball = path.join(tmp, info.filename);
  runStep("extract tarball", "tar", [
    "-xzf",
    tarball,
    "--strip-components=1",
    "-C",
    extractDir,
  ], root);
  writeConsumerManifest(consumerDir, "runba-ui-pack-consumer", "dev.runba.ui.packconsumer");
  fs.copyFileSync(
    path.join(root, "examples", "consumer", "App.tsx"),
    path.join(consumerDir, "App.tsx"),
  );
  runStep("nsh build packed consumer", nsh, ["build", "App.tsx", "-o", "dist"], consumerDir);
  const bundle = path.join(consumerDir, "dist", "bundle.js");
  if (!fs.existsSync(bundle)) throw new Error("解包后的包无法完成 NSH 构建");
  console.log(`✓ 解包消费者构建产物 bundle.js (${fs.statSync(bundle).size} bytes)`);

  // 用解包 tarball 的 types 条件 + 验证时离线生成的 NSH 声明做消费者类型检查，验证发布声明自包含。
  const tsc = resolveTsc(root);
  const nshTypesFromConsumer = path
    .relative(consumerDir, nshTypesDir)
    .replaceAll("\\", "/");
  const consumerTsconfig = {
    compilerOptions: {
      target: "ES2023",
      lib: ["ES2023", "ESNext.Disposable"],
      module: "ESNext",
      moduleResolution: "Bundler",
      jsx: "preserve",
      jsxImportSource: "nsh",
      strict: true,
      noEmit: true,
      isolatedModules: true,
      skipLibCheck: true,
      types: [],
      paths: {
        nsh: [`${nshTypesFromConsumer}/nsh/index.d.ts`],
        "nsh/*": [`${nshTypesFromConsumer}/nsh/*.d.ts`],
        "*": [`${nshTypesFromConsumer}/*.d.ts`],
      },
    },
    files: [
      `${nshTypesFromConsumer}/nsh/globals.d.ts`,
      `${nshTypesFromConsumer}/nsh/assets.d.ts`,
      `${nshTypesFromConsumer}/nsh/tokens.d.ts`,
      `${nshTypesFromConsumer}/nsh/translations.d.ts`,
    ],
    include: ["App.tsx"],
  };
  fs.writeFileSync(
    path.join(consumerDir, "tsconfig.json"),
    `${JSON.stringify(consumerTsconfig, null, 2)}\n`,
    "utf8",
  );
  runStep("typecheck packed consumer", process.execPath, [
    tsc,
    "-p",
    path.join(consumerDir, "tsconfig.json"),
  ], consumerDir);
  console.log("✓ 解包消费者类型检查通过（exports.types -> dist/index.d.ts）");
  if (!fs.existsSync(path.join(extracted, "src", "index.tsx"))) {
    throw new Error("解包目录缺少 src/index.tsx");
  }
  console.log("\n打包验证完成：tarball 清单、声明入口与真实包 NSH 构建均通过。");
  fs.rmSync(tmp, { recursive: true, force: true });
} catch (error) {
  console.error(error instanceof Error ? error.message : String(error));
  process.exit(1);
}
