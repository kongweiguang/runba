<!-- @author kongweiguang -->

# Runba 协议与 SDK 开发入口

`sdk/` 是 Runba 插件协议 v1 的单一来源和完整开发入口：JSON Schema、权限/宿主方法目录、Rust/TypeScript 生成类型、运行时校验器、公开 TypeScript SDK、NSH UI 组件、开发 CLI、脚手架、模板、示例和 Agent 开发 Skill。协议边界与变更策略见[契约 v1](../docs/契约v1.md)。

**状态**：P03 协议 v1 冻结；P14 新增 `@runba/sdk`、`@runba/ui`、`@runba/cli`、`create-runba-plugin`、三类模板、示例与 Skill。CLI 打包 `.runba` 与 P11 预检布局兼容；安装只经宿主统一预检/确认并限定系统临时隔离根，桌面正式入口接线契约见下文。

## 目录与包

| 路径 | 职责 |
|---|---|
| `schema/v1/runba.schema.json` | 唯一结构来源（JSON Schema 2020-12，内部 `$defs` 引用） |
| `data/v1/permissions.json` | 权限授予时机、执行位置和说明 |
| `data/v1/host-methods.json` | 宿主方法、权限、参数与结果字段 |
| `src/validate/` | 手写语义校验（跨字段、权限、排序、关联） |
| `src/schema-validate.ts` | 直接解释嵌入 schema 的结构校验器 |
| `src/generated/` | 生成文件，禁止手改 |
| `fixtures/` | 278 条共享样例，Rust 与 TS 都读取 |
| `scripts/generate.mjs` | 确定性生成与 `--check` 漂移检查 |
| `packages/sdk/` | `@runba/sdk` 1.0.0：`defineCommand`、`createSDK`、类型化宿主调用、权限门、上下文、资源、取消、敏感值、生命周期、事件；`@runba/sdk/nsh` 封装 NSH `host.call("runba.host", ...)` |
| `packages/ui/` | `@runba/ui` 1.0.0：面向 NSH 0.9 的真实 TSX 组件库（Page/List/Grid/Detail/Form/ActionPanel/SearchBar/TextField/TextArea/CodeEditor/Image/Markdown/Table/Toast/Dialog/EmptyState/ErrorState 及工具组件） |
| `packages/cli/` | `@runba/cli` 1.0.0：`runba dev/check/build/test/pack/inspect/install` |
| `packages/create-runba-plugin/` | `npm create runba-plugin` 离线脚手架，构建时把 `templates/` 复制进发布包 |
| `templates/` | `action`、`script`、`nsh` 三类最小模板源（单份维护） |
| `examples/` | 三运行时可运行示例与本地试用说明 |
| `skills/runba-plugin-development/` | 面向 Agent 的 Runba 插件开发 Skill |
| `test/` | 根契约样例、规则、宿主调用和编译期类型测试 |

`@runba/sdk`、`@runba/ui`、`@runba/cli` 的发布产物各自构建到本包 `dist/`，通过构建脚本把 `@runba/contracts` 编译进包内 `vendor/contracts`（或由 CLI 解析仓库包），发布 tarball 不依赖工作区路径或外网安装。

## 快速开始（本机离线）

需要 Node 24 / npm 11 / Rust 1.100.0（仅根契约生成与 Rust 测试）；nsh 0.9.0 CLI（`RUNBA_NSH_BIN` 或 PATH）用于 NSH 构建。

```powershell
# 1) 根契约（已有依赖时）
cd C:\kong\personal-projects\runba\code\runba\sdk
npm ci
npm run verify

# 1.5) 构建真实宿主安装桥（供 runba install 隔离试验使用）
cd C:\kong\personal-projects\runba\code\runba
cargo build -p runba-plugin-host

# 2) 构建 SDK 与 CLI（本地不发布、不联网）
cd sdk\packages\sdk
npm run build
cd ..\ui
npm run build          # 可选：仅生成类型声明；NSH 构建直接编译 src/index.tsx
cd ..\cli
npm run typecheck; npm run build; npm test; npm run pack:check
npm link               # 在本机提供 runba 命令（仅本地链接）
cd ..\create-runba-plugin
npm run typecheck; npm run build; npm test; npm run pack:check

# 3) 新建并验证一个 script 插件（目标放系统临时目录，避免污染仓库）
cd C:\kong\personal-projects\runba\code\runba
node sdk\packages\create-runba-plugin\dist\cli.js "$env:TEMP\runba-tmp-demo" --template script
cd "$env:TEMP\runba-tmp-demo"
runba check --json
runba test
runba dev --command count --input "你好 Runba"
runba pack
runba inspect dist/dev.runba.runba-tmp-demo-1.0.0.runba
# 默认定位仓库 target/debug|release 的真实 runba-plugin-host，仅写临时隔离根
runba install dist/dev.runba.runba-tmp-demo-1.0.0.runba --isolated-root $env:TEMP\runba-trial --yes
```

`runba install` 只做系统临时隔离根中的开发/验收试验；正式使用请在桌面 Runba **插件中心**本地导入 `.runba` 或从市场安装。

仓库内离线构建时，CLI 解析 `@runba/sdk`、`@runba/ui` 的顺序为：项目 `node_modules` → `RUNBA_SDK_ROOT` / `RUNBA_UI_ROOT` / `RUNBA_CONTRACTS_ROOT` → 仓库 `sdk/packages/{sdk,ui}` 与 `sdk` 根。生成到仓库外的独立项目可正常 `npm install` 依赖或设置上述环境变量。

## 模板与示例

| 模板 / 示例 | 运行时 | 入口与构建 | 说明 |
|---|---|---|---|
| `templates/action` / `examples/quick-links` | `action` | 无入口代码 | 声明式 `copy-text`、`open-url`，权限必须为空 |
| `templates/script` / `examples/word-count` | `script` | `src/main.ts` → 自包含 `dist/main.js` | `@runba/sdk` 的 `defineCommand`/`textOutput`/`itemsOutput`、隔离存储；示例演示命令级权限收窄与复制动作 |
| `templates/nsh` / `examples/note-panel` | `nsh` | `App.tsx` + `nsh.json` → 真实 `nsh build` 输出 JS | `@runba/sdk/nsh` 的 `createSDK` + `@runba/ui` 组件；`capabilities.host` 仅 `["runba.host"]` |

- `script` 构建把本地模块、`@runba/sdk` 与纯 JS/TS 依赖内联为一个 IIFE 全局脚本：`globalThis.runbaMain` 为函数；禁止 Node 内建模块、`nsh`、TSX、动态 `import()`、`import/export` 残留和 QuickJS 字节码前缀。不依赖外部模块加载器，适配 P12 QuickJS 工作进程。
- `nsh` 构建必须在系统临时目录调用真实 `nsh build`，只把生成的 `bundle.js` 复制到清单声明的 `dist/main.js`；`bundle.nshc`、`bundle.js.map`、`app.json`、`capabilities.json` 不会进入项目 `dist` 或 `.runba` 包。`nsh instantEntry`（若声明）仍由自包含脚本打包器生成独立 `.js`，供 P12 执行。
- 三类模板/示例都带 `@author` 署名代码、测试与离线开发说明；示例目录说明见 [`examples/README.md`](examples/README.md)。

## CLI 命令与权限模拟

详见 [`packages/cli/README.md`](packages/cli/README.md)。

| 命令 | 作用 |
|---|---|
| `runba check [目录]` | 复用 v1 校验器检查清单，并在内存/临时目录完成真实构建与加载探测；不写项目 dist |
| `runba build [目录]` | 构建入口到 `dist/` |
| `runba test [目录]` | 构建 + 契约冒烟（权限模拟沙箱）+ 执行 `test/**/*.test.mjs` |
| `runba pack [目录]` | 构建并生成 P11 兼容 `.runba` ZIP（白名单文件，确定性排序/摘要） |
| `runba inspect <包或目录>` | 静态检查清单/权限/布局/入口/摘要，不执行不可信代码 |
| `runba install <包或目录>` | 只通过真实 `runba-plugin-host` 做宿主统一预检/确认，展示真实权限与差异并安装到系统临时隔离根；缺失真实桥明确报错，默认不回退参考桥 |
| `runba dev [目录]` | 轮询目录热重载、权限模拟执行、脱敏 host-call 日志；`--once`/`--max-reloads` 便于自动化 |

所有命令支持 `--json`（`dev` 为 NDJSON 事件流）。权限模拟规则：

| 场景 | 模拟规则 |
|---|---|
| `dev` 默认 | 仅授予清单中 `grant=install` 的权限；`clipboard.read/watch`、`files.open/save` 等运行时权限默认拒绝 |
| `test` 冒烟默认 | 授予清单全部权限；仍受命令级 `permissions` 收窄 |
| `--grant <权限>` | 显式放开清单中已声明的运行时权限；未声明权限报 `permission-not-declared`，不能模拟越权 |
| `--deny <权限>` | 移除已声明权限验证拒绝路径；与 `--grant` 冲突报 `permission-conflict` |
| 命令级 `permissions` | 只收窄不扩张；未申请的权限即使插件级已授予仍被拒绝 |

模拟宿主支持 `app/platform/context/theme/storage/settings/logger/random/clipboard(read/write/subscribe)/dialog/notification/window` 的内存实现；`files.*`、`clipboard.writeImage`、`network.fetch`、`command.invoke` 在权限通过后返回 `unsupported`。**开发/测试模拟不访问真实剪贴板、文件选择器、网络、通知或系统跟踪。**

## 调试教程

### 基本排查顺序

1. `runba check --json`：先看 `manifest-invalid`（字段/path/code）、`missing-entry-source`、`forbidden-import`、`unresolved-import`、`nsh-not-found`、`missing-sdk-dist`。
2. `runba test`：查看命令冒烟 `command:<id>` 失败项与 `permission-denied` 等宿主错误码；用户测试文件输出也会一并展示。
3. `runba dev --command <id> --input "..." --once`：看 `[dev] 权限模拟` 授权/拒绝集合和 `[host] method -> ok/error(code)`（不打印参数/正文）；`--json` 输出 NDJSON 事件便于程序断言。
4. 热重载调试：`runba dev <目录> --command <id> --json` 修改源文件后观察 `reload` 代次、`changed` 文件与新 `command` 输出；`--max-reloads 2` 可在两次成功后自动退出。
5. 打包检查：`runba pack` 后 `runba inspect ... --json` 确认条目只有 P11 白名单、入口摘要与构建一致、无 `.nshc`/`.map`/源码/测试。
6. 隔离安装试验：先构建真实宿主桥（`cargo build -p runba-plugin-host`），运行 `runba install <包> --isolated-root <系统临时目录>/trial --yes --json`，确认预检权限、回执状态与隔离根路径；`--reference-bridge` 仅供自动化测试显式选择。正式使用改在桌面插件中心导入/市场安装。

### 常见失败与原因

- `script-load-failed` / `missing-runba-main`：script 入口没有安装 `globalThis.runbaMain`；使用 `defineCommand(...)` 或导出函数。
- `forbidden-import`：`script` 使用了 Node 内建 / `require` / `process` / `fetch` / TSX / `nsh`；应改用 `ctx.host.*` 或改用 `nsh` 模板。QuickJS 无 DOM/定时器/模块加载器。
- `unresolved-import`：第三方依赖未安装或 `@runba/sdk` 未构建 `dist`；设置 `RUNBA_SDK_ROOT` 或正常安装依赖。
- `invalid-nsh-config`：`nsh.json` 的 `capabilities.host` 必须且只能是 `["runba.host"]`，id 应与清单一致；危险原生能力不会在 Runba 生效。
- `permission-denied`：可能是 SDK 本地权限门先拦截（`defineCommand`/`createSDK` 的 `permissions` 未包含或未授予），也可能是宿主模拟拒绝；对照清单权限、命令级收窄与 `--grant/--deny`。
- NSH 视图：`runba dev` 只调用真实 `nsh build` 并报告产物，不渲染 GPUI；真实界面、中文输入法、焦点和剪贴板写入需在宿主 NSH 面板验收，不能用 CLI 输出代替。
- Node 24 调用 `stripTypeScriptTypes` 会向 stderr 输出一次 `ExperimentalWarning`，不影响 `--json` 的 stdout 报告。
- `pnpm`/`npm` 未全局链接 CLI 时，可在 `sdk/packages/cli` 执行 `npm run build` 后用 `node dist/cli.js` 调用，或 `npm link` 提供 `runba` 命令（本地使用，不是发布）。

### 更完整教程

- CLI 各命令、权限模拟矩阵、调试步骤与边界：[`packages/cli/README.md`](packages/cli/README.md)
- 脚手架选项与模板生成说明：[`packages/create-runba-plugin/README.md`](packages/create-runba-plugin/README.md)
- 示例工程：[`examples/README.md`](examples/README.md)
- Agent 开发 Skill：[`skills/runba-plugin-development/SKILL.md`](skills/runba-plugin-development/SKILL.md)

## 宿主安装接线契约

`runba install` 不在 Node 进程里实现安装器，也不读写真实插件目录。它通过一个**长生命周期子进程**与宿主通信，原因是 P11 的 `preflight_id` 令牌保存在 `PluginManager` 内存中，预检与确认必须发生在同一宿主进程/同一管理器实例内。

### 启动方式与定位顺序

- 真实宿主桥：`runba install ... --host-bridge <path>` 或环境变量 `RUNBA_HOST_BRIDGE=<path>`。CLI 启动：

  ```text
  <host-bin> plugin-bridge --isolated-root <系统临时目录绝对路径>
  ```

  若 `<path>` 是 `.js/.mjs/.cjs`，CLI 以 `node <path> plugin-bridge --isolated-root <root>` 启动。环境变量 `RUNBA_ISOLATED_ROOT` 同时传入隔离根。
- 默认定位真实宿主桥（顺序固定，不扫描 `PATH`）：
  1. `--host-bridge` / `RUNBA_HOST_BRIDGE`；
  2. 当前仓库构建产物：从 CLI 位置向上找到含 `Cargo.toml` 的主仓根，检查 `target/debug/runba-plugin-host(.exe)`、`target/release/runba-plugin-host(.exe)`（若设置 `CARGO_TARGET_DIR` 也先查其 debug/release）；
  3. 随安装发行的可信固定路径：CLI 脚本同目录 `runba-plugin-host(.exe)`、CLI 目录同级 `bin/runba-plugin-host(.exe)`；Windows `%ProgramFiles%\Runba\runba-plugin-host.exe`、`%LOCALAPPDATA%\Programs\Runba\runba-plugin-host.exe`；macOS `/Applications/Runba.app/Contents/MacOS/runba-plugin-host`、`/Applications/Runba.app/Contents/Resources/runba-plugin-host`；Linux `/usr/libexec/runba/runba-plugin-host`、`/usr/lib/runba/runba-plugin-host`、`/opt/runba/runba-plugin-host`。
- 真实宿主桥缺失时，`install` 返回 `host-bridge-unavailable` 并提示先 `cargo build -p runba-plugin-host`，或通过 `--host-bridge` / `RUNBA_HOST_BRIDGE` 指定；**不会默认使用静态参考桥制造成功**。主仓 `crates/plugin-host` 的 `runba-plugin-host` 已按本契约提供 `plugin-bridge --isolated-root`，CLI 与它通过同一 NDJSON 协议联调。
- 测试专用隔离参考桥 `dist/isolated-host-bridge.js` **只能**通过显式 `--reference-bridge` 选择（且不能与 `--host-bridge` 同时使用）；它只做静态校验、`health_checked: false`，输出 `hostBridgeKind: "reference"` 与警告，不运行 P12/P13 运行时健康检查，不是正式安装器。
- CLI 在启动桥前校验隔离根为绝对路径、真实路径位于 `os.tmpdir()` 内且不是文件；未传 `--isolated-root` 时自动创建 `%TEMP%/runba-cli-install-*`。拒绝任何非临时目录路径（`invalid-isolated-root`，退出码 2）。

### 协议（stdin/stdout NDJSON）

stdout 只允许协议行，每行一个 JSON；stderr 仅放诊断日志（CLI 收集尾部用于错误提示）。请求与响应按 `id` 关联：

```json
{"id":"1","action":"preflight","packagePath":"C:\\Users\\tester\\AppData\\Local\\Temp\\pkg.runba"}
{"id":"1","ok":true,"result": { /* P11 PreflightReport serde JSON */ }}
```

```json
{"id":"2","action":"confirm","preflightId":"<preflight_id>","approvedPermissions":["storage","clipboard.write"]}
{"id":"2","ok":true,"result": { /* P11 InstallReceipt serde JSON */ }}
```

错误响应：

```json
{"id":"2","ok":false,"error":{"code":"permissions-not-approved","message":"确认权限必须与清单权限集合完全一致"}}
```

可选动作 `{"id":"3","action":"shutdown"}`；CLI 关闭时也会结束 stdin 让桥按 EOF 退出，超时只终止自己启动的子进程。

字段与 P11 serde JSON 保持一致（snake_case）：

- `PreflightReport`：`preflight_id`、`manifest`、`package { sha256, size, file_count, unpacked_size }`、`source { kind, origin, official, publisher_id, publisher_name, ... }`、`permissions[{ permission, base, argument, grant, mediation, description }]`、`permission_diff { added, removed, unchanged, previously_revoked }`、`existing`（可选）、`required_approval`、`warnings`、`created_at_unix_ms`。
- `InstallReceipt`：`plugin_id`、`version`、`previous_version`、`state`、`install_dir`、`data_dir`、`source`、`authorization`、`health_checked`、`committed_at_unix_ms`。

### 宿主实现（桌面组合根映射）

1. 解析并校验 `--isolated-root` 为绝对临时目录；构造 `StoragePaths::under_root(StorageEnvironment::Test, &root)`（与 P06 对齐为 `<root>/runba-test/{config,data,cache,logs}`），**禁止**在给定隔离根时调用 `for_environment(Production)` 或读写真实用户目录。
2. 用真实运行时组合生命周期打开管理器：`ScriptRuntime`（P12）与 `NshRuntime`（P13）分别实现 `PluginLifecycle`，桌面组合根实现组合端口：`check_health` 两边都检查，`stop_instance` 两边都停止。`PluginManager::open(paths, ManagerConfig { host_version: "1.0.0".into(), ..Default::default() }, composite_lifecycle)`。
3. `preflight` 调用 `manager.preflight(PackageSource::local(package_path))`，把返回的 `PreflightReport` 用 `serde_json::to_value` 原样放入 `result`；保持同一管理器实例直至本会话结束。
4. `confirm` 把 `approvedPermissions` 转为 `InstallApproval { approved_permissions }`，调用 `manager.confirm_install_cancellable(&preflight_id, &approval, &cancel_token)`，返回 `InstallReceipt`；P11 会在确认时复核包摘要、来源、注册表状态与完整权限集合，并执行首次激活健康检查/失败回滚。
5. 错误统一映射：`ManagerError::code()` 作为 `error.code`，单行清洗后的 `message()` 作为 `error.message`（可附加 `retryable`、`plugin_id`、`restored_version`）。`preflight-stale` 表示需要重新预检，不能复用旧令牌。
6. `health_checked`：真实运行时健康检查通过为 `true`；任何只做静态校验的测试桥必须为 `false` 并在 `warnings` 明示。

### CLI 侧安全不变量

- CLI 展示预检来源、摘要、权限说明与差异；非交互安装必须显式 `--yes`（`confirmation-required` 退出码 2）。
- 确认前校验 `required_approval` 与 `manifest.permissions` 集合完全一致；确认时只传预检返回的完整列表，不允许空默认批准。
- 确认后校验回执 `plugin_id`/`version` 与预检一致，`install_dir`/`data_dir` 必须是绝对路径且位于本次隔离根与系统临时目录内；越界回执以 `host-bridge-protocol` 拒绝。
- CLI 自身不创建 `registry.json`、版本目录或解包插件文件；这些写操作只发生在宿主桥（真实 `runba-plugin-host` 使用 P11 事务与组合 P12/P13 生命周期；仅测试时显式启用的参考桥写入隔离根并返回 `health_checked: false`）。

### 隔离安装与插件中心正式导入的区别

| 维度 | `runba install`（隔离安装试验） | 插件中心正式导入 / 市场安装 |
|---|---|---|
| 存储 | 系统临时 `--isolated-root` 下的 Test 布局 `<root>/runba-test/...`，可随时丢弃 | 正式 Runba Production 数据目录与持久注册表 |
| 入口 | CLI 终端预览权限 + `--yes`/交互确认，调用真实宿主桥 NDJSON 协议 | 桌面插件中心图形化预检，展示来源、权限说明与权限差异后确认 |
| 来源 | 本地 `.runba`（`local`） | 本地导入或经 P15 签名目录验证的市场版本，校验摘要/序号/来源绑定 |
| 生命周期 | 真实宿主桥在隔离根执行 P11 预检/确认及组合 P12/P13 健康检查；不注册正式命令 | 正式激活命令与搜索条目，支持更新回滚、禁用/卸载/修复、持久数据与设置管理 |
| 用户可见性 | 不会出现在真实启动器、插件中心或生产注册表 | 正常启动、重启保留，可由用户管理和卸载 |
| 目的 | 开发、CI、验收与联调真实宿主预检/确认协议 | 用户日常正式安装与使用 |

本地构建的插件要正式使用，请打开 Runba 插件中心 → 本地导入 `.runba`；CLI 隔离安装成功不代表插件已进入正式宿主或插件中心。正式桌面组合根按上述契约提供 `runba-plugin-host` 并与 CLI 共用同一 NDJSON 协议。

## 协议 TypeScript 用法（`@runba/contracts`）

```ts
import {
  validateManifest,
  validateRequest,
  validateHostCallForRequest,
  validateExchange,
  validateHostCallResultForRequest,
  validateEvent,
  validateEventForInstance,
  validateCatalogVersionManifest,
} from "@runba/contracts";

const manifest = validateManifest(JSON.parse(text));
if (!manifest.ok) {
  for (const issue of manifest.issues) {
    console.error(issue.code, issue.path, issue.message);
  }
} else {
  // manifest.value 是生成类型 Manifest
}

const request = validateRequest(JSON.parse(requestText));
if (request.ok) {
  const call = validateHostCallForRequest(JSON.parse(callText), request.value, ["storage"]);
}
// validateResponse / validateRequest 之后再 validateExchange(request, response)
// 事件用 validateEvent / validateEventForInstance；目录版本与包清单用 validateCatalogVersionManifest
```

- `validateManifest` 等函数接收 `unknown`，结构校验与语义校验都通过才返回 `value`；不要用 `as Manifest` 跳过它们。
- 请求与回执必须成对：`validateExchange(request, response)`、`validateCancelExchange(request, cancel)`；宿主调用用 `validateHostCallForRequest(call, request, grants)` 和 `validateHostCallResultForRequest(call, result, request)` 绑定活请求。
- `context.current` 只返回请求冻结的上下文；结果核验会拒绝与请求上下文不同的值。`HostCall`/`HostCallResult` 都要求 `requestId`，并与实例/代次一致。
- 文件内容走句柄：`files.readText`/`readBytes` 读取，`files.writeText`/`writeBytes` 写入；图片通过 `clipboard.writeImage` 由宿主读取受控句柄。没有路径参数。
- `validateHostCall` 的第二个参数是已授予权限（`string[]`）；未授予的 `network`/`command.invoke` 会返回 `permission-denied`。
- 市场消费方用 `validateCatalogVersionManifest(plugin, version, manifest)` 核对目录与包内清单的 ID、版本、API、运行时、宿主下限、平台和权限。

## 协议 Rust 用法

```rust
use runba_contracts::{decode_manifest, decode_host_call, decode_request, validate_host_call_for_request};

let manifest = decode_manifest(bytes)?;             // 解析 + 结构 + 语义
let call = decode_host_call(bytes)?;
let request = decode_request(request_bytes)?;
validate_host_call_for_request(&call, &request, &grants)?; // grants: &[Permission]
```

`decode_*` 在返回生成类型前执行同一份 schema 和语义规则；`validate_*` 适合已经持有类型的宿主代码。错误是 `ValidationError`，`codes()` 返回稳定错误码集合，`issues()` 给出路径和说明。

## 根契约复跑与生成约束

```powershell
cd C:\kong\personal-projects\runba\code\runba
cargo fmt --all -- --check
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo test --workspace --locked

cd sdk
npm ci
npm run check          # 生成/漂移检查（需要 rustfmt 1.100.0）
npm run typecheck
npm test               # 协议样例、索引、规则、宿主调用与编译期类型
npm run build
```

各包独立验证：

```powershell
cd sdk\packages\sdk;              npm run verify
cd sdk\packages\ui;               npm run verify
cd sdk\packages\cli;              npm run verify   # 含 pack:check；nsh 用例需 RUNBA_NSH_BIN/PATH
cd sdk\packages\create-runba-plugin; npm run verify
```

- 生成器只接受受控 JSON Schema 子集；未识别关键字、内联 `pattern`、非判别式 `oneOf` 会直接失败，避免规则被静默忽略。
- 生成文件不含时间戳；Rust 文件经 `rustfmt` 格式化，因此 `npm run check` 同时覆盖生成和格式化漂移。
- 摘要常量覆盖 schema 与两份数据目录；Rust 测试核对嵌入内容，TS 测试核对源文件，Node `--check` 核对全部生成文件。
- 共享样例索引是 `fixtures/index.json`；新增规则时同时加正例/反例和期望错误码，两侧测试自动对齐。

## 版本与变更

v1 的 `schemaVersion`/`apiVersion` 固定为 `1`。除 `host-call` 参数/结果两个有上限的开放对象外，对象关闭未知字段，因此新增字段、改枚举、放宽权限或方法集合都需要新的协议版本或并行支持；不要在 v1 内悄悄扩展。细节见[契约 v1 第十四节](../docs/契约v1.md#十四变更策略与未决项)。

## 已验证范围与未覆盖

- 本机（Windows 11 x64 / Node 24 / pwsh 7 / Rust 1.100.0）可执行命令见上文各包 `verify`、`pack:check` 入口；CLI 与脚手架通过真实主仓 `runba-plugin-host` 完成 action/script/nsh 三模板隔离安装（含 P11 预检/确认与 P12/P13 健康检查）和独立 tarball 离线消费检查，具体结果以交付记录为准。
- 未验证：macOS/Linux 文件系统与进程行为；真实 GPUI NSH 窗口渲染、系统 IME/焦点（由宿主 P13/P17 验收）；桌面插件中心正式本地导入/市场安装的 production 存储与 UI 交互（由 P16/P17 验收，CLI 只验证隔离根试验）；真实剪贴板/文件/网络/通知/密钥；发布后的 npm 公网安装与签名发布。
