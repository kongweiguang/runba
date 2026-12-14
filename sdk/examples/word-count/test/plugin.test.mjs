// @author kongweiguang

//! 文本统计示例测试：在 Node VM 中验证自包含入口返回 items 且写入隔离存储模拟。

import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { join } from "node:path";
import test from "node:test";
import vm from "node:vm";

const root = process.env["RUNBA_PROJECT_ROOT"] ?? process.cwd();
const entry = join(root, "dist", "main.js");

/** 构造与 v1 Request 字段一致的示例请求，供入口函数直接调用。 */
function request(text) {
  return {
    schemaVersion: 1,
    type: "request",
    requestId: "00000000-0000-4000-8000-000000000021",
    instanceId: "00000000-0000-4000-8000-000000000022",
    generation: 1,
    pluginId: "example.runba.word-count",
    commandId: "summarize",
    context: { kind: "text", text },
    locale: "zh-Hans",
  };
}

test("自包含入口返回字符数/词数/上次输入三项", async () => {
  const code = readFileSync(entry, "utf8");
  assert.equal(/^\s*(?:import|export)\s/m.test(code), false);
  const storage = new Map();
  const context = vm.createContext({
    runbaHost: {
      call: async (method, args) => {
        if (method === "storage.get") return { value: storage.get(args.key) ?? null };
        if (method === "storage.set") {
          storage.set(args.key, args.value);
          return {};
        }
        throw Object.assign(new Error("unexpected host call"), { code: "permission-denied" });
      },
    },
  });
  new vm.Script(code, { filename: "dist/main.js" }).runInContext(context, { timeout: 3000 });
  const main = vm.runInContext("runbaMain", context);
  const output = await main(request("Runba 文本 示例"));
  assert.equal(output.kind, "items");
  assert.equal(output.items.length, 3);
  assert.equal(output.items[0].title, "字符数");
  assert.equal(output.items[1].subtitle, "3");
  assert.equal(output.items[2].actions[0].kind, "copy-text");
  assert.equal(storage.get("last"), "Runba 文本 示例");
});
