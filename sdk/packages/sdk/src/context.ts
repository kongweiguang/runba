// @author kongweiguang

//! 上下文读取与校验：v1 Context 是封闭判别联合，这里集中提供窄化与
//! 安全取值，避免插件对未知字段做裸断言或把 URL 当作普通文本。

import type { Context, ContextKind, ResourceHandle } from "./contracts.js";
import { RunbaError } from "./errors.js";
import { cloneJson, deepFreeze } from "./utils.js";

/** 运行时窄化上下文分支。 */
export function isContextKind<K extends ContextKind>(
  context: Context,
  kind: K,
): context is Extract<Context, { kind: K }> {
  return context.kind === kind;
}

/** 必要时要求指定上下文种类，失败返回稳定 invalid-context。 */
export function requireContext<K extends ContextKind>(
  context: Context,
  kind: K,
): Extract<Context, { kind: K }> {
  if (context.kind !== kind) {
    throw new RunbaError("invalid-context", `需要 ${kind} 上下文，实际为 ${context.kind}`);
  }
  return context as Extract<Context, { kind: K }>;
}

/** 返回文本类上下文的原始字符串；媒体/句柄上下文返回 undefined。 */
export function getContextText(context: Context): string | undefined {
  switch (context.kind) {
    case "text":
    case "json":
    case "number":
    case "date":
    case "expression":
    case "color":
      return context.text;
    case "url":
      return context.url;
    default:
      return undefined;
  }
}

/** 解析 json 上下文；非法 JSON 归为 invalid-context 而不是泄漏原始异常。 */
export function parseJsonContext<T = unknown>(context: Context): T {
  const json = requireContext(context, "json");
  try {
    return JSON.parse(json.text) as T;
  } catch {
    throw new RunbaError("invalid-context", "JSON 上下文无法解析");
  }
}

/** 判断命令 accepts 是否接受当前上下文种类。 */
export function contextAccepts(
  accepts: readonly ContextKind[],
  context: Context | ContextKind,
): boolean {
  const kind = typeof context === "string" ? context : context.kind;
  return accepts.includes(kind);
}

/** 在定义命令时显式校验 accepts；不匹配返回稳定 unsupported-context。 */
export function assertContextAccepted(
  accepts: readonly ContextKind[],
  context: Context | ContextKind,
): void {
  if (!contextAccepts(accepts, context)) {
    const kind = typeof context === "string" ? context : context.kind;
    throw new RunbaError("unsupported-context", `命令不接受 ${kind} 上下文`);
  }
}

/** 冻结的上下文读取器：SDK 与 CommandContext 共用，避免暴露可变引用。 */
export class ContextReader {
  readonly raw: Context;

  /** 复制并冻结上下文，防止插件把后续请求/外部修改混入当前命令视图。 */
  constructor(context: Context) {
    this.raw = deepFreeze(cloneJson(context));
  }

  get kind(): ContextKind {
    return this.raw.kind;
  }

  /** 文本类上下文原文；句柄上下文无文本。 */
  text(): string | undefined {
    return getContextText(this.raw);
  }

  /** 要求 json 上下文并解析，调用方负责泛型目标形状。 */
  json<T = unknown>(): T {
    return parseJsonContext<T>(this.raw);
  }

  /** 窄化到指定上下文分支。 */
  require<K extends ContextKind>(kind: K): Extract<Context, { kind: K }> {
    return requireContext(this.raw, kind);
  }

  accepts(kinds: readonly ContextKind[]): boolean {
    return contextAccepts(kinds, this.raw);
  }

  assertAccepts(kinds: readonly ContextKind[]): void {
    assertContextAccepted(kinds, this.raw);
  }

  /** 读取 image/file 上下文中的单句柄。 */
  handle(): ResourceHandle {
    if (this.raw.kind === "image" || this.raw.kind === "file") {
      return this.raw.handle;
    }
    throw new RunbaError("invalid-context", `当前是 ${this.raw.kind} 上下文，没有单个资源句柄`);
  }

  /** 读取 files 上下文中的文件句柄列表。 */
  handles(): ResourceHandle[] {
    if (this.raw.kind === "files") {
      return this.raw.handles;
    }
    throw new RunbaError("invalid-context", `当前是 ${this.raw.kind} 上下文，不是文件集合`);
  }
}

/** 创建冻结上下文读取器。 */
export function createContextReader(context: Context): ContextReader {
  return new ContextReader(context);
}
