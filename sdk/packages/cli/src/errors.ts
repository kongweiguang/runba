// @author kongweiguang

//! CLI 统一错误类型：保留稳定错误码、退出码与可附加明细，供文本和 JSON 输出复用。
//! 错误消息只描述原因和恢复方向，不包含用户真实目录内容或敏感参数。

export interface CliErrorOptions {
  readonly exitCode?: number;
  readonly details?: readonly string[];
}

export class CliError extends Error {
  readonly code: string;
  readonly exitCode: number;
  readonly details: readonly string[];

  /** 构造带稳定错误码的 CLI 错误，便于测试和调用方按 code 分支而不是解析文本。 */
  constructor(code: string, message: string, options: CliErrorOptions = {}) {
    super(message);
    this.name = "CliError";
    this.code = code;
    this.exitCode = options.exitCode ?? 1;
    this.details = options.details ?? [];
  }

  /** 输出可序列化的错误信封，保证 --json 模式失败时仍保持稳定字段。 */
  toJSON(): {
    ok: false;
    error: { code: string; message: string; details: readonly string[] };
  } {
    return {
      ok: false,
      error: {
        code: this.code,
        message: this.message,
        details: this.details,
      },
    };
  }
}

/** 将未知异常归一为 CliError，避免 Node 内部错误直接泄漏为无分类堆栈。 */
export function toCliError(error: unknown, fallbackCode = "internal"): CliError {
  if (error instanceof CliError) return error;
  if (error instanceof Error) {
    return new CliError(fallbackCode, error.message);
  }
  return new CliError(fallbackCode, String(error));
}

/** 判断值是否为带退出码的 CLI 错误，供入口统一决定退出状态。 */
export function isCliError(error: unknown): error is CliError {
  return error instanceof CliError;
}
