// @author kongweiguang

//! 编译期类型测试；由 `npm run typecheck` 以 lib ES2020（无 DOM/Node）检查。
//! 不参与运行时测试，但固定公开导出、宿主方法签名与 nsh 子入口的类型形状。

import {
  createSDK as createScriptSDK,
  defineCommand,
  textOutput,
  type HostMethod,
  type HostMethodDefinitions,
  type HostMethodDefinitionsCoverage,
  type RunbaSDK,
} from "../src/index.js";
import { createSDK as createNshSDK } from "../src/nsh.js";

const coverage: HostMethodDefinitionsCoverage = true;
const methods: readonly HostMethod[] = [] as readonly (keyof HostMethodDefinitions)[];

async function verifyHostTypes(sdk: RunbaSDK): Promise<void> {
  const appInfo: { version: string; platform: "windows" | "macos" | "linux" } =
    await sdk.host.call("app.info");
  const rawStorage: { value: string | null } = await sdk.host.call("storage.get", {
    key: "draft",
  });
  const storageValue: string | null = await sdk.host.storage.get("draft");
  const keys: string[] = (await sdk.host.call("storage.list", { prefix: "a" })).keys;
  const keysWithoutArgs: string[] = (await sdk.host.call("storage.list")).keys;
  const dark: boolean = await sdk.host.theme.current();
  const bytes: Uint8Array = await sdk.host.random.bytes(16);
  const written: { written: number; sha256: string } = await sdk.host.files.writeBytes(
    "018f0c1e-7a2b-7c3d-8e4f-1234567890ab",
    bytes,
  );
  const context = await sdk.host.context.current();
  const contextualText = context.kind === "text" ? context.text : undefined;
  const output = textOutput(contextualText ?? "ok", { sensitive: true });
  const pending: Promise<{ version: string; platform: "windows" | "macos" | "linux" }> =
    sdk.host.call("app.info", { timeoutMs: 100 });

  // @ts-expect-error storage.get 需要 key 参数
  await sdk.host.call("storage.get");
  // @ts-expect-error storage.set 的 value 必须是 string
  await sdk.host.call("storage.set", { key: "k", value: 1 });
  // @ts-expect-error 未知宿主方法不能通过类型检查
  await sdk.host.call("not.a.method");
  // @ts-expect-error 可选参数类型必须与目录一致
  await sdk.host.files.readText("018f0c1e-7a2b-7c3d-8e4f-1234567890ab", { maxBytes: "x" });

  void appInfo;
  void rawStorage;
  void storageValue;
  void keys;
  void keysWithoutArgs;
  void dark;
  void written;
  void output;
  void pending;
  void headersNoDomOrNode();
}

/** 验证 tsconfig 的 lib 不含 DOM/Node；出现 window/process 必须报错。 */
function headersNoDomOrNode(): void {
  // @ts-expect-error lib 仅 ES2020，不包含 DOM
  void window;
  // @ts-expect-error lib 仅 ES2020，不包含 Node
  void process;
}

const scriptCommand = defineCommand({
  accepts: ["text", "json"],
  permissions: ["storage"],
  async run(ctx) {
    const text = ctx.text();
    const stored = await ctx.host.storage.get("draft");
    return ctx.output.text(text ?? stored ?? "");
  },
});

const scriptSdk: RunbaSDK = createScriptSDK({ permissions: ["storage"] });
const nshSdk: RunbaSDK = createNshSDK({ permissions: ["storage"] });
void coverage;
void methods;
void verifyHostTypes;
void scriptCommand;
void scriptSdk;
void nshSdk;
