// @author kongweiguang

//! 上下文与资源句柄：kind 决定 payload，图片/文件不能互换。

import type { Context } from "../generated/types.ts";
import type { ValidationIssue } from "../issue.ts";
import {
  checkUrl,
  hasControl,
  isColorLiteral,
  isNumberLiteral,
  isValidContextDate,
} from "../rules.ts";
import { checkResourceHandle, push } from "./common.ts";
import { validateDocument } from "./document.ts";

export function checkContext(context: Context, path: string, issues: ValidationIssue[]): void {
  switch (context.kind) {
    case "empty":
      return;
    case "json":
      if (!isValidJson(context.text)) {
        push(issues, "invalid-context", `${path}.text`, "json context text is not valid JSON");
      }
      return;
    case "number":
      if (!isNumberLiteral(context.text)) {
        push(issues, "invalid-context", `${path}.text`, "number context must be a plain decimal literal");
      }
      return;
    case "date":
      if (!isValidContextDate(context.text)) {
        push(issues, "invalid-context", `${path}.text`, "date context must be an ISO date or UTC date-time");
      }
      return;
    case "expression":
      if (hasControl(context.text, false)) {
        push(issues, "invalid-context", `${path}.text`, "expression context must be single-line printable text");
      }
      return;
    case "color":
      if (!isColorLiteral(context.text)) {
        push(issues, "invalid-context", `${path}.text`, "color context must be #rrggbb or #rrggbbaa");
      }
      return;
    case "text":
      return;
    case "url": {
      const reason = checkUrl(context.url, "context");
      if (reason) push(issues, "invalid-url", `${path}.url`, reason);
      return;
    }
    case "image":
      if (context.handle.kind !== "image") {
        push(issues, "invalid-context", `${path}.handle.kind`, "image context requires an image resource");
      }
      checkResourceHandle(context.handle, `${path}.handle`, issues);
      return;
    case "file":
      if (context.handle.kind !== "file") {
        push(issues, "invalid-context", `${path}.handle.kind`, "file context requires a file resource");
      }
      checkResourceHandle(context.handle, `${path}.handle`, issues);
      return;
    case "files": {
      if (context.handles.length === 0) {
        push(issues, "invalid-context", `${path}.handles`, "files context needs at least one handle");
      }
      const ids = new Set<string>();
      context.handles.forEach((handle, index) => {
        const handlePath = `${path}.handles[${index}]`;
        if (ids.has(handle.id)) {
          push(issues, "invalid-resource", `${handlePath}.id`, "duplicate resource handle");
        }
        ids.add(handle.id);
        if (handle.kind !== "file") {
          push(issues, "invalid-context", `${handlePath}.kind`, "files context only accepts file resources");
        }
        checkResourceHandle(handle, handlePath, issues);
      });
      return;
    }
  }
}

function isValidJson(text: string): boolean {
  try {
    JSON.parse(text);
    return true;
  } catch {
    return false;
  }
}

export function validateContext(input: unknown) {
  return validateDocument<Context>("Context", input, (context, issues) => {
    checkContext(context, "$", issues);
  });
}
