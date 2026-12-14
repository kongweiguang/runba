// @author kongweiguang

//! 宿主事件：主题与剪贴板订阅的最小载荷，必须带实例代次和订阅 ID。

import type { Event, Uuid } from "../generated/types.ts";
import type { ValidationIssue, ValidationResult } from "../issue.ts";
import { push, checkResourceHandle } from "./common.ts";
import { validateDocument } from "./document.ts";

export function checkEvent(event: Event, path: string, issues: ValidationIssue[]): void {
  switch (event.kind) {
    case "theme.changed":
      return;
    case "clipboard.changed": {
      const payloadCount = [event.text !== undefined, event.handle !== undefined, event.handles !== undefined]
        .filter(Boolean).length;
      if (payloadCount !== 1) {
        push(issues, "invalid-combination", path, "clipboard.changed takes exactly one payload");
      }
      if (event.entryKind === "text") {
        if (event.text === undefined || event.handle !== undefined || event.handles !== undefined) {
          push(issues, "invalid-context", path, "text clipboard event requires text only");
        }
        return;
      }
      if (event.entryKind === "image") {
        if (event.handle === undefined || event.text !== undefined || event.handles !== undefined) {
          push(issues, "invalid-context", path, "image clipboard event requires one handle only");
          return;
        }
        if (event.handle.kind !== "image") {
          push(issues, "invalid-context", `${path}.handle.kind`, "image clipboard event requires an image resource");
        }
        checkResourceHandle(event.handle, `${path}.handle`, issues);
        return;
      }
      if (event.handles === undefined || event.text !== undefined || event.handle !== undefined) {
        push(issues, "invalid-context", path, "files clipboard event requires handles only");
        return;
      }
      if (event.handles.length === 0) {
        push(issues, "invalid-context", `${path}.handles`, "files clipboard event needs at least one handle");
      }
      const ids = new Set<string>();
      event.handles.forEach((handle, index) => {
        const handlePath = `${path}.handles[${index}]`;
        if (ids.has(handle.id)) {
          push(issues, "invalid-resource", `${handlePath}.id`, "duplicate resource handle");
        }
        ids.add(handle.id);
        if (handle.kind !== "file") {
          push(issues, "invalid-context", `${handlePath}.kind`, "files clipboard event only accepts file resources");
        }
        checkResourceHandle(handle, handlePath, issues);
      });
      return;
    }
  }
}

export function validateEvent(input: unknown): ValidationResult<Event> {
  return validateDocument<Event>("Event", input, (event, issues) => {
    checkEvent(event, "$", issues);
  });
}

export function validateEventForInstance(
  event: Event,
  instanceId: Uuid,
  generation: number,
): ValidationResult<Event> {
  const issues: ValidationIssue[] = [];
  checkEvent(event, "$", issues);
  if (event.instanceId !== instanceId) {
    push(issues, "invalid-correlation", "$.instanceId", "event instanceId does not match the live instance");
  }
  if (event.generation !== generation) {
    push(issues, "invalid-correlation", "$.generation", "event generation does not match the live instance generation");
  }
  return issues.length > 0 ? { ok: false, issues } : { ok: true, value: event };
}
