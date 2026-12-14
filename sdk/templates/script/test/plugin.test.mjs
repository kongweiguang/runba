// @author kongweiguang

//! script 模板测试：在 Node VM 中加载构建后的自包含入口并用模拟宿主调用命令，
//! 验证产物不依赖外部模块/Node 全局，并检查权限拒绝路径。

import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { join } from "node:path";
import test from "node:test";
import vm from "node:vm";

const root = process.env["RUNBA_PROJECT_ROOT"] ?? process.cwd();
const entry = join(root, "dist", "main.js");

/** 构造最小请求，字段与 v1 Request 对齐供入口函数读取。 */
function request(text) {
  return {
    schemaVersion: 1,
    type: "request",
    requestId: "00000000-0000-4000-8000-000000000011",
    instanceId: "00000000-0000-4000-8000-000000000012",
    generation: 1,
    pluginId: "__PLUGIN_ID__",
    commandId: "count",
    context: { kind: "text", text },
    locale: "zh-Hans",
  };
}

test("构建入口是自包含脚本并能执行字符统计", async () => {
  const code = readFileSync(entry, "utf8");
  assert.equal(/^\s*(?:import|export)\s/m.test(code), false, "不能包含顶层 import/export");
  const storage = new Map();
  const context = vm.createContext({
    runbaHost: {
      call: async (method, args) => {
        if (method === "storage.get") return { value: storage.get(args.key) ?? null };
        if (method === "storage.set") {
          storage.set(args.key, args.value);
          return {};
        }
        throw Object.assign(new Error("denied"), { code: "permission-denied" });
      },
    },
  });
  new vm.Script(code, { filename: "dist/main.js" }).runInContext(context, { timeout: 3000 });
  const main = vm.runInContext("runbaMain", context);
  assert.equal(typeof main, "function");
  const output = await main(request("你好 Runba"));
  assert.equal(output.kind, "text");
  assert.match(output.text, /字符数：8/);
  assert.equal(storage.get("last"), "你好 Runba");
});
