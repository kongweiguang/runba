// @author kongweiguang

//! 请求、响应、取消与请求关联。

import type {
  Cancel,
  Request,
  Response,
} from "../generated/types.ts";
import type { ValidationIssue } from "../issue.ts";
import { hasControl } from "../rules.ts";
import { checkContext } from "./context.ts";
import { validateDocument } from "./document.ts";
import { checkOutput } from "./result.ts";
import { push } from "./common.ts";

export function checkRequest(request: Request, path: string, issues: ValidationIssue[]): void {
  checkContext(request.context, `${path}.context`, issues);
}

export function checkResponse(response: Response, path: string, issues: ValidationIssue[]): void {
  switch (response.status) {
    case "ok":
      checkOutput(response.output, `${path}.output`, issues);
      return;
    case "error":
      checkErrorBody(response.error, `${path}.error`, issues);
      return;
    case "cancelled":
      return;
  }
}

export function checkErrorBody(
  error: { message: string },
  path: string,
  issues: ValidationIssue[],
): void {
  if (error.message.trim() !== error.message || hasControl(error.message, true)) {
    push(
      issues,
      "invalid-content",
      `${path}.message`,
      "error message must be trimmed text without control characters",
    );
  }
}

export function validateRequest(input: unknown) {
  return validateDocument<Request>("Request", input, (request, issues) => {
    checkRequest(request, "$", issues);
  });
}

export function validateResponse(input: unknown) {
  return validateDocument<Response>("Response", input, (response, issues) => {
    checkResponse(response, "$", issues);
  });
}

export function validateCancel(input: unknown) {
  return validateDocument<Cancel>("Cancel", input, () => {
    // Cancel 的结构与枚举由 schema 覆盖，关联由 validateCancelExchange 检查。
  });
}

export function validateExchange(request: Request, response: Response) {
  const issues: ValidationIssue[] = [];
  checkRequest(request, "request", issues);
  checkResponse(response, "response", issues);
  if (request.requestId !== response.requestId) {
    push(issues, "invalid-correlation", "response.requestId", "response requestId does not match the request");
  }
  if (request.instanceId !== response.instanceId) {
    push(issues, "invalid-correlation", "response.instanceId", "response instanceId does not match the request");
  }
  if (request.generation !== response.generation) {
    push(issues, "invalid-correlation", "response.generation", "response generation does not match the request");
  }
  if (response.status === "ok") {
    checkOutput(response.output, "response.output", issues, {
      pluginId: request.pluginId,
      commandId: request.commandId,
    });
  }
  return issues.length > 0
    ? { ok: false as const, issues }
    : { ok: true as const, value: response };
}

export function validateCancelExchange(request: Request, cancel: Cancel) {
  const issues: ValidationIssue[] = [];
  checkRequest(request, "request", issues);
  if (request.requestId !== cancel.requestId) {
    push(issues, "invalid-correlation", "cancel.requestId", "cancel requestId does not match the request");
  }
  if (request.instanceId !== cancel.instanceId) {
    push(issues, "invalid-correlation", "cancel.instanceId", "cancel instanceId does not match the request");
  }
  if (request.generation !== cancel.generation) {
    push(issues, "invalid-correlation", "cancel.generation", "cancel generation does not match the request");
  }
  return issues.length > 0
    ? { ok: false as const, issues }
    : { ok: true as const, value: cancel };
}
