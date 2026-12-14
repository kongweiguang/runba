// @author kongweiguang

//! 敏感值与输出构造：协议用 sensitive 标记约束宿主日志/历史/剪贴板行为，
//! SDK 额外提供显式包装，避免插件在调试打印或 JSON 序列化时意外泄露原值。

import type { Action as ContractAction, CommandId, HttpsUrl, Output, OutputItem, PluginId } from "./contracts.js";
import { RunbaError } from "./errors.js";

/** 显式敏感包装；toString/toJSON 只输出占位文本，读取原值必须调用 reveal()。 */
export class SensitiveValue<T> {
  private readonly inner: T;

  /** 包装敏感值；不在包装对象上暴露可枚举原文属性，降低日志误打印风险。 */
  constructor(value: T) {
    this.inner = value;
  }

  /** 显式取出原值；调用方负责只在受控通道或必要计算中使用。 */
  reveal(): T {
    return this.inner;
  }

  /** 防止模板字符串/日志意外打印敏感内容。 */
  toString(): string {
    return "[sensitive]";
  }

  /** 防止 JSON.stringify 把敏感原值带进诊断或存储。 */
  toJSON(): string {
    return "[sensitive]";
  }
}

/** 创建敏感值包装；用于密码、剪贴板正文、令牌等临时值。 */
export function sensitive<T>(value: T): SensitiveValue<T> {
  return new SensitiveValue(value);
}

/** 判断是否是敏感值包装。 */
export function isSensitiveValue(value: unknown): value is SensitiveValue<unknown> {
  return value instanceof SensitiveValue;
}

/** 仅在明确需要原值的位置解包；非包装值原样返回。 */
export function unwrapSensitive<T>(value: T | SensitiveValue<T>): T {
  return value instanceof SensitiveValue ? value.reveal() : value;
}

export interface TextOutputOptions {
  readonly sensitive?: boolean;
}

export interface CopyTextActionOptions {
  readonly sensitive?: boolean;
}

/** 构造 v1 文本输出；只有显式传入 sensitive=true 才写入标记。 */
export function textOutput(text: string, options: TextOutputOptions = {}): Output {
  if (typeof text !== "string") {
    throw new RunbaError("invalid-request", "文本输出需要字符串");
  }
  if (options.sensitive === true) {
    return { kind: "text", text, sensitive: true };
  }
  return { kind: "text", text };
}

/** 构造空输出。 */
export function noneOutput(): Output {
  return { kind: "none" };
}

/** 构造输出行：既接受完整 OutputItem，也接受 title + 其余字段的便捷写法。 */
export function outputItem(item: OutputItem): OutputItem;
export function outputItem(title: string, options?: Omit<OutputItem, "title">): OutputItem;
export function outputItem(
  itemOrTitle: OutputItem | string,
  options: Omit<OutputItem, "title"> = {},
): OutputItem {
  if (typeof itemOrTitle === "string") {
    return { ...options, title: itemOrTitle };
  }
  return { ...itemOrTitle };
}

/** 构造 items 输出；对每行做浅拷贝，避免调用方后续修改数组影响返回值。 */
export function itemsOutput(items: readonly OutputItem[]): Output {
  return { kind: "items", items: items.map((item) => ({ ...item })) };
}

/** 构造受控 copy-text 动作；敏感正文必须显式标记，宿主负责不写日志与普通历史。 */
export function copyTextAction(text: string, options: CopyTextActionOptions = {}): ContractAction {
  if (typeof text !== "string") {
    throw new RunbaError("invalid-request", "copy-text 动作需要字符串");
  }
  if (options.sensitive === true) {
    return { kind: "copy-text", text, sensitive: true };
  }
  return { kind: "copy-text", text };
}

/** 构造打开 HTTPS 链接动作；URL 语义仍由宿主逐次校验。 */
export function openUrlAction(url: string): ContractAction {
  return { kind: "open-url", url: url as HttpsUrl };
}

/** 构造调用插件命令动作；是否指向当前插件由宿主与契约校验。 */
export function invokeCommandAction(pluginId: string, commandId: string): ContractAction {
  return {
    kind: "invoke-command",
    pluginId: pluginId as PluginId,
    commandId: commandId as CommandId,
  };
}
