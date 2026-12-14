// @author kongweiguang

//! 共享语义检查：资源句柄、图标、动作和包内路径。

import type {
  Action,
  Icon,
  PluginId,
  ResourceHandle,
} from "../generated/types.ts";
import { issue, type ValidationIssue } from "../issue.ts";
import {
  actionAllowed,
  actionKey,
  checkAbsolutePath,
  checkRelativePath,
  checkUrl,
  hasControl,
  isTrimmed,
  type ActionScope,
  type PathKind,
} from "../rules.ts";

export function push(
  issues: ValidationIssue[],
  code: ValidationIssue["code"],
  path: string,
  message: string,
): void {
  if (issues.length >= 128) return;
  issues.push(issue(code, path, message));
}

export function checkResourceHandle(
  handle: ResourceHandle,
  path: string,
  issues: ValidationIssue[],
): void {
  const name = handle.name;
  if (name.includes("/") || name.includes("\\") || name.includes(":")) {
    push(issues, "invalid-resource", `${path}.name`, "resource name must be a plain file name");
  }
  if (!isTrimmed(name) || name === "." || name === ".." || hasControl(name, false)) {
    push(issues, "invalid-resource", `${path}.name`, "resource name must be trimmed and printable");
  }
  if (handle.kind === "image" && !handle.mime.startsWith("image/")) {
    push(issues, "invalid-resource", `${path}.mime`, "image resources need an image/* MIME type");
  }
}

export function checkIcon(
  icon: Icon,
  path: string,
  issues: ValidationIssue[],
  allowAppIcon: boolean,
): void {
  switch (icon.kind) {
    case "builtin":
      return;
    case "resource":
      if (icon.handle.kind !== "image") {
        push(issues, "invalid-result", `${path}.handle`, "icon resource must be an image");
      }
      checkResourceHandle(icon.handle, `${path}.handle`, issues);
      return;
    case "app":
      if (!allowAppIcon) {
        push(issues, "invalid-result", path, "plugin results cannot reference host app icons");
      }
      return;
  }
}

export function checkAction(
  action: Action,
  path: string,
  issues: ValidationIssue[],
  scope: ActionScope,
  ownerPlugin?: PluginId,
): void {
  if (!actionAllowed(scope, action.kind)) {
    push(issues, "invalid-action", path, `action ${action.kind} is not allowed in this context`);
  }
  switch (action.kind) {
    case "open-url": {
      const reason = checkUrl(action.url, "action");
      if (reason) push(issues, "invalid-action", `${path}.url`, reason);
      return;
    }
    case "copy-text":
      if (hasControl(action.text, true)) {
        push(issues, "invalid-content", `${path}.text`, "copy text contains control characters");
      }
      return;
    case "launch-app":
      for (const [index, argument] of (action.arguments ?? []).entries()) {
        if (argument.length === 0 || hasControl(argument, false)) {
          push(
            issues,
            "invalid-action",
            `${path}.arguments[${index}]`,
            "launch argument must be non-empty printable text",
          );
        }
      }
      return;
    case "reveal-app":
      return;
    case "open-path":
    case "reveal-path": {
      const reason = checkAbsolutePath(action.path);
      if (reason) push(issues, "invalid-action", `${path}.path`, reason);
      return;
    }
    case "invoke-command":
      if (scope === "plugin" && ownerPlugin !== undefined && action.pluginId !== ownerPlugin) {
        push(
          issues,
          "invalid-action",
          `${path}.pluginId`,
          "plugin output can only invoke its own commands",
        );
      }
      return;
  }
}

export function checkActions(
  actions: readonly Action[],
  path: string,
  issues: ValidationIssue[],
  scope: ActionScope,
  ownerPlugin?: PluginId,
): void {
  const seen = new Set<string>();
  actions.forEach((action, index) => {
    const itemPath = `${path}[${index}]`;
    checkAction(action, itemPath, issues, scope, ownerPlugin);
    const key = actionKey(action);
    if (seen.has(key)) push(issues, "invalid-action", itemPath, "duplicate action target");
    seen.add(key);
  });
}

export function checkManifestPath(
  value: string,
  path: string,
  issues: ValidationIssue[],
  kind: PathKind,
): void {
  const reason = checkRelativePath(value, kind);
  if (reason) push(issues, "invalid-path", path, reason);
}
