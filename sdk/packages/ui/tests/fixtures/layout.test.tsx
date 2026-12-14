// @author kongweiguang
// 布局与反馈 headless 交互测试。
import { expect, open, test } from "nsh/test";

test("Page 标题/返回/头部操作/页脚与主题令牌", async () => {
  const app = await open("./layout-app.tsx", { width: 760, height: 1200 });
  await app.waitFor("text:布局演示");
  expect(app.shows("text:页面外壳、表单与反馈")).toBe(true);
  expect(app.shows("text:底部操作区")).toBe(true);
  expect(app.shows("text:theme:#fafafbff")).toBe(true);

  expect(app.shows("text:back:0")).toBe(true);
  await app.press("text:←");
  await app.waitFor("text:back:1");
  await app.press("id:header-action");
  await app.waitFor("text:header:1");

  await app.press("id:busy-btn");
  await app.waitFor("text:状态:忙碌");
  expect(app.shows("text:处理中…")).toBe(true);
  await app.setColorScheme("dark");
  await app.waitFor("text:theme:#1b1c20ff");
});

test("Form 提交/重置/错误提示与 Detail 复制", async () => {
  const app = await open("./layout-app.tsx", { width: 760, height: 1200 });
  await app.waitFor("text:submits:0 resets:0");
  await app.press("text:保存");
  await app.waitFor("text:submits:1 resets:0");
  await app.press("text:重置");
  await app.waitFor("text:submits:1 resets:1");

  await app.press("id:form-error-btn");
  await app.waitFor("text:字段不合法");
  await app.press("id:form-clear-btn");
  await app.waitFor("text:字段不合法", { state: "gone" });

  await app.press("id:detail-id-copy");
  await app.waitFor("text:copied:runba.demo");
  expect(app.shows("text:没有可显示的详情")).toBe(true);
  expect(app.shows("text:选择条目查看")).toBe(true);
});

test("ActionPanel 操作、禁用/忙碌状态与 Empty/Error/Loading 回调", async () => {
  const app = await open("./layout-app.tsx", { width: 760, height: 1200 });
  await app.press("id:action-primary");
  await app.waitFor("text:action:primary");
  await app.press("id:action-danger");
  await app.waitFor("text:action:danger");
  expect(app.enabled("id:action-busy")).toBe(false);
  expect(app.enabled("id:action-disabled")).toBe(false);

  await app.press("text:生成");
  await app.press("text:了解");
  await app.waitFor("text:empty:1 secondary:1");

  await app.press("text:再试一次");
  await app.press("text:重新加载");
  await app.waitFor("text:retries:1 secondary:1");
  expect(app.shows("text:E_PARSE")).toBe(true);
  expect(app.shows("text:第 2 行：缺少右括号")).toBe(true);
  expect(app.shows("text:处理中…")).toBe(true);
});
