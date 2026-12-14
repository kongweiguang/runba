// @author kongweiguang

//! 插件清单：运行时、入口、命令模式、权限与声明式动作的组合规则。

import {
  permissionPolicy,
} from "../generated/catalogs.ts";
import type {
  Manifest,
  Permission,
  PluginId,
  Runtime,
} from "../generated/types.ts";
import type { ValidationIssue } from "../issue.ts";
import {
  checkNetworkHost,
  hasControl,
  isDangerousPermission,
  isPluginId,
  isTrimmed,
  parseSemver,
  permissionParts,
} from "../rules.ts";
import {
  checkActions,
  checkManifestPath,
  push,
} from "./common.ts";
import { validateDocument } from "./document.ts";

function checkDisplayText(
  value: string,
  path: string,
  issues: ValidationIssue[],
  allowNewlineTab: boolean,
): void {
  if (!isTrimmed(value)) {
    push(issues, "invalid-content", path, "text must not start or end with whitespace");
  }
  if (hasControl(value, allowNewlineTab)) {
    push(issues, "invalid-content", path, "text contains control characters");
  }
}

export function validateManifest(input: unknown) {
  return validateDocument<Manifest>("Manifest", input, (manifest, issues) => {
    checkManifest(manifest, "$", issues);
  });
}

export function checkManifest(manifest: Manifest, path: string, issues: ValidationIssue[]): void {
  checkDisplayText(manifest.name, `${path}.name`, issues, false);
  checkDisplayText(manifest.author, `${path}.author`, issues, false);
  checkDisplayText(manifest.description, `${path}.description`, issues, false);
  if (parseSemver(manifest.version) === undefined) {
    push(issues, "invalid-version", `${path}.version`, "version is not a valid semantic version");
  }
  if (parseSemver(manifest.minHostVersion) === undefined) {
    push(issues, "invalid-version", `${path}.minHostVersion`, "minHostVersion is not a valid semantic version");
  }
  if (manifest.icon !== undefined) {
    checkManifestPath(manifest.icon, `${path}.icon`, issues, "icon");
  }
  if (manifest.instantEntry !== undefined) {
    checkManifestPath(manifest.instantEntry, `${path}.instantEntry`, issues, "entry");
  }
  const hasInstantCommands = manifest.commands.some((command) => command.mode === "instant");

  if (manifest.runtime === "action") {
    if (manifest.entry !== undefined) {
      push(issues, "invalid-combination", `${path}.entry`, "action runtime must not declare an entry");
    }
    if (manifest.instantEntry !== undefined) {
      push(issues, "invalid-combination", `${path}.instantEntry`, "only nsh may declare instantEntry");
    }
  } else if (manifest.entry === undefined) {
    push(issues, "invalid-combination", `${path}.entry`, `${manifest.runtime} runtime requires an entry`);
  } else {
    checkManifestPath(manifest.entry, `${path}.entry`, issues, "entry");
    if (manifest.runtime === "script" && manifest.instantEntry !== undefined) {
      push(issues, "invalid-combination", `${path}.instantEntry`, "only nsh may declare instantEntry");
    }
    if (manifest.runtime === "nsh") {
      if (manifest.instantEntry !== undefined && manifest.entry === manifest.instantEntry) {
        push(issues, "invalid-combination", `${path}.instantEntry`, "instantEntry must be an independent file from entry");
      }
      if (manifest.instantEntry !== undefined && !hasInstantCommands) {
        push(issues, "invalid-combination", `${path}.instantEntry`, "instantEntry is only allowed when an instant command exists");
      }
      if (manifest.instantEntry === undefined && hasInstantCommands) {
        push(issues, "invalid-combination", `${path}.instantEntry`, "nsh instant commands require instantEntry");
      }
    }
  }

  checkPermissions(
    manifest.permissions,
    manifest.runtime,
    `${path}.permissions`,
    manifest.id,
    issues,
  );

  const commandIds = new Set<string>();
  manifest.commands.forEach((command, index) => {
    const commandPath = `${path}.commands[${index}]`;
    if (commandIds.has(command.id)) {
      push(issues, "duplicate-id", `${commandPath}.id`, "duplicate command id");
    }
    commandIds.add(command.id);
    checkDisplayText(command.title, `${commandPath}.title`, issues, false);
    if (command.description !== undefined) {
      checkDisplayText(command.description, `${commandPath}.description`, issues, false);
    }
    const keywords = new Set<string>();
    (command.keywords ?? []).forEach((keyword, keywordIndex) => {
      const keywordPath = `${commandPath}.keywords[${keywordIndex}]`;
      checkDisplayText(keyword, keywordPath, issues, false);
      const normalized = keyword.toLowerCase();
      if (keywords.has(normalized)) {
        push(issues, "duplicate-value", keywordPath, "duplicate keyword ignoring case");
      }
      keywords.add(normalized);
    });
    command.accepts.forEach((accept, acceptIndex) => {
      if (accept === "empty" && command.mode === "instant") {
        push(issues, "invalid-context", `${commandPath}.accepts[${acceptIndex}]`, "instant commands must consume real input, not empty");
      }
    });

    if (command.permissions !== undefined) {
      const manifestPermissions = new Set(manifest.permissions);
      command.permissions.forEach((permission, permissionIndex) => {
        if (!manifestPermissions.has(permission)) {
          push(
            issues,
            "invalid-permission",
            `${commandPath}.permissions[${permissionIndex}]`,
            "command permissions may only narrow the manifest permissions",
          );
        }
      });
      checkPermissions(
        command.permissions,
        manifest.runtime,
        `${commandPath}.permissions`,
        manifest.id,
        issues,
      );
    }

    if (manifest.runtime === "action") {
      if (command.mode !== "action") {
        push(issues, "invalid-combination", `${commandPath}.mode`, "action runtime commands must use mode action");
      }
      if (command.actions === undefined) {
        push(issues, "missing-field", `${commandPath}.actions`, "action runtime commands must declare actions");
      } else {
        if (command.actions.length === 0) {
          push(issues, "invalid-action", `${commandPath}.actions`, "action command needs at least one action");
        }
        checkActions(command.actions, `${commandPath}.actions`, issues, "manifest");
      }
    } else if (manifest.runtime === "script") {
      if (command.mode === "view") {
        push(issues, "invalid-combination", `${commandPath}.mode`, "script runtime does not render views");
      }
      if (command.actions !== undefined) {
        push(issues, "invalid-combination", `${commandPath}.actions`, "script runtime cannot declare manifest actions");
      }
    } else {
      if (command.mode !== "view" && command.mode !== "instant") {
        push(issues, "invalid-combination", `${commandPath}.mode`, "nsh runtime commands must use mode view or instant");
      }
      if (command.actions !== undefined) {
        push(issues, "invalid-combination", `${commandPath}.actions`, "nsh runtime cannot declare manifest actions");
      }
    }
  });
}

export function checkPermissions(
  permissions: readonly Permission[],
  runtime: Runtime,
  path: string,
  owner: PluginId | undefined,
  issues: ValidationIssue[],
): void {
  if (runtime === "action" && permissions.length > 0) {
    push(issues, "invalid-combination", path, "action runtime cannot request host permissions");
  }
  let hasClipboardRead = false;
  for (const permission of permissions) {
    const { base, argument } = permissionParts(permission);
    if (isDangerousPermission(base)) {
      push(issues, "dangerous-permission", path, `permission ${base} is not supported by v1`);
      continue;
    }
    if (permissionPolicy(base) === undefined) {
      push(issues, "invalid-permission", path, `unknown permission ${base}`);
      continue;
    }
    if (base === "clipboard.read") hasClipboardRead = true;
    if (base === "network") {
      if (argument === undefined) {
        push(issues, "invalid-permission", path, "network permission requires a host argument");
      } else {
        const reason = checkNetworkHost(argument, true);
        if (reason) push(issues, "invalid-permission", path, `network permission host is invalid: ${reason}`);
      }
    } else if (base === "command.invoke") {
      if (argument === undefined) {
        push(issues, "invalid-permission", path, "command.invoke requires a target plugin id");
      } else if (!isPluginId(argument)) {
        push(issues, "invalid-permission", path, "command.invoke argument must be a plugin id");
      } else if (owner !== undefined && owner === argument) {
        push(issues, "invalid-permission", path, "command.invoke cannot target the declaring plugin itself");
      }
    } else if (argument !== undefined) {
      push(issues, "invalid-permission", path, `permission ${base} does not take an argument`);
    }
  }
  if (permissions.includes("clipboard.watch") && !hasClipboardRead) {
    push(issues, "invalid-permission", path, "clipboard.watch also requires clipboard.read");
  }
}
