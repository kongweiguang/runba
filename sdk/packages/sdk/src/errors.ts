// @author kongweiguang

//! 稳定错误模型：复用 v1 ErrorCode，统一清洗消息，并把宿主/工作进程的异常
//! 归一为可安全写入响应与回执的 ErrorBody。

import { ERROR_CODE_VALUES } from "./contracts.js";
import type { CancelReason, ErrorBody, ErrorCode, HostMethod } from "./contracts.js";

export interface RunbaErrorOptions {
  readonly retryable?: boolean;
  readonly cause?: unknown;
}

export interface RunbaHostErrorOptions extends RunbaErrorOptions {
  readonly method?: HostMethod | string;
}

export interface RunbaCancelledErrorOptions extends RunbaErrorOptions {}

/** 判断字符串是否是契约冻结的 ErrorCode；未知错误码不能进入 HostCallResult。 */
export function isErrorCode(value: unknown): value is ErrorCode {
  return typeof value === "string" && (ERROR_CODE_VALUES as readonly string[]).includes(value);
}

/** 把任意消息清洗为单行、去控制字符、1–512 字符的契约合法文本。 */
export function sanitizeErrorMessage(value: unknown, fallback = "Runba 操作失败"): string {
  const source =
    typeof value === "string"
      ? value
      : value === undefined || value === null
        ? ""
        : String(value);
  let out = "";
  let pendingSpace = false;
  for (const character of source) {
    const code = character.codePointAt(0) ?? 0;
    const whitespace =
      character === " " ||
      character === "\n" ||
      character === "\t" ||
      character === "\r" ||
      character === "\v" ||
      character === "\f";
    const control = (code <= 0x1f || (code >= 0x7f && code <= 0x9f)) && !whitespace ? true : false;
    if (whitespace) {
      if (out.length > 0) pendingSpace = true;
      continue;
    }
    if (control) continue;
    if (pendingSpace) {
      out += " ";
      pendingSpace = false;
    }
    out += character;
  }
  if (out.length === 0) {
    return sanitizeErrorMessage(fallback, "Runba 操作失败");
  }
  let truncated = "";
  let count = 0;
  for (const character of out) {
    if (count >= 512) break;
    truncated += character;
    count += 1;
  }
  return truncated;
}

/** SDK 统一异常基类；保留稳定 code/retryable 供 P12/P13 映射到响应或回执。 */
export class RunbaError extends Error {
  readonly code: ErrorCode;
  readonly retryable?: boolean;
  readonly cause?: unknown;

  /** 统一清洗消息并保留稳定 code；构造后不允许外部改写错误码或重试语义。 */
  constructor(code: ErrorCode, message: unknown, options: RunbaErrorOptions = {}) {
    const safe = sanitizeErrorMessage(message, code);
    super(safe);
    Object.setPrototypeOf(this, new.target.prototype);
    this.name = "RunbaError";
    this.code = code;
    if (options.retryable !== undefined) {
      this.retryable = options.retryable;
    }
    if (options.cause !== undefined) {
      this.cause = options.cause;
    }
  }

  /** 转为协议 ErrorBody，仅暴露稳定字段，避免把堆栈或内部对象带入回执。 */
  toErrorBody(): ErrorBody {
    const body: { code: ErrorCode; message: string; retryable?: boolean } = {
      code: this.code,
      message: sanitizeErrorMessage(this.message, this.code),
    };
    if (this.retryable !== undefined) {
      body.retryable = this.retryable;
    }
    return body;
  }
}

/** 宿主通道异常：保留方法名以便定位，但不记录参数或敏感正文。 */
export class RunbaHostError extends RunbaError {
  readonly method?: HostMethod | string;

  /** 宿主通道错误：记录方法名用于定位，但不携带调用参数或敏感正文。 */
  constructor(code: ErrorCode, message: unknown, options: RunbaHostErrorOptions = {}) {
    super(code, message, options);
    this.name = "RunbaHostError";
    if (options.method !== undefined) {
      this.method = options.method;
    }
  }
}

/** 本地取消异常：保留取消原因；v1 无 cancelled 错误码，因此按原因映射稳定码。 */
export class RunbaCancelledError extends RunbaError {
  readonly reason: CancelReason;

  /** 取消错误保留原因；v1 无 cancelled 码，因此按 timeout/unavailable 投影为稳定 ErrorCode。 */
  constructor(reason: CancelReason = "user", options: RunbaCancelledErrorOptions = {}) {
    super(reason === "timeout" ? "timeout" : "unavailable", `请求已取消（${reason}）`, options);
    this.name = "RunbaCancelledError";
    this.reason = reason;
  }
}

/** 识别 SDK 自身异常；也接受跨模块/工作进程同形状对象，避免重复包装丢失 code。 */
export function isRunbaError(value: unknown): value is RunbaError {
  if (value instanceof RunbaError) return true;
  if (!(value instanceof Error) && (typeof value !== "object" || value === null)) return false;
  const record = value as { name?: unknown; code?: unknown; message?: unknown };
  return (
    (record.name === "RunbaError" ||
      record.name === "RunbaHostError" ||
      record.name === "RunbaCancelledError") &&
    isErrorCode(record.code) &&
    typeof record.message === "string"
  );
}

/** 识别宿主通道异常；用于脚本工作进程返回的 Error 或 NSH 桥接异常。 */
export function isRunbaHostError(value: unknown): value is RunbaHostError {
  if (value instanceof RunbaHostError) return true;
  if (!(value instanceof Error) && (typeof value !== "object" || value === null)) return false;
  const record = value as { name?: unknown; code?: unknown; message?: unknown };
  return record.name === "RunbaHostError" && isErrorCode(record.code) && typeof record.message === "string";
}

/** 把任意抛出值归一为 RunbaError；保留合法 code/retryable，未知值落到 fallbackCode。 */
export function toRunbaError(value: unknown, fallbackCode: ErrorCode = "internal"): RunbaError {
  if (value instanceof RunbaError) {
    return value;
  }
  const raw = value as
    | {
        name?: unknown;
        code?: unknown;
        message?: unknown;
        retryable?: unknown;
        method?: unknown;
      }
    | null
    | undefined;
  const hasObject = typeof value === "object" && value !== null;
  const code = hasObject && isErrorCode(raw?.code) ? raw.code : fallbackCode;
  const message =
    hasObject && typeof raw?.message === "string"
      ? raw.message
      : typeof value === "string"
        ? value
        : value instanceof Error
          ? value.message
          : `操作失败（${code}）`;
  const retryable =
    hasObject && typeof raw?.retryable === "boolean"
      ? raw.retryable
      : code === "timeout" || code === "unavailable"
        ? true
        : undefined;
  const options: RunbaErrorOptions = {
    cause: value,
    ...(retryable !== undefined ? { retryable } : {}),
  };
  if (hasObject && raw?.name === "RunbaHostError") {
    const method = typeof raw.method === "string" ? raw.method : undefined;
    return new RunbaHostError(code, message, {
      ...options,
      ...(method !== undefined ? { method } : {}),
    });
  }
  return new RunbaError(code, message, options);
}

/** 生成可安全放进 v1 Response/HostCallResult 的 ErrorBody。 */
export function toErrorBody(error: unknown, fallbackCode: ErrorCode = "internal"): ErrorBody {
  return toRunbaError(error, fallbackCode).toErrorBody();
}
