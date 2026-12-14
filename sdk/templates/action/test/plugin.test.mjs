// @author kongweiguang

//! action 模板的最小自动化测试：只校验清单声明与动作边界，不启动宿主或执行代码。

import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { join } from "node:path";
import test from "node:test";

const root = process.env["RUNBA_PROJECT_ROOT"] ?? process.cwd();

test("action 清单声明了受控动作且不申请权限", () => {
  const manifest = JSON.parse(readFileSync(join(root, "plugin.json"), "utf8"));
  assert.equal(manifest.runtime, "action");
  assert.deepEqual(manifest.permissions, []);
  assert.equal(manifest.entry, undefined);
  for (const command of manifest.commands) {
    assert.equal(command.mode, "action");
    assert.ok(Array.isArray(command.actions) && command.actions.length >= 1);
    for (const action of command.actions) {
      assert.ok(["open-url", "copy-text"].includes(action.kind));
    }
  }
});
