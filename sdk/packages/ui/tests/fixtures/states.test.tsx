// @author kongweiguang
// List 错误/加载/空态/重试的 headless 测试。
import { expect, open, test } from "nsh/test";

test("列表结构化错误重试、加载态与空态恢复", async () => {
  const app = await open("./states-app.tsx", { width: 520, height: 360 });
  expect(app.shows("text:Alpha")).toBe(true);

  await app.press("id:set-error");
  await app.waitFor("text:列表读取失败");
  await app.waitFor("text:E_LIST");
  await app.waitFor("text:隔离测试错误");
  expect(app.shows("text:Alpha")).toBe(false);

  await app.press("text:重试读取");
  await app.waitFor("text:retries:1");
  await app.waitFor("text:Alpha");

  await app.press("id:set-loading");
  await app.waitFor("text:列表加载中");
  expect(app.shows("text:Alpha")).toBe(false);

  await app.press("id:set-empty");
  await app.waitFor("text:列表为空");
  await app.waitFor("text:可恢复示例数据");
  await app.press("text:恢复");
  await app.waitFor("text:emptyActions:1");
  await app.waitFor("text:Alpha");

  await app.press("id:set-rows");
  await app.press("text:Beta");
  await app.waitFor("text:selected:b");
});
