// @author kongweiguang
// 内容组件 headless 交互测试：真实表格选择/激活、错误重试、树展开、Markdown 链接、图片失败重试与拖放事件。
import { expect, open, test } from "nsh/test";

test("Table 渲染、选择、激活、错误与重试", async () => {
  const app = await open("./content-app.tsx", { width: 760, height: 1100 });
  expect(app.shows("text:JSON 编辑器")).toBe(true);
  expect(app.shows("text:已启用")).toBe(true);
  await app.press("text:JSON 编辑器");
  await app.waitFor("text:tableSelected:r1");
  await app.waitFor("text:tableActivated:r1:JSON 编辑器");
  await app.keyboard.press("down");
  await app.waitFor("text:tableSelected:r2");

  await app.press("id:table-error-btn");
  await app.waitFor("text:tableError:表格读取失败");
  await app.waitFor("text:表格读取失败");
  expect(app.shows("text:JSON 编辑器")).toBe(false);
  await app.press("text:重试");
  await app.waitFor("text:tableRetries:1");
  await app.waitFor("text:tableError:none");
  await app.waitFor("text:JSON 编辑器");

  await app.press("id:table-clear-error");
  await app.waitFor("text:tableError:none");
});

test("HighlightText 暖橙高亮与错误树/Markdown/图片/拖放", async () => {
  const app = await open("./content-app.tsx", {
    width: 760,
    height: 1100,
    platform: "windows",
  });
  await app.failImages("https://example.com/*");
  expect(app.texts().join("")).toContain("Kerminal 控制面板");
  const span = app.spanStyle("text:K");
  expect(span.color.toLowerCase()).toContain("#e8a55c");

  await app.waitFor("text:result");
  await app.press("text:\"ok\": true");
  await app.waitFor("text:treeSelected:root/a");
  await app.press("text:result");
  await app.waitFor("text:treeExpanded:");
  expect(app.shows("text:\"ok\": true")).toBe(false);
  await app.press("text:result");
  await app.waitFor("text:treeExpanded:root");
  expect(app.shows("text:\"ok\": true")).toBe(true);

  await app.waitFor("text:Markdown 标题");
  await app.press("text:帮助链接");
  await app.waitFor("text:link:https://example.com/help");

  // 无能力授权的远程图片在 headless 中真实加载失败，显示错误态并可重试。
  await app.waitFor("text:无法加载的图片");
  await app.waitFor("text:imageErrors:1");
  expect(app.shows("text:图片加载失败")).toBe(true);
  await app.press("id:image-broken-retry");
  await app.waitFor("text:imageErrors:2");

  expect(app.shows("text:加载内容中")).toBe(true);
  await app.press("text:选择文件");
  await app.waitFor("text:dropAction:1");

  await app.dropFiles("id:dropzone", ["https://example.com/a"]);
  await app.waitFor("text:drop:u0:l1:f0");
});
