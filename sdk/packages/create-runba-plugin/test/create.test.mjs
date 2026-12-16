// @author kongweiguang

//! create-runba-plugin 回归测试：通过构建后的 CLI 在系统临时目录生成项目，
//! 校验占位符替换、模板差异、--force 保护与错误退出码，结束后清理临时目录。

import assert from "node:assert/strict";
import { spawnSync } from "node:child_process";
import { existsSync, mkdtempSync, readFileSync, readdirSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { dirname, join } from "node:path";
import test from "node:test";
import { fileURLToPath } from "node:url";

const here = dirname(fileURLToPath(import.meta.url));
const cli = join(dirname(here), "dist", "cli.js");

/** 调用构建后的脚手架 CLI，返回退出码与输出用于断言。 */
function runCreate(args) {
  const result = spawnSync(process.execPath, [cli, ...args], {
    encoding: "utf8",
    windowsHide: true,
  });
  return { code: result.status ?? 1, stdout: result.stdout ?? "", stderr: result.stderr ?? "" };
}

test("三类模板都能离线生成并替换元数据", () => {
  const workspace = mkdtempSync(join(tmpdir(), "runba-create-test-"));
  try {
    for (const template of ["action", "script", "nsh"]) {
      const target = join(workspace, `${template}-project`);
      const result = runCreate([
        target,
        "--template",
        template,
        "--id",
        `dev.example.${template}-demo`,
        "--name",
        `演示 ${template}`,
        "--description",
        "隔离临时目录测试插件",
        "--author",
        "测试作者",
        "--json",
      ]);
      assert.equal(result.code, 0, result.stderr);
      const report = JSON.parse(result.stdout);
      assert.equal(report.template, template);
      assert.equal(report.pluginId, `dev.example.${template}-demo`);
      const manifest = JSON.parse(readFileSync(join(target, "plugin.json"), "utf8"));
      assert.equal(manifest.id, `dev.example.${template}-demo`);
      assert.equal(manifest.name, `演示 ${template}`);
      assert.equal(manifest.author, "测试作者");
      assert.equal(manifest.runtime, template);
      assert.equal(readFileSync(join(target, "plugin.json"), "utf8").includes("__PLUGIN_"), false);
      assert.equal(existsSync(join(target, "icon.png")), true);
      if (template === "action") {
        assert.equal(manifest.entry, undefined);
      } else {
        assert.equal(manifest.entry, "dist/main.js");
      }
      if (template === "nsh") {
        const nshConfig = JSON.parse(readFileSync(join(target, "nsh.json"), "utf8"));
        assert.equal(nshConfig.id, "dev.example.nsh-demo");
        assert.deepEqual(nshConfig.capabilities.host, ["runba.host"]);
      }
    }
  } finally {
    rmSync(workspace, { recursive: true, force: true });
  }
});

test("非空目录默认拒绝且 --force 不删除用户文件", () => {
  const workspace = mkdtempSync(join(tmpdir(), "runba-create-force-"));
  try {
    const target = join(workspace, "existing");
    assert.equal(runCreate([target, "--template", "action"]).code, 0);
    writeFileSync(join(target, "keep-me.txt"), "user content", "utf8");
    const refused = runCreate([target, "--template", "script"]);
    assert.equal(refused.code, 1);
    assert.match(refused.stderr, /非空/);
    assert.equal(JSON.parse(readFileSync(join(target, "plugin.json"), "utf8")).runtime, "action");
    const forced = runCreate([target, "--template", "script", "--force"]);
    assert.equal(forced.code, 0, forced.stderr);
    assert.equal(JSON.parse(readFileSync(join(target, "plugin.json"), "utf8")).runtime, "script");
    assert.equal(readFileSync(join(target, "keep-me.txt"), "utf8"), "user content");
  } finally {
    rmSync(workspace, { recursive: true, force: true });
  }
});

test("未知模板与非法插件 ID 返回用法错误", () => {
  const workspace = mkdtempSync(join(tmpdir(), "runba-create-invalid-"));
  try {
    assert.equal(runCreate([join(workspace, "a"), "--template", "unknown"]).code, 2);
    const invalidId = runCreate([join(workspace, "b"), "--template", "script", "--id", "Bad_ID"]);
    assert.equal(invalidId.code, 1);
    assert.match(invalidId.stderr, /插件 ID 非法/);
    assert.deepEqual(readdirSync(workspace), []);
  } finally {
    rmSync(workspace, { recursive: true, force: true });
  }
});

test("--list 列出三类模板与 --version", () => {
  const list = runCreate(["--list"]);
  assert.equal(list.code, 0);
  for (const name of ["action", "script", "nsh"]) assert.match(list.stdout, new RegExp(`^${name}\\t`, "m"));
  const version = runCreate(["--version"]);
  assert.equal(version.code, 0);
  assert.match(version.stdout, /create-runba-plugin 0\.1\.0/);
});
