<!-- @author kongweiguang -->

# `@runba/sdk` 1.0.0

Runba 插件公开 TypeScript SDK。它在 `@runba/contracts` 的 v1 生成类型和权限/宿主方法目录之上提供统一宿主调用、命令定义、上下文、资源、取消、敏感值、错误、生命周期与事件封装，可用于 `script`（QuickJS）与 `nsh`（TSX AppView）插件。

当前状态：P14s 实现与验证入口。仅写本目录，不包含 CLI、UI 组件或宿主实现；这些消费方直接引用本包的公开导出。

## 导出与运行时边界

| 入口 | 用途 | 运行时约束 |
|---|---|---|
| `@runba/sdk` | `script` / NSH `instantEntry` 插件入口与通用工具 | 不导入 `nsh`；不依赖 DOM、Node、`fetch`、定时器或模块加载器。构建插件时将 SDK 内联进单个全局脚本。 |
| `@runba/sdk/nsh` | NSH `view` 插件 TSX 入口 | 从 `nsh` 引入 `host`，把 `host.call("runba.host", ...)` 与 `runba.event` 封装成同一套 SDK API；重新导出根入口全部公开 API 并覆盖 `createSDK`。 |

根入口不依赖任何第三方运行时，也不在运行时访问 Node 内建模块；对 `@runba/contracts` 的引用在构建时打入 `dist/vendor/contracts`，因此 `npm pack` 产物可直接安装和发放。

同仓并行消费的 CLI/UI：先运行 `npm run build` 生成 `sdk/packages/sdk/dist/`，可按相对路径导入 `dist/index.js`（或配置等同于包名 `@runba/sdk` 的路径映射）；NSH 侧使用 `@runba/sdk/nsh` 子入口。`package.json` 的 `exports` 已声明 `.` 与 `./nsh`，`npm run pack:check` 会从 tarball 验证这两个入口。

## 最小示例

### Script（QuickJS）

```ts
import { defineCommand, textOutput, itemsOutput } from "@runba/sdk";

defineCommand({
  accepts: ["text", "json"],
  permissions: ["storage"], // 与 plugin.json 一致；本地早检，宿主仍逐次核验
  async run(ctx) {
    const previous = await ctx.host.storage.get("last");
    await ctx.host.storage.set("last", ctx.text() ?? "");
    return textOutput(`上次：${previous ?? "无"}`, { sensitive: false });
  },
});
```

`defineCommand` 在检测到 QuickJS 的 `globalThis.runbaHost` 时会自动把命令安装为 `globalThis.runbaMain`；也可显式 `installScriptMain(command)` 或 `export default defineCommand(...)`。命令函数接收 v1 `Request` 并返回 v1 `Output`；抛出的 `RunbaError` 会把稳定的 `code`/`message`/`retryable` 交给 P12 工作进程映射为错误响应。

`script` 插件不要导入 `@runba/sdk/nsh`，也不要使用 `require`、`process`、`Buffer`、`fetch`、DOM 等宿主未提供的全局。

### NSH（TSX）

```tsx
import { createSDK, textOutput } from "@runba/sdk/nsh";
import { host, mount, signal, Text, View } from "nsh";

const sdk = createSDK({
  permissions: ["storage"],
});
const value = signal("未加载");

async function load() {
  const saved = await sdk.host.storage.get("draft");
  value.set(saved ?? "");
}

host.on("demo.load", () => void load());
mount(() => <View><Text>{value()}</Text></View>);
```

NSH 的 `createSDK()` 从 `host.params` 冻结读取 `requestId` / `instanceId` / `generation` / `commandId` / `context` 等关联字段，每次调用生成合法 `callId`，通过唯一的 `host.call("runba.host", HostCall, options)` 通道发送完整 v1 `HostCall` 信封；回执会核对 `callId`/`requestId`/`instanceId`/`generation`，`status: "error"` 转为 `RunbaHostError`。事件通过 `host.on("runba.event", ...)` 接收并在 SDK 内按实例、代次、订阅 ID 过滤；旧实例或已销毁 SDK 的回调一律丢弃。

## 公开 API 一览

### 命令与 SDK

- `defineCommand(handler | options)`：声明 `accepts`、`permissions`、`commandPermissions` 与 `run`；返回可直接作为 `runbaMain` 的 `DefinedCommand`，在 script 环境自动注册。支持同步或异步返回 `Output`，统一把异常归一为 `RunbaError`。
- `createSDK(options?)`：根入口绑定 `globalThis.runbaHost.call`；`@runba/sdk/nsh` 绑定 NSH `host`。返回 `RunbaSDK`：
  - `host`：类型化宿主调用与便捷命名空间；
  - `request` / `context`：冻结关联信息与 `ContextReader`；
  - `permissions`：`PermissionGate` 本地权限预检（宿主始终是最终授权方）；
  - `lifecycle`：`active`/`hidden`/`stopped` 状态、停止与清理；
  - `events`：`EventHub`；`subscribeTheme`/`subscribeClipboard` 完成订阅、关联与退订；
  - `signal`/`cancel`：请求取消令牌；
  - `dispose()`：停止 SDK、取消令牌、清理事件并拒绝后续调用。
- `installScriptMain(command)`：显式写入 `globalThis.runbaMain`。

### 类型化宿主调用

`host.call(method, args?, options?)` 的方法名、参数、结果均来自与 `host-methods.json` 对齐的 `HostMethodDefinitions`；无参数方法可省略 `args`。`options` 仅包含 `{ timeoutMs?: number }`（NSH 映射为 `host.call` 的 `{ timeout }`，`0` 表示等待宿主回执）。

`host` 同时提供按方法目录分组的便捷方法（单值字段会自然解包，完整字段仍可用 `host.call`）：

- `app` / `platform` / `context` / `command`；`app.openUrl(url, options?)` 只接受 HTTPS 地址，先由宿主播出明确确认对话框，用户确认后才打开并返回 `true`，取消返回 `false`；不会自动打开。`sdk.app` 是 `host.app` 的同一冻结别名
- `clipboard`（`readText`、`writeText(text,{sensitive})`、`writeImage(handle,{sensitive})`、`writePng(base64,{sensitive})`、`subscribe`、`unsubscribe`、`history({ op, payload })`）；`sdk.clipboard` 是同一冻结命名空间的别名。`writePng` 需要已授权 `clipboard.write`，在本地与宿主两端校验 Base64、PNG 签名/IHDR 与体积/像素上限（解码后 ≤6 MiB、单边 ≤8192、总像素 ≤16,000,000），宿主通过 `ClipboardBackend::write_image` 写入，不接受或放宽文件句柄方向；`history` 序列化 payload 为有界 JSON 字符串、调用 v1 `clipboard.history` 并解析返回对象，需要 `clipboard.watch` 与宿主单独授权
- `storage`（`get`、`set`、`delete`、`list`）
- `files`（`pick`、`save`、`readText`、`readBytes`、`writeText`、`writeBytes`；句柄可传 `ResourceHandle` 或 UUID）
- `network`（`fetch(url,{method})`，仅宿主按授权域名执行）
- `random`（`bytes(length)` 返回 `Uint8Array`，`bytesBase64`）
- `settings` / `window` / `theme` / `dialog` / `notification` / `logger`

所有调用都会先检查生命周期、取消令牌与已配置的本地权限门；根入口/NSH 传输分别复用 P12 `runbaHost.call` 与 P13 `runba.host` 信封，不自行构造路径或绕过宿主。

### 权限、上下文、资源与取消

- `permissionForMethod(method, args?)`、`effectiveCommandPermissions(declared, commandPermissions?)`、`createPermissionGate({ permissions, granted?, commandPermissions? })` / `PermissionGate`：使用 `@runba/contracts` 的权限目录与 `grantAllows`（含 `network` 域名通配、`command.invoke` 目标），可在未调用宿主前拒绝未声明/未授予的方法。未提供任何权限配置时不做本地阻断，由宿主核验。
- 上下文：`getContextText`、`isContextKind`、`requireContext`、`parseJsonContext`、`contextAccepts`、`assertContextAccepted`、`createContextReader`；`CommandContext` 与 `sdk.context` 提供 `kind`、`raw`、`text()`、`json()`、`require()`、`handle()`、`handles()`。
- 资源：`requireResourceKind`、`requireFileHandle`、`requireImageHandle`、`resourceId`、`base64ToBytes`、`bytesToBase64`。协议只暴露受控句柄，不含文件路径。
- 取消：`CancellationSource`、`CancellationToken`、`RunbaCancelledError`；宿主调用前后检查 `signal.throwIfCancelled()`，`sdk.cancel(reason)` 或 `sdk.dispose()` 后不再发起新调用。

### 敏感值、输出与错误

- `SensitiveValue`、`sensitive(value)`、`unwrapSensitive`、`isSensitiveValue`：在日志/JSON 中默认显示 `[sensitive]`，必须显式 `reveal()`/`unwrapSensitive()` 才取原值。
- `textOutput(text,{sensitive})`、`itemsOutput(items)`、`noneOutput()`、`outputItem(item)`、`copyTextAction(text,{sensitive})`、`openUrlAction(url)`、`invokeCommandAction(pluginId, commandId)`：构造 v1 `Output`/`Action` 并保留敏感标记。
- `RunbaError`、`RunbaHostError`、`RunbaCancelledError`、`isRunbaError`、`isRunbaHostError`、`toRunbaError`、`toErrorBody`、`sanitizeErrorMessage`：稳定错误码来自 v1 `ErrorCode`，消息清洗为单行 1–512 字符；不回显参数或敏感内容。`toErrorBody` 可直接交给响应/回执构造。

### 生命周期与事件

- `LifecycleController` / `createLifecycle()`：`state`、`disposed`、`hide()`、`show()`、`stop(reason?)`、`dispose()`、`assertLive()`、`onStop(listener)`。SDK 销毁后在途调用返回 `unavailable`，迟到结果不会交付调用方。
- `EventHub`：`on(listener)`、`on("theme.changed", listener)`、`on("clipboard.changed", listener)`、`onTheme`、`onClipboard`、`dispose()`；NSH 传输用 `validateEventForInstance` 校验实例/代次，再按订阅 ID 过滤。`sdk.subscribeTheme` / `sdk.subscribeClipboard` 返回异步退订函数，退订会调用对应 `*.unsubscribe`。

### 契约复用与给 CLI/UI 的导出

根入口重新导出 `@runba/contracts` 的类型、生成目录与校验器（`HOST_METHOD_POLICIES`、`PERMISSION_POLICIES`、`hostMethodPolicy`、`permissionPolicy`、`grantAllows`、`validateManifest`、`validateRequest`、`validateHostCall*`、`validateEvent*` 等），并有本包自有的强类型定义 `HostMethodDefinitions`、`HostMethodArgs`、`HostMethodResult`。CLI/UI 可直接从 `@runba/sdk` 消费这些类型和辅助函数，不需要读取 SDK 内部源码。

## 开发与验证命令

本包不修改 `sdk/` 根清单、锁文件或其它包。验证在 Windows 11 + PowerShell 7 下从本目录运行；构建使用仓库已有的 TypeScript，不联网、不写正式数据目录：

```powershell
cd C:\kong\personal-projects\runba\code\runba\sdk\packages\sdk
npm run typecheck     # src + test/types.ts，lib 仅 ES2020，无 DOM/Node 类型
npm test              # 构建 dist，运行编译产物、NSH mock、QuickJS worker 与无 Node/DOM VM 测试
npm run pack:check    # npm pack 到临时目录，解包验证独立消费 @runba/sdk 与 @runba/sdk/nsh
npm run verify        # 以上全部
```

`npm test` 中 QuickJS worker 回归会查找 `../../../target/debug/runba-script-worker.exe`（或环境变量 `RUNBA_SCRIPT_WORKER`），只通过 stdio 长度前缀 JSON 通信、使用隔离临时数据，不触碰真实剪贴板/文件/网络；未找到已编译 worker 时该子测试会明确跳过，其它测试仍必须通过。

## 边界

- 本包不实现宿主运行时、真实系统能力、安装、市场或 UI；权限最终由 P11/P12/P13 宿主逐次核验。
- 不兼容 DOM/Node/浏览器 API，不提供 `fetch`/定时器/模块加载器；需要网络、文件、剪贴板、随机数等能力时只通过类型化宿主方法。
- 新 PNG 直接复制走 `clipboard.writePng`（宿主有界校验后直写剪贴板），不会把 `files.save` 的只写句柄放宽为可读句柄；打开链接走 `app.openUrl` 的宿主确认流程，SDK 与插件代码都不能绕过确认直接调用系统浏览器。
- `script` 根入口不得导入 `nsh`；只有 `@runba/sdk/nsh` 入口引用 `nsh` 的 `host`。
- 构建产物 `dist/` 为生成物；源码变更后重新运行 `npm run build`。测试与打包只使用系统临时目录或包内临时目录，结束后清理。
