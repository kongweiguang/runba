---
name: runba-plugin-development
description: 在 Runba 离线开发套件中开发、调试、测试、打包与本地验证 Runba 插件（action/script/nsh）时使用；覆盖 create-runba-plugin、runba check/test/dev/pack/inspect/install、权限模拟、@runba/sdk 与 @runba/ui、真实 nsh build、自包含 script JS 与宿主预检确认边界。
author: kongweiguang
---

<!-- @author kongweiguang -->

# Runba 插件开发 Skill（离线开发套件版）

本技能用于通过 Runba 开发者离线套件完成插件开发与本地验证。套件根目录包含 `bin/`、`docs/protocol-v1.md`、`sdk/packages/{sdk,ui,cli,create-runba-plugin}`、`sdk/templates/`、`sdk/examples/`。开始前先读套件 [`README.md`](../../../README.md) 与 [`docs/protocol-v1.md`](../../../docs/protocol-v1.md)。

## 必须遵守的边界

- 协议唯一来源是 `sdk/schema/v1/runba.schema.json`、`sdk/data/v1/*.json` 与 `@runba/contracts` 校验器；不要手写复制规则，不要放宽 v1 字段。
- 优先使用 `@runba/sdk`（`defineCommand`、`createSDK`、`@runba/sdk/nsh`）与 `@runba/ui`，不要另起 SDK/UI。
- `script` 入口必须打包为自包含全局 JS：只用标准 ECMAScript 与 `globalThis.runbaHost.call`，不得包含顶层 `import/export`、Node/DOM/定时器/外部运行时依赖或 `.nshc` 字节码。
- `nsh` 入口必须由真实 `nsh 0.9.0 build` 生成 JS；`nsh.json` 的 `capabilities.host` 只能是 `["runba.host"]`；包内不得有 `bundle.nshc`、`.map`、`app.json`。
- 安装必须经宿主统一预检确认；`runba install` 默认只定位真实 `runba-plugin-host`，缺失时明确报 `host-bridge-unavailable`，不得默认回退静态参考桥。`--reference-bridge` 仅供自动化测试显式选择，不代表正式安装。
- 只使用系统临时目录（如 `$env:TEMP`）或项目自身 `dist/`；不读写真实剪贴板、用户配置、插件目录、密钥或系统设置；不联网发布、不提权。
- 新函数写中文函数级注释说明设计原因与约束；人工维护源码与文档保留 `@author kongweiguang` 署名（JSON 与二进制除外）。

## 工具调用方式

套件解包后可直接调用内置启动器，无需联网安装依赖：

```powershell
$kit = '<解包目录>'
$env:Path = (Join-Path $kit 'bin') + ';' + $env:Path
# 或：node "$kit\bin\runba.mjs" <参数>
# 可选：nsh 0.9.0 不在 PATH 时设置
$env:RUNBA_NSH_BIN = 'C:\path\to\nsh.exe'
```

启动器会把 `RUNBA_SDK_ROOT`、`RUNBA_UI_ROOT`、`RUNBA_CONTRACTS_ROOT` 指向套件内的已构建包；即使生成的插件工程没有 `node_modules`，也能完成 script/nsh 构建。若直接调用 `sdk/packages/cli/dist/cli.js`，CLI 也会按套件布局自动解析这些包。

## 工作流

### 1. 新建项目

```powershell
node "$kit\bin\create-runba-plugin.mjs" "$env:TEMP\my-plugin" --template script --id dev.example.my-plugin --json
# 三类模板：action（声明动作）、script（@runba/sdk + 隔离存储）、nsh（@runba/sdk/nsh + @runba/ui + 真实 nsh build）
```

目标目录非空且未加 `--force` 时会拒绝；`--force` 只覆盖模板同名文件，不删除其它文件。

### 2. 检查、测试、开发、打包、静态检查

```powershell
cd "$env:TEMP\my-plugin"
runba check . --json          # 契约校验 + 内存/临时构建探测，不写 dist
runba test . --json           # 构建 + 契约冒烟 + test/**/*.test.mjs
runba dev . --command count --input "你好 Runba" --once --json
runba pack . --json           # 白名单 ZIP，输出 dist/<id>-<version>.runba
runba inspect dist/dev.example.my-plugin-0.1.0.runba --json
```

- 模板命令 ID：`action` 为 `copy`/`open`，`script` 为 `count`，`nsh` 为 `panel`。
- `dev` 默认只授予清单中安装时机权限，运行时权限（如 `clipboard.read`、`files.*`）默认拒绝；`test` 冒烟默认授予清单全部权限；可用 `--grant <权限>` / `--deny <权限>` 调整，未声明权限报 `permission-not-declared`。
- `dev --json` 输出 NDJSON 事件：`permissions`、`reload`、`command`、`host-call`、`script-log`；日志脱敏，不打印参数或敏感正文。
- `nsh view` 的 `dev`/`test` 只验证真实 `nsh build` 产物与边界；界面、焦点、IME、剪贴板写入必须在 Runba 宿主 NSH 面板中验收。

### 3. 隔离安装试验与正式安装边界

```powershell
runba install dist/dev.example.my-plugin-0.1.0.runba --isolated-root "$env:TEMP\runba-trial" --yes --json
```

该命令只通过真实 `runba-plugin-host` 写入系统临时隔离根；套件不包含宿主桥，缺失时返回 `host-bridge-unavailable`。正式使用请在桌面 Runba **插件中心**“本地导入”`.runba` 或从市场安装；CLI 隔离安装不会出现在插件中心或真实启动器中。

## 常见错误定位

| 错误码 | 处理 |
|---|---|
| `manifest-invalid` | 按 `@runba/contracts` 的 path/明细修正 `plugin.json`（ID、SemVer、权限、accepts/mode/actions 组合） |
| `missing-entry-source` | `script` 放 `src/<入口同名>.ts/.js`（默认 `src/main.ts`）；`nsh` 放 `App.tsx` 与 `nsh.json` |
| `forbidden-import` / `unresolved-import` | `script` 禁止 Node 内建、`nsh`、TSX；只使用受控宿主方法，或改用 `nsh` 模板 |
| `script-load-failed` / `missing-runba-main` | 入口必须用 `defineCommand(...)` 安装 `globalThis.runbaMain` |
| `nsh-not-found` / `missing-sdk-dist` | 设置 `RUNBA_NSH_BIN`/`--nsh-bin`；确认套件 `sdk/packages/sdk/dist` 未被删除 |
| `invalid-nsh-config` | `nsh.json` 的 `capabilities.host` 只能为 `["runba.host"]`，`id` 与清单一致 |
| `permission-denied` | 对照清单权限、命令级收窄与 `--grant/--deny`；不要试图模拟未声明权限 |
| `package-layout` / `package-entry-type` | 包内只保留白名单文件；移除 `.nshc`、`.map`、源码、测试与可执行文件 |
| `host-bridge-unavailable` | 需要在外部构建/指定真实 `runba-plugin-host`（`--host-bridge` / `RUNBA_HOST_BRIDGE`）；参考桥只用于自动化测试 |
| `confirmation-required` / `invalid-isolated-root` | 非交互安装需 `--yes`；隔离根必须是系统临时目录内绝对路径 |

## 交付前检查

1. 运行 `runba check`、`runba test`、`runba dev --once`、`runba pack`、`runba inspect` 并保存输出。
2. 确认 `.runba` 条目仅包含 `plugin.json`、`README.md`、图标、声明的 `dist/*.js`、可选 `assets/`、`locales/`；不含 `.nshc`、`.map`、源码、测试、`package.json`。
3. 确认没有写真实插件/配置目录、没有联网/发布/提权；临时目录可清理。
4. 报告写明改动、命令、通过/跳过项与未覆盖范围（如 NSH 界面未在宿主面板渲染、未实机验证平台）。
