// @author kongweiguang

//! 结果条目、搜索结果集合与命令输出。

import type {
  CommandId,
  Output,
  OutputItem,
  PluginId,
  ResultItem,
  ResultSet,
} from "../generated/types.ts";
import type { ValidationIssue } from "../issue.ts";
import {
  actionKey,
  charLength,
  formatStableKey,
  hasControl,
  isTrimmed,
} from "../rules.ts";
import { validateDocument } from "./document.ts";
import { checkActions, checkIcon, push } from "./common.ts";

export interface Owner {
  readonly pluginId: PluginId;
  readonly commandId: CommandId;
}

export function checkResultItem(
  item: ResultItem,
  path: string,
  issues: ValidationIssue[],
  owner?: Owner,
): void {
  if (!isTrimmed(item.title) || hasControl(item.title, false)) {
    push(issues, "invalid-content", `${path}.title`, "title must be trimmed single-line text");
  }
  if (item.subtitle !== undefined && (!isTrimmed(item.subtitle) || hasControl(item.subtitle, false))) {
    push(issues, "invalid-content", `${path}.subtitle`, "subtitle must be trimmed single-line text");
  }

  const id = item.id;
  switch (item.kind) {
    case "application":
      if (item.source !== "app-index") {
        push(issues, "invalid-combination", `${path}.source`, "application items must come from app-index");
      }
      if (item.applicationSource === undefined) {
        push(issues, "missing-field", `${path}.applicationSource`, "application items must declare applicationSource");
      }
      if (item.plugin !== undefined) {
        push(issues, "invalid-combination", `${path}.plugin`, "application items cannot reference a plugin command");
      }
      if (!id.startsWith("app:")) {
        push(issues, "invalid-id", `${path}.id`, "application item id must start with app:");
      }
      break;
    case "command":
      if (item.source !== "plugin") {
        push(issues, "invalid-combination", `${path}.source`, "command items must come from a plugin");
      }
      if (item.applicationSource !== undefined) {
        push(issues, "invalid-combination", `${path}.applicationSource`, "command items cannot declare applicationSource");
      }
      if (item.plugin === undefined) {
        push(issues, "missing-field", `${path}.plugin`, "command items must declare their plugin reference");
      } else {
        const expected = `plugin:${formatStableKey(item.plugin.pluginId, item.plugin.commandId)}`;
        if (id !== expected) {
          push(issues, "invalid-id", `${path}.id`, "command item id must equal plugin:<pluginId>:<commandId>");
        }
        if (
          owner !== undefined &&
          (item.plugin.pluginId !== owner.pluginId || item.plugin.commandId !== owner.commandId)
        ) {
          push(
            issues,
            "invalid-result",
            `${path}.plugin`,
            "plugin output references a different plugin command",
          );
        }
      }
      break;
    case "custom": {
      if (item.source !== "builtin" && item.source !== "user") {
        push(issues, "invalid-combination", `${path}.source`, "custom items must come from builtin or user sources");
      }
      if (item.plugin !== undefined || item.applicationSource !== undefined) {
        push(issues, "invalid-combination", path, "custom items cannot reference plugins or application sources");
      }
      const prefixOk =
        (item.source === "builtin" && id.startsWith("builtin:")) ||
        (item.source === "user" && id.startsWith("user:"));
      if (!prefixOk) {
        push(issues, "invalid-id", `${path}.id`, "custom item id prefix must match its source");
      }
      break;
    }
  }

  const pluginScope = item.source === "plugin";
  if (item.icon !== undefined) {
    checkIcon(item.icon, `${path}.icon`, issues, !pluginScope);
  }
  checkMatch(item, path, issues);

  const scope = pluginScope ? "plugin" : "host";
  checkActions([item.primaryAction], `${path}.primaryAction`, issues, scope, owner?.pluginId);
  if (item.actions !== undefined) {
    checkActions(item.actions, `${path}.actions`, issues, scope, owner?.pluginId);
    const primary = actionKey(item.primaryAction);
    if (item.actions.some((action) => actionKey(action) === primary)) {
      push(issues, "invalid-action", `${path}.actions`, "secondary actions must not repeat the primary action");
    }
  }
}

function checkMatch(item: ResultItem, path: string, issues: ValidationIssue[]): void {
  const resultMatch = item.match;
  if (resultMatch === undefined) return;
  const matchPath = `${path}.match`;
  let fieldLength: number | undefined;
  if (resultMatch.field === "title") {
    fieldLength = charLength(item.title);
  } else if (resultMatch.field === "subtitle") {
    if (item.subtitle === undefined) {
      push(issues, "invalid-result", `${matchPath}.field`, "match field subtitle requires a subtitle");
    } else {
      fieldLength = charLength(item.subtitle);
    }
  }

  const sorted = [...resultMatch.ranges].sort((left, right) => left.start - right.start || left.end - right.end);
  const sameOrder = sorted.every((range, index) => range.start === resultMatch.ranges[index]?.start && range.end === resultMatch.ranges[index]?.end);
  if (!sameOrder) {
    push(issues, "invalid-order", `${matchPath}.ranges`, "match ranges must be sorted by start offset");
  }
  let previousEnd = 0;
  resultMatch.ranges.forEach((range, index) => {
    const rangePath = `${matchPath}.ranges[${index}]`;
    if (range.end <= range.start) {
      push(issues, "invalid-range", rangePath, "match range end must be greater than start");
    }
    if (range.start < previousEnd) {
      push(issues, "invalid-order", rangePath, "match ranges must not overlap");
    }
    if (fieldLength !== undefined && range.end > fieldLength) {
      push(issues, "invalid-result", rangePath, "match range exceeds the matched text length");
    }
    previousEnd = range.end;
  });
}

export function checkResultItems(
  items: readonly ResultItem[],
  path: string,
  issues: ValidationIssue[],
  owner: Owner | undefined,
): void {
  const ids = new Set<string>();
  items.forEach((item, index) => {
    const itemPath = `${path}[${index}]`;
    if (ids.has(item.id)) {
      push(issues, "duplicate-id", `${itemPath}.id`, "duplicate result item id");
    }
    ids.add(item.id);
    checkResultItem(item, itemPath, issues, owner);
  });
}

function checkOutputItem(
  item: OutputItem,
  path: string,
  issues: ValidationIssue[],
  owner?: Owner,
): void {
  if (!isTrimmed(item.title) || hasControl(item.title, false)) {
    push(issues, "invalid-content", `${path}.title`, "title must be trimmed single-line text");
  }
  if (item.subtitle !== undefined && (!isTrimmed(item.subtitle) || hasControl(item.subtitle, false))) {
    push(issues, "invalid-content", `${path}.subtitle`, "subtitle must be trimmed single-line text");
  }
  if (item.icon !== undefined) {
    checkIcon(item.icon, `${path}.icon`, issues, false);
  }
  if (item.actions !== undefined) {
    checkActions(item.actions, `${path}.actions`, issues, "plugin", owner?.pluginId);
  }
}

function checkOutputItems(
  items: readonly OutputItem[],
  path: string,
  issues: ValidationIssue[],
  owner?: Owner,
): void {
  items.forEach((item, index) => {
    checkOutputItem(item, `${path}[${index}]`, issues, owner);
  });
}

export function checkOutput(
  output: Output,
  path: string,
  issues: ValidationIssue[],
  owner?: Owner,
): void {
  switch (output.kind) {
    case "none":
      return;
    case "text":
      if (hasControl(output.text, true)) {
        push(issues, "invalid-content", `${path}.text`, "output text contains control characters");
      }
      return;
    case "items":
      if (output.items.length === 0) {
        push(issues, "invalid-range", `${path}.items`, "items output needs at least one item");
      }
      checkOutputItems(output.items, `${path}.items`, issues, owner);
      return;
  }
}

export function validateResultItem(input: unknown) {
  return validateDocument<ResultItem>("ResultItem", input, (item, issues) => {
    checkResultItem(item, "$", issues);
  });
}

export function validateResultSet(input: unknown) {
  return validateDocument<ResultSet>("ResultSet", input, (set, issues) => {
    checkResultItems(set.items, "$.items", issues, undefined);
  });
}

export function validateOutput(input: unknown) {
  return validateDocument<Output>("Output", input, (output, issues) => {
    checkOutput(output, "$", issues);
  });
}
