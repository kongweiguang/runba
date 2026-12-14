// @author kongweiguang

//! dev 模式测试：一次性权限模拟、拒绝路径、JSON 事件输出与目录热重载。
//! 热重载测试通过修改临时项目源文件触发轮询重建，不依赖系统级文件监控或跟踪。

import assert from "node:assert/strict";
import { spawn } from "node:child_process";
import { readFileSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import test from "node:test";
import {
  cleanupWorkspace,
  cliPath,
  copyTemplate,
  findNshBin,
  makeWorkspace,
  runCli,
  waitFor,
} from "./helpers.mjs";

test("dev --once 在权限模拟中执行脚本并记录脱敏 host-call", () => {
  const workspace = makeWorkspace("dev-once");
  try {
    const project = copyTemplate("script", join(workspace, "project"));
    const ok = runCli([
      "dev",
      project.root,
      "--command",
      "count",
      "--input",
      "你好 Runba",
      "--once",
    ]);
    assert.equal(ok.code, 0, ok.stderr);
    assert.match(ok.stdout, /\[dev\] 权限模拟：已授予 \[storage\]/);
    assert.match(ok.stdout, /\[host\] #1 storage\.get -> ok/);
    assert.match(ok.stdout, /\[host\] #1 storage\.set -> ok/);
    assert.match(ok.stdout, /字符数：8/);
    const denied = runCli([
      "dev",
      project.root,
      "--command",
      "count",
      "--input",
      "你好 Runba",
      "--deny",
      "storage",
      "--once",
    ]);
    assert.equal(denied.code, 1);
    assert.match(denied.stdout, /未授予 \[storage\]/);
    assert.match(denied.stdout, /storage\.get -> error\(permission-denied\)/);
    assert.match(denied.stderr, /permission-denied/);
    const jsonRun = runCli([
      "dev",
      project.root,
      "--command",
      "count",
      "--input",
      "abc",
      "--once",
      "--json",
    ]);
    assert.equal(jsonRun.code, 0, jsonRun.stderr);
    const events = jsonRun.stdout
      .trim()
      .split(/\r?\n/u)
      .map((line) => JSON.parse(line));
    assert.ok(events.some((event) => event.type === "permissions"));
    assert.ok(events.some((event) => event.type === "reload" && event.ok === true));
    assert.ok(events.some((event) => event.type === "host-call" && event.method === "storage.get"));
    const command = events.find((event) => event.type === "command" && event.status === "ok");
    assert.match(command.output.text, /字符数：3/);
    // 未声明权限不能通过 --grant 越权。
    const undeclared = runCli([
      "dev",
      project.root,
      "--grant",
      "clipboard.read",
      "--once",
    ]);
    assert.equal(undeclared.code, 1);
    assert.match(undeclared.stderr, /permission-not-declared/);
  } finally {
    cleanupWorkspace(workspace);
  }
});

test("dev 目录热重载在源文件修改后重建并运行新版本命令", async () => {
  const workspace = makeWorkspace("dev-watch");
  try {
    const project = copyTemplate("script", join(workspace, "project"));
    const child = spawn(
      process.execPath,
      [
        cliPath,
        "dev",
        project.root,
        "--command",
        "count",
        "--input",
        "one",
        "--interval",
        "60",
        "--max-reloads",
        "2",
        "--json",
      ],
      { cwd: workspace, windowsHide: true, stdio: ["ignore", "pipe", "pipe"] },
    );
    let stdout = "";
    let stderr = "";
    let modified = false;
    child.stdout.setEncoding("utf8");
    child.stderr.setEncoding("utf8");
    child.stdout.on("data", (chunk) => {
      stdout += chunk;
      if (!modified && stdout.includes('"type":"watch"')) {
        modified = true;
        const sourcePath = join(project.root, "src", "main.ts");
        const source = readFileSync(sourcePath, "utf8");
        writeFileSync(sourcePath, source.replace("字符数：", "总字符数："), "utf8");
      }
    });
    child.stderr.on("data", (chunk) => {
      stderr += chunk;
    });
    const exitCode = await new Promise((resolvePromise, rejectPromise) => {
      const timer = setTimeout(() => {
        child.kill();
        rejectPromise(new Error(`dev 热重载超时\nstdout=${stdout}\nstderr=${stderr}`));
      }, 20_000);
      child.on("exit", (code) => {
        clearTimeout(timer);
        resolvePromise(code);
      });
      child.on("error", (error) => {
        clearTimeout(timer);
        rejectPromise(error);
      });
    });
    assert.equal(exitCode, 0, `dev 退出码异常：${stderr}`);
    const events = stdout
      .trim()
      .split(/\r?\n/u)
      .filter((line) => line.trim() !== "")
      .map((line) => JSON.parse(line));
    const reloads = events.filter((event) => event.type === "reload" && event.ok === true);
    assert.equal(reloads.length >= 2, true);
    assert.equal(reloads[0].generation, 1);
    assert.equal(reloads[1].generation, 2);
    assert.ok(reloads[1].changed.includes("src/main.ts"));
    const commands = events.filter((event) => event.type === "command" && event.status === "ok");
    assert.equal(commands.length >= 2, true);
    assert.match(commands[0].output.text, /^字符数：3/);
    assert.match(commands[1].output.text, /^总字符数：3/);
  } finally {
    cleanupWorkspace(workspace);
  }
});

const nshBin = findNshBin();

test(
  "dev 对 nsh view 只做真实构建热重载并明确由宿主渲染",
  { skip: nshBin === undefined ? "未找到 nsh 0.9.0 CLI（设置 RUNBA_NSH_BIN 后运行）" : false },
  () => {
    const workspace = makeWorkspace("dev-nsh");
    try {
      const project = copyTemplate("nsh", join(workspace, "project"));
      const result = runCli(
        ["dev", project.root, "--command", "panel", "--once"],
        { env: { RUNBA_NSH_BIN: nshBin } },
      );
      assert.equal(result.code, 0, result.stderr);
      assert.match(result.stdout, /\[dev\] reload #1 成功/);
      assert.match(result.stdout, /命令 panel \[built\]/);
      assert.match(result.stdout, /宿主 NSH 面板/);
    } finally {
      cleanupWorkspace(workspace);
    }
  },
);
