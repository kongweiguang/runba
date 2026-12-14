// @author kongweiguang

//! 开发/测试的权限模拟：所有权限名称与授予时机直接读取 @runba/contracts 的权限目录，
//! 命令行调整只能收缩或显式放开已声明权限，不能模拟“未声明的越权”成功。

import type { Manifest, ManifestCommand, PermissionGrant, PermissionPolicy } from "./contracts.js";
import { permissionPolicy } from "./contracts.js";
import { CliError } from "./errors.js";
import type { PermissionSimulation } from "./types.js";

export interface PermissionSimulationOptions {
  readonly grant?: readonly string[];
  readonly deny?: readonly string[];
  /** test 冒烟默认按清单全部权限授予；dev 默认只授予安装时机权限，运行时权限需显式 grant。 */
  readonly defaultGrantAll?: boolean;
}

/** 提取权限基础名，用于查目录里的授予时机与说明；参数原样保留在完整权限字符串中。 */
export function permissionBase(permission: string): string {
  const index = permission.indexOf(":");
  return index < 0 ? permission : permission.slice(0, index);
}

/** 查询契约权限目录的授予时机；未知权限返回 undefined 由调用方拒绝。 */
export function permissionGrantOf(permission: string): PermissionGrant | undefined {
  const policy = permissionPolicy(permissionBase(permission));
  return policy?.grant;
}

/** 读取权限目录说明；未知权限返回稳定兜底文本，避免报告崩溃。 */
export function permissionDescription(permission: string): string {
  return permissionPolicy(permissionBase(permission))?.description ?? "未知权限";
}

/** 校验命令行给出的权限必须已在清单声明；--grant 不能绕过清单凭空扩权。 */
function assertDeclared(manifest: Manifest, values: readonly string[], flag: string): void {
  const declared = new Set(manifest.permissions);
  for (const value of values) {
    if (!declared.has(value)) {
      throw new CliError(
        "permission-not-declared",
        `${flag} 指定的权限 ${value} 未在 plugin.json 中声明；开发模式不能模拟越权`,
      );
    }
  }
}

/** 合并命令行重复/逗号分隔的权限参数并去除空白项。 */
export function parsePermissionArgs(values: readonly string[]): string[] {
  const result: string[] = [];
  for (const value of values) {
    for (const part of value.split(",")) {
      const trimmed = part.trim();
      if (trimmed !== "" && !result.includes(trimmed)) result.push(trimmed);
    }
  }
  return result;
}

/** 计算默认授予集合：dev 仅安装时机权限，test 可以显式使用全量冒烟模式。 */
function defaultGranted(manifest: Manifest, defaultGrantAll: boolean): string[] {
  return manifest.permissions.filter((permission) => {
    if (defaultGrantAll) return true;
    return permissionGrantOf(permission) === "install";
  });
}

/** 生成开发/测试权限模拟结果；runtime 权限默认拒绝，--grant 后仍受命令级收窄约束。 */
export function simulatePermissions(
  manifest: Manifest,
  options: PermissionSimulationOptions = {},
): PermissionSimulation {
  const grants = options.grant ?? [];
  const denies = options.deny ?? [];
  assertDeclared(manifest, grants, "--grant");
  assertDeclared(manifest, denies, "--deny");
  const overlap = grants.filter((permission) => denies.includes(permission));
  if (overlap.length > 0) {
    throw new CliError(
      "permission-conflict",
      `权限同时出现在 --grant 与 --deny：${overlap.join(", ")}`,
      { exitCode: 2 },
    );
  }
  const granted = new Set(defaultGranted(manifest, options.defaultGrantAll ?? false));
  for (const permission of grants) granted.add(permission);
  for (const permission of denies) granted.delete(permission);
  const effective = manifest.permissions.filter((permission) => granted.has(permission));
  const denied = manifest.permissions.filter((permission) => !granted.has(permission));
  return {
    declared: [...manifest.permissions],
    installGranted: effective.filter((permission) => permissionGrantOf(permission) === "install"),
    runtimeGranted: effective.filter((permission) => permissionGrantOf(permission) === "runtime"),
    effective,
    denied,
  };
}

/** 按命令级 permissions 收窄模拟授权；未声明命令级权限时继承插件级模拟结果。 */
export function commandSimulatedGrants(
  manifest: Manifest,
  command: ManifestCommand,
  simulation: PermissionSimulation,
): string[] {
  const effective = new Set(simulation.effective);
  if (command.permissions === undefined) return [...simulation.effective];
  return command.permissions.filter((permission) => effective.has(permission));
}

/** 把权限目录条目转为可展示文本，便于 dev/install 输出权限说明而不重复文案。 */
export function describePermissionLine(permission: string): string {
  const policy: PermissionPolicy | undefined = permissionPolicy(permissionBase(permission));
  if (policy === undefined) return `${permission}（未知权限）`;
  return `${permission} [${policy.grant}/${policy.mediation}] ${policy.description}`;
}
