// @author kongweiguang
// 列表与网格的真实 headless 交互测试：不依赖 DOM，由 NSH 引擎驱动按键、按压与回收列表。
import { expect, open, test } from "nsh/test";
import { nextGridIndex, nextListIndex, readItemKey } from "@runba/ui";

test("列表键盘导航、激活、虚拟化与空数据恢复", async () => {
  const app = await open("./list-app.tsx", { width: 480, height: 420 });
  await app.waitFor("text:selected:id-1");

  // 虚拟列表初始只挂载视口附近行，第 200 项尚不存在。
  expect(app.texts().filter((text) => text.startsWith("Item ")).length).toBeLessThan(60);
  expect(app.shows("text:Item 200")).toBe(false);

  await app.keyboard.press("down");
  await app.waitFor("text:selected:id-2");
  await app.keyboard.press("end");
  await app.waitFor("text:selected:id-200");
  await app.waitFor("text:Item 200");
  await app.keyboard.press("home");
  await app.waitFor("text:selected:id-1");
  await app.keyboard.press("enter");
  await app.waitFor("text:activated:Item 1");

  // 按行按下选中并激活第二项。
  await app.press("id:row-id-2");
  await app.waitFor("text:selected:id-2");
  await app.waitFor("text:activated:Item 2");

  // 通过 ref 跳到最后一项，验证真实滚动与回收。
  await app.press("id:jump");
  await app.waitFor("text:Item 200");

  // 清空数据后显示空态；恢复数据自动选中首项。
  await app.press("id:clear");
  await app.waitFor("text:count:0");
  expect(app.shows("text:暂无内容")).toBe(true);
  expect(app.shows("text:selected:none")).toBe(true);
  await app.press("id:restore");
  await app.waitFor("text:count:4");
  await app.waitFor("text:selected:id-1");
});

test("网格二维导航保持列并在末行就近", async () => {
  const app = await open("./grid-app.tsx", { width: 420, height: 300 });
  await app.waitFor("text:selected:a");
  await app.keyboard.press("right");
  await app.waitFor("text:selected:b");
  await app.keyboard.press("right");
  await app.waitFor("text:selected:c");
  // 第三列再向右不跨行。
  await app.keyboard.press("right");
  expect(app.shows("text:selected:c")).toBe(true);
  const cellA = app.layout("id:cell-a");
  const cellB = app.layout("id:cell-b");
  const cellD = app.layout("id:cell-d");
  expect(cellA).not.toBeNull();
  expect(cellB).not.toBeNull();
  expect(cellD).not.toBeNull();
  expect(cellA!.x).toBeLessThan(cellB!.x);
  expect(cellA!.y).toBeLessThan(cellD!.y);

  // 从 (0,2) 下移到末行不足处，落到最后一个有效格 e。
  await app.keyboard.press("down");
  await app.waitFor("text:selected:e");
  await app.keyboard.press("left");
  await app.waitFor("text:selected:d");
  await app.keyboard.press("up");
  await app.waitFor("text:selected:a");
  await app.keyboard.press("end");
  await app.waitFor("text:selected:e");
  await app.keyboard.press("enter");
  await app.waitFor("text:activated:E");
  await app.press("id:cell-b");
  await app.waitFor("text:selected:b");
  await app.waitFor("text:activated:B");
});

test("选中项消失时清空选择且回车不误启动", async () => {
  const app = await open("./stale-app.tsx", { width: 420, height: 240 });
  await app.waitFor("text:selected:a");
  await app.keyboard.press("enter");
  await app.waitFor("text:activated:Alpha");
  await app.press("id:remove");
  await app.waitFor("text:selected:none");
  await app.keyboard.press("enter");
  expect(app.shows("text:activated:Alpha")).toBe(true);
  expect(app.shows("text:Beta")).toBe(true);
});

test("键盘与键值纯函数边界", () => {
  expect(nextListIndex(-1, 0, "down")).toBe(-1);
  expect(nextListIndex(-1, 3, "down")).toBe(0);
  expect(nextListIndex(-1, 3, "up")).toBe(2);
  expect(nextListIndex(2, 3, "down", false)).toBe(2);
  expect(nextListIndex(2, 3, "down", true)).toBe(0);
  expect(nextListIndex(1, 3, "home")).toBe(0);
  expect(nextListIndex(1, 3, "end")).toBe(2);

  expect(nextGridIndex(0, 5, 3, "right")).toBe(1);
  expect(nextGridIndex(2, 5, 3, "right")).toBe(2);
  expect(nextGridIndex(2, 5, 3, "down")).toBe(4);
  expect(nextGridIndex(4, 5, 3, "left")).toBe(3);
  expect(nextGridIndex(3, 5, 3, "up")).toBe(0);
  expect(nextGridIndex(-1, 5, 3, "down")).toBe(0);
  expect(nextGridIndex(-1, 5, 3, "up")).toBe(4);
  expect(nextGridIndex(4, 5, 3, "down")).toBe(4);

  expect(readItemKey({ id: "x" }, 0)).toBe("x");
  expect(readItemKey({ key: "k" }, 0)).toBe("k");
  expect(readItemKey("text", 2)).toBe("2");
  expect(readItemKey({ id: "bad" }, 1, () => {
    throw new Error("boom");
  })).toBe("1");
});
