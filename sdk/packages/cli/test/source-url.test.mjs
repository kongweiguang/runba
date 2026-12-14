// @author kongweiguang

//! script sourceURL 回归：同源码放在两个不同绝对路径下，构建产物与 .runba 包必须一致，
//! 且 sourceURL 只能包含项目内相对模块路径，既保留 dev 调试定位能力又不泄露主机路径。

import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { join } from "node:path";
import test from "node:test";
import {
  cleanupWorkspace,
  copyTemplate,
  makeWorkspace,
  parseJsonOutput,
  runCli,
} from "./helpers.mjs";

/** 在给定工作区内创建同一标识的 script 模板工程并打包，返回入口源码与包字节供字节级比较。 */
function buildSameSourcePackage(workspace, subdirectory) {
  const projectRoot = join(workspace, subdirectory, "project");
  const project = copyTemplate("script", projectRoot, {
    id: "dev.example.source-url",
    name: "Source URL Test",
    description: "相同源码跨绝对路径可复现测试",
    author: "Runba",
    projectName: "source-url-test",
  });
  const pack = runCli(["pack", project.root, "--json"]);
  assert.equal(pack.code, 0, pack.stderr);
  const report = parseJsonOutput(pack);
  const built = readFileSync(join(project.root, "dist", "main.js"), "utf8");
  const archiveBytes = readFileSync(report.file);
  return { projectRoot: project.root, built, archiveBytes, report };
}

test("script 包 sourceURL 仅含相对路径且两个绝对路径的相同源码产物一致", () => {
  const workspace = makeWorkspace("source-url");
  try {
    const first = buildSameSourcePackage(workspace, "a");
    const second = buildSameSourcePackage(workspace, join("nested", "longer-path-b"));
    assert.match(first.built, /\/\/# sourceURL=src\/main\.ts/u, "应保留相对 sourceURL 供 dev 调试定位");
    assert.match(second.built, /\/\/# sourceURL=src\/main\.ts/u);
    assert.equal(first.built.includes(first.projectRoot), false, "入口不能包含项目绝对路径");
    assert.equal(first.built.includes(second.projectRoot), false, "入口不能包含另一绝对路径");
    assert.equal(/sourceURL=[A-Za-z]:[\\/]/u.test(first.built), false, "sourceURL 不能带盘符绝对路径");
    assert.equal(first.built, second.built, "相同源码在不同绝对路径下入口字节必须一致");
    assert.equal(first.archiveBytes.equals(second.archiveBytes), true, "相同源码在不同绝对路径下 .runba 字节必须一致");
    assert.equal(first.report.sha256, second.report.sha256, "两个绝对路径的打包摘要必须一致");

    const dev = runCli([
      "dev",
      first.projectRoot,
      "--command",
      "count",
      "--input",
      "Runba",
      "--once",
      "--json",
    ]);
    assert.equal(dev.code, 0, dev.stderr);
    const events = dev.stdout
      .split(/\r?\n/u)
      .filter((line) => line.trim() !== "")
      .map((line) => JSON.parse(line));
    assert.equal(
      events.some(
        (event) => event.type === "command" && event.commandId === "count" && event.status === "ok",
      ),
      true,
      "sourceURL 调整后 dev 仍应可执行命令",
    );
  } finally {
    cleanupWorkspace(workspace);
  }
});
