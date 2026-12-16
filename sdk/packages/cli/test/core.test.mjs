// @author kongweiguang

//! 核心单元测试：ZIP 读写安全边界、权限模拟规则、CLI 基础帮助与版本输出。

import assert from "node:assert/strict";
import test from "node:test";
import {
  DEFAULT_PACKAGE_LIMITS,
  checkZipLayout,
  readZip,
  validateZipEntryName,
  writeZip,
} from "../dist/zip.js";
import { simulatePermissions, commandSimulatedGrants, parsePermissionArgs } from "../dist/permissions.js";
import { runCli } from "./helpers.mjs";

test("ZIP 写出后可读回且 CRC 损坏会被拒绝", () => {
  const bytes = writeZip([
    { path: "plugin.json", data: Buffer.from('{"schemaVersion":1}', "utf8") },
    { path: "dist/main.js", data: Buffer.from("globalThis.runbaMain = function () {};", "utf8") },
  ]);
  const archive = readZip(bytes);
  assert.equal(archive.entries.length, 2);
  const manifest = archive.entries.find((entry) => entry.path === "plugin.json");
  assert.equal(manifest?.data.toString("utf8"), '{"schemaVersion":1}');
  // 在本地文件头后翻转一个数据字节，验证读取器拒绝 CRC 校验失败而不是带病返回。
  const corrupted = Buffer.from(bytes);
  const dataOffset = 30 + Buffer.byteLength("dist/main.js", "utf8");
  const targetIndex = bytes.indexOf(Buffer.from("globalThis.runbaMain", "utf8"));
  assert.ok(targetIndex > 0);
  corrupted[targetIndex + 2] ^= 0xff;
  assert.throws(() => readZip(corrupted), /CRC32|解压失败/);
  void dataOffset;
});

test("ZIP 路径与包布局规则拒绝穿越、保留名、字节码与未知顶层目录", () => {
  assert.throws(() => validateZipEntryName("../evil.js"), /非法|穿越/);
  assert.throws(() => validateZipEntryName("dist/CON.js"), /保留设备名/);
  assert.throws(() => validateZipEntryName("dist/a\\b.js"), /非法/);
  assert.deepEqual(validateZipEntryName("dist/"), { path: "dist", isDir: true });
  assert.equal(validateZipEntryName("dist/main.js").path, "dist/main.js");
  assert.equal(validateZipEntryName("plugin.json").path, "plugin.json");
  assert.throws(() => checkZipLayout("dist/main.nshc", false, DEFAULT_PACKAGE_LIMITS), /不被接受/);
  assert.throws(() => checkZipLayout("dist/main.js.map", false, DEFAULT_PACKAGE_LIMITS), /不被接受|只接受/);
  assert.throws(() => checkZipLayout("src/main.ts", false, DEFAULT_PACKAGE_LIMITS), /不允许顶层路径/);
  assert.doesNotThrow(() => checkZipLayout("assets/logo.png", false, DEFAULT_PACKAGE_LIMITS));
  assert.doesNotThrow(() => checkZipLayout("locales/zh-Hans.json", false, DEFAULT_PACKAGE_LIMITS));
});

test("权限模拟默认只授予安装时机权限并强制声明边界与命令收窄", () => {
  const manifest = {
    permissions: ["storage", "clipboard.read", "clipboard.watch", "clipboard.write"],
    commands: [],
  };
  const defaultSim = simulatePermissions(manifest);
  assert.deepEqual(defaultSim.effective, ["storage", "clipboard.write"]);
  assert.deepEqual(defaultSim.runtimeGranted, []);
  assert.deepEqual(defaultSim.denied, ["clipboard.read", "clipboard.watch"]);
  const granted = simulatePermissions(manifest, { grant: ["clipboard.read", "clipboard.watch"] });
  assert.deepEqual(granted.runtimeGranted, ["clipboard.read", "clipboard.watch"]);
  assert.deepEqual(
    simulatePermissions(manifest, { deny: ["storage"] }).denied.includes("storage"),
    true,
  );
  assert.throws(
    () => simulatePermissions(manifest, { grant: ["network:api.example.com"] }),
    /未在 plugin\.json 中声明/,
  );
  assert.throws(
    () => simulatePermissions(manifest, { grant: ["storage"], deny: ["storage"] }),
    /同时出现在 --grant 与 --deny/,
  );
  const command = { permissions: ["storage"] };
  assert.deepEqual(commandSimulatedGrants(manifest, command, granted), ["storage"]);
  assert.deepEqual(parsePermissionArgs(["storage, clipboard.write", "storage"]), [
    "storage",
    "clipboard.write",
  ]);
});

test("CLI 版本、帮助、未知子命令退出码符合约定", () => {
  const version = runCli(["--version"]);
  assert.equal(version.code, 0);
  assert.match(version.stdout, /^runba 0\.1\.0/m);
  const help = runCli(["--help"]);
  assert.equal(help.code, 0);
  for (const command of ["dev", "check", "test", "pack", "install", "inspect"]) {
    assert.match(help.stdout, new RegExp(command));
  }
  const unknown = runCli(["does-not-exist"]);
  assert.equal(unknown.code, 2);
  assert.match(unknown.stderr, /unknown-command/);
  const badOption = runCli(["check", "--bad-option"]);
  assert.equal(badOption.code, 2);
  assert.match(badOption.stderr, /invalid-option/);
});
