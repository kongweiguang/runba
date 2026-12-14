// @author kongweiguang
// 独立验证脚本共享环境解析：定位离线 tsc、NSH 0.9 CLI，并统一子进程退出处理。
import { spawnSync } from "node:child_process";
import fs from "node:fs";
import path from "node:path";

/**
 * 查找可用 TypeScript 编译器。
 * 优先本包 node_modules，其次 SDK 公共 node_modules，最后系统 tsc；
 * 这样离线环境也能使用已存在的 TypeScript 5.9，而不触发联网下载 NSH 的 TS 7。
 */
export function resolveTsc(root) {
  const candidates = [
    path.join(root, "node_modules", "typescript", "bin", "tsc"),
    path.resolve(root, "..", "..", "node_modules", "typescript", "bin", "tsc"),
    path.resolve(root, "..", "..", "..", "node_modules", "typescript", "bin", "tsc"),
  ];
  for (const candidate of candidates) {
    if (fs.existsSync(candidate)) return candidate;
  }
  throw new Error("找不到 TypeScript；请安装 typescript 5.9 或先在 SDK 根运行 npm install。");
}

/**
 * 查找 NSH 0.9 CLI。
 * 优先使用 NSH_BIN（本机离线二进制），否则探测 PATH 上的 nsh；
 * 不静默回退到其他工具，避免误用版本不一致的编译器生成不可加载的包。
 */
export function resolveNsh() {
  const fromEnv = process.env.NSH_BIN?.trim();
  if (fromEnv) {
    if (!fs.existsSync(fromEnv)) {
      throw new Error(`NSH_BIN 指向的文件不存在：${fromEnv}`);
    }
    return fromEnv;
  }
  const probe = spawnSync("nsh", ["--version"], { stdio: "ignore" });
  if (!probe.error && probe.status === 0) return "nsh";
  throw new Error(
    "找不到 NSH 0.9 CLI：请把 nsh 加入 PATH，或设置 NSH_BIN 指向 nsh 0.9.0 可执行文件。",
  );
}

/**
 * 在忽略目录 `.tmp/nsh-types` 离线生成 NSH 0.9 类型声明。
 * P14v 移除仓库内整套 generated d.ts，改为每次验证通过已安装的 NSH CLI `nsh init --template ts` 现场生成，
 * 避免把上游生成物、尾部空白和体积带进暂存区与发布物；返回 `.nsh/types` 绝对路径供 tsconfig 与消费者检查使用。
 */
export function ensureNshTypes(root, nsh) {
  const appDir = path.join(root, ".tmp", "nsh-types");
  fs.mkdirSync(path.dirname(appDir), { recursive: true });
  fs.rmSync(appDir, { recursive: true, force: true });
  runStep("generate nsh types", nsh, ["init", appDir, "--template", "ts"], root);
  const typesDir = path.join(appDir, ".nsh", "types");
  const required = [
    "nsh/index.d.ts",
    "nsh/base.d.ts",
    "nsh/types.d.ts",
    "nsh/globals.d.ts",
    "nsh/tokens.d.ts",
  ];
  for (const item of required) {
    if (!fs.existsSync(path.join(typesDir, item))) {
      throw new Error(`NSH init 未生成预期声明：${path.join(typesDir, item)}`);
    }
  }
  return typesDir;
}

/**
 * 运行一步外部命令并保留完整输出。
 * 子进程使用继承 stdio 以便 CI/终端看到真实错误；失败时抛错交给入口统一退出。
 */
export function runStep(label, command, args, cwd) {
  console.log(`\n[${label}] ${command} ${args.join(" ")}`);
  const result = spawnSync(command, args, { cwd, stdio: "inherit" });
  if (result.error) {
    throw new Error(`[${label}] 无法启动：${result.error.message}`);
  }
  if (result.status !== 0) {
    throw new Error(`[${label}] 失败，退出码 ${result.status ?? "unknown"}`);
  }
}

/**
 * 在临时消费者目录创建指向本包的 node_modules 链接。
 * Windows 使用 junction，无需管理员权限也可让 NSH 构建器按真实包名与 exports 解析源码。
 */
export function linkPackage(sourceDir, targetDir) {
  fs.mkdirSync(path.dirname(targetDir), { recursive: true });
  fs.rmSync(targetDir, { recursive: true, force: true });
  fs.symlinkSync(sourceDir, targetDir, process.platform === "win32" ? "junction" : "dir");
}

/** 写入最小 NSH 工程声明，供临时消费者构建验证使用。 */
export function writeConsumerManifest(dir, name, id) {
  fs.mkdirSync(dir, { recursive: true });
  fs.writeFileSync(
    path.join(dir, "nsh.json"),
    `${JSON.stringify({ name, id, version: "1.0.0", build: 1 }, null, 2)}\n`,
    "utf8",
  );
}
