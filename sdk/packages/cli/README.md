<!-- @author kongweiguang -->

# `@runba/cli` 1.0.0

Runba 插件开发命令行：在离线本机完成三类插件的目录开发、热重载、权限模拟、契约检查、测试、打包、静态检查和隔离安装试验。

- `action`：声明式动作，不执行代码。
- `script`：TypeScript 入口打包为**自包含全局 JS**（内联 `@runba/sdk`，无 `import/export`、无 Node/DOM 依赖、无 `.nshc`），由 P12 QuickJS 工作进程加载 `globalThis.runbaMain`。
- `nsh`：TSX 入口通过**真实 `nsh 0.9.0 build`** 生成 JS，只把 `bundle.js` 复制为 `dist/main.js`，排除 `bundle.nshc`、source map 与 `app.json` 等非包文件。

本包不重写协议 schema：CLI 构建时把 `sdk/src` 的 `@runba/contracts` 校验器编译到 `dist/vendor/contracts`，所有清单与回执校验复用 v1 同一来源。

## 构建与本地提供命令

仓库内不需要联网发布即可试用：

```powershell
cd C:\kong\personal-projects\runba\code\runba\sdk\packages\cli
npm run typecheck
npm run build
npm test                    # 构建 + 20 项测试；nsh 用例需 RUNBA_NSH_BIN 或 PATH 中有 nsh；真实桥已构建时追加真实宿主安装用例
npm run pack:check          # npm pack 到临时目录，解包后离线检查/打包/隔离安装（真实桥可用时用真实桥，否则测试显式走参考桥）
npm link                    # 可选：在本机提供全局 runba 命令（仅本地链接，不发布）
```

如果 `nsh 0.9.0` CLI 不在 `PATH`，执行 `nsh` 相关命令前设置：

```powershell
$env:RUNBA_NSH_BIN = "C:\path\to\nsh.exe"
```

`runba check/build/test/pack` 支持 `--nsh-bin <路径>` 覆盖环境变量。CLI 会在临时目录准备 NSH 构建所需的 `node_modules/@runba/{sdk,ui}` 映射（优先项目 `node_modules`、`RUNBA_SDK_ROOT`/`RUNBA_UI_ROOT`，其次仓库 `sdk/packages/{sdk,ui}`），不修改用户项目目录。

## 命令

```text
runba check   [目录] [--json] [--nsh-bin <路径>]
runba build   [目录] [--json] [--nsh-bin <路径>]
runba test    [目录] [--json] [--nsh-bin <路径>] [--grant <权限>]... [--deny <权限>]...
              [--skip-user-tests] [--timeout <毫秒>]
runba pack    [目录] [--json] [--out <文件>] [-o <文件>] [--nsh-bin <路径>]
runba inspect <包或目录> [--json]
runba install <包或目录> [--json] [--isolated-root <临时目录绝对路径>]
              [--host-bridge <runba-plugin-host 路径>] [--yes|-y]
              只通过真实 runba-plugin-host 的宿主统一预检/确认安装到系统临时隔离根；
              CLI 自身不写真实插件目录，默认定位真实宿主桥并在缺失时明确报错。
              正式使用请由桌面 Runba 插件中心导入 .runba 或从市场安装。
              测试专用参数 --reference-bridge 仅显式选择静态参考桥，不用于正式流程。
runba dev     [目录] [--json] [--command <命令ID>] [--input <文本>] [--context <种类>]
              [--grant <权限>]... [--deny <权限>]... [--interval <毫秒>]
              [--once] [--max-reloads <次数>] [--timeout <毫秒>] [--nsh-bin <路径>]
              [--dialog-confirm]
runba --version | --help
```

退出码：`0` 成功；`1` 构建/检查/测试/安装/命令失败；`2` 参数或确认前置错误。`--json` 时标准输出只有结构化 JSON（`dev` 为 NDJSON 事件流），错误时向标准错误写 `{"ok":false,"error":{"code","message","details"}}`。

### check

- 用 `@runba/contracts` 的 `validateManifest` 校验 `plugin.json`。
- `script`：在内存打包所有静态依赖并做 VM 加载探测，确认安装 `globalThis.runbaMain`，**不写项目 dist**。
- `nsh`：在临时目录调用真实 `nsh build` 校验 TSX 可构建并检查生成 JS 语法与外部导入边界，**不写项目 dist**；要求 `nsh.json` 的 `capabilities.host` 仅为 `["runba.host"]`。
- `action`：校验声明式动作与权限为空，无构建产物。

### build

- `script`：写入 `dist/main.js`；NSh 插件的可选 `instantEntry` 若存在则同时打包为独立脚本入口。
- `nsh`：调用真实 `nsh build` 后把 JS 写入 `plugin.json` 的 `entry`（通常 `dist/main.js`），不生成也不保留字节码文件。
- `action`：无产物。

### test

1. 先执行真实构建到 `dist/`。
2. 运行契约冒烟：
   - `action`：逐命令检查声明动作数量；
   - `script`：在 Node VM 沙箱中按 v1 Request 调用每个命令，自动选择命令接受的首个示例上下文，验证响应通过 `validateExchange`，宿主方法走权限白名单模拟；
   - `nsh`：验证真实 `nsh build` 产物存在；对 `instant` 命令用脚本沙箱执行 `instantEntry`；`view` 命令明确只做静态检查（不假装渲染 GPUI）。
3. 执行 `test/**/*.test.mjs|js|cjs` 与 `tests/**/*.test.mjs|js|cjs`（可用 `--skip-user-tests` 跳过），注入环境变量：
   `RUNBA_PROJECT_ROOT`、`RUNBA_DIST_DIR`、`RUNBA_PLUGIN_ID`、`RUNBA_PLUGIN_VERSION`、`RUNBA_PLUGIN_RUNTIME`。

`test` 冒烟默认授予清单全部权限（仍受命令级 `permissions` 收窄）；可用 `--grant`/`--deny` 覆盖，规则同 dev。

### pack

- 先执行构建并核对 `dist` 摘要与内存构建一致。
- 只收录 P11 允许的白名单文件：根 `plugin.json`、`README.md`、清单图标、`dist/` 中声明的入口 JS、`assets/`、`locales/`。不打包 `src/`、`package.json`、`test/`、lock 文件、`.nshc`、`.map`、原生库或可执行文件。
- 生成确定性 ZIP（固定时间戳、按路径码元排序、Deflate/Store 自动选择、CRC32 校验），默认输出 `dist/<plugin-id>-<version>.runba`。
- 写盘前用同一套 `readZip`/`validatePackageArchive` 回读校验，拒绝路径穿越、重复/大小写冲突、保留设备名、加密/符号链接条目、大小越界、入口缺失或二进制内容、清单不一致。

### inspect

- `.runba`：只读静态解析，**不执行包内任何代码**；输出清单、权限、大小/摘要、条目列表、警告。
- 源项目目录：读取清单与文件清单，提示是否尚未生成 `dist` 入口或存在禁止打包的 dist 残留（`.nshc`/`.map` 等）；不修改项目。

### install（隔离安装试验）

`runba install` 不直接写任何插件注册表或真实数据目录，也不是桌面插件中心的替代品：

1. 目录输入会先在系统临时目录打包成 `.runba`，文件输入直接使用该包。
2. 只定位并启动**真实宿主桥 `runba-plugin-host`**（按以下顺序）：
   - `--host-bridge <路径>`；
   - 环境变量 `RUNBA_HOST_BRIDGE`；
   - 当前仓库构建产物：从 CLI 安装位置向上查找含 `Cargo.toml` 的主仓根，检查 `target/debug/runba-plugin-host(.exe)`、`target/release/runba-plugin-host(.exe)`（以及 `CARGO_TARGET_DIR` 对应目录）；
   - 随安装发行的可信固定路径：CLI 脚本同目录 `runba-plugin-host(.exe)`、CLI 目录同级 `bin/runba-plugin-host(.exe)`；Windows `%ProgramFiles%\Runba\runba-plugin-host.exe`、`%LOCALAPPDATA%\Programs\Runba\runba-plugin-host.exe`；macOS `/Applications/Runba.app/Contents/MacOS/runba-plugin-host`、`/Applications/Runba.app/Contents/Resources/runba-plugin-host`；Linux `/usr/libexec/runba/runba-plugin-host`、`/usr/lib/runba/runba-plugin-host`、`/opt/runba/runba-plugin-host`。
   不扫描 `PATH`。找不到时返回 `host-bridge-unavailable`，明确提示 `cargo build -p runba-plugin-host` 或通过 `--host-bridge` / `RUNBA_HOST_BRIDGE` 指定，**绝不默认使用静态参考实现**。
3. 按 [宿主安装接线契约](../../README.md#宿主安装接线契约) 启动 `<host-bin> plugin-bridge --isolated-root <临时根>`（JS 路径用当前 Node 启动），通过 NDJSON 发送 `preflight`，展示真实权限、来源与权限差异。
4. 必须用户交互确认或显式传 `--yes`；确认时把宿主返回的完整 `required_approval` 原样传入 `confirm`，CLI 不会用空数组或默认批准替代。
5. 校验宿主回执的 `plugin_id`/`version` 与预检一致，且 `install_dir`/`data_dir` 位于本次隔离根并处于系统临时目录内。
6. 未提供 `--isolated-root` 时自动创建系统临时目录 `runba-cli-install-*` 并在输出中提示；显式隔离根必须是系统临时目录内的绝对路径，否则以 `invalid-isolated-root` 拒绝（退出码 2）。CLI 永远不解析或触碰真实配置/插件目录。

**测试专用静态参考桥**：只有显式传入 `--reference-bridge` 时才会使用随 CLI 分发的 `dist/isolated-host-bridge.js`（且不能与 `--host-bridge` 同时使用）。它只实现隔离协议与静态校验，回执 `health_checked: false`，输出 `hostBridgeKind: "reference"` 与警告文本；仅用于 CLI 自动化测试，不得用于正式流程，也不会被普通 `install` 默认选中。

**隔离安装与插件中心正式导入的区别**：

| 维度 | `runba install` 隔离安装试验 | 桌面 Runba 插件中心正式导入/市场安装 |
|---|---|---|
| 数据目录 | 系统临时隔离根 `<root>/runba-test/...`（P06 Test 布局） | 正式 Runba 数据目录（Production 布局） |
| 来源 | 本地 `.runba` 文件，来源固定标记为 `local` | 本地导入或经签名目录验证的市场版本，记录真实来源/目录序号 |
| 确认入口 | CLI 终端预览权限 + `--yes`/交互确认 | 插件中心图形化预检：权限说明、新增/移除差异、曾撤销权限、来源与警告 |
| 事务/生命周期 | 真实宿主桥 `runba-plugin-host` 在隔离根调用 P11 预检/确认并执行组合 P12/P13 健康检查 | 同一 P11 事务 + P16 管理界面，正式激活命令、更新回滚、禁用/卸载/修复与持久数据管理 |
| 可见范围 | 仅存在于本次临时隔离根，不会出现在真实启动器搜索、插件中心或持久设置中 | 正式注册命令，可在搜索/主窗口使用，重启后保留，接受正式权限管理 |
| 用途 | 插件开发/CI/验收、验证 `.runba` 预检与健康检查 | 用户日常正式安装与使用 |

正式使用本地构建的插件：打开桌面 Runba 插件中心 → 本地导入 `.runba` → 查看真实权限与来源 → 确认安装。CLI 的隔离安装结果不会、也不应被当作插件中心正式安装。

### dev

- 使用可中断轮询扫描项目目录（默认 300ms，`--interval` 最小 50ms），忽略 `dist`、`node_modules`、`.git`、`.nsh`、`.runba*`、`test/tests`；不依赖系统文件监控或跟踪。
- 每次变化触发完整构建；构建失败在监听模式记录 `reload 失败` 并继续等待下次修改；`--once` 时失败退出 1。
- `--command <id>` 指定要执行的命令：
  - `script` 与 `nsh` 的 `instant` 命令：加载新构建产物到干净 VM 沙箱，允许的宿主方法用内存替身模拟；打印脱敏 `[host] method -> ok/error(code)`，不打印调用参数和敏感正文；敏感输出只显示长度。
  - `action`：打印声明动作，不执行代码。
  - `nsh` 的 `view` 命令：重新构建真实 JS 并报告产物摘要，明确视图渲染由宿主 NSH 面板完成。
- `--input <文本>` 与 `--context <empty|text|json|number|date|expression|color|url|image|file|files>` 构造命令输入；未指定时按命令 `accepts` 选首个示例。
- `--json` 输出 NDJSON 事件：`permissions`、`reload`、`watch`、`command`、`host-call`、`script-log`。
- `--once` 构建（并执行指定命令）一次退出；`--max-reloads <n>` 累计 n 次成功重载后退出，方便自动化验证热重载。

## 权限模拟

权限列表与授予时机直接读取 vendored `@runba/contracts`：

| 模式/参数 | 行为 |
|---|---|
| `dev` 默认 | 只授予清单中 `grant=install` 的权限；`clipboard.read`、`clipboard.watch`、`files.open`、`files.save` 等 `grant=runtime` 权限默认拒绝 |
| `test` 冒烟默认 | 授予清单全部权限，便于跑通模板和示例；仍受命令级 `permissions` 收窄 |
| `--grant <权限>` | 显式放开已声明的运行时权限；可重复或逗号分隔；**未在 `plugin.json` 声明的权限直接报 `permission-not-declared`，不能模拟越权** |
| `--deny <权限>` | 从模拟集合移除已声明权限，用于验证拒绝路径；与 `--grant` 冲突报 `permission-conflict` |
| 命令级 `permissions` | 只收窄不扩张；`--grant` 放开某权限后，命令未申请的权限仍被拒绝 |

模拟宿主在 `call()` 前按 v1 `validateHostCallForRequest` 校验关联、方法参数和权限，返回结果也按 `validateHostCallResultForRequest` 复核。支持的内存方法：`app.info`、`platform.info`、`context.current`、`theme.current/subscribe/unsubscribe`、`storage.*`、`settings.*`、`logger.log`、`random.bytes`（仅安全随机）、`clipboard.readText/writeText/subscribe/unsubscribe`、`dialog.confirm`（默认 false，可用 `--dialog-confirm`）、`notification.show`、`window.hide/detach`。`files.*`、`clipboard.writeImage`、`network.fetch`、`command.invoke` 在权限通过后返回 `unsupported`，**开发模拟不访问真实剪贴板、文件选择器、网络或系统通知**。

## 调试教程

### 1. 新建并跑通最小流程

```powershell
# 主仓构建真实宿主桥（script/nsh 健康检查还需要 runba-script-worker，可同时构建 runba-script-runtime）
cd C:\kong\personal-projects\runba\code\runba
cargo build -p runba-plugin-host

# 仓库内本地提供 CLI
cd sdk\packages\cli
npm run build && npm link
cd C:\kong\personal-projects\runba\code\runba
node sdk\packages\create-runba-plugin\dist\cli.js "$env:TEMP\runba-tmp-demo" --template script
# 发布后可用：npm create runba-plugin my-plugin -- --template script

cd "$env:TEMP\runba-tmp-demo"
runba check --json
runba test
runba dev --command count --input "你好 Runba"
runba pack
runba inspect dist/dev.runba.runba-tmp-demo-1.0.0.runba
# 默认定位当前仓库 target/debug|release 的真实 runba-plugin-host，只写临时隔离根
runba install dist/dev.runba.runba-tmp-demo-1.0.0.runba --isolated-root $env:TEMP\runba-trial --yes
```

需要正式使用时，改在桌面 Runba 插件中心“本地导入”该 `.runba`，不要把隔离安装结果当作正式安装。

### 2. 排查构建/导入失败

- `missing-entry-source`：`script` 约定入口为 `src/<entry 同名>.ts/.js`（默认 `src/main.ts`）；`nsh` 需要根 `App.tsx` 与 `nsh.json`。
- `forbidden-import`：`script` 入口导入 Node 内建模块、`nsh` 或 TSX 会被拒绝。QuickJS 工作进程没有 `require`/`process`/`fs`/`fetch`/DOM/定时器，请改用 `ctx.host.*`；需要界面请使用 `nsh` 模板。
- `unresolved-import`：裸依赖必须安装到项目 `node_modules` 或在仓库内解析 `@runba/sdk`/`@runba/ui`；可设置 `RUNBA_SDK_ROOT`、`RUNBA_UI_ROOT`、`RUNBA_CONTRACTS_ROOT`。
- `script-load-failed`：入口打包后没有安装 `globalThis.runbaMain`。使用 `defineCommand({ ... })` 或 `export default` 导出一个函数。
- `nsh-not-found` / `missing-sdk-dist`：设置 `RUNBA_NSH_BIN`、`--nsh-bin`、`RUNBA_SDK_ROOT`，确保 `@runba/sdk` 已构建 `dist`。
- `invalid-nsh-config`：`nsh.json` 的 `capabilities.host` 必须且只能是 `["runba.host"]`；危险原生能力即使声明也不会被 Runba 授权，check 会提示警告。

### 3. 调试权限与宿主调用

```powershell
runba dev --command count --input "secret" --deny storage --once   # 预期 permission-denied
runba dev --command panel --grant clipboard.read --once            # 若清单已声明该权限
runba dev --command count --input "abc" --json --once              # 机器可读事件流
```

- 先看 `[dev] 权限模拟`：确认清单权限、命令收窄和 `--grant/--deny` 后的模拟集合。
- 再看 `[host]`：只显示方法名与结果/错误码，不显示参数正文，避免日志泄漏敏感数据。
- SDK 内置权限门可能先于宿主模拟报 `permission-denied`（例如 `defineCommand`/`createSDK` 的 `permissions` 已配置且未授予）；两种来源最终都归为 `permission-denied`。
- `runba test` 失败时错误明细会列出失败的命令与宿主错误码；可加 `--grant/--deny` 改变冒烟模拟，或用 `--skip-user-tests` 单独定位契约冒烟。

### 4. 调试 NSH 界面

- `runba dev --command panel` 只负责真实 `nsh build` 热重载与产物摘要；**它不渲染 GPUI 窗口**，不要用终端输出代替界面验收。
- 检查 `nsh.json` 的 `capabilities.host`、`id` 与清单一致；`@runba/sdk/nsh` 的 `createSDK()` 会从 `host.params` 读取关联字段，所有宿主调用经唯一 `runba.host` 通道。
- 真实 UI、剪贴板写入和焦点行为需在宿主 NSH 面板中验收；CLI 打包只包含 `dist/main.js` 等白名单文件，`.nshc`/`.map` 会被拒绝或忽略。

### 5. 排查打包与安装

```powershell
runba inspect dist/<id>-<version>.runba --json
# 先构建真实桥，或显式传 --host-bridge / 设置 RUNBA_HOST_BRIDGE
runba install dist/<id>-<version>.runba --isolated-root $env:TEMP\runba-trial --yes --json
# 仅自动化测试需要显式选择静态参考桥（不会默认使用）：
# runba install dist/<id>-<version>.runba --isolated-root $env:TEMP\runba-trial --reference-bridge --yes --json
```

- `host-bridge-unavailable`：CLI 未找到真实 `runba-plugin-host`；按提示先 `cargo build -p runba-plugin-host`，或传 `--host-bridge <路径>` / 设置 `RUNBA_HOST_BRIDGE`。不会回退到静态参考桥。
- `host-bridge-exited` / `host-bridge-protocol` / `host-bridge-timeout`：真实宿主桥异常退出、输出非协议内容、响应缺字段或超时；检查宿主桥日志与 P11 预检/确认实现。
- `package-layout` / `package-entry-type` / `entry-missing` / `manifest-invalid`：按 inspect 输出的 `code` 和明细修复；包根部只允许 `plugin.json`、`README.md`、图标，子目录只允许 `dist`（仅 `.js`）、`assets`、`locales`，并拒绝 `.nshc`/`.map`/可执行扩展名。
- `confirmation-required`：非交互安装必须显式 `--yes`，确认会批准预检展示的完整权限。
- `invalid-isolated-root`：隔离根必须在系统临时目录内且为绝对路径；CLI 拒绝写入真实目录。
- `preflight-stale` / `permissions-not-approved`：宿主桥在确认时复核包摘要与完整权限列表；重新预检或传完整权限。
- 正式宿主接线契约与隔离安装/插件中心导入的区别见 [SDK 文档的宿主安装接线契约](../../README.md#宿主安装接线契约)。

## 边界与未覆盖

- 本机实测环境为 Windows 11 x64 / Node 24 / pwsh 7；macOS/Linux 文件系统、进程与路径行为未实机验证。
- `runba dev` 的脚本执行是 Node VM 权限模拟，不是 P12 QuickJS 工作进程；打包产物仍以自包含全局 JS 为目标，并在 check/test 阶段通过 VM 加载探测。真实 P12/P13 运行由宿主集成后验收。
- `runba test` 的 NSH 用例只验证真实 `nsh build` 产物与静态边界，不启动 NSH AppView；真实界面/输入法/焦点在宿主面板验收。
- 真实宿主桥 `runba-plugin-host` 由主仓 `crates/plugin-host` 提供，需先构建或用 `--host-bridge` / `RUNBA_HOST_BRIDGE` / 随安装固定路径定位；测试专用静态参考桥只能通过 `--reference-bridge` 显式选择，不执行 P12/P13 运行时健康检查，不是正式安装器。
- `runba install` 只做临时隔离安装试验，不替代桌面插件中心正式导入/市场安装；正式安装结果只由插件中心/P11 生产事务产生。
- 本机用主仓 `target/debug/runba-plugin-host` 真实宿主桥验证了三类模板的隔离预检/确认/健康检查与独立 tarball 离线消费；正式插件中心的本地导入/市场安装 UI 与 production 存储不在本 CLI 验收范围。
- `stripTypeScriptTypes` 在 Node 24 会向 stderr 输出一次 `ExperimentalWarning`，不影响 stdout 的 JSON 报告。
