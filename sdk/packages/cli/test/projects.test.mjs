// @author kongweiguang

//! 项目级 CLI 集成测试：模板项目 check/test/pack/inspect，验证构建产物与包布局，
//! 以及真实 nsh build 生成 JS 且不携带外部字节码（无 nsh 环境时显式跳过）。

import assert from "node:assert/strict";
import { existsSync, mkdirSync, readFileSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import test from "node:test";
import { readZip } from "../dist/zip.js";
import {
  cleanupWorkspace,
  copyTemplate,
  findNshBin,
  listFiles,
  makeWorkspace,
  parseJsonOutput,
  runCli,
} from "./helpers.mjs";

test("action 模板：check/test/pack/inspect 全程离线并只打包白名单文件", () => {
  const workspace = makeWorkspace("action");
  try {
    const project = copyTemplate("action", join(workspace, "project"));
    const check = runCli(["check", project.root, "--json"]);
    assert.equal(check.code, 0, check.stderr);
    const checkReport = parseJsonOutput(check);
    assert.equal(checkReport.ok, true);
    assert.equal(checkReport.plugin.runtime, "action");
    assert.deepEqual(checkReport.artifacts, []);
    const testRun = runCli(["test", project.root, "--json"]);
    assert.equal(testRun.code, 0, testRun.stderr);
    const testReport = parseJsonOutput(testRun);
    assert.equal(testReport.userTests.executed, true);
    const pack = runCli(["pack", project.root, "--json"]);
    assert.equal(pack.code, 0, pack.stderr);
    const packReport = parseJsonOutput(pack);
    assert.equal(packReport.file.endsWith("dev.example.test-action-0.1.0.runba"), true);
    assert.ok(existsSync(packReport.file));
    const entries = packReport.entries.map((entry) => entry.path);
    assert.deepEqual(entries, ["README.md", "icon.png", "plugin.json"]);
    const archive = readZip(readFileSync(packReport.file));
    assert.equal(archive.entries.some((entry) => entry.path.startsWith("src/")), false);
    const inspect = runCli(["inspect", packReport.file, "--json"]);
    assert.equal(inspect.code, 0, inspect.stderr);
    const inspectReport = parseJsonOutput(inspect);
    assert.equal(inspectReport.kind, "package");
    assert.equal(inspectReport.manifest.runtime, "action");
    assert.deepEqual(inspectReport.files.map((file) => file.path), entries);
    // 目录摘要也应可读，并提示尚未构建 dist（action 无 entry 不提示）。
    const dirInspect = runCli(["inspect", project.root, "--json"]);
    assert.equal(dirInspect.code, 0, dirInspect.stderr);
    assert.equal(parseJsonOutput(dirInspect).kind, "directory");
  } finally {
    cleanupWorkspace(workspace);
  }
});

test("script 模板：check 不写 dist，test 构建并运行用户测试，pack 自包含无外部模块", () => {
  const workspace = makeWorkspace("script");
  try {
    const project = copyTemplate("script", join(workspace, "project"));
    const check = runCli(["check", project.root, "--json"]);
    assert.equal(check.code, 0, check.stderr);
    const checkReport = parseJsonOutput(check);
    assert.equal(checkReport.artifacts[0].output, "dist/main.js");
    assert.equal(checkReport.artifacts[0].kind, "script");
    assert.equal(existsSync(join(project.root, "dist", "main.js")), false, "check 不应写项目 dist");
    const testRun = runCli(["test", project.root, "--json"]);
    assert.equal(testRun.code, 0, testRun.stderr);
    const testReport = parseJsonOutput(testRun);
    assert.equal(testReport.userTests.executed, true);
    assert.ok(testReport.checks.some((checkItem) => checkItem.name === "command:count" && checkItem.ok));
    const distCode = readFileSync(join(project.root, "dist", "main.js"), "utf8");
    assert.equal(/^\s*(?:import|export)\s/m.test(distCode), false, "入口必须是自包含脚本");
    assert.equal(distCode.includes("globalThis.runbaMain"), true);
    assert.equal(distCode.includes("\u0000"), false, "入口不能包含二进制内容");
    const pack = runCli(["pack", project.root, "--json"]);
    assert.equal(pack.code, 0, pack.stderr);
    const packReport = parseJsonOutput(pack);
    assert.deepEqual(packReport.entries.map((entry) => entry.path), [
      "README.md",
      "dist/main.js",
      "icon.png",
      "plugin.json",
    ]);
    const inspect = runCli(["inspect", packReport.file, "--json"]);
    assert.equal(inspect.code, 0, inspect.stderr);
    const report = parseJsonOutput(inspect);
    assert.equal(report.manifest.runtime, "script");
    assert.deepEqual(report.permissions, ["storage"]);
    assert.equal(report.warnings.length, 0);
  } finally {
    cleanupWorkspace(workspace);
  }
});

const nshBin = findNshBin();

test(
  "nsh 模板：真实 nsh build 生成 JS 且包内无 .nshc/.map",
  { skip: nshBin === undefined ? "未找到 nsh 0.9.0 CLI（设置 RUNBA_NSH_BIN 或加入 PATH 后运行）" : false },
  () => {
    const workspace = makeWorkspace("nsh");
    try {
      const project = copyTemplate("nsh", join(workspace, "project"));
      const env = { RUNBA_NSH_BIN: nshBin };
      const check = runCli(["check", project.root, "--json"], { env });
      assert.equal(check.code, 0, check.stderr);
      const checkReport = parseJsonOutput(check);
      assert.equal(checkReport.artifacts[0].kind, "nsh");
      assert.equal(checkReport.artifacts[0].output, "dist/main.js");
      assert.equal(existsSync(join(project.root, "dist", "main.js")), false, "check 不写 dist");
      const testRun = runCli(["test", project.root, "--json"], { env });
      assert.equal(testRun.code, 0, testRun.stderr);
      const testReport = parseJsonOutput(testRun);
      assert.equal(testReport.userTests.executed, true);
      const entry = join(project.root, "dist", "main.js");
      const bytes = readFileSync(entry);
      assert.notEqual(bytes[0], 0x1c, "入口不能是字节码");
      assert.equal(bytes.includes(0), false);
      assert.equal(bytes.toString("utf8").includes("nsh:rt"), true);
      assert.equal(existsSync(join(project.root, "dist", "bundle.nshc")), false);
      assert.equal(existsSync(join(project.root, "dist", "main.js.map")), false);
      const pack = runCli(["pack", project.root, "--json"], { env });
      assert.equal(pack.code, 0, pack.stderr);
      const packReport = parseJsonOutput(pack);
      assert.deepEqual(packReport.entries.map((item) => item.path), [
        "README.md",
        "dist/main.js",
        "icon.png",
        "plugin.json",
      ]);
      const archive = readZip(readFileSync(packReport.file));
      assert.equal(archive.entries.some((item) => item.path.endsWith(".nshc")), false);
      assert.equal(archive.entries.some((item) => item.path.endsWith(".map")), false);
      const inspect = runCli(["inspect", packReport.file, "--json"], { env });
      assert.equal(inspect.code, 0, inspect.stderr);
      const report = parseJsonOutput(inspect);
      assert.equal(report.manifest.runtime, "nsh");
      assert.equal(report.warnings.length, 0);
      // 目录文件列表只读检查不应产生源目录额外文件。
      assert.equal(listFiles(project.root).some((file) => file.includes("node_modules")), false);

      // 追加 instantEntry 场景：真实 nsh build 产物与自包含即时入口需同时生成并打包。
      const instantProject = copyTemplate("nsh", join(workspace, "instant"));
      const manifestPath = join(instantProject.root, "plugin.json");
      const manifest = JSON.parse(readFileSync(manifestPath, "utf8"));
      manifest.instantEntry = "dist/instant.js";
      manifest.commands.push({
        id: "calc",
        title: "即时计算",
        keywords: ["calc", "express"],
        accepts: ["expression"],
        mode: "instant",
        permissions: ["storage"],
      });
      writeFileSync(manifestPath, `${JSON.stringify(manifest, null, 2)}\n`, "utf8");
      mkdirSync(join(instantProject.root, "src"), { recursive: true });
      writeFileSync(
        join(instantProject.root, "src", "instant.ts"),
        [
          '// @author kongweiguang',
          'import { defineCommand, textOutput } from "@runba/sdk";',
          'defineCommand({',
          '  id: "calc",',
          '  accepts: ["expression"],',
          '  permissions: ["storage"],',
          '  async run(ctx) {',
          '    const value = ctx.text() ?? "";',
          '    await ctx.host.storage.set("last", value);',
          '    return textOutput(`表达式：${value}`);',
          '  },',
          '});',
          '',
        ].join("\n"),
        "utf8",
      );
      const instantTest = runCli(["test", instantProject.root, "--json"], { env });
      assert.equal(instantTest.code, 0, instantTest.stderr);
      const instantReport = parseJsonOutput(instantTest);
      assert.ok(
        instantReport.checks.some((item) => item.name === "command:calc" && item.ok),
        "nsh instant 命令应通过脚本冒烟",
      );
      assert.ok(existsSync(join(instantProject.root, "dist", "instant.js")));
      const instantPack = runCli(["pack", instantProject.root, "--json"], { env });
      assert.equal(instantPack.code, 0, instantPack.stderr);
      const instantPackReport = parseJsonOutput(instantPack);
      assert.ok(instantPackReport.entries.some((item) => item.path === "dist/main.js"));
      assert.ok(instantPackReport.entries.some((item) => item.path === "dist/instant.js"));
    } finally {
      cleanupWorkspace(workspace);
    }
  },
);
