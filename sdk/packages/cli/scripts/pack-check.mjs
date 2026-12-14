// @author kongweiguang

//! CLI 发布前打包检查：npm pack 到临时目录后从解包产物运行 CLI，验证 vendor 契约、
//! 三个模板的完整离线试用流程、显式宿主桥定位与真实 runba-plugin-host 兼容性。
//! 未构建真实桥时才在测试中显式传 --reference-bridge，绝不依赖默认回落。

import { spawnSync } from "node:child_process";
import {
  cpSync,
  existsSync,
  lstatSync,
  mkdirSync,
  mkdtempSync,
  readFileSync,
  readdirSync,
  rmSync,
  writeFileSync,
} from "node:fs";
import { tmpdir } from "node:os";
import { delimiter, dirname, join, resolve } from "node:path";
import { fileURLToPath } from "node:url";

const here = dirname(fileURLToPath(import.meta.url));
const packageRoot = dirname(here);
const sdkRoot = dirname(dirname(packageRoot));
const repoRoot = dirname(sdkRoot);
const workRoot = mkdtempSync(join(tmpdir(), "runba-cli-pack-"));

/** 同步执行命令并在失败时抛出包含尾部输出摘要的错误。 */
function run(command, args, options = {}) {
  const result = spawnSync(command, args, {
    cwd: options.cwd ?? workRoot,
    encoding: "utf8",
    windowsHide: true,
    shell: options.shell ?? (process.platform === "win32" && /\.(?:cmd|bat)$/iu.test(command)),
    env: { ...process.env, ...(options.env ?? {}) },
    input: options.input ?? "",
  });
  if (options.expectFailure !== true && result.status !== 0) {
    throw new Error(
      `${command} ${args.join(" ")} 失败（${result.status ?? "unknown"}）：${(result.stdout ?? "").slice(-1200)}${(result.stderr ?? "").slice(-1200)}`,
    );
  }
  return result;
}

/** 通过当前 npm 的 cli 入口执行命令，避免 Windows 下裸 npm 需要 shell 与引号拼接。 */
function runNpm(args, cwd) {
  const npmCli = process.env.npm_execpath;
  if (npmCli !== undefined && npmCli !== "") {
    return run(process.execPath, [npmCli, ...args], { cwd });
  }
  return run("npm", args, { cwd, shell: process.platform === "win32" });
}

/** 递归列出普通文件路径，用于模板复制与占位符替换。 */
function listFiles(root, rel = "") {
  const out = [];
  const directory = join(root, ...rel.split("/").filter(Boolean));
  for (const entry of readdirSync(directory)) {
    const relPath = rel === "" ? entry : `${rel}/${entry}`;
    const full = join(directory, entry);
    const stat = lstatSync(full);
    if (stat.isDirectory()) out.push(...listFiles(root, relPath));
    else if (stat.isFile()) out.push(relPath);
  }
  return out.sort();
}

/** 复制模板到临时项目并替换元数据占位符，模拟用户用 create-runba-plugin 生成的工程。 */
function copyTemplate(template, target, id) {
  const source = join(sdkRoot, "templates", template);
  const tokens = {
    __PLUGIN_ID__: id,
    __PLUGIN_NAME__: `Pack Check ${template}`,
    __PLUGIN_DESCRIPTION__: "打包检查临时插件",
    __PLUGIN_AUTHOR__: "Runba",
    __PROJECT_NAME__: `pack-check-${template}`,
  };
  mkdirSync(target, { recursive: true });
  for (const rel of listFiles(source)) {
    const destination = join(target, ...rel.split("/"));
    mkdirSync(dirname(destination), { recursive: true });
    const sourcePath = join(source, ...rel.split("/"));
    if (/\.(?:json|md|ts|tsx|mjs|js|txt|gitignore)$/u.test(rel) || rel.endsWith(".gitignore")) {
      let content = readFileSync(sourcePath, "utf8");
      for (const [key, value] of Object.entries(tokens)) content = content.split(key).join(value);
      writeFileSync(destination, content, "utf8");
    } else {
      cpSync(sourcePath, destination);
    }
  }
}

/** 查找仓库当前构建出的真实 runba-plugin-host，供打包后的 CLI 显式注入验证。 */
function findRepoHostBridge() {
  const names =
    process.platform === "win32"
      ? ["runba-plugin-host.exe", "runba-plugin-host"]
      : ["runba-plugin-host"];
  for (const profile of ["debug", "release"]) {
    for (const name of names) {
      const candidate = join(repoRoot, "target", profile, name);
      if (existsSync(candidate)) return candidate;
    }
  }
  return undefined;
}

/** 查找真实 nsh 0.9.0 CLI；未找到时报告明确跳过 NSH 模板而非伪造构建。 */
function findNshBin() {
  const configured = process.env.RUNBA_NSH_BIN;
  if (configured && existsSync(configured)) return configured;
  for (const directory of (process.env.PATH ?? process.env.Path ?? "").split(delimiter)) {
    if (directory.trim() === "") continue;
    for (const suffix of process.platform === "win32" ? [".exe", ".cmd", ".bat", ""] : [""]) {
      const candidate = join(directory, `nsh${suffix}`);
      if (existsSync(candidate)) return candidate;
    }
  }
  return undefined;
}

try {
  const pack = runNpm(["pack", "--json", "--pack-destination", workRoot], packageRoot);
  let filename;
  try {
    const parsed = JSON.parse(pack.stdout);
    filename = Array.isArray(parsed) ? parsed[0]?.filename : undefined;
  } catch {
    filename = undefined;
  }
  if (typeof filename !== "string") {
    throw new Error(`npm pack 未返回文件名：${pack.stdout}`);
  }
  const tarball = join(workRoot, filename);
  const consumer = join(workRoot, "consumer");
  mkdirSync(consumer, { recursive: true });
  writeFileSync(
    join(consumer, "package.json"),
    `${JSON.stringify({ name: "runba-cli-consumer", version: "1.0.0", private: true }, null, 2)}\n`,
    "utf8",
  );
  runNpm(["install", "--offline", "--no-audit", "--no-fund", tarball], consumer);
  const packedRoot = join(consumer, "node_modules", "@runba", "cli");
  for (const required of [
    "dist/cli.js",
    "dist/isolated-host-bridge.js",
    "dist/vendor/contracts/index.js",
  ]) {
    if (!existsSync(join(packedRoot, required))) {
      throw new Error(`CLI 发布包缺少 ${required}`);
    }
  }
  const cli = join(packedRoot, "dist", "cli.js");
  const installedBin =
    process.platform === "win32"
      ? join(consumer, "node_modules", ".bin", "runba.cmd")
      : join(consumer, "node_modules", ".bin", "runba");
  if (!existsSync(installedBin)) {
    throw new Error(`离线安装 tarball 后未找到 runba bin：${installedBin}`);
  }
  const version = run(process.execPath, [cli, "--version"]);
  if (!/runba 1\.0\.0/u.test(version.stdout)) {
    throw new Error(`打包后 CLI 版本异常：${version.stdout}`);
  }
  const packedEnv = {
    RUNBA_SDK_ROOT: join(sdkRoot, "packages", "sdk"),
    RUNBA_UI_ROOT: join(sdkRoot, "packages", "ui"),
  };
  const realBridge = findRepoHostBridge();
  const nshBin = findNshBin();
  if (nshBin !== undefined) packedEnv.RUNBA_NSH_BIN = nshBin;
  const templates = nshBin === undefined ? ["action", "script"] : ["action", "script", "nsh"];
  const commands = { action: ["--command", "copy"], script: ["--command", "count", "--input", "你好 Runba"], nsh: ["--command", "panel"] };

  // 未配置真实宿主桥时，打包 CLI 必须明确失败而不是默认使用参考实现。
  const missingProject = join(workRoot, "project-missing-check");
  copyTemplate("action", missingProject, "dev.example.pack-missing");
  const missingPack = JSON.parse(
    run(process.execPath, [cli, "pack", missingProject, "--json"], { env: packedEnv }).stdout,
  );
  const missingIso = join(workRoot, "iso-missing");
  const missingResult = run(
    process.execPath,
    [
      cli,
      "install",
      missingPack.file,
      "--isolated-root",
      missingIso,
      "--yes",
      "--json",
    ],
    {
      env: { ...packedEnv, RUNBA_HOST_BRIDGE: join(workRoot, "no-such-host", "runba-plugin-host.exe") },
      expectFailure: true,
    },
  );
  if (missingResult.status === 0) {
    throw new Error("打包 CLI 在真实宿主桥缺失时不应成功安装");
  }
  if (!/host-bridge-unavailable/u.test(`${missingResult.stderr}${missingResult.stdout}`)) {
    throw new Error(`打包 CLI 缺失宿主桥错误码不符：${missingResult.stderr}`);
  }

  for (const template of templates) {
    const project = join(workRoot, `project-${template}`);
    copyTemplate(template, project, `dev.example.pack-${template}`);
    const check = run(process.execPath, [cli, "check", project, "--json"], { env: packedEnv });
    const checkReport = JSON.parse(check.stdout);
    if (checkReport.ok !== true || checkReport.plugin.runtime !== template) {
      throw new Error(`模板 ${template} check 结果异常`);
    }
    run(process.execPath, [cli, "test", project, "--json"], { env: packedEnv });
    run(process.execPath, [cli, "dev", project, ...commands[template], "--once", "--json"], {
      env: packedEnv,
    });
    const packed = run(process.execPath, [cli, "pack", project, "--json"], { env: packedEnv });
    const packReport = JSON.parse(packed.stdout);
    if (!existsSync(packReport.file)) throw new Error(`模板 ${template} 未生成 .runba`);
    const inspect = JSON.parse(
      run(process.execPath, [cli, "inspect", packReport.file, "--json"], { env: packedEnv }).stdout,
    );
    if (inspect.manifest?.runtime !== template) {
      throw new Error(`模板 ${template} inspect 结果异常`);
    }
    const iso = join(workRoot, `iso-${template}`);
    const installArgs = [
      cli,
      "install",
      packReport.file,
      "--isolated-root",
      iso,
      "--yes",
      "--json",
      ...(realBridge === undefined ? ["--reference-bridge"] : ["--host-bridge", realBridge]),
    ];
    const install = run(process.execPath, installArgs, { env: packedEnv });
    const installReport = JSON.parse(install.stdout);
    if (
      installReport.ok !== true ||
      !existsSync(join(iso, "runba-test", "data", "plugins", "registry.json"))
    ) {
      throw new Error(`模板 ${template} 隔离安装失败`);
    }
    if (realBridge !== undefined) {
      if (installReport.hostBridgeKind !== "explicit" || !installReport.hostBridge.includes("runba-plugin-host")) {
        throw new Error(`模板 ${template} 未通过真实宿主桥安装：${installReport.hostBridge}`);
      }
    } else if (installReport.hostBridgeKind !== "reference") {
      throw new Error(`模板 ${template} 测试参考桥未显式标记：${installReport.hostBridgeKind}`);
    }
  }
  if (nshBin === undefined) {
    console.log("提示：未找到 nsh 0.9.0 CLI，跳过 NSH 模板打包检查（设置 RUNBA_NSH_BIN 可完整覆盖三类模板）。");
  }
  console.log(
    `@runba/cli 打包检查通过：${resolve(tarball)}（离线安装 tarball 后完成 ${templates.join("/")} 模板 check/test/dev/pack/inspect/install${realBridge === undefined ? "；未发现仓库真实宿主桥，安装步骤显式使用 --reference-bridge" : `；安装步骤使用真实宿主桥 ${realBridge}`}）`,
  );
} finally {
  rmSync(workRoot, { recursive: true, force: true });
}
