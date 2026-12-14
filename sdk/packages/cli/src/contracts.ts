// @author kongweiguang

//! 对 @runba/contracts 的统一再导出。协议校验只消费单一来源的生成类型与校验器，
//! CLI 不复制 schema 规则；构建时这些引用会被改写为包内 vendor 相对路径。

export {
  HOST_METHOD_POLICIES,
  PERMISSION_POLICIES,
  grantAllows,
  hostMethodPolicy,
  isHostCompatible,
  isPluginId,
  permissionPolicy,
  validateContext,
  validateExchange,
  validateHostCall,
  validateHostCallForRequest,
  validateHostCallResult,
  validateHostCallResultForRequest,
  validateManifest,
  validateOutput,
  validateRequest,
  validateResponse,
} from "@runba/contracts";

export type {
  Action,
  Context,
  ContextKind,
  HostCall,
  HostCallResult,
  HostMethod,
  Manifest,
  ManifestCommand,
  Output,
  OutputItem,
  Permission,
  PermissionGrant,
  PermissionMediation,
  Request,
  Response,
  Runtime,
} from "@runba/contracts";

export type {
  PermissionPolicy,
  HostMethodPolicy,
} from "@runba/contracts";

import type { ValidationIssue } from "@runba/contracts";
import type { ValidationIssueView } from "./types.js";

/** 把契约校验问题裁剪为可序列化字段，避免把内部错误对象带出 CLI 输出。 */
export function issuesToView(
  issues: readonly ValidationIssue[] | readonly { readonly code: string; readonly path: string; readonly message: string }[],
): ValidationIssueView[] {
  return issues.map((item) => ({ code: item.code, path: item.path, message: item.message }));
}
