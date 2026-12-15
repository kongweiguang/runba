<!-- @author kongweiguang -->

# P23w Windows 私有桌面验收

2026-12-15 · [实施计划](../../../docs/实施计划.md) · [实施进度](../../../docs/实施进度.md) · [界面设计](../../../docs/界面设计.md) · [主仓入口](../README.md)

本文件记录 **P23w** 在 Windows 11 x64 上对预构建 Release `runba.exe` 与同目录 `runba-script-worker.exe` 的私有桌面实测、复用证据、未覆盖边界和不可验证项的可复跑检查方法。

本次只写入主仓：

- `tests/platform/windows/run.ps1`：PowerShell 7 验收脚本（不调用 Cargo/npm，不重编宿主或 worker）。
- `docs/P23-windows.md`：本文件。

未修改共享文档、P22 文件、`target/soak` 或正式数据；未提交、推送或发布；未转派。

## 一、所测版本与环境摘要

| 项 | 实测值 |
|---|---|
| 系统 | Windows 11 专业版 10.0.26300.0，AMD64；PowerShell 7.7.0，.NET 11.0.0 |
| 仓库 | `C:\kong\personal-projects\runba\code\runba`，`main` 位于 `a43d255`（工作区含并行 P22 未提交改动） |
| 固定脚本 | `tests/platform/windows/run.ps1`，SHA-256 `805cbfa3757484b5d0285189d0f7b21f68cea420a8d34398d53db52bc70f314a` |
| Release `runba.exe` | 86,726,144 字节，SHA-256 `efb59dbd222dc7871672dfa6bd52d3e925aa58dffeda9c308604b37b4465e5c0`，源文件 mtime `2026-12-14T16:49:09.554Z` |
| Release `runba-script-worker.exe` | 1,638,400 字节，SHA-256 `2c55688e9b6dfda0a7cf159ff19f8736083e548ce872eb06509a7d71a68697aa`，源文件 mtime `2026-12-14T16:45:22.546Z` |
| Release `runba-plugin-host.exe` | 10,029,056 字节，SHA-256 `638d06605596ec3ece13f889a3570aa294b315905a7bdf27cb97c64f1a6b5d36`；主程序内嵌插件宿主库，本验收不启动该桥 |
| 私有桌面 | `RunbaP23w-93976-7c04523a`（当前线程桌面前后均为 `Default`，窗口站 `WinSta0`） |
| 唯一 profile | `p23w-a-20261214164958-d90be7`、`p23w-b-...`、`p23w-g-...`（guard）；缺失 profile 为 `p23w-missing-...` |
| 测试快捷键 | A 初始 `Ctrl+Alt+Shift+F11`；备用 `Ctrl+Alt+Shift+F9`；guard/默认键 `Alt+Space` |
| 验收报告 | `C:\Users\24052\AppData\Local\Temp\runba-p23w-acceptance.json`，SHA-256 `a43aa03da70c48338ccf4de045724f2fed216c67501de3a5189c23a0a50414d0` |
| 原始证据目录 | `C:\Users\24052\AppData\Local\Temp\runba-p23w-20261214164955-pid93976-a8a2d0c5`（固定副本与日志，`-KeepTemp` 保留） |
| 结果 | **25/26 项通过，verdict=fail**；未通过项为下文“真实缺口”中的 `hotkey_conflict_preserves_requested_shortcut` |

### 版本快照说明（并行重建边界）

`target/release` 在本次验收期间被并行 P22 任务多次重建。验收脚本在启动时连续复制 `runba.exe` 与 `runba-script-worker.exe` 到独立目录，复制后回读源 SHA-256 确认两者取自同一稳定复制窗口，之后全程只运行固定副本，结束后再次核对副本哈希未变。

因此本轮报告的 `runba.exe` 是重建后的 `efb59d...`，**不是**进度文档中 P22 长测记录的最初候选 `b855c731...`（`b1a5fba5...` worker）。同时当前 worker 的 mtime（16:45:22Z）早于 runba（16:49:09Z），且 worker 哈希已从此前候选变为 `2c5568...`；这一对文件来自同一 `target/release` 目录快照，但**不能仅凭已保存哈希证明二者来自同一批次编译**。未触碰 `target/soak` 来获取其固定副本。P22 收尾后需用最终固定同源 pair 重跑本脚本补齐版本对应关系。

## 二、安全边界与复跑方法

### 执行边界

- 所有宿主/客户端控制命令都启动在 `CreateDesktopW` 创建的私有桌面；脚本只枚举该桌面句柄上本机 PID 的窗口，不调用 `SwitchDesktop`/`SetThreadDesktop`，不切换到用户当前桌面。
- 启动、显示、隐藏、二次实例、冲突改键与退出的宿主进程均在本次创建并加入独立 Job Object；只查询自有进程句柄和 Job 进程列表，不枚举系统进程表、不使用系统跟踪、不提权。
- 不读写剪贴板、不发送键盘/鼠标输入、不点击真实托盘、不访问正式数据目录；测试数据只写在唯一 `--isolated-root` 下，结束后删除；固定副本、日志和事件位于系统临时目录的唯一运行目录。
- 验收脚本不调用 Cargo/npm 或其他构建工具，不改写 `target/soak` 任何路径；只读复用 P10/P17/P21/六包报告与截图/包摘要。运行前后当前桌面必须一致。
- 快捷键使用非默认功能键以避开长测/外部应用占用的全局热键；`Alt+Space` guard 仅用于固定环境（若系统上默认键空闲则由 guard 占用，否则如实记录 1409 冲突），不作为产品成功证据。

### 命令

```powershell
cd C:\kong\personal-projects\runba\code\runba

# 读取预构建 target/release/runba.exe 与 runba-script-worker.exe；
# 默认报告写到 %TEMP%\runba-<runId>-report.json，并在结束后清理运行目录。
pwsh -NoLogo -NoProfile -File .\tests\platform\windows\run.ps1

# 保留固定副本与日志，指定报告路径（本次实测命令）：
pwsh -NoLogo -NoProfile -File .\tests\platform\windows\run.ps1 `
  -KeepTemp -Report "$env:TEMP\runba-p23w-acceptance.json"
```

可选参数：`-RepoRoot`、`-RunbaBin`、`-WorkerBin`、`-Report`、`-KeepTemp`。退出码：全部检查通过为 0；存在未通过检查为 1；参数/预检/Win32 辅助类初始化失败为 2。

复跑预期：当前被测快照会因 `hotkey_conflict_preserves_requested_shortcut` 以退出码 1 结束并输出 `checks=25/26`；修复该启动设置/CLI 快捷键冲突状态问题后应达到 `26/26`、`verdict=pass`。脚本报告 `verdict`、每项 `checks`、`failedChecks`、固定哈希、复用证据哈希与清理结果；不要只凭退出码判断具体缺口。

## 三、实测结果

### 1. 复用证据（只读校验通过）

| 证据 | 文件 | 校验结果 |
|---|---|---|
| P10 | `target/p10-main.json`；`design/native-p10/manifest.json` + 7 张截图 | checks=17/17、pass=true；7 张截图存在且 SHA-256 与清单一致；报告 SHA-256 `97d31a37007d9c9b8ef100c486b254711819065fabd1f14cbf6a30a4a3c0f999` |
| P17 | `target/p17-main.json`；`target/p17-desktop-main.json` | e2e checks=110/110、failures=0、pass=true；桌面 checks=27/27、pass=true；报告 SHA-256 `9675e3d1a274f22ec819ca572afd58704c73df589c1bcd017f33007124e8583d` / `249f750ac787fe80d61addf5f30d58948f1b77458ab029f1295736a9e892158f` |
| P21 | `target/p21-desktop-main.json`；`design/native-settings/manifest.json` + 12 张截图 | checks=21/21、pass=true；设置清单 pass=true、32/32 checks、12 张截图 SHA-256 一致；报告 SHA-256 `2c4d3295b768c58cce4a59ff9dbd5dd2d1a5ffee9c1bf8fdade2d2dd2068f457` |
| 原始六包 | `design/native-official/manifest.json` + 19 张截图；`code/runba-plugins/dist/artifacts/*.runba` | 清单 pass=true、50/50 checks、19 张截图哈希一致；六个插件 ID 与版本齐全，六个包大小和 SHA-256 全部与清单一致；清单 SHA-256 `1d00eff845c5ec1492b488fa62d61e46d44c8870f8e30b4cb8649f21466f701b` |

六包逐项核对（只读，不重新安装）：

| 插件 | 版本 | 字节 | SHA-256 |
|---|---|---:|---|
| `runba.calculator` | 1.0.0 | 115635 | `db07de4a5aa21e20e13eddfd41681e838f05403d42c4c3a8c815fb5a14cba574` |
| `runba.code-helper` | 1.0.0 | 150231 | `23ae30d45a74865c483333f27f14c6e90319915920dea71e35eb40c0cce83b2f` |
| `runba.password` | 1.0.0 | 61384 | `319dd32f818e18ea4ffe7a6b5c143c67d8130046dc89faf2375ec4fb133344fa` |
| `runba.json-editor` | 1.0.0 | 74371 | `a09da043b4b3dc497d0f364d44b30702d2b8455abe74f147259088f6c2e5dc63` |
| `runba.qrcode` | 1.0.0 | 106727 | `8028fbc4d9404cb450da17c0e755d4cb106cff51156b458a79cc2a446deec768` |
| `runba.clipboard` | 1.0.0 | 70440 | `a0ad8c6963dea3de478c167fc84eab634b9701645f6d2e391217750619997707` |

这些是主控/既有阶段产出的证据复用与完整性校验，本轮没有重跑它们的窗口/插件用例；P17/P18w 证据中的宿主/worker 哈希与本次 Release 快照不同，不能当作对本次 Release pair 的插件行为背书。

### 2. 公开行为实测项

- **CLI 表面与固定副本**：`--version` 输出 `runba 1.0.0`，`--help` 退出 0 且包含 `toggle`/`rebind`/`status`/`--isolated-root`；复制副本前后 SHA-256 一致，结束后固定 `runba`/worker 副本哈希仍一致。
- **私有桌面与隔离根**：桌面创建后名称核对一致，当前桌面始终 `Default`；A 隐藏启动成功（PID/profile/版本/`visible=false`/快捷键 `active`/`lastPlacement=null`），托盘 `available=false` 且保留真实失败原因（`Win32 错误 2147500037`），`fallbackEntries` 含 `runba toggle` 与 `runba rebind <快捷键>`。隔离根内存在 `apps` 与 `runba-test/{config,data,cache,logs}`，首次产生 6 个文件 53,568 字节，含 `runba.sqlite3`、WAL/SHM、索引快照与日志；B/guard 也各自生成独立隔离根，最终全部删除。
- **二次实例**：同 profile 第二进程退出 0，stdout 含“已在运行/已转发显示请求”；原 PID 不变且 `visible=true`。私有桌面窗口枚举只针对本 PID，检测到 1 个主窗口（另有隐藏启动时的 0 个窗口）；`visibleRect`（1200×555）完整落在 `workArea`（3840×2088，DPI 144）内。
- **profile 隔离与错误恢复文案**：缺失 profile 的 `status`/`toggle`/`rebind` 均非零退出并输出原因/实际状态/恢复操作；缺失 profile 的 `quit` 幂等退出 0 并输出“未运行”；A 不受影响。
- **toggle 真实显隐**：`toggle` 返回 `visible=false`、`visibleRect=null`，私有桌面主窗口从 1 变为 0；再次 `toggle` 恢复 `visible=true`、主窗口 1 个且矩形在工作区内。隐藏后 `lastFocusRestore` 如实记录 `attempted=false, restored=false, reason=先前没有可恢复的前台窗口`（私有桌面没有前台窗口）。观察到主窗口隐藏后仍有 2 个约 50×50 的可见辅助窗口（非主窗口），已按宽高 ≥100 过滤并记录，不伪装为“零可见窗口”。
- **快捷键冲突、改键与恢复**：
  - A 持有 `Ctrl+Alt+Shift+F11`；同桌面 B 以同快捷键启动得到 `state=conflict`、`active=null`、原因 Win32 1409、3 个建议键 `Ctrl+Alt+Space`/`Alt+Shift+Space`/`Ctrl+Shift+Space`、备用入口完整、托盘不可用；A 保持 `active`。
  - 冲突期间 B 仍可通过 `toggle` 真实显示/隐藏（主窗口 1→0）；B 改绑被占用键与系统保留键 `Win+L` 均失败（退出 1，保留冲突状态与可恢复错误文案）。
  - B 改绑空闲 `Ctrl+Alt+Shift+F9` 成功恢复 `active`；A 尝试改绑 F9 失败并保留原 F11；B `quit` 释放 F9 后，A 可改绑 F9 再改回 F11，证明事务式改键与旧键释放。
- **有序退出与清理**：B、A 与重启后的 A 均 `quit` 退出 0、宿主退出码 0、stdout 含“会话已有序退出”和“清理=true”、Job 无残留进程、句柄关闭；退出后 `status`/`toggle` 报错并带恢复提示，重复 `quit` 幂等输出“未运行”。隔离根在退出后保留（A 文件数 6→4，SQLite WAL 合并，主库存在）。
- **重启与异常恢复**：同 profile/快捷键/隔离根重启成功（新 PID，状态 active/隐藏，隔离根复用）；强制终止本次 Job（退出码 137）后同 profile 再次启动成功并恢复 active/hidden，证明互斥量、命名管道、热键和窗口资源被系统回收；最终会话有序退出，私有桌面关闭，隔离根全部删除，固定副本哈希未变，当前桌面仍为 `Default`。

### 3. 真实缺口/未通过项

#### `hotkey_conflict_preserves_requested_shortcut`（FAIL）

复现：

1. 私有桌面启动 A（独立隔离根，`--shortcut Ctrl+Alt+Shift+F11 --hidden`），A 成功注册 F11。
2. 启动 B（独立隔离根，相同 `--shortcut Ctrl+Alt+Shift+F11 --hidden`）；B 首次注册 F11 得到 1409 冲突。
3. 等待首次后台初始化/设置应用稳定（脚本在就绪后等待 1.5 秒），再读 `status`。

实测：`state=conflict, active=null`，但 `requested=Alt+Space`，原因是 `快捷键 Alt+Space 已被其他程序或系统占用（Win32 错误 1409）`，而不是传入的 `Ctrl+Alt+Shift+F11`。在初始化完成前的瞬态快照里曾看到 `requested=F11`，因此该行为同时带时序敏感性。

原因（只读核对工作区源码）：`crates/desktop/src/launcher/runtime.rs` 的 `maybe_apply_startup_settings` 在启动就绪后把设置中的默认/持久快捷键 `Alt+Space` 应用到平台；当 B 没有 active 热键且 `Alt+Space` 也冲突时，`crates/platform/src/windows/runtime.rs` 的 `record_hotkey_failure` 会把 `hotkey_status.requested` 覆盖为 `Alt+Space`，丢失 CLI 传入的冲突快捷键信息。当前测试环境里 `Alt+Space` 已被其他程序/系统占用（guard 同样记录 1409），所以没有观察到“成功切到 Alt+Space”的分支；若默认键空闲，同一代码路径会尝试改绑到 `Alt+Space`，可能直接覆盖 CLI `--shortcut`——此分支本轮因环境占用未实测。

影响：CLI `--shortcut` 在首次启动冲突时的状态提示/候选键可能指向错误的快捷键；启动设置与 CLI 快捷键在无持久设置时的优先级需要主控/负责人明确并修正或确认按预期接受。本轮不修改产品代码，因此 P23w 报告保持 fail（其余 25 项通过）。

#### 其他版本/覆盖缺口

- **同版本 worker 未在本次新 profile 触发**：脚本固定并校验了 `runba-script-worker.exe`，临时注入 `RUNBA_SCRIPT_WORKER` 与 `RUNBA_ISOLATED_ROOT`；但新 profile 未安装插件，未实际生成插件工作进程。插件真实执行复用 P17/P21/六包证据，且当前 worker 与 P22 文档中的候选哈希不同，需最终构建 pair 复跑确认。
- **P22 候选版本已变化**：见第一节版本快照说明；本轮没有触碰 `target/soak` 或长测进程。
- **视觉与私有桌面限制**：私有桌面没有 Explorer 通知区域与可恢复前台窗口，不能验证真实托盘图标/气泡/鼠标点击、真实跨应用焦点恢复/启动后焦点、真实桌面 IME 候选窗与多屏像素表现；隐藏后残留的两个小辅助窗口对真实桌面的视觉影响未验证。
- **其他未测**：ARM64、真实微软拼音/系统 IME、真实热键按键注入、真实剪贴板/P20 服务与睡眠唤醒/锁屏、系统缩放与多显示器混合 DPI、真实应用启动（非隔离 P10 证据）、设置窗口/插件中心/插件面板真实 UI、升级/安装/卸载与签名、网络/市场、macOS/Linux。

## 四、不可验证项的可复跑检查方法

以下检查应在**专用 Windows 测试机、测试账号或隔离 VM** 上执行，不在用户当前桌面、正式数据或真实剪贴板上操作；每项记录 OS 版本、二进制 SHA-256、执行人/时间、报告或截图路径、失败时的原因。

### 1. Windows ARM64 原生构建

1. 在 ARM64 Windows 11 真机或 ARM64 VM 上准备 `P24`/P25 产出的 ARM64 便携包（不能使用 x64 二进制转译结果）。
2. 先核对 PE 机器类型，确认宿主、worker、插件宿主与 NSH 均为 ARM64（`0xAA64`，x64 为 `0x8664`）：

```powershell
$path = 'C:\path\to\arm64\runba.exe'
$bytes = [IO.File]::ReadAllBytes($path)
$peOffset = [BitConverter]::ToInt32($bytes, 0x3C)
$machine = [BitConverter]::ToUInt16($bytes, $peOffset + 4)
'0x{0:X4}' -f $machine   # 期望 0xAA64
```

3. 在 ARM64 机器上执行 `runba.exe --version`、`runba.exe --smoke`，再运行同一验收脚本并显式指定 ARM64 二进制：
   `pwsh -NoLogo -NoProfile -File .\tests\platform\windows\run.ps1 -RunbaBin <ARM64 runba.exe> -WorkerBin <ARM64 runba-script-worker.exe> -KeepTemp -Report <report.json>`。
4. 验收判据同 x64 的 26 项；另外核对任务管理器中进程为 ARM64 架构、无 x64 模拟提示，插件 worker/NSH 可真实启动。记录机器型号/Windows build、各二进制 SHA-256 与 PE machine、报告 JSON 和失败项；如仍在修复 `hotkey_conflict_preserves_requested_shortcut` 之前复跑，允许该项单列缺口但不得把其余失败省略。

### 2. 真实微软拼音与 WebView/输入法

1. 在专用测试账号或 VM 的输入桌面启用“微软拼音”（简体中文），关闭第三方输入法，确认 Explorer 正常运行；不要操作当前用户桌面。
2. 用隔离根启动可见 Release 实例（例如 `runba.exe start --profile p23-ime --shortcut Ctrl+Alt+Shift+F6 --isolated-root <临时绝对路径>`），点击/聚焦搜索框。
3. 通过测试机物理键盘、远程控制台或 VM 控制台真实键入拼音（如 `jisuan`），检查：候选窗出现；方向键/退格/回车由输入法消费；提交“计算”后搜索框文本/结果更新；组合态按 Esc 只取消候选，不隐藏启动器；非组合态按 Esc 按设计隐藏；失焦/返回后输入法与非组合状态恢复；无崩溃、无乱码、无焦点卡在隐藏窗口。
4. 记录候选窗/提交结果截图、`status` JSON（`visible/lastPlacement/visibleRect`）、隔离根和进程日志；把中文输入与 ASCII 自动化结果分开记录。若只有私有桌面而没有输入桌面，则标记为“需真机输入桌面”而不是通过。

### 3. 多显示器、混合 DPI 与真实托盘

1. 在测试机/VM 配置至少两块显示器（或虚拟显示器），分别设置 100% 与 150% 缩放，保留不同位置（含负坐标副屏）和任务栏；启动 Explorer，使用专用测试账号。
2. 启动可见实例后检查真实通知区域：托盘图标存在，左键切换显隐；右键菜单包含显示/隐藏、冲突时的“改用候选”和退出；核对托盘菜单改键与 IPC `rebind` 走同一状态。
3. 将光标分别放在主屏/副屏后执行 `toggle` 或热键，核对 `status.lastPlacement.{monitor,work_area,rect,dpi}` 与 `visibleRect`：窗口完整落在目标屏工作区内，居中/上缘符合界面设计，不越界；改变分辨率/DPI 或断开一块屏后重新显示，确认目标矩形被夹回新工作区且输入框/内容可达。
4. 焦点场景：打开记事本等测试应用并聚焦，唤起 Runba 再隐藏，验证焦点返回原窗口；从启动器启动临时测试 `.lnk` 应用，验证应用获得焦点且历史记录写入；最后恢复显示配置并清理测试应用与临时数据。证据用每屏截图、`status` JSON、窗口矩形和日志，不能用私有桌面无 Explorer/无前台的结果替代。

### 4. 其他 P23 边界

- **真实剪贴板/P20**：专用测试账号内只使用自造文本/图片，验证默认关闭监听、单独授权后记录、敏感内容跳过、禁用后停止监听、自动粘贴失败回退复制；检查隔离根之外的正式目录未被测试写入（先记录基线哈希/修改时间，结束清理授权数据）。
- **睡眠/唤醒与锁屏**：在测试机执行睡眠/唤醒、锁屏/解锁和切屏，验证托盘图标、热键重注册、窗口可见范围与焦点状态；记录唤醒前后 `status` 和事件日志。
- **真实应用启动与安装/升级**：在隔离测试账号中使用临时 `apps` 目录与测试 `.lnk` 验证真实进程启动/焦点/历史；按 P24/P25 在干净 VM 快照验证便携/安装包、升级保留配置和历史、卸载保留/清除数据、无残留进程/开机项/热键；正式数据不在本项范围内。

## 五、本轮交付与结论

- 交付 `tests/platform/windows/run.ps1`（可复跑、无重编、私有桌面+Job+唯一 profile+只读证据校验）和本文件。
- 实测通过：Release CLI/版本、固定副本哈希稳定、私有桌面与隔离目录布局、隐藏启动、二次实例转发、profile 隔离错误恢复、toggle 真实显隐与工作区定位、真实 RegisterHotKey 冲突/候选/备用入口、冲突改键失败保持状态、改键恢复与旧键释放、有序退出清理、优雅/异常终止后的重启恢复、最终清理与当前桌面不变；P10/P17/P21/六包证据只读校验通过。
- 实测失败 1 项：CLI `--shortcut` 首次冲突时，等待设置初始化后 `status.requested` 被默认 `Alt+Space` 的失败重绑覆盖；已记录复现、原因与待确认优先级，未在本次修改产品代码。
- 未覆盖：ARM64、真实微软拼音、多显示器/DPI/真实托盘、真实剪贴板与睡眠唤醒、同版本 worker 在本次新 profile 的插件触发，以及 P24/P25 安装升级正式链路；对应可复跑方法见第四节。

## 六、P23b 联调返工与 Windows 复验（2026-12-15）

本节记录在 P23w 25/26 与 Linux P23l 反馈后的桌面侧返工；不修改 Pi W 的验收脚本与历史报告，Windows Release 重新构建后使用独立报告复跑。

### 1. 修复内容

- **显式 CLI 快捷键优先与冲突恢复**：CLI 解析保留 `--shortcut` 是否显式指定；`run_gui_session_with_shortcut_priority` 将该标记传入 `LauncherRuntime::start_with_shortcut_priority`。启动设置仅在非显式且平台请求键匹配初始选项时应用持久化快捷键；显式 CLI 冲突或成功都保持 CLI 请求键与原因，不被默认/持久设置 `Alt+Space` 覆盖。平台 `do_rebind` 在无活动键且已处于冲突/不可用时，失败改绑也保留原请求键、原因和建议，不再覆盖为失败尝试的键。
- **NSH 面板 Esc 统一收口恢复焦点**：`LauncherView` 面板根节点增加 `capture_key_down` 捕获阶段处理，在 GPUI 宿主键盘分发层先于内嵌 NSH AppView 的冒泡消费/失焦逻辑捕获普通 Esc，停止传播并发出唯一的 `PanelBackRequested`；宿主原有关闭流程停止面板、恢复窗口高度并重新聚焦启动器输入框。IME 优先：`prefer_character_input`（平台输入法优先字符输入）或宿主自身组合态时放行，不拦截输入法取消组合的 Esc。
- **M3 跨平台后端测试夹具**：`desktop/src/launcher/backend.rs` 删除非 Windows `write_lnk` panic；新增跨平台应用夹具：Windows 写 `.lnk`，Linux 写带绝对可执行目标与绝对 PNG 图标的 `.desktop`，macOS 创建最小 `.app` 包（XML `Info.plist`、真实可执行文件、`AppIcon.png`）。三个后端测试（真实索引/搜索/持久化/启动失败重扫、后台清理失效入口、删除与新增顺序刷新）在 Unix 真测等价发现、图标、启动与刷新链路，不删除测试。
- **M4 平台文案断言**：`desktop/tests/cli.rs` 的无实例 `toggle` 断言按平台区分 Windows 命名管道文案（“没有找到运行中的 Runba 实例”）与 Unix 套接字文案（“没有运行中的 Runba 会话”），两端都要求真实退出码 1、说明没有运行实例并给出 `runba start` 恢复操作；未移除断言。
- **macOS 依赖整合（P23n 清单）**：`crates/platform/Cargo.toml` 的 macOS 依赖新增 `objc2 = "=0.6.5"`，`objc2-app-kit 0.3.2` 增加 `NSScreen`、`NSWorkspace`、`objc2-core-foundation` 特性；`Cargo.lock` 仅补 `runba-platform` 的 `objc2 0.6.5` 直接依赖边，未新增包版本。未修改 Pi M 正在处理的 `crates/platform/src/unix/`。

### 2. Windows 复验命令与结果

```powershell
cd C:\kong\personal-projects\runba\code\runba

cargo build --release --locked -p runba-desktop --bin runba `
  -p runba-script-runtime --bin runba-script-worker `
  -p runba-plugin-host --bin runba-plugin-host

cargo run --release --locked -p runba-desktop --example p17_acceptance -- `
  --report target/p17-desktop-p23b.json

pwsh -NoLogo -NoProfile -File .\tests\platform\windows\run.ps1 `
  -KeepTemp -Report "$env:TEMP\runba-p23w-p23b-final.json"

cargo test --locked -p runba-platform -p runba-launcher-view -p runba-desktop --lib --tests
cargo clippy --locked -p runba-platform -p runba-launcher-view -p runba-desktop --all-targets -- -D warnings
cargo tree --locked --offline -p runba-platform --target aarch64-apple-darwin --depth 1
```

| 项 | 实测结果 |
|---|---|
| Release `runba.exe` | SHA-256 `BA42C5CF231E0EB21B6628111DE8CEB72A6734A2D2EDC5A9AD901207CF503FE0` |
| Release `runba-script-worker.exe` | SHA-256 `2C55688E9B6DFDA0A7CF159FF19F8736083E548CE872EB06509A7D71A68697AA` |
| Release `runba-plugin-host.exe` | SHA-256 `3BC678C9083AAC26E01B2CF4A9205ADD26CAF109977BCC3CD9E25481E198A065` |
| P17 真实私有桌面回归 | `PASS 27/27`，报告 `target/p17-desktop-p23b.json` SHA-256 `4D222991E04322D4F881CFBAAD7BD73A03D1BB2D7C183EEA9F33D82D1E0A6081`；`nsh_panel_return_restores_query_selection_and_focus` 同时覆盖真实 NSH AppView 聚焦下按 Escape：面板关闭、窗口高度恢复 `208`、查询保留 `p17panel`、后续键入得到 `p17panelx` |
| P23w 私有桌面验收 | `verdict=pass`，**26/26**；报告 `%TEMP%\runba-p23w-p23b-final.json` SHA-256 `8F0967779B643EAD70062B7ADC5AC71FE56B12A17E48B03EBDFEFF6F2AEBC939`；`hotkey_conflict_preserves_requested_shortcut` 由 FAIL 变为 PASS，B 冲突等待设置初始化后 `requested=Ctrl+Alt+Shift+F11`、冲突原因指向 F11；冲突失败改绑保持状态，改绑 F9 成功恢复 active，旧键事务保留 |
| 自动化测试 | `runba-platform` 23+4、`runba-launcher-view` 13+21、`runba-desktop` 55 库 + 6 CLI + 2 私有桌面进程测试全部通过（含新增 2 项显式/隐式快捷键优先级测试及 M3 三个跨平台夹具测试） |
| 严格 clippy | 上述三个包 `--all-targets -- -D warnings` 通过 |
| macOS 依赖树 | `cargo tree --locked --offline -p runba-platform --target aarch64-apple-darwin --depth 1` 退出 0，直接依赖含 `objc2 0.6.5`、`objc2-app-kit 0.3.2`、`objc2-foundation 0.3.2`；feature 树确认 `NSScreen`/`NSWorkspace`/`objc2-core-foundation` 启用，未拉入 Linux 专属包 |

### 3. 剩余风险与未验证范围

- P23w 脚本对 `target/p17-desktop-main.json` 的复用仍保持既有 27 项计数；本轮真实 Windows Escape 回归写独立报告 `target/p17-desktop-p23b.json`，未覆盖 Pi W 的既有证据文件。P23w 新快照的 worker 哈希 `2c55...` 与 P22 文档旧候选不同，属同一 `target/release` 目录当前构建产物；本任务未触碰 `target/soak` 及其进程。
- Linux Xvfb 真实窗口复跑由另派执行；当前 Windows 主机不能替代 Linux X11/Openbox 真实键盘与焦点测试，且 `crates/platform/src/unix/` 由 Pi M 独占修改，本轮未改不越界。
- macOS 仅完成清单/锁与离线依赖树静态核对，本机无 macOS 工具链与实机，未编译、链接或验证 AppKit 探测、Carbon 热键或真机 IME。
- 显式 CLI 快捷键在默认 `Alt+Space` 空闲且持久化设置指向另一可用键时的真实进程分支未单独跑私有桌面脚本，由启动优先级纯函数测试与冲突路径真实进程测试覆盖；IME 组合态 Esc 优先逻辑由 `prefer_character_input`/宿主组合态守卫实现，真实微软拼音候选窗仍需专用输入桌面验证。
- 仍保留的 P23w 未覆盖项（ARM64、真实微软拼音、多显示器混合 DPI、真实托盘、真实剪贴板、睡眠唤醒、安装升级）不变。

## 七、P23c 返工与 P23r 第 2/4/6 项回归（2026-12-15）

本节只处理 P23r 审查的第 2、4、6 项；第 1、3、5 项留给对应 Unix/测试脚本任务，未修改 `crates/platform/src/unix/`、`desktop/src/launcher/unix_platform.rs`、`docs/P23-macos.md` 或外部测试脚本。未重编 Release、未运行 bench，未触碰 `target/soak`、真实凭据、剪贴板或用户数据。

### 1. 修复内容

- **第 2 项：嵌入 NSH 面板 IME 组合态 Esc**
  - `crates/launcher-view/src/model.rs` 增加 `PanelCompositionProbe`（`Arc<dyn Fn(&mut Window, &mut App) -> bool>`）并保存在 `PanelState`；`LauncherView::set_panel_composition_probe` 由宿主在打开面板后绑定，`hide_panel` 释放，避免旧实例残留。
  - `crates/desktop/src/launcher/panel.rs` 新增 `PanelHost::has_ime_composition`，直接读取真实内嵌 `AppView` 的 `EntityInputHandler::marked_text_range`；`crates/desktop/src/launcher/runtime.rs` 在打开面板时把当前 `PanelHost` 的探针绑定到启动器视图。
  - `crates/launcher-view/src/view.rs` 的捕获阶段 `panel_escape_requested` 改用真实 AppView 探针，不再用启动器保留查询框 `controller.is_composing()` 代替面板组合态；组合态下放行 Esc 给平台输入法/内嵌 AppView。面板模式的根冒泡 `on_key_down` 不再二次处理 Esc，避免组合态被内嵌视图清理后又在冒泡阶段误关面板；非组合态仍由捕获阶段发出唯一 `PanelBackRequested`。
  - `crates/desktop/examples/p17_acceptance.rs` 在原有 `nsh_panel_return_restores_query_selection_and_focus` 检查内加入真实回归：打开真实 NSH 面板并等待夹具输入框聚焦，通过 `AppView` 的 `EntityInputHandler::replace_and_mark_text_in_range` 建立 IME 组合态，发送真实 Escape 后确认面板保持打开且组合态被清理；再发送第二次 Escape 关闭面板，恢复窗口高度、查询选中与启动器输入焦点。保持 P17 报告 27 项检查数不变。
- **第 4 项：消除 macOS `libtest` 递归**
  - `crates/desktop/src/launcher/backend.rs` 的 Unix 应用夹具不再复制/硬链接当前 libtest 测试二进制，改为生成带 `0755` 权限的独立 shell 脚本作为启动目标：脚本写入 `runba-p23-fixture` marker 后立即退出，忽略传入参数。macOS `.app` 的 `CFBundleExecutable` 指向该脚本；Linux `.desktop` 的绝对 `Exec` 也改用脚本，不再依赖测试二进制的 `--list` 行为。
  - `AppFixture` 增加 `marker_path`，真实启动测试在成功路径轮询并校验 marker 内容（5 秒上限），证明应用索引真实执行了夹具而不只是 `open`/spawn 返回成功；Windows 夹具仍用当前测试二进制的 `.lnk`，不写 marker。
- **第 6 项：基准异常/超时回收 Job 树与临时根**
  - `crates/desktop/Cargo.toml` 的 Windows 开发依赖补充 `Win32_Security` 与 `Win32_System_JobObjects`（`Cargo.lock` 未因本项改动）。
  - `crates/desktop/examples/p22_bench.rs` 新增 `JobGuard`：创建启用 `JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE` 的匿名 Job，子进程以 `CREATE_SUSPENDED` 创建、加入 Job 后才 `ResumeThread`；`run_on_private_desktop` 的父进程等待由无限改为 30 分钟有界等待，超时/等待异常时 `TerminateJobObject` 并等待活动进程归零，再关闭桌面。
  - 父进程预生成隔离根并通过 `RUNBA_P22_BENCH_ROOT` 交给子进程；新增 `TempRootGuard` 在父进程和 `run_child` 的成功、错误、结果缺失和 drop 路径清理临时根，避免 `run_child` 的 `result?` 提前返回跳过 `remove_dir_all`，也覆盖子进程被超时终止后父进程兜底清理。
  - `SpawnedRunba` 持有自己的 Job：启动真实 `runba` 时先挂起创建再加入 Job；`wait_exit` 超时时先终止 Job 树并确认活动进程归零；`Drop` 也先终止/等待 Job 树、关闭 Job 句柄后再关闭进程句柄与日志文件。
  - 示例内新增 2 个单元测试：`job_guard_close_terminates_suspended_child` 验证关闭 Job 会终止挂起创建后恢复的子进程；`temp_root_guard_removes_directory_on_drop` 验证错误/drop 路径会删除隔离根目录。

### 2. 实际执行命令与结果

```powershell
cd C:\kong\personal-projects\runba\code\runba

cargo check --locked -p runba-launcher-view -p runba-desktop `
  --lib --example p17_acceptance --example p22_bench
cargo test --locked -p runba-desktop --lib
cargo test --locked -p runba-launcher-view --lib
cargo test --locked -p runba-desktop --example p22_bench
cargo clippy --locked -p runba-launcher-view -p runba-desktop --all-targets -- -D warnings
cargo run --locked -p runba-desktop --example p17_acceptance -- `
  --report target/p17-desktop-p23c.json
rustfmt --edition 2024 --check <本次修改的 7 个 Rust 文件>
```

| 项 | 实测结果 |
|---|---|
| `cargo check` | 退出 0，按 `--locked` 编译 `runba-launcher-view`/`runba-desktop` 库与 P17/P22 示例 |
| `runba-desktop` 库测试 | **55/55** 通过（含 `launcher::backend::tests` 5 项跨平台后端夹具/刷新测试） |
| `runba-launcher-view` 库测试 | **13/13** 通过 |
| P22 示例单元测试 | **2/2** 通过（Job 关闭终止挂起创建子进程、TempRootGuard drop 删除隔离根） |
| 严格 clippy | `runba-launcher-view` 与 `runba-desktop` `--all-targets -- -D warnings` 通过 |
| P17 真实私有桌面验收 | **PASS 27/27**，报告 `target/p17-desktop-p23c.json` SHA-256 `05FD1A22C8DE4795B684A5C6746D14A245F80A0C1A12E824F41725FB83FDF212`；`nsh_panel_return_restores_query_selection_and_focus` 详情包含 `composing_panel_open=true composing_escape_cleared=true`，第二次 Escape 后 `escape_query="p17panel"`、`escape_viewport=(680.0, 208.0)`、`typed="p17panelx"` |
| 格式检查 | 本次修改 7 个 Rust 文件 `rustfmt --edition 2024 --check` 通过 |

### 3. 剩余风险与未验证范围

- **真实系统 IME 候选窗未在本机验证**：P17 回归通过真实嵌入手柄和真实 GPUI 键分发覆盖了“AppView 标记区组合态时 Esc 不关面板、由内嵌视图清理组合、再次 Esc 才返回”的逻辑，但本机没有专用输入桌面与真实微软拼音候选窗；Windows 微软拼音、macOS 系统拼音、Linux Fcitx/IBus 的候选窗/合成事件仍需各平台专用输入桌面或 VM 回归。
- **macOS/Linux 夹具仅静态修改**：本机仅有 `x86_64-pc-windows-msvc` 目标，未编译/执行 macOS `.app` 脚本启动路径，也未在 Linux 运行新的 `.desktop` + marker 夹具；macOS `open -na` 实际是否接受该可执行脚本及 5 秒 marker 等待需在 macOS 门禁实跑确认（如系统策略不接受脚本，可在 macOS 门禁内改用 clang 编译最小 marker helper）。
- **P22 完整基准/超时路径未重跑**：按任务边界未重编 Release、未运行 bench；Job 与临时根行为由编译、clippy 和 2 项示例单元测试覆盖，完整 30 分钟超时分支及实际基准中的嵌套 Job 路径需后续基准任务确认。父进程被强制终止（如 `TerminateProcess`/任务管理器结束）时，Job 句柄关闭会由内核回收子进程树，但临时根目录可能仍残留（没有控制台 Ctrl+C 处理器），这是本项保留的异常边界。
- 未修改 P23r 第 1、3、5 项或任何 `platform/src/unix` 文件；P24/P25 及既有未覆盖项不变。

## 八、P23d 续派返工：面板焦点恢复、注释同步与 marker 竞态（2026-12-15）

本节处理 P23r2 第 3 项，并同步 `runtime.rs` 过时 Unix 轮询注释、修正 `backend.rs` 的 Unix marker 初创空文件竞态。只修改 `launcher-view/src/view.rs`、`desktop/src/launcher/{panel,runtime,backend}.rs`、`desktop/examples/p17_acceptance.rs` 和本文件；未改 `adapter.rs`/`window.rs`（P23l3 占用），未重编 Release、未运行 bench、未触碰 `target/soak`、真实输入/剪贴板或用户数据。

### 1. 修复内容

- **面板模式焦点恢复（优先通过 view 暴露）**
  - `LauncherView` 在 `view.rs` 内新增并私有持有 `PanelFocusRestorer`：`set_panel_focus_restorer` 由宿主绑定当前 `PanelHost`，`focus_active_input` 暴露统一入口（面板打开时只恢复真实 AppView，面板未打开时才聚焦启动器输入框；加载/错误态没有 AppView 时返回 false，不把焦点落回隐藏查询框）。`show_panel` 重置回调、`hide_panel` 释放回调，避免旧面板实体被后续窗口激活误引用。
  - `attach_window` 改为按当前模式分流焦点：窗口重新激活观察器走 `focus_active_target`；同时注册 `cx.on_focus` 监听启动器焦点句柄“自身成为最终焦点”，在适配器仍无条件调用 `view.focus_handle()` 的现有路径下立即把焦点转交给面板恢复回调（使用 `on_focus` 而非 `on_focus_in`，因为面板根节点注册同一句柄作为焦点路径锚点，AppView 聚焦时该句柄已是祖先，`on_focus_in` 不会触发）。
  - 面板根节点增加 `.track_focus(&self.focus_handle)` 作为焦点路径锚点；面板模式下 `LauncherView` 的 `EntityInputHandler` 增加模式守卫：`accepts_text_input` 返回 false，`text_for_range`/`selected_text_range`/`marked_text_range`/`bounds_for_range`/`character_index_for_point`/`text_length_utf16` 返回 None，`unmark_text`/`replace_text_in_range`/`replace_and_mark_text_in_range` 忽略平台误投递事件，确保激活/重显示过渡期间即使句柄短暂切换也不会改写保留的 query 或伪装 IME 组合态。
  - `PanelHost` 新增 `focus_app` 返回是否找到可聚焦 AppView；`runtime.rs` 打开面板时绑定焦点恢复回调并调用 `view.focus_active_input`，`close_panel` 隐藏面板后同样走 view 的焦点入口，恢复启动器查询框。未修改 `adapter.rs`/`window.rs`，现适配器行为由 view 的焦点转交兼容。
- **Unix 轮询注释同步**
  - `RuntimeHost::set_wake_notifier` 默认实现注释从“Unix 仍由轮询”改为说明 Windows/Unix 已各自接入热键、IPC 与托盘/Portal 唤醒，未覆盖平台保持空操作、1000ms 仅作定时兜底；`wait_for_activity` 注释同步说明平台事件通过 Notify 立即唤醒。
- **Unix marker 初创空文件竞态**
  - `backend.rs` 的夹具脚本改为先写同目录 `*.ran.tmp` 再 `mv -f` 原子改名为 marker，`wait_for_fixture_marker` 循环等待完整 `runba-p23-fixture` 内容直到 5 秒上限，既避免首次看见空文件立即断言，也容忍旧脚本或调度间隙的半成品。
- **P17 私有桌面真实回归**
  - 在既有 `nsh_panel_return_restores_query_selection_and_focus` 内补齐（保持 P17 报告 27 项检查数）：
    1. **失焦再激活**：在私有桌面打开独立 GPUI 探针窗口真实抢占激活，等待启动器 `is_window_active=false`，关闭探针并 `activate_window` 等待恢复 active；核对 GPUI 焦点句柄为 `launcher_focused=false, panel_focused=true`，向窗口派发真实 `u` 键后真实 AppView 输入框文本含 `u`，启动器保留 query 仍为 `p17panel`。
    2. **组合态 Esc**：通过真实 AppView `EntityInputHandler` 建立 `ni` 组合态并发送 Escape，面板保持打开且组合态被清理（`composing_panel_open=true, composing_escape_cleared=true`）。
    3. **隐藏重显示**：通过真实 IPC `runba toggle` 隐藏再显示窗口（等待 `window.is_none()/!visible` 与恢复），确认面板实例存活；再次核对 `reshow_launcher_focused=false, reshow_panel_focused=true`，通过真实 `HostChannel` 发送 `p13.focus-input` 回到夹具输入框后派发 `r`，AppView 文本含 `ur` 而启动器 query 仍为 `p17panel`。
    4. **返回恢复**：重显示后派发普通 Escape 关闭面板，等待窗口高度收敛后验证 query/选中保留、`escape_viewport=(680, 208)`，后续键入 `x` 得到 `p17panelx`。
  - 同时把面板返回后的固定帧数等待改为有界等待“窗口视口高度与当前布局高度收敛”（`wait_launcher_viewport_matches_layout`），避免高负载下下一帧 resize 尚未到达造成既有高度断言偶发失败；不改生产窗口尺寸逻辑。

### 2. 实际执行命令与结果

```powershell
cd C:\kong\personal-projects\runba\code\runba

cargo check --locked -p runba-launcher-view -p runba-desktop `
  --lib --tests --example p17_acceptance
cargo test --locked -p runba-launcher-view --lib
cargo test --locked -p runba-desktop --lib
cargo clippy --locked --no-deps -p runba-launcher-view -p runba-desktop `
  --lib --example p17_acceptance -- -D warnings
cargo run --locked -p runba-desktop --example p17_acceptance -- `
  --report target/p17-desktop-p23d.json
cargo run --locked -p runba-desktop --example p17_acceptance -- `
  --report target/p17-desktop-p23d-repeat.json
rustfmt --edition 2024 --check <本次修改的 5 个 Rust 文件>
```

| 项 | 实测结果 |
|---|---|
| `cargo check` | 退出 0，按 `--locked` 检查两个目标 crate 库、测试与 P17 示例 |
| `runba-launcher-view` 库测试 | **13/13** 通过 |
| `runba-desktop` 库测试 | **61/61** 通过（含并行任务新增测试；`launcher::backend::tests` 全部通过） |
| 严格 clippy | 指定两包 `--no-deps --lib --example p17_acceptance -- -D warnings` 通过；另单独 `cargo clippy --locked -p runba-launcher-view --lib -- -D warnings` 通过 |
| P17 真实私有桌面验收 | **PASS 27/27**，报告 `target/p17-desktop-p23d.json` SHA-256 `BD9D7C479B213CFD18B959C67D2C8D936869A5886E9002910C37FE233E360B00`；检查详情 `activation_ok=true launcher_focused=false panel_focused=true activation_query="p17panel" activation_input=Some("u") composing_panel_open=true composing_escape_cleared=true reshow_ok=true panel_survived_hide=true reshow_launcher_focused=false reshow_panel_focused=true reshow_query="p17panel" reshow_input=Some("ur") escape_query="p17panel" escape_viewport=(680, 208) typed="p17panelx"` |
| P17 重复复跑 | **PASS 27/27**，报告 `target/p17-desktop-p23d-repeat.json` SHA-256 `E3DBBC99343087083DBD7A74C3C9CD4FACF57C82F6DCC9A2692FB65287A0CE4D` |
| 格式检查 | 本次修改 5 个 Rust 文件 `rustfmt --edition 2024 --check` 与 `git diff --check` 通过 |

### 3. 剩余风险与未验证范围

- 真实系统 IME 候选窗仍未在本机专用输入桌面验证；P17 通过真实 AppView `EntityInputHandler` 组合标记、真实 GPUI 键分发和真实 HostChannel/窗口激活覆盖了焦点句柄与组合态守卫，Windows 微软拼音、macOS 拼音、Linux Fcitx/IBus 候选窗仍需对应输入桌面/VM 实跑。
- 本机仅 `x86_64-pc-windows-msvc`；`backend.rs` marker 原子改名与循环等待仅在 Windows 编译检查，Linux/macOS 门禁需实际执行夹具启动测试确认 shell 行为。
- `adapter.rs`/`window.rs` 未修改，P23l3 后续若调整窗口聚焦调用，应保持调用 `LauncherView::focus_active_input` 或保留启动器句柄聚焦触发 view 焦点转交的语义；当前回归覆盖现有适配器路径。
- 完整 clippy 非 `--no-deps` 在本轮并行工作区会被 `crates/plugin-center` 的 P24k 改动阻断（`production_config.rs` 的 `chunks_exact_to_as_chunks` 与未使用字段警告），不在本任务写入范围；目标两包使用 `--no-deps` 严格门禁通过。
- 按派工要求未做全量/Release 重编、未运行 bench、未改共享文档/其他项目或 `target/soak`，无提交、推送或发布。

## 九、P25w2 续派：修复固定旧计数并强化复用证据校验（2026-12-15）

本轮只改 `tests/platform/windows/run.ps1` 与 `docs/P23-windows.md`。针对 P25f3 已验收的 `59 项检查 / 22 张截图` 与主控 `target/final-platform.log` 中 `reuse_official_six_plugin_evidence` 失败（旧脚本固定要求 50/19），根治所有固定旧计数，同时保留 P18w 原有 50 项与 P25f 新增 9 项回归；未重编、未启动宿主、未触碰 `target/soak`、真实桌面、剪贴板、正式数据或系统跟踪，无提交或共享文档修改。

### 1. 校验规则（不再比较固定总数，改为必需集合 + 严格身份/摘要）

- **检查集**：新增 `Test-RequiredCheckSet`，按必需检查名集合核对，不再用固定 `checks.Count` 相等判断。所有实际检查必须名称非空、唯一且 `pass=true`；必需检查一个不能少；允许未来追加通过项（扩展被记录在 `extra`），但追加失败/重复/空名都会使校验失败。
  - P10 必需 17 项；P17 后台必需 110 项、桌面必需 27 项；P21 桌面必需 21 项、设置清单必需 32 项；原始六包必需 59 项（P18w 50 项 + P25f 新增 9 项，含 `p25f_market_catalog_signature_verified` 到 `p25f_session_shutdown_cleans_resources`）。
  - 报告顶层 `pass` 必须为真；P17 `failures` 若存在必须为空；P21 设置清单 `checksPassed/checksTotal` 必须与实际检查统计一致；P10 清单 `checksPassed == checksTotal` 且不少于必需 17 项。
- **截图身份与摘要**：增强 `Test-ScreenshotManifest`。
  - 必需身份集合：P10 7 个 `(file|theme|scenario)`；P21 12 个 `(file|theme|scenario)`；原始六包 22 个 `(file|plugin|scenario)`（含新增 `p25f-01-clipboard-image-tag.png|qrcode|clipboard-image-tag`、`p25f-02-qrcode-scan-valid.png|qrcode|clipboard-image-scan-valid`、`p25f-03-qrcode-scan-invalid.png|qrcode|clipboard-image-scan-invalid`）。
  - 每条截图必须有合法叶子文件名（拒绝目录分隔符/路径穿越/绝对路径）、合法 64 位 SHA-256、若声明宽高则必须为正数；文件名与身份不得重复；文件必须位于对应证据目录且 SHA-256 与清单一致；目录内未登记的 `.png` 视为破坏证据；允许追加已登记且身份唯一、文件/摘要有效的扩展截图。
  - 六包插件清单顶层 `pass=true`、`defects` 必须为空；必需六 ID 各出现一次：`runba.calculator`、`runba.code-helper`、`runba.password`、`runba.json-editor`、`runba.qrcode`、`runba.clipboard`；每个插件必须有非空 `id/name/version/command/artifact/sha256/size`，`artifact` 叶子必须为 `<id>-<version>.runba` 且不得为绝对路径或含 `..`；`code/runba-plugins/dist/artifacts` 下实际文件必须存在且大小、SHA-256 与清单一致；拒绝缺失必需插件、重复 ID、身份/路径不符或产物不匹配，允许追加合法扩展插件。
- 原有 26 项启动器私有桌面验收检查全部保留，未删减或弱化；pinned 二进制、目标 profile、恢复/清理等逻辑未改。

### 2. 隔离验证（未启动宿主、未编译）

- PowerShell AST 语法检查：通过（`PARSE_OK`）。
- 隔离 fixture（在 `%TEMP%` 复制真实 P10/P17/P21 报告、三套截图清单/图片、六个当前 `.runba` 产物；测试后删除）：
  - 正常证据：4 项复用检查全部通过；六包详情为 `official checks=59 passed=59 required=59/59 extra=0`、`截图=22（必需22/22，额外0）身份/摘要核验通过`、`插件=6（必需6/6，产物匹配6/6）通过`、`defects=0`；当前清单 SHA-256 `eb9271f8981f6f06fb373d687ac9626b507753bf940581de23cba39b676167aa`。
  - 正向扩展：向六包清单追加 1 个通过检查与 1 张已登记新截图（同步新增 P10/P17/P21 检查与 P21 清单计数）后全部通过；六包详情变为 `checks=60 passed=60 required=59/59 extra=1`、`截图=23（必需22/22，额外1）`，验证不再因未来扩展失败。
  - 破坏证据 16 组全部按预期拒绝：缺少必需检查、追加失败检查、重复检查、缺少必需截图、截图哈希不符、重复截图身份、未登记 PNG、产物字节篡改、产物缺失、缺少必需插件、重复插件 ID、`pass=false`、`defects` 非空、P10 必需检查失败、P21 设置检查失败、P21 截图哈希不符。隔离测试共 24 个断言全部通过（`SELFTEST_OK assertions=24`）。
- 只读调用抽取函数核对当前真实证据（不启动宿主）：4 项复用检查全部通过，六包为 `checks=59 required=59/59`、`截图=22 required=22/22`、`插件=6/6`；`run.ps1` 当前 SHA-256 `26479c8193d44c343e4e9cbc52da26c5929898dea76b8215087d352528c172e9`。

### 3. 缺口与主控复跑

- 本轮按派工未实际启动宿主、未运行全量私有桌面脚本，也未编译/打包；主控需用同一 Release 固定 pair 重跑 `tests/platform/windows/run.ps1` 确认 `target/final-platform.log` 对应的 25/26 变为 26/26，并核对新报告 `reusedEvidence.official` 的 `checks=59`、`screenshots=22`、`plugins=6`、`missing*` 为空及 `artifactsValid=true`。
- 未来证据继续追加检查/截图/合法扩展插件无需改脚本计数即可通过；若新增**必需**场景，应在后续验收任务中把其名称/身份加入本脚本必需集合，而不是恢复固定总数，以保持扩展能力与回归强度。
- 历史 P23w/P23b–P23d 实测记录保持原样；P23w 早期 25/26 的 CLI 快捷键问题已由 P23b 修复，P23w2 仍保留该回归检查。
