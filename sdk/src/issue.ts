// @author kongweiguang

//! 校验结果与稳定错误码。错误码是协议的一部分，新增只能追加。

export type IssueCode =
  | "invalid-json"
  | "invalid-type"
  | "missing-field"
  | "unknown-field"
  | "invalid-enum"
  | "invalid-const"
  | "invalid-range"
  | "invalid-format"
  | "duplicate-value"
  | "invalid-schema"
  | "invalid-id"
  | "duplicate-id"
  | "invalid-version"
  | "invalid-order"
  | "invalid-path"
  | "invalid-permission"
  | "dangerous-permission"
  | "invalid-url"
  | "invalid-combination"
  | "invalid-context"
  | "invalid-action"
  | "invalid-resource"
  | "invalid-correlation"
  | "unknown-method"
  | "permission-denied"
  | "invalid-argument"
  | "invalid-result"
  | "invalid-content";

export interface ValidationIssue {
  readonly code: IssueCode;
  readonly path: string;
  readonly message: string;
}

export type ValidationResult<T> =
  | { readonly ok: true; readonly value: T }
  | { readonly ok: false; readonly issues: readonly ValidationIssue[] };

export function failure<T>(issues: readonly ValidationIssue[]): ValidationResult<T> {
  return { ok: false, issues };
}

export function issue(code: IssueCode, path: string, message: string): ValidationIssue {
  return { code, path, message };
}
