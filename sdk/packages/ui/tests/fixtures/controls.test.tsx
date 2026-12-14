// @author kongweiguang
// 控件 headless 交互测试：由真实 NSH 引擎输入、按键并断言回显，不触碰正式数据与系统剪贴板。
import { expect, open, test } from "nsh/test";

test("文本输入、清除、掩码显示切换与多行输入", async () => {
  const app = await open("./controls-app.tsx", { width: 820, height: 1100 });
  await app.waitFor("text:field:abc");
  expect(app.value("id:field-input")).toBe("abc");

  await app.type("id:field-input", "d");
  await app.waitFor("text:field:abcd");

  await app.press("id:field-input-clear");
  await app.waitFor("text:field:");

  await app.type("id:area-input", "!");
  expect(app.value("id:area-input")).toContain("第一行");

  const reveal = app.accessibility("id:secret-input-reveal");
  expect(reveal?.label).toBe("显示内容");
  await app.press("id:secret-input-reveal");
  const hidden = app.accessibility("id:secret-input-reveal");
  expect(hidden?.label).toBe("隐藏内容");
  expect(app.value("id:secret-input")).toBe("secret");
});

test("搜索框焦点内方向键导航，离开焦点后释放按键", async () => {
  const app = await open("./controls-app.tsx", { width: 820, height: 1100 });
  await app.waitFor("text:nav:none");
  await app.type("id:search-input", "k");
  await app.keyboard.press("down");
  await app.waitFor("text:nav:next");
  await app.keyboard.press("up");
  await app.waitFor("text:nav:previous");

  // 焦点移到另一个输入后，SearchBar 的临时绑定已清理，按下方向键不再更新 nav。
  await app.type("id:other-input", "x");
  await app.keyboard.press("down");
  expect(app.shows("text:nav:previous")).toBe(true);
  expect(app.value("id:search-input")).toBe("k");
});

test("分段选择、页签、下拉选择、复选框、开关与滑块", async () => {
  const app = await open("./controls-app.tsx", { width: 820, height: 1100 });
  await app.waitFor("text:segment:enc");
  await app.press("id:segment-dec");
  await app.waitFor("text:segment:dec");

  await app.press("id:tab-two");
  await app.waitFor("text:tab:two");

  await app.waitFor("text:select:a");
  await app.press("id:select");
  await app.waitFor("text:GBK");
  await app.press("text:GBK");
  await app.waitFor("text:select:b");

  await app.press("id:check");
  await app.waitFor("text:checked:true");
  await app.press("id:switch-switch");
  await app.waitFor("text:switched:true");

  expect(app.shows("text:16 位")).toBe(true);
  await app.press("id:set-slider");
  await app.waitFor("text:slider:40");
  await app.waitFor("text:40 位");
});

test("代码编辑器渲染文本与诊断包装", async () => {
  const app = await open("./controls-app.tsx", { width: 820, height: 1100 });
  await app.waitFor("text:JSON");
  expect(app.texts().join("\n")).toContain("\"a\": 1");
  expect(app.shows("id:code-editor")).toBe(true);
});

test("复制按钮成功/失败反馈与字段复制", async () => {
  const app = await open("./controls-app.tsx", { width: 820, height: 1100 });
  await app.waitFor("text:copied:none");
  await app.press("id:copy-ok");
  await app.waitFor("text:copied:good");
  await app.waitFor("text:已复制");

  await app.press("id:copy-bad");
  await app.waitFor("text:failure:failed");
  await app.waitFor("text:复制失败");
  expect(app.shows("text:copied:good")).toBe(true);

  await app.press("id:copy-field-copy");
  await app.waitFor("text:copied:copy-value");
});

test("Dialog 打开、关闭按钮与 Esc 关闭", async () => {
  const app = await open("./controls-app.tsx", { width: 820, height: 1100 });
  await app.waitFor("text:dialogClosed:0");
  expect(app.shows("text:对话框内容")).toBe(false);
  await app.press("id:open-dialog");
  await app.waitFor("text:对话框内容");
  await app.press("id:demo-dialog-close");
  await app.waitFor("text:dialogClosed:1");
  await app.waitFor("text:对话框内容", { state: "gone" });

  await app.press("id:open-dialog");
  await app.waitFor("text:对话框内容");
  await app.keyboard.press("escape");
  await app.waitFor("text:dialogClosed:2");
});

test("原生确认框 Cancel/Confirm 映射为布尔结果", async () => {
  const app = await open("./controls-app.tsx", { width: 820, height: 1100 });
  app.onDialog((dialog) => (dialog.title === "确认继续？" ? "确定" : null));
  await app.press("id:ask-confirm");
  await app.waitFor("text:confirm:true");
  app.onDialog(() => null);
  await app.press("id:ask-confirm");
  await app.waitFor("text:confirm:false");
});

test("Toast 操作、关闭与自动消失", async () => {
  const app = await open("./controls-app.tsx", { width: 820, height: 1100 });
  await app.press("id:show-toast");
  await app.waitFor("text:保存成功");
  await app.waitFor("text:已写入隔离草稿");
  await app.press("id:toast-runba-toast-1-close");
  await app.waitFor("text:保存成功", { state: "gone" });

  // 操作按钮触发后自动关闭。
  await app.press("id:show-toast");
  await app.waitFor("text:保存成功");
  await app.press("text:撤销");
  await app.waitFor("text:toastAction:yes");
  await app.waitFor("text:保存成功", { state: "gone" });

  await app.press("id:show-auto-toast");
  await app.waitFor("text:自动关闭");
  await app.wait(400);
  await app.waitFor("text:自动关闭", { state: "gone" });
});
