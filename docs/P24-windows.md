<!-- @author kongweiguang -->

# P24w Windows 发行打包与隔离验收（P24w2/P24w3/P24w4 返工）

2026-12-15 · [实施计划](../../../docs/实施计划.md) · [实施进度](../../../docs/实施进度.md) · [界面设计](../../../docs/界面设计.md) · [主仓入口](../README.md)

本文记录 Windows 发行接口 v1 在 P24w2 的返工及 P24w3 的签名封存闭环修复：P24w2 修复独立审查 P24r 第 1/5/8 项，去掉清单本机工具路径，补 VCRUNTIME 官方下载前置提示、正式签名门禁与插件市场说明；P24w3 修复 P24r2 第 3 项签名封存哈希循环，按“三件载荷先签、打包、setup 后签、仅已签有效且签名者/时间戳一致且 ZIP/载荷/清单一致才封存”收口，并只读联动 P24x2 最新接口。P24w2 只写 `packaging/windows/`、`dist/windows-x64/` 与本文件并在独立临时目录验收；P24w3 按派工只改 `packaging/windows/` 与本文件（未改 `dist/windows-x64/`），仅运行临时目录合成夹具正反测试；全程未改源码、共享文档、`target/soak`、用户注册表/开始菜单/桌面/配置，未触碰真实密钥/证书/凭据、旧安装包、桌面、其他仓、推送或提交。

## P25a Windows .runba 打开方式登记（P25gap 1）

### 1. 变更

- `packaging/windows/runba.iss` 仅在真实模式（所有条目 `Check: IsRealMode`；便携 ZIP 与测试模式完全不写注册表）为当前用户登记 `.runba` 打开方式：
  - `.runba\OpenWithProgids` 增加 `Runba.runba` 值，不写 `.runba` 默认值、不创建/写入 `UserChoice`、不使用 `ChangesAssociations=yes`，因此不覆盖用户已有默认程序或其它应用的打开方式；
  - 自建 ProgID `Software\Classes\Runba.runba`（名称 `Runba 插件包`、`DefaultIcon={app}\Runba.ico`、`shell\open\command` 固定为 `"{app}\runba.exe" "%1"`）；
  - `Software\Classes\Applications\Runba.exe`（`FriendlyAppName`、`SupportedTypes` 的 `.runba`、同一 `"{app}\runba.exe" "%1"` 命令）；
  - `Software\Runba\Capabilities` 的 `ApplicationName`/`ApplicationDescription`/`FileAssociations\.runba=Runba.runba` 与 `Software\RegisteredApplications` 的 `Runba` 值。
  - 卸载清理只移除 Runba 自己的值/键：`OpenWithProgids\Runba.runba` 用 `uninsdeletevalue`，`OpenWithProgids` 与 `.runba` 仅用 `uninsdeletekeyifempty`，自建 ProgID/Applications/Capabilities 用 `uninsdeletekey`，`RegisteredApplications\Runba` 用 `uninsdeletevalue`；不删除 `.runba` 根键默认值、`UserChoice`、共享键或其它程序值。
  - Inno 卸载按安装日志逆序撤销，因此 `.runba\OpenWithProgids` 三条安装条目按外层键→内层键→值排列（`.runba` keyifempty → `OpenWithProgids` keyifempty → `Runba.runba` uninsdeletevalue），卸载时先删值再逐层删除空键；静态测试同时校验该顺序并含换序负测。
- 统一入口命令为 `"{app}\runba.exe" "%1"`，即 Windows 向程序传入单个绝对 `.runba` 路径；宿主 CLI 侧统一接口 `runba <单个绝对.runba路径>`，已在运行实例的跨进程 open-file 转交由另人负责，本轮未改源码。
- `packaging/windows/files/README.txt` 同步说明安装版登记 .runba 打开方式、不覆盖用户选择、卸载只清本程序，以及便携版/测试模式不写注册表。
- 修复 `packaging/windows/verify.ps1` 第 1897 行尾随空格（未改其断言内容）。未操作 Git 暂存区（此前已暂存的 packaging/windows 保持原暂存状态）。
- 新增 `packaging/windows/test-file-association.ps1`：静态解析 `runba.iss`/README 契约，执行 9 个隔离负向内存变异（缺 `IsRealMode`、写入 UserChoice、`%*`、删除 `.runba` 键、换序清理条目、写 `.runba` 默认值、`ChangesAssociations=yes`、缺 Applications 命令、README 旧声明），并调用 ISCC 仅向系统临时目录临时编译检查语法后删除；不安装、不写注册表、不启动桌面/安装包。

### 2. 实测与限制

```powershell
cd C:\kong\personal-projects\runba\code\runba
pwsh -NoProfile -File packaging/windows/test-file-association.ps1
```

实测：**11/11 通过，exit 0**（1 项静态契约 + 9 项负向变异拒绝 + 1 项 ISCC 临时编译成功）；临时编译产物已清理，未写 `dist`、未操作注册表或桌面。

- **未真实验证**：按派工禁止安装到真实系统/操作注册表，本轮未实机验证 Windows 资源管理器“打开方式”显示、用户已有默认程序不被覆盖、真实真实注册表键值布局或双击拉起；需在 P25 干净测试账号/VM 中只读检查并人工确认。
- **宿主联动**：`"%1"` 与 Linux `%f`/macOS LaunchServices 统一向主程序传单个绝对 `.runba` 路径；主程序参数解析与已有实例转交由其他任务负责，本轮未改源码，真实双击等宿主实现完成后再做端到端验收。
- 便携版与测试模式不写注册表由所有条目 `Check: IsRealMode` 保证；即使 `.runba` 键在安装前已存在，卸载也只清空 Runba 自身值，不删除其他程序条目/用户选择，`.runba` 与 `OpenWithProgids` 仅在为空时删除。

## P24w4 测试卸载隔离根与 TEMP 变化防误删（P24r3 5）

### 1. 修复内容

- **绑定安装时专属隔离根**：测试模式安装时在安装时 TEMP（`TESTTEMP`）下创建唯一专属隔离根 `<TESTTEMP>\runba-isolated-<id>`（标识由进程号+系统 tick 及碰撞后缀生成），并在根内写入 `.runba-isolation-id`（`RUNBA_ISOLATION_ID=2` + `TOKEN=<id>`）；证明升级为 UTF-8 v2 六行格式：`RUNBA_MODE_PROOF=2`、`MODE=TEST`、`TESTTEMP=`、`TESTROOT=`、`TESTID=`、`TESTDATA=`。证明暂存文件在 `PrepareToInstall` 生成并回读，随 `[Files]` 事务复制到 `{app}\.runba-install-mode`。
- **禁止动态 TEMP 决定清理目标**：卸载器测试模式只从安装证明读取 `TESTTEMP`/`TESTROOT`/`TESTID`/`TESTDATA`；不再调用当前 `GetTestRoot()` 参与卸载路径判定。即使卸载时 TEMP 被改为另一目录（含指向虚构用户 AppData 的路径），清理目标仍只为 `<TESTROOT>\<TESTDATA>\Roaming\Runba` 与 `Local\Runba`，不会跟随当前 TEMP。
- **损坏/冲突/缺失一律拒绝**：`ReadModeProof` 严格校验 v2 六行 UTF-8、绝对路径、无父目录组件、`TESTROOT` 直接位于 `TESTTEMP` 下、目录名与 `TESTID` 一致、标识文件普通非重解析且 TOKEN 匹配；旧版 v1 测试证明、缺失、损坏、额外行、TESTDATA 穿越、旧 `.runba-testmode` 冲突、`MODE=INSTALLED` 配 `/TESTMODE=1`、标识缺失/不匹配均在测试模式卸载器初始化阶段返回 False 中止，不改动安装与数据。
- **避免主动选到真实 AppData**：新增 `IsUnsafeIsolationPath`，拒绝任何等于/祖先覆盖真实 `{userappdata}`/`{localappdata}`/`{userprofile}` 的路径，以及与真实 `AppData\Runba`/`LocalAppData\Runba` 任一方向重叠的路径；安装时 TEMP/安装目录、证明中的 TESTTEMP/TESTROOT、卸载目标 Base 都经过该安全检查，同时保留原有重解析点（`HasReparseComponent`/`TreeHasReparse`）阻断。真实模式 v1 证明和原有清理逻辑保持兼容。
- **升级复用绑定根**：测试模式覆盖安装时，若已有有效 v2 证明绑定同一安装时 TEMP 与同一 TESTDATA，则复用原专属隔离根与标识以保留数据；否则新建绑定根；安装失败只清理本次新建的根，复用旧根时不删除。
- 新增 `packaging/windows/test-uninstall-isolation.ps1`：只将现有 Release 三件作为 ISCC 临时安装包载荷（不运行 runba/便携），全部验证只在自建独立临时根与用例内虚构 `fake-user`/AppData 哨兵中静默执行安装/卸载。

### 2. 实测命令与结果

```powershell
cd C:\kong\personal-projects\runba\code\runba
pwsh -NoProfile -File packaging/windows/test-uninstall-isolation.ps1
```

实测：**13/13 通过，exit 0**；自建临时根与输出已清理，未触碰真实用户 AppData、真实注册表、桌面、凭据或 `dist/`。

| 用例 | 结果 |
|---|---|
| `positive_temp_change_clears_bound_root_not_fake_appdata` | 安装时 TEMP=自建 `install-temp`、`TESTDATA=AppData`；卸载时 TEMP 改为自建 `fake-user`（内含虚构 `AppData\Roaming\Runba` / `Local\Runba` 哨兵）。结果：exit 0、安装移除、绑定隔离根内 `AppData\Roaming\Runba`/`Local\Runba` 移除、绑定根标识保留、虚构 fake AppData 哨兵哈希不变（未按动态 TEMP 指向 fake AppData） |
| `positive_uninstall_default_preserves_bound_data` | 未传 `/CLEARDATA=1`：安装移除，绑定根内数据与 fake 哨兵均保留 |
| `positive_test_upgrade_reuses_bound_root` | 测试模式覆盖安装复用同一 `TESTROOT`/`TESTID`，数据保留；改变 TEMP 卸载仍只清理绑定根数据，fake 哨兵不变 |
| 9 个证明负向用例 | 证明缺失、旧 v1 证明、额外行、TESTDATA 穿越 `..\fake-user\AppData`、TESTROOT 篡改为虚构 fake AppData、标识文件缺失、标识 TOKEN 不匹配、旧 `.runba-testmode` 冲突、真实 `MODE=INSTALLED` 配 `/TESTMODE=1`：全部 exit 1，安装文件、绑定根数据、fake 哨兵与日志拒绝标记均保持不变 |
| `negative_reparse_blocks_bound_cleanup` | 绑定根数据子树内目录联接：卸载 exit 0 但清理被拒绝，绑定数据/fake 哨兵/联接目标哨兵保留 |

- `test-uninstall-isolation.ps1`、`verify.ps1`、`runba.iss` 语法/编译检查通过；`verify.ps1` 已同步 v2 证明与绑定根路径、升级根复用/回滚、证明负测和重解析用例，但本轮按派工不运行桌面/安装包全量 verify（未改 `dist/`）。
- P24w3 签名门禁 15/15 仍保持；本轮未修改 `signing-gate.ps1`/`test-signing-gate.ps1`。

### 3. P24w4 限制

- 本轮所有验证均在自建临时根与虚构哨兵 AppData 中，未使用真实用户路径作为 TEMP 或清理目标；未运行真实模式卸载/安装、真实桌面、注册表、便携程序或现有 dist 产物；测试安装包使用现有 Release 仅作载荷并输出到临时目录。
- 真实模式 `MODE=INSTALLED` 分支未变且仍未实机执行；测试模式证明格式升级为 v2，旧 v1 测试安装（P24w2/w3 产生的临时测试安装）不再允许清数据，符合失败关闭要求；正式发布验证与便携运行时 pending 状态仍按前文留待主控复跑。

## P24w3 签名封存闭环（P24r2 3）

### 1. 修复内容

- **消除哈希循环**：`packaging/windows/signing-gate.ps1` 改为区分“已封存”和“待封存过渡”状态。未封存时允许两类合法输入并校验其自洽性：
  1. **直接外部签名 setup 后未刷新**：清单 `artifacts.setup.sha256` 与 `SHA256SUMS.txt` 仍一致记录签名前 setup 哈希，当前 setup 已由外部签名为不同字节；
  2. **P24x2 已刷新**：`packaging/release/windows-refresh-hashes.ps1` 已把清单与 `SHA256SUMS.txt` 同步更新为签名后 setup 哈希，但 `signing.performed/verified=false` 且清单 setup 状态仍为 `NotSigned`。
  既非同步刷新后的当前哈希、又非彼此一致的签名前哈希时拒绝封存。默认正式校验（不带 `-SealAfterExternalSigning`）只接受已封存且一致的清单，未封存状态必须通过封存流程。
- **三载荷先签、setup 后签**：封存前强制校验三件载荷在清单中已记录 `authenticodeStatus=Valid`、载荷目录文件哈希/大小与清单一致且签名有效；setup 当前文件签名有效。所有四件都必须：Authenticode `Valid`、签名者主题/指纹精确匹配 `-ExpectedSubject`/`-ExpectedThumbprint`、带可信时间戳且时间戳主题/指纹非空合法。缺少/不匹配/未签/无时间戳均失败关闭。
- **ZIP/载荷与清单一致**：新增便携 ZIP 深层校验：ZIP 文件哈希/大小与清单和 SHA256SUMS 一致；固定六条目集合、空 `Runba.portable`、无 `Runba.cmd`/插件载荷；逐条流式 SHA-256 核对 ZIP 内三件与清单二进制及已签载荷目录完全一致；内部 `SHA256SUMS.txt` 与实际条目一致；外层 `SHA256SUMS.txt` 必须恰好两项且摘要一致。任一载荷/ZIP/清单/校验和不符即拒绝封存。
- **事务封存**：仅在全部校验通过后更新清单（setup 大小/哈希/签名状态、ZIP 大小/哈希、三件载荷签名状态、`signing.performed/verified/verifiedBy/verifiedAtUtc/signerSubject/signerThumbprint/timestampPresent/timestampSubject/timestampThumbprint`）与 `SHA256SUMS.txt`，写入后回读校验；写失败恢复原清单/校验和字节。已封存后再运行封存为幂等（字节不变），默认正式校验会重新核验签名/时间戳/ZIP/载荷/清单一致。
- **隔离测试夹具**：`-TestSignatureFixturePath` 仅用于系统临时目录内的合成产物与模拟公开签名记录，脚本强制产物/载荷/夹具路径都在系统临时目录且拒绝 `target/soak`，输出显著 `[TEST-FIXTURE]` 标记并在封存清单写 `signing.testFixture=true`；不接触真实密钥、证书、签名工具或真实产物，不是正式签名证据。
- 新增 `packaging/windows/test-signing-gate.ps1`：在独立临时目录生成合成三件载荷、ZIP、清单与夹具，执行正反测试并清理临时目录；不运行安装包、桌面或真实证书/签名。

### 2. 实测命令与结果

```powershell
cd C:\kong\personal-projects\runba\code\runba
pwsh -NoProfile -File packaging/windows/test-signing-gate.ps1

# 只读本地未签名校验与正式未配置失败关闭（真实 dist 产物未被修改）
pwsh -NoProfile -File packaging/windows/signing-gate.ps1 `
  -ArtifactsDir 'C:\kong\personal-projects\runba\code\runba\dist\windows-x64' -AllowUnsignedLocalTest
pwsh -NoProfile -File packaging/windows/signing-gate.ps1 `
  -ArtifactsDir 'C:\kong\personal-projects\runba\code\runba\dist\windows-x64'
```

实测结果：

- `test-signing-gate.ps1`：**15/15 通过，exit 0**。
  - 正向 `positive_direct_preseal_seal_verify_idempotent`：合成清单记录签名前 setup 哈希，替换 setup 为“签名后”字节（测试夹具模拟），封存 exit 0；清单/SHA256SUMS/签名者/时间戳/ZIP 字段断言通过；正式校验 exit 0；幂等再封存 exit 0 且清单/SHA256SUMS 字节不变。
  - 正向 `positive_p24x2_refresh_then_seal`：在临时合成目录调用 P24x2 `packaging/release/windows-refresh-hashes.ps1`（只读脚本，仅写临时目录）exit 0，随后本门禁封存 exit 0、正式校验 exit 0。
  - 负向 13 例全部 exit 1 且清单/校验和逐字节不变：载荷未签、setup 未签、签名者主题不符、签名者指纹不符、缺时间戳、时间戳证书指纹非法、载荷目录哈希与清单不符、ZIP 文件哈希与清单不符、清单/校验和 setup 哈希不一致、ZIP 内 exe 与清单/载荷不符（ZIP 与清单摘要本身自洽仍被拒）、ZIP 缺固定条目、已封存后篡改 setup、测试夹具位于系统临时目录外被拒。
- 真实 `dist/windows-x64`（本轮未改）只读检查：本地未签名模式 exit 0；无参数默认正式模式 exit 2（未配置签名者/载荷目录，失败关闭）；带伪造期望参数正式校验 exit 1，`dist/windows-x64` 全部文件哈希前后不变。
- `test-signing-gate.ps1`、`signing-gate.ps1` PowerShell 语法解析均为 0 错误；临时测试目录已清理。

### 3. 只读联动 P24x2 最新接口（不修改其文件）

读取到的 P24x2 最新接口文件及 SHA-256：`packaging/release/windows-sign.ps1` `8b196a0b…b9cb2`、`packaging/release/windows-refresh-hashes.ps1` `c6ff57ab…040`、`packaging/release/windows-evidence.ps1` `fad60dd6…f26`、`.github/workflows/formal-release.yml` `ff07da30…ced`、`packaging/release/release-check.mjs` `e0c78c24…42d`。

- 最新 workflow Windows 顺序为：`cargo xtask package --formal-release --build-only`（只构建三件）→ `windows-sign.ps1` 签三件 exe → `cargo xtask package --formal-release --prebuilt target/release` → `windows-sign.ps1` 签 setup → `windows-refresh-hashes.ps1` 刷新 setup 哈希 → `packaging/windows/signing-gate.ps1 -SealAfterExternalSigning` → `windows-evidence.ps1` 独立采集 Authenticode 证据 → `release-check.mjs artifacts --platform windows --mode formal --windows-evidence ...`。受保护环境变量为 `RUNBA_WINDOWS_SIGN_SUBJECT`、`RUNBA_WINDOWS_SIGN_THUMBPRINT`、`RUNBA_WINDOWS_TIMESTAMP_URL`（以及受控签名工具/存储开关），由 P24x2 签名交接脚本消费；本门禁只用其中的公开签名者主题/指纹作为命令行输入，不读取任何私钥或凭据。
- 兼容性结论：本门禁同时接受 P24x2 `windows-refresh-hashes.ps1` 刷新后的未封存状态和直接签名后未刷新的签名前哈希状态；因此 P24x2 现有 refresh 步骤可保留，不需要修改其脚本或 workflow 接口。封存后清单字段（`signing.performed/verified/verifiedBy/signerSubject/signerThumbprint/timestampPresent`、`artifacts.setup.authenticodeStatus=Valid`、三件载荷 `authenticodeStatus=Valid`、setup/ZIP 大小与哈希）与 `windows-evidence.ps1`/`release-check.mjs` 正式回读期望一致，测试中已断言这些字段。`windows-evidence.ps1` 仍会独立重新调用 `Get-AuthenticodeSignature` 核对 setup 与载荷并写证据，不能由本门禁的测试夹具或清单字段替代。
- 未改 P24x2 任何文件；其真实 runner、证书、时间戳服务和正式 workflow 仍未运行，不在本轮范围。

### 4. P24w3 限制与未覆盖

- 全部正向测试仅使用系统临时目录中的合成文件与模拟签名夹具（不接触真实密钥/证书/签名工具），不能作为真实签名、时间戳或正式发行通过证据；真实签名需发布负责人在受控执行器完成并由 `windows-evidence.ps1`/`release-check.mjs` 复核。
- 本轮按派工未改 `dist/windows-x64/`，现有 P24w2 产物仍为未签名本地构建且便携运行时待 P24h 重编复跑；现有 `verification.json` 仍是 P24w2 报告，未在 P24w3 重跑安装器/桌面。P24x2 workflow 的真实 Windows job 未运行。
- 本门禁不执行签名，不验证证书吊销/信任链以外的组织策略（`Get-AuthenticodeSignature` 状态 Valid + 主题/指纹/时间戳证书字段校验）；`-SealAfterExternalSigning` 的真实证书链/时间戳服务与 P24x2 外部证据采集留待真实正式环境。

## 一、交付物与哈希

从主仓根 `C:\kong\personal-projects\runba\code\runba` 使用当前已编译 Release 三件执行：

```powershell
pwsh -NoProfile -File packaging/windows/package.ps1 `
  -BinDir 'C:\kong\personal-projects\runba\code\runba\target\release' `
  -OutDir 'C:\kong\personal-projects\runba\code\runba\dist\windows-x64' `
  -Version 1.0.0 -Arch x64
```

当前 `dist/windows-x64/`（**用尚未重编的现有 Release 构建，便携运行时验收待复跑**）：

| 文件 | 字节 | SHA-256 |
|---|---:|---|
| `Runba-1.0.0-windows-x64-setup.exe` | 29,221,655 | `f6105cb5a625e38ab0e214a15b1856f81b2c4cb106b489bb2248cd4ce58ee775` |
| `Runba-1.0.0-windows-x64-portable.zip` | 38,932,797 | `44b426b197214b17db96eb33850ad83d01005fa351d76ac29ab0fbc8204e63f0` |
| `Runba-1.0.0-windows-x64-manifest.json` | 2,397 | `b958809f602536b2ff111fb44cf01033a23f1b168d98156edc33c7e010287323` |
| `SHA256SUMS.txt` | 203 | `5da8086690440461118904d6086a0cef87bc3b8cd0e7565981b151fff93b7995` |
| `verification.json`（28 项活动检查通过，1 项待复跑，verdict=pending） | 49,710 | `c7521228b44549b265d25700d3296ba5d28d67b2295ad722de7677b754036fb2` |

输入 Release 三件（未运行 Cargo 编译，哈希与 P23b 一致；**当前 Release 尚无 P24h 的 `Runba.portable` 支持**）：

| 二进制 | 字节 | PE machine | SHA-256 |
|---|---:|---|---|
| `runba.exe` | 86,743,552 | `0x8664` | `ba42c5cf231e0eb21b6628111de8ceb72a6734a2d2edc5a9ad901207cf503fe0` |
| `runba-script-worker.exe` | 1,638,400 | `0x8664` | `2c55688e9b6dfda0a7cf159ff19f8736083e548ce872eb06509a7d71a68697aa` |
| `runba-plugin-host.exe` | 10,029,056 | `0x8664` | `3bc678c9083aac26e01b2cf4a9205add26caf109977bcc3cd9e25481e198a065` |

**签名状态：未签名。** 安装包 `Get-AuthenticodeSignature` 为 `NotSigned`，清单 `signing.performed=false`、`verified=false`、`formalGate=packaging/windows/signing-gate.ps1`。本轮未调用签名工具、未访问证书存储/私钥/凭据，未下载或打包任何运行库。正式签名需发布负责人在独立授权环境完成后通过门禁。

清单已移除本机 `iscc` 路径（`manifest.iscc=false`、无 `C:\Users\...` 绝对路径）；`installerTool` 仅记录 `Inno Setup 6`。

### `packaging/windows/` 文件

| 路径 | 职责 |
|---|---|
| `package.ps1` | 发行 v1 入口：三件 PE 架构/版本校验、便携 ZIP、Inno 安装包、清单与 SHA256SUMS、OutDir 原子替换；清单不含本机工具路径 |
| `runba.iss` | Inno Setup 6.7 安装脚本：安装模式证明、卸载清数据失败关闭、路径重解析阻断、升级备份恢复、VCRUNTIME 前置提示、调试隔离故障注入（仅测试模式） |
| `signing-gate.ps1` | 正式签名门禁：三载荷先签、setup 后签；校验签名/时间戳/签名者/ZIP/载荷/清单一致后事务封存；支持 P24x2 refresh 过渡与直接预签名过渡；本地未签名如实校验；不接触私钥/凭据 |
| `test-signing-gate.ps1` | 签名门禁隔离正反测试：仅用系统临时目录合成产物与模拟签名夹具，不接触真实密钥/证书、桌面或安装包 |
| `test-uninstall-isolation.ps1` | 测试模式卸载隔离验收：用现有 Release 仅作载荷临时编 setup，在自建独立临时根与虚构哨兵 AppData 中验证 TEMP 变化不误删、绑定根/标识、证明负测、升级复用与重解析 |
| `test-file-association.ps1` | P25a `.runba` 打开方式静态契约、负向变异与 ISCC 临时编译检查（不安装、不写注册表） |
| `ChineseSimplified.isl` | 简体中文消息（与 Inno `Default.isl` 296 键一致，无重复） |
| `Runba.portable`（ZIP 根，由 `package.ps1` 生成 0 字节文件） | 便携标记，必须为 exe 同级普通空文件；不再提供 `Runba.cmd`、不覆盖环境变量 |
| `files/install-mode-installed.txt` | 真实模式安装证明模板（CRLF 精确 36 字节），由 `[Files]` 作为受跟踪文件安装为 `.runba-install-mode` |
| `files/README.txt` | 安装版/便携版双语说明，含未配置市场、官方保留 ID 本地导入限制、VCRUNTIME 官方提示、签名与校验说明 |
| `runba.ico`、`wizard-large.bmp`、`wizard-small.bmp`、`make-assets.ps1` | 图标与现代向导图及离线重绘脚本 |
| `verify.ps1` | 隔离验收：ZIP、运行时依赖、安装/覆盖升级/卸载保留与清数据、慢/失败、证明负测、重解析、升级中途回滚、VCRUNTIME、签名门禁；便携运行时入口按特征门控 |

## 二、P24w2 修复要点

### 1. 卸载清数据的可靠安装模式证明与失败关闭（P24r 1）

- 安装包写入受跟踪的 `.runba-install-mode`：
  - 真实模式由 `files/install-mode-installed.txt` 复制为 `RUNBA_MODE_PROOF=1\r\nMODE=INSTALLED\r\n`。
  - 测试模式在 `PrepareToInstall` 预检全部通过后于 Inno 暂存 `{tmp}\runba-mode-proof.txt` 生成 v2 绑定证明（P24w4：UTF-8 六行，含 `TESTTEMP`/`TESTROOT`/`TESTID`/`TESTDATA`；详见文首 P24w4 章节），随后由 `[Files]` 的 external 条目随安装事务复制进 `{app}`；生成/回读/类型/重解析校验失败时返回错误，安装前中止。证明文件不是安装完成后额外手写，安装失败/回滚由 Inno 事务处理。
- 卸载器严格解析证明（精确 CRLF、长度上限 512 字节、普通文件、拒绝重解析/目录、拒绝 `.runba-testmode` 旧标记冲突）：
  - `/TESTMODE=1` 时必须同时满足：证明严格为 `TEST`、`{app}` 位于当前隔离 `TEMP` 内且不等于 `TEMP`、路径无重解析组件、目标已安装文件无占用；任一不满足在 `InitializeUninstall` 直接返回 False，卸载器以非零退出且不删除任何安装/数据文件。
  - 不带 `/TESTMODE=1` 时仅当证明严格为 `INSTALLED` 才允许数据清理；证明缺失、损坏、冲突、旧标记存在或模式参数冲突时一律拒绝清除（`UninstallDataClearAllowed=false`），即使传入 `/CLEARDATA=1` 也只保留数据；测试标记误用绝不回退到真实用户目录。
  - 清理前对 Roaming/Local 两个目标目录同时做路径祖先链与整棵子树的重解析扫描（符号链接、目录联接等），任一异常整次拒绝清除；只接受以 `\Runba` 结尾的目录。测试模式只按证明中的安全相对 `TESTDATA` 在隔离 `TEMP` 下构造清理路径，绝不访问真实 AppData；真实模式仅限 `{userappdata}\Runba` 与 `{localappdata}\Runba`。
- 隔离负测（不运行任何旧版不安全卸载器）：在测试安装后分别制造 **标记缺失、证明头损坏、`TESTDATA=..\outside` 越界、标记为 `MODE=INSTALLED` 却传 `/TESTMODE=1`、有效测试标记加旧 `.runba-testmode` 冲突** 五种情况，全部以非零退出、安装文件与测试数据快照完全不变、日志含拒绝原因；恢复有效证明后才正常清理成功。另测目录内子目录联接与 `TESTDATA` 基目录联接两种路径重解析，均完成程序卸载但清理被拒绝，真实数据哨兵与联接目标哨兵均未被删除。

### 2. 卸载中途失败与升级故障恢复（P24r 8）

- Inno 文件替换中途失败已验证：仅靠 Inno 内置回滚不会恢复被覆盖的旧版本载荷（实测旧 `runba.exe` 变为新版本），因此在 `runba.iss` 增加显式升级事务保护：升级前将已安装的受跟踪文件（三件 exe、README、ico、模式证明、卸载器 dat/exe）备份到 Inno 暂存备份目录；`ssDone` 成功时清理备份；`DeinitializeSetup` 在未完成时按备份恢复旧二进制/卸载器/证明，缺失项删除新产物并清理备份。备份失败则在安装前拒绝，不修改目标。
- 测试专用 `/TESTFAULT=mid-install` 仅当 `/TESTMODE=1` 生效；在全部载荷（含卸载器更新和证明复制）完成后通过缺失 external 源触发 Inno 回滚与显式恢复。负测使用附加了唯一标记的 0.9.0 测试载荷（旧 `runba.exe` 哈希与最终不同），验证：中途失败退出 `5`、日志含 `Rolling back changes`、安装目录整树快照（含旧二进制/卸载器/证明）与用户数据快照逐字节恢复；移除故障后重试升级退出 `0`、载荷哈希为 1.0.0、数据保持，再卸载保留数据并移除安装。原“写入前锁定失败”用例保留；`PrepareToInstall` 冲突/越界仍退出 `7` 且无部分文件。

### 3. 便携入口改为 `Runba.portable` 空普通文件（P24r 5）

- 按 P24h 源码约定（`crates/desktop/src/cli.rs` 当前工作树已实现，尚未进入现有 Release 二进制）：便携 ZIP 不再包含 `Runba.cmd`，改为在根目录放入 0 字节普通文件 `Runba.portable`；不覆盖 `APPDATA`/`LOCALAPPDATA` 或任何环境变量。主程序检测同级空普通 `Runba.portable` 后使用 `StoragePaths::under_root(StorageEnvironment::Production, <exe_dir>/data)`，数据位于 `<exe_dir>\data\runba-production\{config,data,cache,logs}`，并保持真实系统索引与 Production 绑定。
- `verify.ps1` 已补好便携运行入口：先校验 ZIP 中 `Runba.portable` 为空普通文件、无 `Runba.cmd`、README 指引正确；检测解压后的 `runba.exe` 是否包含 `Runba.portable` 特征字符串。当前旧 Release 不含该特征，**按派工要求禁止运行真实便携启动**，只记录 pending（`verdict=pending`、退出码 `2`）。主控重编 Release 后，无需改脚本即可运行新入口：以私有桌面隐藏启动，使用隔离哨兵 `APPDATA`/`LOCALAPPDATA` 证明未被写入，预期生产布局 `<exe_dir>\data\runba-production\{config,data,cache,logs}`、SQLite 存在、零插件、无 `runba-test`、有序退出且 Job 无残留。传入 `-AllowPendingPortableRuntime` 只用于当前阶段核对其余活动检查（verdict=pass_with_pending，退出 0），不把待复跑项算作通过。

### 4. 清单去本机路径、VCRUNTIME 提示、签名门禁与 README

- **清单去本机路径**：`package.ps1` 不再写 `iscc` 字段；验收断言 manifest 无 `"iscc"` 且无用户绝对路径。
- **VCRUNTIME140 前置**：安装包 `PrepareToInstall` 检查 `{win}\System32\vcruntime140.dll` 或 `{sys}\vcruntime140.dll`；缺失时中止安装并显示/记录微软官方页面 `https://learn.microsoft.com/cpp/windows/latest-supported-vc-redist`（中英文提示均告知安装匹配架构的 Microsoft Visual C++ 2015–2022 Redistributable），不自动下载、不打包无授权软件。隔离负测用仅测试模式有效的 `/SIMULATEMISSINGVCRUNTIME=1` 触发：退出 `7`、目标目录未创建、日志含 `VCRUNTIME140.dll` 与官方 URL。
- **正式签名门禁**：`signing-gate.ps1` 的 P24w3 闭环见文首章节：默认正式校验只接受已封存且签名/时间戳/签名者/ZIP/载荷/清单一致的状态；`-SealAfterExternalSigning` 接受同步记录签名前哈希或 P24x2 refresh 后的签名后哈希两种未封存过渡，验证通过才事务封存清单与 SHA256SUMS；`-AllowUnsignedLocalTest` 只核对本地未签名状态如实标记。脚本不调用 signtool、不接触私钥/证书存储。验收实测本地模式退出 `0`、默认未配置正式模式退出 `2`（拒绝未签名发布）。
- **README 市场说明**：双语说明当前正式市场站点与公钥尚未配置，六款官方工具尚不能从正式市场获取；原版官方保留 ID 的本地包会被拒绝导入（`official-id-takeover`），需等待正式签名市场；第三方本地包可进入预检与权限确认但受来源/平台/权限限制。安装向导欢迎/完成文案同步改为不承诺当前可直接从市场获取插件。
- **保护旧输出**：打包先在独立临时目录生成并校验全部产物，再整目录原子替换 `OutDir`；失败不改旧 OutDir 的负测（错误架构触发退出 `1`，哨兵文件保留且无半成品）通过。最终重打前另将 P24w 初包备份到独立临时目录，未删除旧备份。

## 三、隔离验收命令与结果

```powershell
cd C:\kong\personal-projects\runba\code\runba

# 当前阶段（旧 Release，便携运行时待复跑）：28 项活动检查全过、1 项 pending，退出码 2
pwsh -NoProfile -File packaging/windows/verify.ps1 `
  -ArtifactsDir 'C:\kong\personal-projects\runba\code\runba\dist\windows-x64' `
  -BinDir 'C:\kong\personal-projects\runba\code\runba\target\release' `
  -Report 'C:\kong\personal-projects\runba\code\runba\dist\windows-x64\verification.json'

# 仅用于当前阶段核对除便携运行时外的活动检查（报告 verdict=pass_with_pending，退出 0）
pwsh -NoProfile -File packaging/windows/verify.ps1 `
  -ArtifactsDir 'C:\kong\personal-projects\runba\code\runba\dist\windows-x64' `
  -BinDir 'C:\kong\personal-projects\runba\code\runba\target\release' `
  -Report <临时报告路径> -AllowPendingPortableRuntime

# 正式签名门禁（当前本地产物只能做未签名如实校验；默认正式模式若不配置会失败关闭）
pwsh -NoProfile -File packaging/windows/signing-gate.ps1 `
  -ArtifactsDir 'C:\kong\personal-projects\runba\code\runba\dist\windows-x64' -AllowUnsignedLocalTest
```

最终 `dist/windows-x64/verification.json` 结果：**total=28，passed=28，failed=0，pending=1，verdict=pending，exit=2**；待复跑项为 `portable_fresh_zero_plugins_production_data_root`（当前 Release 无 `Runba.portable` 功能，已禁止真实便携启动）。同一构建在临时目录加 `-AllowPendingPortableRuntime` 运行时 28/28 活动检查通过、verdict=pass_with_pending、exit=0。

| 检查项 | 结果摘要 |
|---|---|
| 产物/哈希/清单/签名如实 | 4 文件齐全；SHA256SUMS 与清单一致；输入三件哈希/架构与清单一致；`NotSigned`、`signing.performed=false` |
| 清单无本机路径 | 无 `iscc` 字段、无用户绝对路径；`installerTool=Inno Setup 6` |
| 打包失败恢复 | 错误架构触发 exit=1，旧 OutDir 哨兵保留且无半成品 |
| 正式签名门禁 | 本地未签名如实校验 exit=0；默认正式门禁未配置 exit=2 拒绝未签名发布 |
| 双语资源 | 296 键与 Inno Default 完全一致，0 重复；中英文欢迎/市场/卸载/证明/VCRUNTIME 文案存在 |
| ZIP 与安全解压 | 6 条目精确匹配：三件 exe、空 `Runba.portable`、README、SHA256SUMS；无 `Runba.cmd`；内部/外部哈希一致；恶意 `../` 条目与截断 ZIP 拒绝且清理 |
| 运行时依赖 | 66 项导入 0 未解析；仅三件目录 `--version`/`--smoke`(14 项)/worker EOF/宿主桥 shutdown 全通过 |
| 已安装程序首启 | 真实 Production 环境（仅 APPDATA/LOCALAPPDATA 隔离重定向到临时根）隐藏启动，零插件、无 `runba-test`、数据布局正确、有序退出 |
| 测试模式安装 | exit=0；文件集（含 `.runba-install-mode`）与哈希/证明精确匹配；无快捷方式/注册表创建；HKCU Runba 键不变 |
| 覆盖升级与锁 | 锁定 worker 预检拒绝 exit=7，旧安装与数据快照不变；解锁重试 exit=0 数据保持；锁定卸载器 exit=1 完整保留 |
| 卸载保留/清数据 | 默认卸载 exit=0，安装移除，Roaming/Local 数据逐文件哈希一致；重建后 `/CLEARDATA=1` exit=0，安装与隔离 Roaming/Local Runba 目录移除 |
| 真实版本升级 | 0.9.0（旧 `runba.exe` 附加唯一标记）→1.0.0 exit=0，追加卸载日志、最终载荷哈希正确、数据保留、卸载保留数据 |
| 升级中途失败回滚 | `/TESTFAULT=mid-install` exit=5，日志含回滚，旧安装整树快照（含旧二进制/卸载器/证明）与数据完全恢复；重试 exit=0，数据保持，卸载正常 |
| 目标冲突/祖先/越界 | 目标文件名被目录占用 exit=7 无部分文件并可重试；父路径为文件 exit=7；TESTDATA/TEMP 根/隔离外目录 exit=7 |
| VCRUNTIME 官方提示 | 模拟缺失 exit=7、无文件创建，日志含 `VCRUNTIME140.dll` 与微软官方页面 URL |
| 卸载证明失败关闭 | 缺失/损坏/TESTDATA 越界/`MODE=INSTALLED` 与 `/TESTMODE=1` 冲突/旧标记冲突 5 例全部拒绝（非零退出、安装与数据快照不变），恢复有效证明后清理成功 |
| 路径重解析阻断 | 数据子树内目录联接与 TESTDATA 基目录联接两例均完成卸载但拒绝清理，数据与联接目标哨兵均保留 |
| 系统副作用与清理 | 测试前后 HKCU Runba 键不存在；私有桌面关闭，当前桌面前后均为 `Default`，Job 无残留 PID，临时根删除 |

## 四、待复跑、限制与对接

1. **便携运行时待主控重编后复跑（当前唯一 pending）**：`target/release/runba.exe`（SHA-256 `ba42c5cf…03fe0`）仍是 P24h 之前构建，不含 `Runba.portable` 检测；本轮未触碰真实便携运行。当前 `dist/windows-x64/Runba-1.0.0-windows-x64-portable.zip` 已含空 `Runba.portable` 与更新 README，但旧二进制不会启用便携数据根，**不能作为最终便携版交付**。主控重编符合 P24h 的 Release 三件后，重新执行 `package.ps1` 生成新 dist，再运行 `verify.ps1`（不带 `-AllowPendingPortableRuntime`）；预期便携入口自动运行并达到 exit=0、verdict=pass，同时按新哈希更新本文与清单/报告。
2. **真实模式系统集成未执行**：受不改注册表/开始菜单/桌面/配置限制，真实模式的 HKCU 卸载项、开始菜单/可选桌面快捷方式、Add/Remove Programs、真实 AppData 下的 `MODE=INSTALLED` 清理与交互卸载提示未实机执行；本轮负测均在 `/TESTMODE=1` 与隔离 TEMP 下验证证明/重解析/清理逻辑。真实静态证明文件内容与读取逻辑通过静态核对，需 P25 在专用测试账号/干净 VM 验证真实安装与交互卸载。
3. **正式签名未执行**：`signing-gate.ps1` 已通过 P24w3 临时合成夹具正反测试（15/15）与本地未签名/失败关闭核对；未持有证书、未调用签名工具、未生成真实签名产物，也未验证真实证书链/时间戳/封存流程（`-SealAfterExternalSigning`）。正式签名与发布权限归独立门禁。
4. **中途失败故障注入边界**：已验证“全部载荷替换后 external 源读取失败”的优雅中止回滚与显式备份恢复；未验证进程被强制杀死/断电瞬间的恢复（可能留下临时备份或混合安装，需重跑安装器/人工恢复），也未注入图标/注册表阶段真实失败（真实模式分支未执行）。测试专用 `/TESTFAULT=mid-install` 仅在 `TESTMODE=1` 下生效，真实模式恒为 False。
5. **VCRUNTIME 实际缺失未实删系统 DLL**：通过测试模式模拟参数验证提示与官方 URL；未在未安装 VC++ 运行库的干净 Windows 11 上实测真实前置失败或安装后首次启动，`VCRUNTIME140.dll` 仍为本机 System32 的 Microsoft 运行库。P25 干净环境需确认该前置，正式发行可考虑声明要求或由发行门禁处理（受仅接收三件 Release 产物限制，本轮未夹带运行库）。
6. **ARM64 与交互界面**：`runba.iss` arm64 分支仍仅编译层面可用，无 ARM64 Release/主机未实测；安装向导自定义图标/向导图与双语消息已通过 ISCC 编译和静态核对，未在交互桌面逐页视觉验收。
7. **市场配置**：README 已如实写明正式市场未配置与官方包本地导入限制；正式站点/公钥配置属 P24k 门禁，不在本轮范围。便携源码（P24h）在本轮工作树中并行修改但未重编，本包只按 P24h 约定准备入口与文档，不改其源码。
