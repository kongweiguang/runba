<!-- @author kongweiguang -->

# P22s Windows 24 小时真实常驻验收脚本

文档入口：[实施计划](../../../docs/实施计划.md) · [实施进度](../../../docs/实施进度.md) · [主仓入口](../README.md)

交付物：

| 路径 | 用途 |
|---|---|
| `tests/soak/run.ps1` | PowerShell 7 单脚本：固定复制已有 Release 二进制，在私有桌面真实常驻并输出报告 |
| `docs/P22-soak.md` | 运行方法、安全边界、报告字段、验收判据、短测证据和未覆盖范围 |

本次 P22s 只新增上述两个路径，未修改其他主仓文件，未提交、推送或发布。

## 一、用途与安全边界

- **轻量、可复跑**：脚本不调用 Cargo、不做重型构建，只读取已有构建（默认 `target/release/runba.exe` 与 `target/release/runba-script-worker.exe`），用 PowerShell 7 自带的 Roslyn 内存编译一个 Win32 P/Invoke 辅助类。
- **所有写入限于忽略目录**：每次运行在 `target/soak/<UTC时间>-pid<pid>-<随机>/` 下建立唯一目录，固定副本放到 `bin/`，日志和证据写到 `logs/`、`manifest.json`、`samples.csv`、`events.ndjson`、`report.json`；临时 `isolated-root/` 也在这里创建并在退出检查后删除。已有 `.gitignore` 的 `**/target/` 忽略整个目录。
- **固定二进制**：复制 `runba.exe` 和 `runba-script-worker.exe` 到唯一 `bin/`，记录源文件与复制件的 SHA-256，复制后核对相等；启动时只使用副本，通过 `RUNBA_SCRIPT_WORKER` 指向固定 worker 副本，运行结束后再次核对副本哈希未变。源路径可用 `-RunbaBin` / `-WorkerBin` 覆盖（短测可指向 Debug，默认必须 Release）。
- **私有桌面隔离**：用 `CreateDesktopW` 创建唯一私有桌面 `RunbaSoak-<pid>-<随机>`，再用 `CreateProcessW(..., lpDesktop, ...)` 把宿主放到该桌面；脚本不调用 `SwitchDesktop` 或 `SetThreadDesktop`，运行前后读取并比对当前线程桌面（`Default` 等）必须一致，因此不切换、不抢夺当前用户桌面。
- **只监控自己创建的进程**：宿主先以挂起方式创建，立即加入本次创建的 Job Object（`JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE`）后再恢复；后续只通过自己的宿主句柄和本 Job 的 `QueryInformationJobObject` 查询活动 PID/记账，不 `OpenProcess` 枚举、不扫描系统进程表、不使用系统跟踪、不提权。Job 内 Windows 自动挂接的 `System32\conhost.exe` 被识别为系统辅助进程单列；除宿主、固定 worker 副本和系统 conhost 之外出现任何进程路径都记异常。
- **真实隔离数据**：命令行固定使用唯一 `--profile`、`--hidden`、唯一 `--isolated-root <runDir>\isolated-root`。`--isolated-root` 走现有 `StorageEnvironment::Test`：存储只在隔离根下，剪贴板/文件对话框/通知/网络等系统绑定显式拒绝，剪贴板历史使用默认拒绝配置（不启动监听、不访问系统凭据库/系统剪贴板）；脚本也不读写任何真实用户配置、应用数据或用户目录，只读取系统版本/CPU 注册表项和自身工作区二进制。
- **不启用热键/剪贴板干扰**：脚本不调用 `toggle`、`rebind`、不发送热键或键盘输入、不读写剪贴板。`--shortcut Ctrl+Alt+Shift+F12` 在私有桌面内由 Runba 自行登记（现有平台实现按窗口所属桌面生效）；脚本只读取 `status.shortcut.state` 记录，不触发该快捷键。
- **后台助手约束**：脚本内部不启动后台助手；`status`/`quit` 是同步、无窗口、有超时的短客户端进程。主控若要把 24 小时脚本本身放后台，使用 `Start-Process -WindowStyle Hidden`（见下）。

## 二、运行方法

在 `C:\kong\personal-projects\runba\code\runba` 下运行，要求 PowerShell 7：

```powershell
# 正式 24 小时常驻（默认 86400 秒、60 秒采样、60 秒预热）
pwsh -NoLogo -NoProfile -File .\tests\soak\run.ps1

# 主控若需后台运行，必须使用隐藏窗口（示例只返回脚本 PID）
$p = Start-Process -FilePath pwsh -WindowStyle Hidden -PassThru `
  -ArgumentList @('-NoLogo','-NoProfile','-File',
    'C:\kong\personal-projects\runba\code\runba\tests\soak\run.ps1')
$p.Id

# 短测（必须显式允许，否则脚本拒绝并把短运行当作通过）
pwsh -NoLogo -NoProfile -File .\tests\soak\run.ps1 `
  -AllowShortRun -DurationSeconds 10 -SampleIntervalSeconds 2 `
  -WarmupSeconds 2 -StartupTimeoutSeconds 20 -QuitTimeoutSeconds 10
```

可选参数：`-RunbaBin`、`-WorkerBin`、`-ProfileName`、`-Shortcut`、`-RepoRoot`、`-DurationSeconds`、`-SampleIntervalSeconds`、`-WarmupSeconds`、`-StartupTimeoutSeconds`、`-QuitTimeoutSeconds`。默认使用当前唯一 `target/soak/<runId>/` 中固定副本。

### 查看与核对报告

```powershell
$runDir = Get-ChildItem .\target\soak -Directory | Sort-Object LastWriteTime | Select-Object -Last 1
$reportPath = Join-Path $runDir.FullName 'report.json'
$r = Get-Content $reportPath -Raw | ConvertFrom-Json -Depth 20

$r.verdict
$r.pass
$r.validationPass
$r.hostActiveMonotonicSeconds
$r.totalScriptMonotonicSeconds
$r.criteria | Format-List
$r.anomalies | Format-Table -AutoSize
$r.resources.targets | Format-List
$r.cleanup | Format-List

# 周期样本趋势（CSV）与状态/退出日志
Import-Csv (Join-Path $runDir.FullName 'samples.csv') |
  Select-Object sampleIndex,utc,elapsedSeconds,hostAlive,statusOk,visible,shortcutState,
    cpuNormalizedPercent,hostPrivateMiB,combinedPrivateMiB,hostHandles,workerCount,helperCount |
  Format-Table -AutoSize
Get-Content (Join-Path $runDir.FullName 'logs\host.stdout.log')
Test-Path (Join-Path $runDir.FullName 'isolated-root')   # 正常清理后应为 False
```

`manifest.json` 记录运行开始时的环境、固定副本源/副本 SHA-256 和隔离根；`events.ndjson` 增量记录生命周期与异常事件；`samples.csv` 每行包含 UTC、相对启动的单调耗时、status 核对结果和本 Job 的 CPU/内存/句柄/IO 趋势。

## 三、报告判据与异常/中断语义

### 采样与资源

- 宿主启动后轮询 `status --profile ...` 至就绪，之后按 `SampleIntervalSeconds` 定期调用；每次核对：进程句柄仍存活、Job 仍有宿主、`status.running=true`、`status.pid` 等于本次创建宿主 PID、`status.profile` 等于唯一 profile、`status.visible=false`（隐藏常驻）。启动/采样超时、字段不一致、非零退出或宿主提前退出都记异常。
- 每次采样读取本 Job 记账（Job User+Kernel 累计时间）和 Job 内进程的 `GetProcessTimes`、`GetProcessMemoryInfo`（`PrivateUsage`、`WorkingSet`）、句柄数、IO 字节；分别记录宿主、固定 worker、系统 conhost，合并值包含三者。CSV 还记录 `shortcutState`、`trayAvailable`、`statusLatencyMs`、`workerPids`、`helperPids`。
- 报告汇总样本数、预热后稳态样本数、CPU 原始百分比（单核=100%）、按逻辑处理器归一化百分比（类似任务管理器总 CPU），以及内存/句柄最小、均值、最大、P95 和每小时线性趋势（MiB/h、句柄/h）。
- 报告单独给出计划目标评估：`targets.cpuIdleTargetMet`（稳态归一化均值 ≤ 0.2%）与 `targets.privateMemoryTargetMet`（合并私有内存最大 ≤ 50 MiB，计划中的“争取”目标，含宿主、worker 和 conhost）。**这两个目标不改变运行完整性 `pass` 的定义**，便于 P22a/主控对照未达目标；24 小时验收必须同时查看 `pass` 与 `resources.targets`。

### 清理

- 正常完成或收到中断后，优先向本次 profile 发送 `quit`，有界等待宿主退出；核对退出码为 0、stdout 包含“有序退出”和“清理=true”、Job 退出后无残留进程。
- 若 `quit` 失败、超时或 Job 仍有进程：记录异常，调用 `TerminateJobObject` 兜底并等待宿主结束，报告会明确 `fallbackTerminateUsed=true`；不会因此标记通过。
- 关闭进程/Job/私有桌面句柄并核对均成功，删除隔离根并重试核对不存在；再次核对固定副本 SHA-256 未变、当前桌面未变。任何清理失败追加异常并令 `pass=false`。

### 通过条件与退出码

| 情况 | verdict | pass | validationPass | 退出码 |
|---|---|---:|---:|---:|
| 完整 24 小时、全程无异常、清理全通过 | `pass` | `true` | `false` | 0 |
| 显式 `-AllowShortRun` 且短时运行完整性全通过（**不冒充 24 小时**） | `validation-pass` | `false` | `true` | 0 |
| 宿主/status/资源采样异常、清理失败、固定哈希变化、桌面变化 | `fail` | `false` | `false` | 1 |
| 收到 Ctrl+C / Ctrl+Break 中断（尝试优雅清理后仍不通过） | `interrupted` | `false` | `false` | 130 |
| 参数错误、未允许的短时运行、运行前缺少二进制 | （无报告或参数错误） | — | — | 2 |

`pass` 仅当 `DurationSeconds >= 86400`、实际宿主单调存活时长 `hostActiveMonotonicSeconds >= 86400`、所有完整性 `criteria` 为真且异常数为 0 时为 `true`。`anomalies`、清理失败或中断任一出现都不会通过；脚本自身被强杀时由 Job 的 `KILL_ON_JOB_CLOSE` 回收自有子进程，且不会产生“通过”报告。标准输出与报告同时打印 `verdict/pass/validationPass/实际单调耗时/报告路径`。

## 四、本轮短测与效果验证（未启动 24 小时）

环境：Windows 11 x64 10.0.26300.0（注册表 `ProductName` 显示 Windows 10 Pro），AMD Ryzen 9 7950X（32 逻辑处理器），63.148 GiB 内存，PowerShell 7.7.0，.NET 11.0.0，本地时间 UTC+8。Release 二进制由 Pi A 已构建的现有产物复制，未重新编译：

- `runba.exe` SHA-256：`b855c731685d54e26145c34e65a79d332120ae56362a14b54f17f1e257cde523`
- `runba-script-worker.exe` SHA-256：`b1a5fba504ab558e1d6c6471b4e0657c7026a1ab16e79a670b3d0e808244251b`
- 最终脚本 SHA-256：`53986ad5b026175bbf83a362eb01f12a6c9f84c75a5587cca89dd42ccd198c99`

### 1. 短时通过验证（脚本实际可用）

命令：

```powershell
pwsh -NoLogo -NoProfile -File .\tests\soak\run.ps1 -AllowShortRun `
  -DurationSeconds 10 -SampleIntervalSeconds 2 -WarmupSeconds 2 `
  -StartupTimeoutSeconds 20 -QuitTimeoutSeconds 10
```

报告：`target\soak\20261214T162214382Z-pid18628-475e4776\report.json`（UTC 时间戳 `2026-12-14T16:22:14Z` 附近）。实测：

- `verdict=validation-pass`，`pass=false`，`validationPass=true`，`integrityPass=true`，异常 0。
- 宿主实际单调存活 `10.090878s`，总脚本耗时 `10.707737s`，5 个样本、4 个预热后稳态样本。
- 宿主 PID 一致、`visible=false`、`shortcutState=active`、`trayAvailable=false`（私有桌面无 Explorer 托盘），每次 status 均成功。
- 稳态 CPU 归一化均值 `0.024349%`（原始均值 `0.779152%`），CPU 0.2% 目标满足；宿主私有内存最大 `58.550781 MiB`，含固定 worker（未启动）和系统 conhost 的合并私有内存最大 `59.777344 MiB`，50 MiB 争取目标未达并如实记录（不影响完整性 `validation-pass`）。
- 运行期间 Job 内仅宿主 + 系统 `conhost.exe`，无插件 worker；本地隔离根产生 4 个文件、20800 字节并在退出后删除；宿主退出码 0，`quit` 退出码 0，stdout 含“有序退出/清理=true”，Job 无残留进程，句柄/私有桌面关闭成功，固定副本 SHA-256 前后一致，当前桌面前后均为 `Default`。

### 2. 中断不能标通过

用隐藏后台启动同一最终脚本（`-AllowShortRun -DurationSeconds 20 ...`），在 `host-ready` 后向仅属于该脚本的进程组发送 `CTRL_BREAK`（不触碰其他进程）。结果：

- 报告 `target\soak\20261214T162231655Z-pid57672-989b9a8c\report.json`：`verdict=interrupted`，`pass=false`，`validationPass=false`，`integrityPass=false`，退出码 130。
- 仍执行优雅 `quit`：宿主退出码 0、清理标记为真、隔离根已删除、无异常；但中断结论保持不通过。

### 3. 异常不能标通过

用 `Start-Process -WindowStyle Hidden` 启动短测脚本，在宿主启动阶段强制结束本次创建的宿主 PID（只依据该次运行事件中的自有 PID）。结果：

- 报告 `target\soak\20261214T162240107Z-pid90924-86793f4d\report.json`：`verdict=fail`，`pass=false`，`validationPass=false`，退出码 1，异常包含 `host-exited-during-startup`、`host-exit-code`、`cleanup-marker-missing`、`isolated-root-unused`；Job 退出后无残留，隔离根已清理。

另核对：不传 `-AllowShortRun` 运行 10 秒被拒绝并退出 2；源二进制路径不存在时在创建运行目录前失败并退出 2，不产生通过报告。

## 五、未覆盖与后续

- **未启动 24 小时**：本轮只做上述短时/中断/异常验证，24 小时完整常驻必须由主控在审阅脚本后亲自运行默认命令；本文不预称 24 小时通过，也不把短测 `validationPass` 当作 P22s 验收通过。
- **GPU/共享资源**：未采集 GPU 与共享工作集拆分（需要额外全局 GPU 性能计数器，不符合轻量、仅自有进程边界）；只记录 `PrivateUsage`、`WorkingSet`、CPU、句柄和 IO，`WorkingSet` 仍包含可共享页面但未单列。
- **无插件常驻**：脚本固定复制并会在出现时监控 `runba-script-worker.exe`，但本轮只验证无插件空闲常驻；未覆盖插件 worker 长期运行、插件开关 200 次、100 个插件清单、连续唤起 1,000 次、压力/规模测试（属于 P22a/P22x 或后续任务）。
- **私有桌面限制**：不验证交互式热键触发、真实托盘菜单点击、微软拼音输入法、多屏/DPI、锁屏/睡眠唤醒、第三方窗口焦点与真实系统剪贴板；私有桌面依靠隔离与现有 P05/P20/P21 测试边界，真实桌面交互留 P23/P25。
- **平台与构建**：只在 Windows x64、PowerShell 7.7、现有 Release 构建上实测；未覆盖 macOS/Linux、Windows ARM64、无 PowerShell 7 环境或 Release 重新构建后的新哈希（重新构建后直接复跑，报告会记录新 SHA-256）。
- **强杀脚本本身**：脚本被 `Stop-Process`/崩溃强杀时无法写最终报告；Job 的 `KILL_ON_JOB_CLOSE` 会回收自有子进程，但该次不会产生通过结论。
