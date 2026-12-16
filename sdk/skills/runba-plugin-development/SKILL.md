---
name: runba-plugin-development
description: 开发、调试、测试、打包与本地隔离安装 Runba 插件（action/script/nsh）时使用；覆盖 npm create runba-plugin、runba dev/check/test/pack/inspect/install、权限模拟、三类模板、@runba/sdk 与 @runba/ui、真实 nsh build、自包含 script JS 以及宿主统一预检确认接线边界。
author: kongweiguang
---

<!-- @author kongweiguang -->

# Runba 插件开发 Skill（Agent）

本技能指导 Agent 在当前仓库中完成 Runba 0.1.0 插件开发与本地验证。开始前先核对：
[C:\kong\personal-projects\runba\docs\实施计划.md](../../../../../docs/实施计划.md)、
[C:\kong\personal-projects\runba\docs\实施进度.md](../../../../../docs/实施进度.md)、
[契约 v1](../../../docs/契约v1.md)、
[P11](../../../docs/P11.md)、
[P12](../../../docs/P12.md)、
[P13](../../../docs/P13.md)、
[SDK 文档](../../README.md) 与 [CLI 文档](../../packages/cli/README.md)。

## 必须遵守的边界

- 只改被分配范围内的文件；不提交、不推送、不发布、不转派、不修改其它包或共享文档（除非任务明确授权）。
- 协议以 `sdk/schema/v1/runba.schema.json`、`sdk/data/v1/*.json` 和 `@runba/contracts` 校验器为唯一来源，**不重写 schema、不复制校验规则**。
- 优先复用 `@runba/sdk`（`defineCommand`、`createSDK`、`@runba/sdk/nsh`）与 `@runba/ui`（真实 NSH 组件）；不要另起一套 SDK 或 UI。
- `script` 入口必须打包为**自包含全局 JS**：只使用标准 ECMAScript 内建与 `globalThis.runbaHost.call`，不能有顶层 `import/export`、Node/DOM/定时器/第三方运行时依赖，不得包含 `.nshc` 字节码。
- `nsh` 入口必须用**真实 `nsh 0.9.0 build`** 生成 JS；`nsh.json` 的 `capabilities.host` 只能是 `["runba.host"]`；不启用原生剪贴板/文件/网络能力；包内只放 JS，不放 `bundle.nshc`、`.map`、`app.json`。
- 安装必须经宿主统一预检确认（P11 `preflight` → 展示真实权限与差异 → 完整 `required_approval` → `confirm_install_cancellable`）。CLI 不直接写真实插件目录；仅使用系统临时隔离根。`runba install` 默认必须定位真实 `runba-plugin-host`（`--host-bridge` / `RUNBA_HOST_BRIDGE`、当前仓库构建产物、随安装发行的可信固定路径），缺失时明确报 `host-bridge-unavailable` 并给出构建/指定指引，**禁止默认回退静态参考桥**。`--reference-bridge` 仅允许自动化测试显式选择，不代表真实宿主安装（`health_checked=false`）。
- 自动化、开发和测试只使用系统临时目录/仓库内被忽略目录；不读取/修改真实剪贴板、配置、插件目录、密钥或系统设置；不联网发布、不提权、不使用系统跟踪。
- 新函数写中文函数级注释说明设计原因/约束/取舍；人工维护代码与文档保留 `@author kongweiguang`（JSON 与二进制除外）。

## 工作流

### 1. 新建项目

```powershell
cd C:\kong\personal-projects\runba\code\runba\sdk\packages\create-runba-plugin
npm run build
node dist\cli.js <目标目录> --template <action|script|nsh> --id dev.example.<name>
# 或在 npm create 可用时：
npm create runba-plugin <目标目录> -- --template script
```

三类模板：`action`（无代码声明动作）、`script`（`@runba/sdk` + 隔离存储）、`nsh`（`@runba/sdk/nsh` + `@runba/ui` + 真实 `nsh build`）。生成前确认目录非空时未加 `--force` 会拒绝且不删用户文件。

### 2. 本地提供 CLI 与 nsh

```powershell
cd C:\kong\personal-projects\runba\code\runba\sdk\packages\cli
npm run typecheck
npm run build
npm test
npm link
# nsh 不在 PATH 时：
$env:RUNBA_NSH_BIN = "C:\path\to\nsh.exe"
```

仓库内离线构建依赖解析顺序：项目 `node_modules` → `RUNBA_SDK_ROOT`/`RUNBA_UI_ROOT`/`RUNBA_CONTRACTS_ROOT` → `sdk/packages/{sdk,ui}` 与 `sdk` 根。`@runba/sdk` 需已构建 `dist`（其自身 `npm run build`）。

### 3. 开发与调试

```powershell
# 真实宿主桥（隔离安装/预检联调必需）
cd C:\kong\personal-projects\runba\code\runba
cargo build -p runba-plugin-host

runba check <目录> --json
runba test <目录>
runba dev <目录> --command <id> --input "<文本>" --once
runba dev <目录> --command <id> --json          # NDJSON 事件流 + 目录热重载
runba pack <目录> --json
runba inspect dist/<id>-<version>.runba --json
runba install dist/<id>-<version>.runba --isolated-root $env:TEMP\runba-trial --yes --json
```

`runba install` 只是临时隔离根中的开发/验收试验，不会把插件注册到真实启动器/插件中心。正式使用本地 `.runba` 请在桌面 **Runba 插件中心**“本地导入”并按界面查看权限确认；从市场安装也由插件中心完成签名目录校验、预检确认与正式数据管理。CLI 隔离安装成功不代表正式导入或启用。

- 权限模拟：`dev` 默认只授予 `grant=install` 权限，运行时权限（`clipboard.read/watch`、`files.open/save`）默认拒绝；`--grant <清单已声明权限>` 显式放开，`--deny` 撤销；未声明权限报 `permission-not-declared`。`test` 冒烟默认授予清单全部权限，仍受命令级 `permissions` 收窄。
- `dev` 宿主流调用日志只显示 `method -> ok/error(code)`，不打印参数/正文；敏感结果只显示长度；`--json` 可被脚本断言热重载 `reload` 代次、`changed` 文件与 `command` 输出。
- `dev` 对 `nsh view` 只重新构建真实 JS，不伪造 GPUI 渲染；真实 UI/焦点/输入法必须在宿主 NSH 面板验收。
- `check`/`inspect` 不写项目 `dist`、不执行不可信包代码；`pack` 只收录 P11 白名单（`plugin.json`、`README.md`、图标、声明的 dist 入口 JS、`assets/`、`locales/`），自动排除源码、测试、`package.json`、`.nshc`、`.map` 与原生库。

### 4. 常见错误定位

| 错误码 | 处理 |
|---|---|
| `manifest-invalid` | 按 `@runba/contracts` 校验 path/明细修正 `plugin.json`（ID、SemVer、权限、accepts/mode/actions 组合） |
| `missing-entry-source` | `script` 放 `src/<entry 同名>.ts/.js`（默认 `src/main.ts`）；`nsh` 放根 `App.tsx` + `nsh.json` |
| `forbidden-import` / `unresolved-import` | `script` 禁止 Node 内建、`nsh`、TSX；安装/解析依赖或设置对应 `RUNBA_*_ROOT` |
| `script-load-failed` / `missing-runba-main` | 入口必须用 `defineCommand(...)` 或导出函数安装 `globalThis.runbaMain` |
| `nsh-not-found` / `missing-sdk-dist` | 设置 `RUNBA_NSH_BIN`/`--nsh-bin`；先构建 `@runba/sdk` |
| `invalid-nsh-config` | `nsh.json` 的 `capabilities.host` 只保留 `["runba.host"]`，id 与清单一致 |
| `permission-denied` / `permission-not-declared` | 对照权限模拟与清单声明、命令级收窄；不要试图让模拟越权 |
| `package-layout` / `package-entry-type` / `entry-missing` | 修正文件布局/清单引用；不把手写 `.nshc`/`.map`/原生库放入包 |
| `confirmation-required` / `invalid-isolated-root` | 非交互安装显式 `--yes`；隔离根必须是系统临时目录内绝对路径 |
| `host-bridge-unavailable` / `host-bridge-exited` / `host-bridge-protocol` | 先 `cargo build -p runba-plugin-host`，或用 `--host-bridge` / `RUNBA_HOST_BRIDGE` 指向真实宿主桥；不得用静态参考桥代替真实安装 |
| `preflight-stale` / `permissions-not-approved` | 宿主确认复核失败：重新预检或传完整 `required_approval`，不静默跳过权限 |

### 5. 宿主安装接线（给桌面/宿主开发者）

CLI 通过长生命周期子进程 NDJSON 协议调用宿主桥（保持 P11 预检令牌在同一进程内存有效）：

- 启动：`<host-bin> plugin-bridge --isolated-root <系统临时目录绝对路径>`。CLI 默认只定位真实 `runba-plugin-host`：`--host-bridge` / `RUNBA_HOST_BRIDGE` → 仓库当前构建产物 `target/debug|release/runba-plugin-host(.exe)` → 随安装发行固定路径；缺失时直接报错，不默认回退。测试专用静态参考桥只能通过 `--reference-bridge` 显式选择。
- 请求行：`{"id":"1","action":"preflight","packagePath":"<绝对 .runba 路径>"}`；确认：`{"id":"2","action":"confirm","preflightId":"...","approvedPermissions":[<完整 required_approval>]}`；可选 `shutdown`。
- 响应行：`{"id":"1","ok":true,"result":<P11 PreflightReport/InstallReceipt serde JSON>}` 或 `{"id":"1","ok":false,"error":{"code":"<ManagerError::code>","message":"..."}}`；stdout 不得输出协议外文本。
- 宿主实现：在隔离根上打开 `PluginManager::open(StoragePaths::under_root(StorageEnvironment::Test, &root), config, composite_lifecycle)`（组合 P12 `ScriptRuntime` 与 P13 `NshRuntime` 生命周期），`preflight(PackageSource::local(path))` 返回报告，`confirm_install_cancellable(&preflight_id, &InstallApproval { approved_permissions }, &cancel)` 返回回执；绝不在给定隔离根时解析或打开 Production 目录。详见 `sdk/README.md` 的“宿主安装接线契约”。

## 交付前检查清单

1. 运行 `npm run typecheck && npm run build && npm test`（在改动的包目录；CLI 还需 `npm run pack:check`）。
2. 对三模板/示例或目标任务项目实际运行 `runba check`、`runba test`、`runba pack`、`runba inspect`；有权限/交互变化时加 `runba dev --deny/--grant` 验证拒绝路径。
3. 确认 `.runba` 条目只有 P11 白名单、无 `.nshc`/`.map`/源码/测试；script 入口无顶层 ESM 导入；nsh 入口来自真实 `nsh build`。
4. 确认没有写真实插件/配置目录、没有联网/发布/提交/提权；测试数据已从临时目录清理。
5. 报告写明：实际改动文件、执行的命令与结果、已验证范围、未覆盖项（例如未实机验证的 macOS/Linux、未在宿主面板渲染 NSH 视图、仅测试显式启用的参考桥 `health_checked=false` 非正式安装器等）。
