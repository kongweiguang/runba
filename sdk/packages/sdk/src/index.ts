// @author kongweiguang

//! `@runba/sdk`：script（QuickJS）与 NSH instantEntry 使用的公开入口。
//! 本文件不得导入 nsh；仅绑定 P12 的 globalThis.runbaHost.call。

import { createScriptBridge } from "./host.js";
import { createSDKWithBridge } from "./sdk-core.js";
import type { SDKOptions, RunbaSDK } from "./sdk-core.js";

export * from "./public.js";

export type ScriptSDKOptions = SDKOptions;

/**
 * 创建绑定 P12 脚本宿主桥的 SDK。可在命令上下文之外创建并复用；
 * defineCommand 内部会为每次请求创建独立实例以隔离关联/取消与生命周期。
 */
export function createSDK(options: ScriptSDKOptions = {}): RunbaSDK {
  const bridge = createScriptBridge(options.request);
  return createSDKWithBridge(bridge, options);
}
