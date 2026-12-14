// @author kongweiguang

//! 脚手架打包检查：npm pack 后离线安装 tarball 到临时项目，从 node_modules 的
//! bin 入口生成三类模板，验证发布包自包含且占位符、清单与图标完整。

import { spawnSync } from "node:child_process";
import { existsSync, mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { dirname, join, resolve } from "node:path";
import { fileURLToPath } from "node:url";

const here = dirname(fileURLToPath(import.meta.url));
const packageRoot = dirname(here);
const workRoot = mkdtempSync(join(tmpdir(), "runba-create-pack-"));

/** 同步执行命令并在失败时输出尾部日志，供打包检查定位缺件。 */
function run(command, args, options = {}) {
  const result = spawnSync(command, args, {
    cwd: options.cwd ?? workRoot,
    encoding: "utf8",
    windowsHide: true,
    shell: options.shell ?? (process.platform === "win32" && /\.(?:cmd|bat)$/iu.test(command)),
  });
  if (result.status !== 0) {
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

try {
  const pack = runNpm(["pack", "--json", "--pack-destination", workRoot], packageRoot);
  let tarballName;
  try {
    const parsed = JSON.parse(pack.stdout);
    tarballName = Array.isArray(parsed) ? parsed[0]?.filename : undefined;
  } catch {
    tarballName = undefined;
  }
  if (typeof tarballName !== "string") {
    throw new Error(`npm pack 未返回 tarball 文件名：${pack.stdout}`);
  }
  const tarball = join(workRoot, tarballName);
  const consumer = join(workRoot, "consumer");
  mkdirSync(consumer, { recursive: true });
  writeFileSync(
    join(consumer, "package.json"),
    `${JSON.stringify({ name: "create-runba-consumer", version: "1.0.0", private: true }, null, 2)}\n`,
    "utf8",
  );
  runNpm(["install", "--offline", "--no-audit", "--no-fund", tarball], consumer);
  const binName = process.platform === "win32" ? "create-runba-plugin.cmd" : "create-runba-plugin";
  const binPath = join(consumer, "node_modules", ".bin", binName);
  if (!existsSync(binPath)) {
    throw new Error(`离线安装 tarball 后未找到 bin：${binPath}`);
  }
  const installedCli = join(consumer, "node_modules", "create-runba-plugin", "dist", "cli.js");
  if (!existsSync(installedCli)) {
    throw new Error(`离线安装 tarball 后缺少 dist/cli.js：${installedCli}`);
  }
  for (const template of ["action", "script", "nsh"]) {
    const target = join(consumer, `project-${template}`);
    run(
      process.execPath,
      [
        installedCli,
        target,
        "--template",
        template,
        "--id",
        `dev.example.pack-${template}`,
        "--json",
      ],
      { cwd: consumer },
    );
    const manifest = JSON.parse(readFileSync(join(target, "plugin.json"), "utf8"));
    if (manifest.runtime !== template || manifest.id !== `dev.example.pack-${template}`) {
      throw new Error(`模板 ${template} 生成清单异常`);
    }
    const text = readFileSync(join(target, "plugin.json"), "utf8");
    if (text.includes("__PLUGIN_")) {
      throw new Error(`模板 ${template} 仍含未替换占位符`);
    }
    if (!existsSync(join(target, "icon.png"))) {
      throw new Error(`模板 ${template} 缺少 icon.png`);
    }
  }
  console.log(
    `create-runba-plugin 打包检查通过：${resolve(tarball)}（离线安装 tarball 后通过 bin 生成三类模板成功）`,
  );
} finally {
  rmSync(workRoot, { recursive: true, force: true });
}
