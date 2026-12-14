// @author kongweiguang

//! 受控权限预检：直接复用 @runba/contracts 的权限目录与方法策略，
//! 在调用宿主前拦截未声明/未授予的方法；宿主仍是最终授权方，绝不能只依赖本层。

import {
  grantAllows,
  hostMethodPolicy,
  permissionParts,
} from "./contracts.js";
import type { HostMethod, Permission } from "./contracts.js";
import { RunbaError } from "./errors.js";

export interface PermissionGateOptions {
  /** 清单声明的权限；未提供且未提供 granted 时不做本地预检。 */
  readonly permissions?: readonly Permission[];
  /** 宿主实际授予的快照；提供时再与清单取交集，避免本地放宽。 */
  readonly granted?: readonly Permission[];
  /** 命令级 permissions；只允许作为清单子集，省略时继承清单。 */
  readonly commandPermissions?: readonly Permission[];
  /** 设为 false 时只保留 can/assert API 而不在宿主调用前抛错。 */
  readonly enforce?: boolean;
}

/** 提取 HTTPS URL 的主机名用于 network 权限匹配；格式错误留给宿主返回 invalid-request。 */
export function hostFromHttpsUrl(url: string): string | undefined {
  const match = /^https:\/\/([^/?#]+)/i.exec(url);
  if (!match) return undefined;
  const authority = match[1] ?? "";
  if (authority.length === 0 || authority.includes("@") || authority.includes(":")) {
    return undefined;
  }
  return authority.toLowerCase();
}

/** 返回方法所需权限标签；network/command.invoke 带调用参数，便于错误信息与本地判断。 */
export function permissionForMethod(
  method: HostMethod | string,
  args: Readonly<Record<string, unknown>> = {},
): string | null {
  const policy = hostMethodPolicy(method as HostMethod);
  if (policy === undefined || policy.permission === null) return null;
  if (policy.permission === "network") {
    const url = args["url"];
    const host = typeof url === "string" ? hostFromHttpsUrl(url) : undefined;
    return host === undefined ? "network" : `network:${host}`;
  }
  if (policy.permission === "command.invoke") {
    const pluginId = args["pluginId"];
    return typeof pluginId === "string" ? `command.invoke:${pluginId}` : "command.invoke";
  }
  return policy.permission;
}

/** 计算命令生效权限：命令级列表只能是清单子集；只去重不扩权。 */
export function effectiveCommandPermissions(
  declared: readonly Permission[] | undefined,
  commandPermissions?: readonly Permission[],
): Permission[] | undefined {
  if (commandPermissions === undefined) {
    return declared === undefined ? undefined : Array.from(new Set(declared));
  }
  const source = declared === undefined ? commandPermissions : commandPermissions.filter((item) => declared.includes(item));
  return Array.from(new Set(source));
}

/** 本地权限门；只做调用前的失败早诊断，不替代 P11/P12/P13 的逐次宿主核验。 */
export class PermissionGate {
  readonly declared: readonly Permission[] | undefined;
  readonly granted: readonly Permission[] | undefined;
  private readonly effective: readonly Permission[] | undefined;
  private readonly enforce: boolean;

  /** 计算本地可判定权限集合；未配置任何权限时保持不阻断，交由宿主最终核验。 */
  constructor(options: PermissionGateOptions = {}) {
    this.declared = effectiveCommandPermissions(options.permissions, options.commandPermissions);
    if (options.granted === undefined) {
      this.granted = undefined;
      this.effective = this.declared;
    } else {
      this.granted = Array.from(new Set(options.granted));
      this.effective =
        this.declared === undefined
          ? this.granted
          : this.granted.filter((item) => this.declared?.includes(item) === true);
    }
    this.enforce = options.enforce !== false;
  }

  private get checking(): boolean {
    return this.enforce && this.effective !== undefined;
  }

  /** 检查指定权限标签是否被当前本地权限集合允许（含通配与精确参数）。 */
  has(permission: string): boolean {
    if (this.effective === undefined) return true;
    const parts = permissionParts(permission);
    return this.effective.some((grant) => grantAllows(grant, parts.base, parts.argument));
  }

  /** 按方法目录计算所需权限并检查，未知方法一律视为不允许。 */
  canMethod(method: HostMethod | string, args: Readonly<Record<string, unknown>> = {}): boolean {
    const policy = hostMethodPolicy(method as HostMethod);
    if (policy === undefined) return false;
    if (policy.permission === null) return true;
    if (this.effective === undefined) return true;
    let requiredArgument: string | undefined;
    if (policy.permission === "network") {
      const url = args["url"];
      requiredArgument = typeof url === "string" ? hostFromHttpsUrl(url) : undefined;
      if (requiredArgument === undefined) return false;
    } else if (policy.permission === "command.invoke") {
      const pluginId = args["pluginId"];
      if (typeof pluginId !== "string") return false;
      requiredArgument = pluginId;
    }
    return this.effective.some((grant) => grantAllows(grant, policy.permission as string, requiredArgument));
  }

  /** 断言权限标签；本地门关闭或未配置权限时不抛错。 */
  assertPermission(permission: string): void {
    if (!this.checking) return;
    if (!this.has(permission)) {
      throw new RunbaError("permission-denied", `缺少宿主权限：${permission}`);
    }
  }

  /** 断言方法调用权限；未知方法统一报 unsupported，避免误降级成权限错误。 */
  assertMethod(method: HostMethod | string, args: Readonly<Record<string, unknown>> = {}): void {
    const policy = hostMethodPolicy(method as HostMethod);
    if (policy === undefined) {
      throw new RunbaError("unsupported", "未知宿主方法");
    }
    if (!this.checking) return;
    if (!this.canMethod(method, args)) {
      const required = permissionForMethod(method, args) ?? method;
      throw new RunbaError("permission-denied", `缺少宿主权限：${required}`);
    }
  }
}

/** 创建本地权限门。 */
export function createPermissionGate(options: PermissionGateOptions = {}): PermissionGate {
  return new PermissionGate(options);
}
