// @author kongweiguang
// 示例：命令级权限收窄到 storage，返回 items 列表与复制动作；clipboard.write 未在命令级申请。

import { copyTextAction, defineCommand, itemsOutput } from "@runba/sdk";

/**
 * 返回字符数、词数和上次输入三项结果；用命令级 permissions 展示只继承 storage 权限。
 * 设计原因：剪贴板写入只放在结果动作里交给宿主执行，插件代码本身不调用剪贴板接口。
 */
defineCommand({
  id: "summarize",
  accepts: ["text"],
  permissions: ["storage", "clipboard.write"],
  commandPermissions: ["storage"],
  async run(ctx) {
    const text = ctx.text() ?? "";
    const previous = await ctx.host.storage.get("last");
    await ctx.host.storage.set("last", text);
    const trimmed = text.trim();
    const words = trimmed === "" ? 0 : trimmed.split(/\s+/u).length;
    return itemsOutput([
      { title: "字符数", subtitle: String(Array.from(text).length) },
      { title: "词数", subtitle: String(words) },
      {
        title: "上次输入",
        subtitle: typeof previous === "string" && previous !== "" ? previous : "无",
        actions: [copyTextAction(trimmed === "" ? "无" : trimmed)],
      },
    ]);
  },
});
