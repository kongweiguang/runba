<!-- @author kongweiguang -->

# P25e / P25e2 Windows 成品验收工具与实测记录

2026-12-15 · [主仓入口](../README.md) · [实施计划](../../../docs/实施计划.md) · [实施进度](../../../docs/实施进度.md) · [界面设计](../../../docs/界面设计.md) · [P24 Windows 发行](P24-windows.md) · [P24 宿主隔离入口](P24-host.md) · [P24 市场隔离快照](P24-market.md)

本页记录 P25e 的 Windows 成品黑盒验收工具（`tests/release/windows/`）和 P25e2 对最终 Windows x64 成品的真实隔离全链路回归。最终成品输入：

- `dist/windows-x64/Runba-1.0.0-windows-x64-setup.exe`：SHA-256 `03cd7017fa9f8c90ecaad1072c8292fcc6717bd89e4da7eb5f6ebf2f831888aa`
- `dist/windows-x64/Runba-1.0.0-windows-x64-portable.zip`：SHA-256 `9ff2e7e1a75360103a570be8f7fd6120311775be2db976d8c114bb53bb9fb23f`
- `dist/developer/runba-offline-test-market-1.0.0.zip`：六个原 ID 公开测试市场（测试公钥 keyId `D5BE4E41EF38FB79`，catalog SHA-256 `ebdb10f6179c6ea3bb6379719d817f73a457cf5e062e044918e0dc3c4194c8ef`，快照文件摘要 `521db10c858a6e0f42fac09f6d92de5886f3e18b38592ef7c6bb404da2cae19f`）

## 一、本次实测结论

| 实测入口 | 结果 | 核心证据 |
|---|---|---|
| 工具自测 `selftest.ps1` | **18/18 PASS**，退出码 0 | `target/p25/selftest-report.json`，SHA-256 `6ef23d52bc444f289e53c7dca301e902a67c6193262cbf7175f83945c145d525` |
| 最终产物安装包 TestMode 全链路 | **24 项全部通过**（24 pass / 0 fail / 0 pending），退出码 0，`verdict=pass` | 报告 `target/p25/p25e2-main/report.json`，报告 SHA-256 `7642b6bc4d765579c4b0114aedfcec35bd8a29b8697a8a755a69aa77c4277f96`；证据 `target/p25/p25e-20261214202336-pid88700-c84af067/evidence`；35 张真实成品截图全部非空白 |
| 最终便携 ZIP 全链路 | **24 项检查全部非失败**（23 pass + 1 skip，跳过项为按输入模式不卸载宿主），退出码 0，`verdict=pass` | 报告 `target/p25/p25e2-portable/report.json`，报告 SHA-256 `b32712cf3b9e3d1649cdd411fd289799a5212a877e478aef5c794c4cf4e86497`；证据 `target/p25/p25e-20261214202157-pid15892-c830ea7b/evidence`；35 张成品截图全部非空白 |
| 给定隔离安装目录全链路 | **23 项检查全部非失败**（22 pass + 1 skip，跳过项为按输入模式不卸载宿主），退出码 0，`verdict=pass` | 报告 `target/p25/p25e2-installdir/report.json`，报告 SHA-256 `4ab84c7a6b492f3bcdac9efdc9600671c7866ac71d10859827fba3a872980519`；证据 `target/p25/p25e-20261214202523-pid85044-876082f9/evidence`；35 张成品截图全部非空白 |

三套真实成品运行都使用 `--isolated-root <自建临时根> --profile <唯一 profile> --test-market <解包测试快照>`，数据只落在各自临时隔离根；`--hidden` 启动、真实 `runba.exe / runba-script-worker.exe / runba-plugin-host.exe` 三件参与，未使用任何编译专用验收入口。三套运行结束后隔离根、解包市场、沙箱、临时安装目录、Inno `runba-isolated-*` / `is-*.tmp` 均已清理，仅保留 `evidence/` 证据目录与 `report.json`（TestMode 安装模式最终清理 `removed=9/9`，便携与安装目录模式 `removed=6/6`）。发行三件 SHA-256 运行前后不变；测试市场快照整目录摘要运行前后不变。

未发现阻断上述验收清单的产品缺陷。P25e2 过程中遇到并修复的是验收脚本自身问题（见第四节），不要求修改生产源码或包装。仍需主控关注的未覆盖边界见第七节。

## 二、复跑入口与参数

要求 Windows 11 x64、PowerShell 7、Python 3（只读 SQLite 状态）和 Node 24（调用既有 `packaging/release/release-check.mjs`）。所有输入产物只读，脚本自身只写 `target/p25/<runId>`（证据与报告）和运行期临时隔离目录。

```powershell
# 工具自测（只启动合成 WinForms 窗口，不运行成品/安装器）
pwsh -NoProfile -File .\tests\release\windows\selftest.ps1 `
  -Report .\target\p25\selftest-report.json

# A. 最终发行产物目录：发行 v1 校验 + 安装包 TestMode 安装/卸载
pwsh -NoProfile -File .\tests\release\windows\run.ps1 `
  -ArtifactsDir 'C:\kong\personal-projects\runba\code\runba\dist\windows-x64' `
  -TestMarketZip 'C:\kong\personal-projects\runba\code\runba\dist\developer\runba-offline-test-market-1.0.0.zip' `
  -Report 'C:\kong\personal-projects\runba\code\runba\target\p25\p25e2-main\report.json'

# B. 最终便携 ZIP：校验白名单/内部校验和/零字节 Runba.portable 后解包运行
pwsh -NoProfile -File .\tests\release\windows\run.ps1 `
  -ArtifactsDir 'C:\kong\personal-projects\runba\code\runba\dist\windows-x64' `
  -PortableZip 'C:\kong\personal-projects\runba\code\runba\dist\windows-x64\Runba-1.0.0-windows-x64-portable.zip' `
  -Report 'C:\kong\personal-projects\runba\code\runba\target\p25\p25e2-portable\report.json'

# C. 给定已隔离安装目录（只读运行，不卸载既有目录）
pwsh -NoProfile -File .\tests\release\windows\run.ps1 `
  -InstallDir 'C:\path\to\isolated-install' `
  -ArtifactsDir 'C:\kong\personal-projects\runba\code\runba\dist\windows-x64' `
  -Report 'C:\kong\personal-projects\runba\code\runba\target\p25\p25e2-installdir\report.json'
```

- 必须显式给出 `-ArtifactsDir`、`-InstallDir`、`-PortableZip` 之一；不隐式回退到 `dist/windows-x64`，避免未获指示时误跑当前或旧产物。`-TestMarketZip` 缺省取 `dist/developer/runba-offline-test-market-1.0.0.zip`。
- `-InstallDir` 与 `-PortableZip` 互斥。给定 `-InstallDir` / `-PortableZip` 不卸载既有输入目录，`host_uninstall_testmode_removes_install_preserves_isolated_data` 记为 `skip`；只有 `-ArtifactsDir` 路径执行 TestMode 安装/卸载。
- 可选参数：`-Shortcut`（默认 `Ctrl+Alt+Shift+F10`；本机 F8 被其他进程占用时会触发产品热键冲突卡，脚本强制要求 `status.shortcut.state=active`，如再冲突可显式传其他空闲组合）；`-RendererMode swapchain|default`（默认 `swapchain`，仅设置 `GPUI_DISABLE_DIRECT_COMPOSITION=1`）；`-ArtifactsMode test|formal`；`-PythonExe`；`-StatusTimeoutSeconds`；`-AllowScreenshotGap`；`-SkipHostUninstall`；`-KeepTemp`。
- 退出码：`0=pass`，`1=fail`，`2=pass_with_pending`（例如 `-AllowScreenshotGap` 截图记 pending 或 `-SkipHostUninstall`）。`pass_with_pending` 不能当作完整通过。
- 默认运行目录 `target/p25/p25e-<UTC>-pid<pid>-<随机>/`，内含 `evidence/events.ndjson`、`evidence/logs/`、`evidence/state/`、`evidence/screenshots/`（含 `manifest.json`），报告默认在运行目录 `report.json` 或 `-Report` 指定路径。默认清理运行期隔离目录，仅保留证据与报告；`-KeepTemp` 保留临时目录供排查。

## 三、实现要点与隔离边界

1. **成品只读核验**：`-ArtifactsDir` 校验唯一 `*-manifest.json`、`SHA256SUMS.txt`、setup/portable 大小与 SHA-256，并调用 `packaging/release/release-check.mjs artifacts --platform windows --arch x64 --mode test|formal`；核对三件 PE machine `0x8664`、`--version` 与包版本一致、安装/便携目录无 `.runba` 或 `plugins/` 预装载荷。便携 ZIP 仅接受固定六条目（三件 exe、零字节普通文件 `Runba.portable`、`README.txt`、`SHA256SUMS.txt`）并复核内部校验和。
2. **P24w4 v2 测试安装证明**：TestMode 安装后严格校验 `.runba-install-mode` 为六行 `RUNBA_MODE_PROOF=2 / MODE=TEST / TESTTEMP / TESTROOT / TESTID / TESTDATA`，核对 `TESTTEMP` 等于本次运行根、`TESTROOT` 是其下 `runba-isolated-<id>`、标识文件 `.runba-isolation-id` 的 `RUNBA_ISOLATION_ID=2 / TOKEN=<id>` 一致；安装与卸载器只以 `TEMP/TMP=<本次运行根>` 启动，避免沙箱 `USERPROFILE` 落在 TEMP 内被安装器 `IsUnsafeIsolationPath` 拒绝；安装/卸载日志断言无 `Creating shortcuts`/`Creating registry entries`（卸载无对应删除）后才通过。卸载器 `uninstall_testmode` 只移除本次临时安装目录并保留隔离根的数据；最后清理 `runba-isolated-*` 与 Inno 留下的 `is-*.tmp`。
3. **私有桌面与 Job**：`CreateDesktopW` 创建唯一 `RunbaP25-*` 桌面，不调用 `SwitchDesktop` / `SetThreadDesktop`；宿主、安装器、卸载器都用挂起创建、加入 `KILL_ON_JOB_CLOSE` 独立 Job 后恢复；只枚举自有 PID 窗口、只操作自有 Job 进程。结束前核对当前桌面不变、Job 活动 PID 为 0、进程/Job 句柄关闭。
4. **环境隔离**：宿主/CLI 子进程的 `APPDATA`、`LOCALAPPDATA`、`USERPROFILE`、`TEMP`、`TMP` 重定向到本次沙箱，并清除 `RUNBA_MARKET_*`、`RUNBA_UPDATE_*`、正式签名与授权环境变量；沙箱 profile 下预先创建空的 `Desktop/Documents/Downloads/Pictures`，避免 Windows 原生 `IFileOpenDialog` 尝试打开 `%USERPROFILE%\Desktop` 时弹出“位置不可用”模态框阻塞真实对话框。隔离根检查无 `runba-production`，沙箱检查无 `Runba`/`RunbaTest`/`RunbaDevelopment` 痕迹。宿主环境变量 `RUNBA_SCRIPT_WORKER` 指向本次安装目录的 worker，`RUNBA_ISOLATED_ROOT` 指向隔离根。
5. **DPI 感知与输入**：验收进程启用 Per-Monitor DPI Aware V2（`SetProcessDpiAwarenessContext(-4)`），使 `GetWindowRect`/`GetClientRect`/`PrintWindow` 与鼠标物理坐标统一；节点坐标按当前视图逻辑常量（主窗口 800 宽、插件中心 1120×760、设置 1120×800、启动器空态/首页高度）经窗口 DPI 缩放换算为物理客户区坐标，用 `PostMessage` 投递鼠标/键盘消息（鼠标抬起 lParam 与按下一致以适配 GPUI 按下/抬起命中）。启动器就绪等待读取物理客户区逻辑高度（无冲突卡时首次首页 237、已有最近/固定项 348，空态 370），并强制校验 `status.shortcut.state=active`，避免热键冲突提示卡把内容整体下移 74px。
6. **状态证据**：不只看截图，读取隔离根 SQLite `settings(app, launcher.state.v1)`（复制主库与 `-wal/-shm/-journal` 到临时目录后只读，避免干扰原库）、插件管理器 `plugins/registry.json`、插件隔离 `storage.json`、市场缓存 `state.json`（camelCase `cacheGeneration`）与 `generations/` 文件摘要。历史事件 `query` 字段在空时会被省略，StrictMode 下统一用 `Get-HistoryQueryText` 按属性是否存在取值。
7. **截图**：对真实成品窗口用 `PrintWindow(PW_RENDERFULLCONTENT)`（回退普通 `PrintWindow` / 窗口 DC `BitBlt`）在私有桌面抓 PNG，检查 PNG 头、颜色数与非主色占比；任一截图空白/失败默认判失败，`-AllowScreenshotGap` 才降级为 pending。三套实测各 35 张截图全部通过（含额外汇总保留的 03a 固定前首页、03b 右键菜单、03c 固定后首页）。

## 四、P25e2 排查并修复的脚本问题（均属验收工具）

1. **P24w4 v2 安装证明与清理**：旧脚本只接受 `RUNBA_MODE_PROOF=1`，且未清理安装器绑定的 `runba-isolated-*` 与卸载暂存 `is-*.tmp`；已改为严格解析并验证 v2 六行证明、断言日志无快捷方式/注册表集成、清理这些测试临时目录。最终安装模式 `removed=9/9`。
2. **安装器/卸载器环境冲突**：旧脚本把沙箱 `USERPROFILE` 放在运行根内，P24w4 v2 安装器 `IsUnsafeIsolationPath(TEMP)` 把“TEMP 为 USERPROFILE 祖先”判为不安全并拒绝安装（exit=7）。安装/卸载器改为与 `packaging/windows/verify.ps1` 一致只绑定 `TEMP/TMP`；TestMode 日志断言无 registry/shortcut 集成。
3. **DPI 虚拟化**：原 PowerShell 进程 DPI  unaware，在 150% 缩放下 `GetWindowRect/GetClientRect` 返回 800 宽逻辑值而 `GetDpiForWindow` 返回 1.5，导致截图只抓到左上角且按 1.5 换算后的点击落空。启用 Per-Monitor V2 后真实客户区为 1200×… 物理像素，截图完整、坐标命中正常；自测合成 WinForms 窗口同步按 DPI 缩放，点击抬起坐标验证为 `clicked:525,330`（350,220 逻辑 × 1.5）。
4. **热键冲突**：本机 `Ctrl+Alt+Shift+F8` 被外部进程占用，产品显示“无法启动全局快捷键”错误卡导致首页多 74px 且重启后高度 422，旧就绪判据超时。默认改为 `Ctrl+Alt+Shift+F10`，并在首次/固定重启/离线重启后强制校验 `status.shortcut.state=active`，冲突即明确报错并提示用 `-Shortcut` 指定空闲组合。
5. **插件命令/历史状态**：
   - 修正 `$freshPlugins = if (...) { @() } else { ... }` 在空数组时 `.Count` 为空引发的 StrictMode 异常。
   - 修正市场缓存 `state.json` 字段为 camelCase `cacheGeneration`（原脚本误读 `cache_generation`，导致插件中心打开后等待刷新超时）。
   - 新增 `Get-HistoryQueryText` 处理序列化省略 `query` 的事件；修正 `Wait-LauncherHistoryEvent` 默认 `[AllowNull()][string]$Query=$null` 实际绑定为空串的问题（空串/未传均视为不过滤 query）。
   - 修正 PowerShell 双引号中 `$thirdPartyId:probe` / `$pluginId:panel` 被当成作用域变量的插值 bug，统一写 `${id}`。
6. **原生文件对话框被外壳模态框阻塞**：沙箱 profile 缺少 `Desktop` 等目录时，真实 `IFileOpenDialog` 弹出“位置不可用”模态框（指向沙箱 `%USERPROFILE%\Desktop`），使主“打开”对话框禁用。沙箱预建 `Desktop/Documents/Downloads/Pictures` 后真实对话框正常打开、填入并点击“选择 .runba 插件包”成功。
7. **停用插件阴性验证**：`p25probe` 查询仍会命中内置编码助手的即时结果（任意文本都会产生 Base64 即时结果），因此不能要求回车后总历史不变。改为验证搜索窗口不再出现本地插件“匹配结果”组（逻辑高度由约 314 降至约 200，停用后实测 200），回车不增加目标 `plugin:dev.runba.p25.thirdparty:probe` 历史，`storage.json` 摘要不变，并保留截图 20。
8. **卸载结果字段**：修正主流程误读 `handlesAllClosed`（实际返回 `handlesClosed`）；补齐卸载后进程/句柄、安装文件移除与隔离数据保留断言。

## 五、真实成品覆盖矩阵与实测结果

以下为三套运行共同通过的项目（`runba.calculator/clipboard/code-helper/json-editor/password/qrcode` 为测试市场安装顺序与六个原 ID）：

| 验收项 | 真实黑盒动作 | 实测状态与截图证据 |
|---|---|---|
| 发行 v1 合法性与零预装 | 校验清单/SHA256SUMS/release-check、三件 `--version` 与 PE64、无 `.runba` / `plugins/`；便携模式复核六条目与 0 字节 `Runba.portable` | 三件哈希与给定清单一致；`release_v1_artifacts_integrity`、`three_binaries_arch_version_and_zero_preinstall`、便携模式 `portable_zip_layout_and_integrity` 通过 |
| TestMode v2 安装 | `/VERYSILENT /DIR=<运行根>/install /TESTMODE=1 /TESTDATA=testdata`，核对 v2 六行绑定证明、日志无快捷方式/注册表集成、安装目录三件哈希 | 安装 exit=0，`proof=v2-bound`，`testId=p22660-296804609`（主运行），`skippedSystemIntegration=true`；`01-home-zero-plugins.png` |
| 隔离无预装首启 | `--hidden` + 唯一 profile + 绝对 `--isolated-root` + 解包测试快照 `--test-market`；等待后端初始化后核对空插件注册表/SQLite/隔离目录 | 首次 `status.visible=false`，`runba-test/{config,data,cache,logs}`、SQLite 存在，注册表 0 插件；`fresh_start_zero_plugins_isolated_layout` |
| 临时应用发现与拼音启动 | 自写最小 `.lnk`（标题「计算器验收应用」→ `cmd.exe /c echo … > marker`），输入 `jsqysyy` 回车 | marker=`RUNBA_P25_APP_OK`，历史 `app:w:254dd…` query=`jsqysyy`，启动器隐藏；`02-pinyin-search.png` |
| 右键固定与固定重启 | 右键首个应用格打开真实菜单→Down×2→Enter 固定，`quit` 有序退出后同 profile/根/市场重启 | SQLite `pinnedIds` 含该 app，重启前后一致；清理退出 `cleanMarker=true`、Job 0；`03a/03b/03c`、`03-home-pinned.png`、`04-home-pinned-after-restart.png` |
| 插件中心安装六包 | 真实品牌菜单打开插件中心，逐行选中并按测试市场顺序安装，核对确认弹层→确认 | 六个注册表记录 `active 1.0.0`、`source.kind=market-test`、`official=false`、`package_sha256` 与快照包一致；`05-confirm-install-calculator.png` |
| 六包试用与即时命令 | 每次点成功提示「立即使用」打开真实 NSH 面板并截图/返回；计算稿纸输入 `0.1 + 0.2`、编码小助手输入 `SGVsbG8=` 触发即时结果并回车打开对应面板 | 六个面板均打开（启动器逻辑高度 600 附近）、历史写入六个 `plugin:<id>:<viewCommand>`；即时查询历史 query 保留；`06-plugin-*-panel.png` 六张、`07-plugin-*-instant.png` 两张 |
| 剪贴板先授权（Test 隔离） | 安装后先打开剪贴板面板核对未运行时授权且无历史文件；设置→插件页点击授权 `clipboard.read`/`clipboard.watch`（关闭成功提示条后恢复行坐标）并回读注册表；再次打开面板 | 授权前 `runtimeGranted=0`、有效含 `clipboard.write` 不含 read/watch、无 `history.v1.enc`；授权后 `runtimeGranted=clipboard.read+clipboard.watch`、`effectiveGranted` 三者齐全、`epoch=3`，仍无历史文件且无生产目录；`06-plugin-clipboard-panel-before-grant.png`、`08/09/10` 截图 |
| 本地第三方包导入与运行 | 插件中心“导入本地包”→真实原生文件对话框填入 v1 `.runba` 并选择→确认弹层→安装；启动器输入 `p25probe` 回车 | 注册表 `source=local`、`storage` 安装批准；`runtime-host/storage.json={"seed":"v1"}`；历史 `plugin:dev.runba.p25.thirdparty:probe` query=`p25probe`，启动器隐藏；`11/12/13` 截图 |
| 本地升级保留数据 | 再导入 v2 `.runba` 升级，比较升级前后 storage 字节哈希；运行 `p25probe` | 版本 `2.0.0 active`，升级前后 storage 摘要不变，运行后 `seed=v1` 保留且 `last=p25probe`；`14/15/16` 截图 |
| 错误升级回滚 | 导入入口语法错误的 v3 `.runba` 并确认 | 注册表保持 `2.0.0 active` 且 `last_failure.code=activation-failed`，storage 摘要不变，下载临时目录为空；`17/18` 截图 |
| 停用/启用/卸载/清数据 | 已安装页选中本地插件→禁用；启动器查 `p25probe` 对照；启用→卸载（默认保留独立数据）→保留数据行→清除数据二次确认弹层 | 禁用后 `state=disabled`、无匹配结果组（逻辑高度 200）、目标历史不增、storage 不变；启用后卸载记录移除且数据目录保留；确认清数据后数据目录移除；`19/20/21/22/23` 截图 |
| 离线使用与缓存恢复 | 确认缓存至少两代，`quit` 后破坏当前 `generations/<cacheGeneration>/catalog.json`；同 profile/根/市场重启；核对固定项、历史、六插件、剪贴板授权保留并运行 `0.1 + 0.2`；打开插件中心等待自动刷新提交新代 | 固定项/历史/六插件/授权全保留，离线计算命令执行成功；根 `catalog.json` 与快照摘要一致，`cacheGeneration` 从被破坏代切换到新有效代（例：`seq-1-ebdb10f6179c-90384-47` → `seq-1-ebdb10f6179c-30008-1`），降级代目录均 2 个且有效；`24/25/26` 截图 |
| 有序退出与清理 | 最终 CLI `quit`、`status` 非零、校验三件哈希、快照摘要、沙箱与隔离根无生产目录、桌面未切换、Job 0、句柄关闭 | 全部通过；主运行 `removed=9/9`，便携/安装目录运行 `removed=6/6`，`kept=0`；证据目录仅保留 `evidence/` |
| TestMode 卸载 | 主运行最后执行 `unins000.exe /VERYSILENT /SUPPRESSMSGBOXES /NORESTART /TESTMODE=1` | 卸载 exit=0，安装目录载荷与证明移除，日志 `skippedSystemIntegration=true`，隔离根 SQLite 仍存在；便携/安装目录模式按输入语义 SKIP |
| 截图真实性 | 35 张截图逐张 PNG 头/尺寸/哈希/颜色数/主色占比校验 | 三套运行均 `screenshots=35 nonblankPassed=35 failed=0`；`PrintWindowFull` 捕获真实 GPUI/NSH 窗口 |

实测产物摘要：
- 主运行（安装模式）`evidence/screenshots/manifest.json` SHA-256 `192126b1993d1b927529c7a7fcf8eda11b8571675dbcef5e4f529d3dd22c3280`；
- 便携模式 `manifest.json` SHA-256 `bde9db3074e25d43408e2c2c9ccd9718dadd028d4fa643200f3a6793428091b3`；
- 安装目录模式 `manifest.json` SHA-256 `325ea683cd3f16365afcdc5c4f695c112eeb3da1433d1f052b9de8fb6a937d84`。

## 六、工具自测（P25e2 后 18/18）

```powershell
pwsh -NoProfile -File .\tests\release\windows\selftest.ps1 `
  -Report .\target\p25\selftest-report.json
```

实测 **18/18 PASS**，退出码 0，报告 `target/p25/selftest-report.json` SHA-256 `6ef23d52bc444f289e53c7dca301e902a67c6193262cbf7175f83945c145d525`。覆盖：4 脚本解析 0 错、内联 if 静态检查、参数绑定不被清空、受保护路径拒绝、ZIP 穿越/反斜杠拒绝与正常解包、真实测试市场 ZIP 六包/签名/摘要（digest `521db10c…`）、第三方三版本包夹具、便携 ZIP 六条目/PE64/零字节标记与非零标记拒绝、授权摘要 runtime/disabled、快捷方式 LinkInfo Unicode 目标/参数、SQLite 只读读取、历史 query 字段缺失 StrictMode 安全、私有桌面合成窗口枚举（DPI 150% 下 client=780×450 scale=1.5）、PrintWindowFull PNG（802×506，unique=55，content=0.195943）、窗口消息点击（`clicked:525,330`）、原生对话框填写/提交、Job 与句柄清理、桌面关闭且当前桌面仍为 `Default`。

## 七、仍需主控知悉的边界与缺口

1. **深层 NSH 面板内控件未逐个自动化**：成品 GPUI/NSH 控件没有稳定 AutomationId/受控测试入口；本轮通过真实点击安装/授权/导入并打开六个真实插件面板、截图与注册表/历史/存储断言覆盖了宿主侧全链路，但没有逐个点击六个面板内部业务控件（例如剪贴板面板内“启用并授权”、JSON 编辑/导出、二维码保存/扫描等）。P18w/P19/P20 的编译专用窗口验收不能替代最终包深层 UI 证据；若 P25 要求成品级深层交互，需要产品暴露受控可访问标识/测试入口，或批准专用 VM 真实桌面方案后再补。
2. **剪贴板真实系统行为**：Test 环境按设计拒绝真实系统剪贴板、历史加密存储和自动粘贴；本轮验证了未授权先拒绝、显式授权才进 `runtime_granted/effective_granted`、Test 不产生 `history.v1.enc`、不写生产目录。真实系统剪贴板的读写/监听/自动粘贴和授权后错误事件 UI 未测，需专用测试账号/VM 用自造内容单独验收；不能触碰用户真实剪贴板。
3. **主程序升级未覆盖**：P24u 更新运行时只在 Production 初始化，隔离 Test 模式不会弹出真实更新对话框/访问更新源；本轮覆盖了安装包 TestMode 安装/卸载和插件升级/失败回滚，但未测主程序签名更新源检查、下载、重启交接与失败回退。需在专用 VM 与受保护正式更新源/最终签名产物上另验。
4. **原生对话框系统外壳副作用边界**：本轮通过真实 `IFileOpenDialog` 验证了本地包导入；脚本自身不读写注册表，安装/卸载器日志已断言无快捷方式/注册表集成，但 Windows Shell 原生文件对话框的最近位置 MRU 属于系统外壳行为，本轮未读取或校验 HKCU 中的 Shell MRU。
5. **真实系统桌面与交互**：私有桌面已验证真实后台窗口渲染、消息点击、文件对话框与 Job 清理，但 Explorer/托盘/全局热键真实按下/前台焦点恢复/微软拼音候选/多屏缩放/真实安装向导界面等仍依赖 P23/P25 的专用实机或 VM；ARM64 未在本轮复跑（当前为 Windows x64），正式代码签名与正式 `-ArtifactsMode formal` 也未在本轮执行（当前产物 `signing.performed=false`，本地未签名）。
6. **热键环境依赖**：默认 `Ctrl+Alt+Shift+F10`；执行前需确认未被其他程序占用，脚本会以 `status.shortcut.state=active` 强制失败提示，可用 `-Shortcut` 指定其他空闲组合。产品在热键冲突时显示错误卡并继续运行是现有设计行为，不属于本轮阻断缺陷。
7. **未覆盖的模式**：本轮真实成品三套运行分别覆盖最终安装包（含卸载）、便携 ZIP 与给定安装目录；三者共用同一隔离测试链路。`-KeepTemp` 运行只用于排查，本轮最终两套干净运行（`main`、`portable`）与安装目录运行均为默认清理，`kept=0`。

## 八、P25e 准备阶段历史记录（保留审计）

- P25e 初版工具曾通过 17/17 自测；收尾做路径拒绝自检时发生过一次脚本顶部同名变量初始化清空 `-InstallDir` 导致回退默认旧产物目录的误触：旧安装包 TestMode 在临时隔离目录被运行一次（exit=0），旧 `runba.exe` 因不支持 `--test-market` 立即退出，未创建窗口/截图，未进入验收步骤；临时目录已删除，旧产物 SHA-256 未变，未触碰真实桌面/剪贴板/注册表/凭据/生产数据。该事件已修复（参数绑定保护自测 `parameter_binding_not_clobbered`，并移除隐式默认产物回退，必须显式指定输入）。
- P25e2 已在主控授权下对最终 Windows 成品完成上述真实隔离回归；本节仅保留历史审计，不影响本次成品通过结论。
