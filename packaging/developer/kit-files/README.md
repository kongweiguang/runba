<!-- @author kongweiguang -->

# Runba 开发者离线套件 1.0.0

本套件对应 Runba 1.0、插件协议与 API **v1**，解包即可离线使用；不依赖 Runba 源码仓库、npm 公网或本机已有项目。只包含已构建的分发产物、三类模板、示例、开发 Skill 与简明文档，不包含用户配置、私钥、缓存、`node_modules`、Rust `target` 或正式宿主安装包。

## 环境要求

| 项 | 要求 |
|---|---|
| Node.js | **>= 24**（`runba` CLI 使用 Node 24 的 TypeScript 类型剥离与内置测试运行器） |
| `nsh` CLI | 可选；仅 `nsh` 运行时的 `build/check/test/pack/dev` 需要 **nsh 0.9.0**。将其加入 `PATH`，或设置 `RUNBA_NSH_BIN` / `NSH_BIN`，或在命令中传 `--nsh-bin <路径>`。本套件不捆绑 NSH 二进制 |
| 真实宿主桥 | 可选；`runba install` 的隔离安装试验需要外部 `runba-plugin-host`。本套件不包含宿主、worker 或安装器 |

## 目录

```text
.
├─ bin/                               runba / create-runba-plugin 启动脚本（.cmd 供 Windows，无后缀脚本供 Unix）
├─ docs/protocol-v1.md                协议 v1 简明参考；完整结构以 sdk/schema 与 sdk/data 为准
├─ kit.json                           套件与包版本清单
├─ sdk/                               @runba/contracts 1.0.0 分发产物（dist、schema、data）
│  ├─ packages/sdk/                   @runba/sdk 1.0.0（dist、README）
│  ├─ packages/ui/                    @runba/ui 1.0.0（src TSX、类型声明、theme.json、README）
│  ├─ packages/cli/                   @runba/cli 1.0.0（dist、README）
│  ├─ packages/create-runba-plugin/   create-runba-plugin 1.0.0（dist、内置模板副本、README）
│  ├─ templates/{action,script,nsh}/  三类最小模板源
│  ├─ examples/                       quick-links（action）、word-count（script）、note-panel（nsh）
│  └─ skills/runba-plugin-development/ 面向 Agent 的开发 Skill
└─ README.md
```

`sdk/` 根部就是 `@runba/contracts` 包；四个子包与它一起构成可独立解析的离线布局。`runba` CLI 会优先使用启动器设置的环境变量（`RUNBA_SDK_ROOT`、`RUNBA_UI_ROOT`、`RUNBA_CONTRACTS_ROOT`），未设置时也会按套件目录自动定位 `@runba/sdk`、`@runba/ui` 与 contracts，因此不需要在生成的插件工程里执行联网 `npm install`。

## 快速开始（PowerShell 7）

```powershell
# 进入解包后的套件根目录（以下假设当前目录即套件根）
$kit = (Get-Location).Path
$env:Path = (Join-Path $kit 'bin') + ';' + $env:Path

# nsh 运行时的本机 prerequisites（若 nsh 0.9.0 已在 PATH 可省略）
$env:RUNBA_NSH_BIN = 'C:\path\to\nsh.exe'

# 新建 script 插件（目标放在系统临时目录）
node .\bin\create-runba-plugin.mjs "$env:TEMP\runba-demo" --template script --id dev.example.demo --json
cd "$env:TEMP\runba-demo"

runba check . --json
runba test .
runba dev --command count --input "你好 Runba" --once
runba pack .
runba inspect dist/dev.example.demo-1.0.0.runba --json
```

不修改 `PATH` 时可直接调用套件启动器：

```powershell
node <解包目录>\bin\runba.mjs check <插件目录> --json
node <解包目录>\bin\create-runba-plugin.mjs <目标目录> --template action --id dev.example.links --json
```

Linux / macOS 同样可用 `node <解包目录>/bin/runba.mjs ...`，或把 `<解包目录>/bin` 加入 `PATH`。Windows 的 `.cmd` 与 Unix 的无后缀启动脚本只是转发到对应的 `.mjs` 启动器。

### 三类模板

| 模板 | 运行时 | 命令示例 | 构建产物 | 说明 |
|---|---|---|---|---|
| `action` | `action` | `runba dev --command copy` | 无 | 声明式 `copy-text` / `open-url`，不执行代码、权限必须为空 |
| `script` | `script` | `runba dev --command count --input "你好"` | `dist/main.js` | `@runba/sdk` 的 `defineCommand`，打包为自包含全局 JS，由 QuickJS 工作进程加载 |
| `nsh` | `nsh` | `runba dev --command panel` | `dist/main.js` | `@runba/sdk/nsh` + `@runba/ui`，调用真实 `nsh build`，只保留纯 JS 入口 |

示例位于 `sdk/examples/`：`quick-links`（action）、`word-count`（script，演示命令级权限收窄与复制动作）、`note-panel`（nsh，展示 `@runba/ui` 页面与 Toast）。示例同样可直接用套件 CLI 检查、测试与打包。

## CLI 常用命令

```text
runba check   [目录] [--json]
runba build   [目录] [--json]
runba test    [目录] [--json] [--grant <权限>]... [--deny <权限>]...
runba dev     [目录] [--json] [--command <id>] [--input <文本>] [--once]
runba pack    [目录] [--json] [--out <文件>]
runba inspect <包或目录> [--json]
runba install <包或目录> [--json] [--isolated-root <临时目录>] [--host-bridge <宿主桥>] [--yes]
```

- `check`：校验 `plugin.json` 与 v1 契约，并在内存或系统临时目录完成真实构建与加载探测；不写项目 `dist`。
- `test`：构建后执行契约冒烟与 `test/**/*.test.mjs`；`dev` 默认只授予安装时机权限，`test` 冒烟默认授予清单全部权限，均可用 `--grant`/`--deny` 调整，但不能模拟未声明的越权。
- `dev`：轮询目录热重载，`--once` 执行一次；`--json` 输出 NDJSON 事件流。`nsh view` 只验证真实 `nsh build` 产物，不在终端渲染界面。
- `pack`：只收录白名单文件（`plugin.json`、`README.md`、图标、声明的 `dist/*.js`、`assets/`、`locales/`），生成确定性 `.runba` ZIP；拒绝源码、测试、`.nshc`、`.map` 与可执行扩展名。
- `inspect`：只读静态解析包或目录，不执行包内代码。
- `install`：只通过真实 `runba-plugin-host` 在系统临时隔离根做预检/确认/健康检查试验；本套件不含宿主桥，缺失时会明确返回 `host-bridge-unavailable`。`--reference-bridge` 仅为自动化测试的静态参考桥，不是正式安装器。

生成项目的 `npm run check` / `npm test` / `npm run pack` 会调用 `runba`，请先把套件 `bin` 加入 `PATH`。CLI 不访问真实剪贴板、文件选择器、网络或系统通知；这些能力在 CLI 阶段由内存模拟返回允许/拒绝或 `unsupported`。

## 宿主安装接线契约

`runba install` 不直接写插件注册表，而是启动外部真实宿主桥 `runba-plugin-host`（`plugin-bridge --isolated-root <系统临时目录>`）完成统一预检、展示真实权限与差异、再确认安装并执行健康检查。CLI 默认从 `--host-bridge` / `RUNBA_HOST_BRIDGE` / 当前仓库构建产物或随安装固定路径定位宿主桥，缺失时返回 `host-bridge-unavailable`，不会回退 `--reference-bridge` 静态参考桥。正式安装请使用桌面 Runba 插件中心；完整协议、字段与边界见 `sdk/packages/cli/README.md`。

## 离线测试市场快照

离线六包与对应的**测试签名市场快照**单独打包交付，不在本开发套件内，也不会自动安装到用户环境。该快照仅用于离线联调、验签与宿主/插件测试：

- 使用公开测试密钥签名，目录下载地址为保留测试域 `https://cdn.runba.test/...`；
- 包含六款官方插件 1.0.0 的原始 `.runba` 字节（未改动、未重打包），清单摘要、版本、权限与目录一致；按 P24k 隔离快照约定放在 `artifacts/`，签名目录的 `/packages/<文件名>` 由宿主映射到该目录；
- 不是正式市场快照，不包含正式私钥，不得作为正式来源发布或预装。

## 精简范围与边界

- 套件只保留运行所需的已构建文件：`sdk/packages/ui` 仅带 TSX 源码与 `dist/*.d.ts`，不含上游示例构建缓存、`.nshc`、source map、测试或开发脚本；各包 `package.json` 去掉了原仓构建脚本与 `devDependencies`。
- 需要修改 SDK/协议或重新生成契约时，请在 Runba 主仓按 P14 流程构建；本套件中的分发产物不包含 TypeScript 构建依赖。
- 未包含：正式宿主程序、`runba-plugin-host`、`runba-script-worker`、NSH 编译器二进制、正式市场私钥、用户数据目录、全局命令链接或任何系统/注册表更改。
- 本机验证范围为 Windows 11 x64 + Node.js 24；macOS/Linux 的脚本仅按 POSIX 启动器提供，未在本套件验证。真实 NSH 界面渲染、系统 IME/剪贴板/文件对话框仍需在 Runba 宿主中验收。

更多细节见 `docs/protocol-v1.md`、各包 `README.md` 与 `sdk/skills/runba-plugin-development/SKILL.md`。
