// @author kongweiguang
// 最小 script 插件模板：只使用 @runba/sdk 与受控宿主方法，构建结果内联为自包含全局脚本。

import { defineCommand, textOutput } from "@runba/sdk";

/**
 * 统计输入字符数并把最近一次输入保存在插件隔离存储。
 * 设计原因：只申请 storage 安装时机权限，不接触剪贴板、文件、网络或敏感值。
 */
defineCommand({
  id: "count",
  accepts: ["text"],
  permissions: ["storage"],
  async run(ctx) {
    const text = ctx.text() ?? "";
    const previous = await ctx.host.storage.get("last");
    await ctx.host.storage.set("last", text);
    const count = Array.from(text).length;
    const lastHint = typeof previous === "string" && previous.length > 0 ? previous : "无";
    return textOutput(`字符数：${count}；上次：${lastHint}`);
  },
});
