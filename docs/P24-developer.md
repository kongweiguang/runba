<!-- @author kongweiguang -->

# P24d 开发者与离线测试发行材料（P24d2 续派）

2026-12-15 · [主仓入口](../README.md) · [实施计划](../../../docs/实施计划.md) · [实施进度](../../../docs/实施进度.md) · [CLI 文档](../sdk/packages/cli/README.md)

前置：P03 v1、1.0.0，P14/P15/P17，六款官方包 38/38 已验收；P24d 初包已核对 ZIP。本轮为 P24d2 续派，只在主仓 `packaging/developer/`、`dist/developer/`、`docs/P24-developer.md`、`sdk/packages/cli/`（仅 sourceURL 问题及对应构建/测试）与系统临时目录内工作；未改其他仓、六包字节或签名、生产数据或系统；未提交/推送/发布；未触碰 `target/soak` 或其进程。

## 一、本轮改动

### 1. 离线市场按 P24k 隔离快照布局统一为 `artifacts/`

- 离线 ZIP 内目录由 `packages/` 改为 `artifacts/`，与主仓 P24k `crates/plugin-center/src/isolated_snapshot.rs` 约定一致：
  - 根目录固定入口：`catalog.json`、`catalog.json.minisig`、`public-key.txt`；
  - 六包位于 `artifacts/<plugin-id>-<version>.runba`；
  - 签名目录中的下载 URL 保持 `https://cdn.runba.test/packages/<文件名>` 不变，宿主按 `/packages/<文件名>` 映射到本地 `artifacts/<文件名>`。
- `catalog.json`、`catalog.json.minisig`、`public-key.txt` 与六个 `.runba` 字节原样复用/复制，**未改签名、未改六包、未重打包**；源产物仍为 `../runba-plugins/dist/artifacts` 与 `../runba-plugins/dist/reports/official-market`。
- `expected.json` 仅将本地 `artifact` 字段适配为 `artifacts/...`（摘要、版本、命令、探针等原样保留，不参与签名）；`test-market.json` 增加 `layout: { artifactDirectory: "artifacts", catalogDownloadPrefix: "/packages/" }` 与 `artifacts` 清单；`README.md` 同步说明。
- 验证同时断言：ZIP 内不存在旧 `packages/` 目录；签名目录 URL 仍以 `/packages/<文件名>` 结尾；本地 `artifacts/` 六包与签名目录/`expected.json` 的摘要、大小、版本、运行时、权限一致；每包经 CLI `inspect` 前后字节不变。

### 2. `packaging/developer/package.mjs` 失败安全与仅替换自有文件

- 删除开头 `fs.rmSync(OUT_ROOT)`；完整打包、验证、报告与校验和先在独立系统临时目录和内存中生成，全部成功后才进入输出提交阶段。
- 新增 `replaceGeneratedFiles(outRoot, deliverables)` 事务式替换：
  - 仅允许写入固定 5 个自有文件：`runba-developer-kit-1.0.0.zip`、`runba-offline-test-market-1.0.0.zip`、`MANIFEST.json`、`verification.json`、`SHA256SUMS`；不删除、不覆盖无关文件/目录；
  - 拒绝输出根为符号链接/文件；拒绝覆盖目录/符号链接等同名目标，预检失败时不改任何文件；
  - 新内容先写输出目录内 `.p24d-stage-*` 暂存区，逐项备份旧文件再改名替换；任意一步失败逆序删除新文件、恢复旧备份并清理暂存区；若回滚不完整则保留暂存备份并报告路径，避免二次丢失；
  - 成功后不残留暂存目录；失败前置/中途均保留上一版和无关文件。
- 导出 `runPackaging(options)` 与 `replaceGeneratedFiles` 供回归测试；`main()` 仅在直接执行时运行，导入测试不触发打包。新增 `runPackaging` 测试注入点（仅函数选项，不暴露 CLI 参数），用于验证失败不触碰既有输出。
- 新增回归 `packaging/developer/test/package.test.mjs`（4 项，全部通过）：成功替换保留无关文件；中途失败逆序回滚并恢复旧文件/清理新文件；拒绝覆盖目录目标且不改旧文件；`runPackaging` 前置失败不触碰既有输出与无关文件。

### 3. 脚本包 `sourceURL` 绝对路径问题与可复现修复

- 核实属实：`sdk/packages/cli/src/script-bundle.ts` 的 `stripTypes` 将绝对 `filePath` 传给 Node `stripTypeScriptTypes({ sourceUrl: filePath })`，会生成 `//# sourceURL=C:\...\src\main.ts`，导致：
  - 打包产物泄露主机绝对目录/临时路径；
  - 相同源码放在不同绝对路径下构建的 `dist/main.js` 与 `.runba` 字节不同。
- 从生成源头修复（仅改 `sdk/packages/cli`）：
  - 新增 `sourceUrlForModule(root, filePath, moduleId)`：项目内模块写相对模块 ID（如 `src/main.ts`），包内依赖写 `pkg:` ID，外部兜底只写 `external/<basename>`，绝不输出盘符/绝对路径；
  - `stripTypes` 改用该稳定 sourceURL，保留 `//# sourceURL=` 形式供 dev 堆栈定位源文件，不破坏调试；
  - 重新构建 `sdk/packages/cli/dist`（72 个文件，改写 6 个 contracts 引用）。
- 新增回归 `sdk/packages/cli/test/source-url.test.mjs`：同一模板放在两个不同绝对路径下，断言 `dist/main.js` 与 `.runba` 字节/摘要完全一致、含 `//# sourceURL=src/main.ts`、不含项目绝对路径或盘符 URL，并验证 `dev --once` 仍可执行命令。
- 修复后重打，开发套件与离线市场 ZIP、`MANIFEST.json`、`verification.json`、`SHA256SUMS` 连续两次运行完全一致。

### 4. 文档相对路径与避免过期摘要

- `docs/P24-developer.md` 共享计划/进度链接修正为 `../../../docs/实施计划.md`、`../../../docs/实施进度.md`（从 `code/runba/docs/` 出发正确指向工作区 `runba/docs/`）；主仓入口保持 `../README.md`。
- 套件内复制 CLI README 的 SDK 根链接原为 `../../README.md`（套件未复制 SDK 根 README），打包时统一改写为 `../../../README.md#宿主安装接线契约`；套件根 `README.md` 新增同名小节，链接可解析。
- `package.mjs` 新增 Markdown 相对链接检查：组装套件、离线市场文档、解包后的套件/市场以及主仓 `docs/P24-developer.md` 均验证本地相对链接目标存在；链接失效会阻止提交输出。
- 本文件不再内嵌会随重打变化的归档/清单/验证报告摘要或大小；当前准确值请以 `dist/developer/SHA256SUMS`、`dist/developer/MANIFEST.json`、`dist/developer/verification.json` 与离线市场内 `test-market.json` 为准。离线市场签名目录摘要/签名摘要与六包摘要属不可变输入，仍以源报告和市场快照文件为准。

## 二、交付物

### 开发套件与离线测试市场（`dist/developer/`）

| 文件 | 说明 |
|---|---|
| `runba-developer-kit-1.0.0.zip` | 独立离线开发套件：`@runba/contracts`、`@runba/sdk`、`@runba/ui`、`@runba/cli`、`create-runba-plugin`（均 1.0.0，协议 v1）、三类模板、三示例、开发 Skill、简明文档、Windows/Unix 启动器；已刷新为修复 sourceURL 后的 CLI 构建 |
| `runba-offline-test-market-1.0.0.zip` | 离线六包 + 测试签名市场快照：根目录 `catalog.json`、`catalog.json.minisig`、`public-key.txt`、`expected.json`、`README.md`、`test-market.json`，六包位于 `artifacts/` |
| `MANIFEST.json` | 交付清单：两个归档摘要/大小、套件与市场全部文件路径/大小/SHA-256/权限、`artifactDirectory: "artifacts"`、`catalogDownloadPrefix: "/packages/"`、验证报告摘要 |
| `verification.json` | 本次真实解包验证的结构化证据（无临时绝对路径），含 `market.p24kSnapshotLayout=true`、`market.artifactDirectory="artifacts"` |
| `SHA256SUMS` | 上述四个文件的 SHA-256 校验和（格式 `<hash>  <file>`，不含自身） |

`dist/developer/` 被主仓 `/.gitignore` 的 `/dist/` 规则忽略；交付物保存在磁盘，不随普通提交进入仓库。当前摘要/大小不在此文件硬编码，避免记录过期摘要。

### 离线六包（快照内 `artifacts/`，与源产物字节一致）

| 插件 ID | 版本 | 运行时 | 权限 |
|---|---|---|---|
| `runba.calculator` | 1.0.0 | nsh | `clipboard.write`, `storage` |
| `runba.clipboard` | 1.0.0 | nsh | `clipboard.read`, `clipboard.watch`, `clipboard.write` |
| `runba.code-helper` | 1.0.0 | nsh | `clipboard.write`, `files.open`, `files.save` |
| `runba.json-editor` | 1.0.0 | nsh | `clipboard.read`, `clipboard.write`, `files.open`, `files.save` |
| `runba.password` | 1.0.0 | nsh | `clipboard.write`, `random` |
| `runba.qrcode` | 1.0.0 | nsh | `clipboard.read`, `clipboard.write`, `files.open`, `files.save` |

市场签名元数据：`sequence: 1`、trusted comment `runba-market catalog sequence=1`、key id `D5BE4E41EF38FB79`（公开测试公钥）；`test-market.json` 显式 `testOnly: true`、`official: false`。测试专用，不是正式市场，不预装、不冒充正式。

### 代码与文档变更文件

- `packaging/developer/package.mjs`
- `packaging/developer/kit-files/README.md`（宿主安装接线契约小节、artifacts 说明）
- `packaging/developer/market-files/README.md`（artifacts/ 与 P24k 映射说明）
- `packaging/developer/test/package.test.mjs`（新增回归）
- `docs/P24-developer.md`（本文件）
- `sdk/packages/cli/src/script-bundle.ts`（sourceURL 相对化）
- `sdk/packages/cli/test/source-url.test.mjs`（新增回归）
- `sdk/packages/cli/dist/`（由 `npm run build` 重新生成，随套件分发）

## 三、实测命令与证据

环境：Windows 11 x64、PowerShell 7.7.0、Node.js v24.18.0、npm 11.16.0；`nsh 0.9.0 (24aaed6)` 位于系统临时目录并通过 `RUNBA_NSH_BIN` 注入（未安装到系统）。

### 1. CLI sourceURL 修复与全量验证

```powershell
cd C:\kong\personal-projects\runba\code\runba\sdk\packages\cli
$env:RUNBA_NSH_BIN = "$env:TEMP\nsh-0.9.0\nsh\bin\nsh.exe"
npm run verify
```

结果：typecheck 通过；构建 72 个文件/改写 6 个 contracts 引用；**21 项测试全部通过**（原 20 项 + 新增 sourceURL 回归，含 nsh 真实构建与两绝对路径一致断言）；`pack:check` 通过（离线 tarball 消费、action/script/nsh 模板 check/test/dev/pack/inspect/install；本机存在仓库构建的真实宿主桥时按其现有流程使用）。修复后解包套件实测入口仅含 `//# sourceURL=src/main.ts`，不含临时绝对路径。

### 2. 打包输出失败保护回归

```powershell
node --test packaging/developer/test/package.test.mjs
```

结果：4/4 通过（成功保留无关文件、失败中途回滚恢复、拒绝覆盖目录目标、`runPackaging` 前置失败不触碰旧输出）。

另在独立系统临时目录执行函数级实测：预置上一版五个自有文件、无关文件 `unrelated.txt` 与嵌套 `nested/keep.txt`，运行完整 `runPackaging({ outRoot: tempOut })` 后：
- 五个自有文件全部更新为新版本，无关文件内容保持不变，无 `.p24d-stage-*` 残留；
- 再以 `failBeforeVerify: true` 注入前置失败，抛出错误后上一版五个文件内容逐字节未变、无关文件未变；
- 输出 `{"fullRerunPreservedUnrelated":true,"failurePreservedPrevious":true,...}`。

### 3. 实际重打与确定性

```powershell
cd C:\kong\personal-projects\runba\code\runba
node packaging/developer/package.mjs
```

结果：`P24d 打包与独立解包验证通过`；开发套件 287 文件、离线测试市场六包位于 `artifacts/`、模板验证 `action, script, nsh`。连续两次运行 `SHA256SUMS` 逐字节一致（`deterministic_rerun=True`），修复 sourceURL 后不再出现验证报告随临时路径漂移。

脚本内部独立临时目录解包验证通过项：清除 `RUNBA_*`/`NODE_PATH`/`NODE_OPTIONS` 后导入套件 contracts/SDK/UI；启动器版本、Windows `.cmd` 与 `PATH` 解析；三模板创建→检查（不写 dist）→测试（契约冒烟 + 用户测试）→`dev --once`→打包白名单→`inspect`；缺失宿主桥返回 `host-bridge-unavailable`；三示例 `check`；套件与市场 Markdown 链接校验；市场签名/全局签名复验、六包 `artifacts/` 布局与字节不变检查。

### 4. 独立 `Expand-Archive` 复核

用 PowerShell `Expand-Archive` 将最终两个 ZIP 解到独立临时目录（不依赖脚本内置解包器）：

- 离线市场根目录含 `catalog.json`、`catalog.json.minisig`、`public-key.txt` 与 `artifacts/*.runba`，无 `packages/` 目录；`catalog.json` 六个下载 URL 仍为 `https://cdn.runba.test/packages/...`，与 `test-market.json` 的 `artifactDirectory: "artifacts"`、`catalogDownloadPrefix: "/packages/"` 及 P24k 的 URL→本地路径映射一致；
- 解包套件内 CLI 直接运行生成的 script 包入口只含 `//# sourceURL=src/main.ts`，无临时绝对路径；CLI README 链接指向套件根 README 的“宿主安装接线契约”小节；
- 测试临时目录已清理。

## 四、未覆盖与阻塞

1. **P24k 宿主联调**：本轮按 P24k `isolated_snapshot.rs` 的目录契约与 URL 映射构造并静态/CLI 验证快照布局；未在本轮重新编译或运行 P24k 宿主/插件中心或其隔离快照集成测试（属 P24k/P25 范围）。
2. **平台**：仅 Windows 11 x64 / PowerShell 7.7 / Node 24.18.0 实测；套件内 POSIX 启动脚本与 Linux/macOS 行为未实测。
3. **外部依赖**：套件不捆绑 `nsh 0.9.0`、`runba-plugin-host`、`runba-script-worker` 或正式桌面程序；`nsh` 模板/示例验证依赖外部 nsh CLI（缺失时打包脚本记录跳过并警告，不伪造）；`runba install` 真实隔离安装成功路径未在本套件验证，已验证缺失宿主桥错误路径。
4. **界面/系统能力**：CLI 对 NSH view 只验证真实 `nsh build` 产物，不渲染 GPUI；真实输入法、焦点、剪贴板/文件/通知需宿主验收，未在本轮重跑。
5. **正式发行**：离线市场为公开测试密钥与 `cdn.runba.test` 测试域的测试快照，不是正式市场/正式签名；未做正式站点、代码签名、公证、升级/卸载全链路。
6. **sourceURL 范围**：修复并验证的是 script 打包器写入 TypeScript 的 `//# sourceURL` 绝对路径问题；未改其它 SDK/CLI 行为或 nsh 编译器产物。当前无 SDK 缺文件或阻塞项。
