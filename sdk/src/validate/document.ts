// @author kongweiguang

//! 结构校验 + 语义校验的统一入口；避免每个文档重复拼装错误。

import { failure, type ValidationIssue, type ValidationResult } from "../issue.ts";
import { validateShape } from "../schema-validate.ts";

export function validateDocument<T>(
  schema: string,
  input: unknown,
  check: (value: T, issues: ValidationIssue[]) => void,
): ValidationResult<T> {
  const shapeIssues = validateShape(schema, input);
  if (shapeIssues.length > 0) return failure<T>(shapeIssues);
  const issues: ValidationIssue[] = [];
  const value = input as T;
  check(value, issues);
  return issues.length > 0 ? failure<T>(issues) : { ok: true, value };
}
