#requires -Version 7.0
# @author kongweiguang
<#
P25search 试用入口真实搜索/启动/重启/旧空索引升级验收（Windows 私有桌面）。
从当前 dist/windows-x64 与 dist/developer 生成独立临时预览（不触碰在用 dist/preview
及其 workspace），以真实本机应用来源（仅只读读取开始菜单/桌面/App Paths/Store）
验证：首次可用推荐、中文/拼音/首字母/英文搜索、键盘回车启动真实无害系统快捷方式、
重启后再搜索启动、旧版空索引快照升级自动重建且保留 pinned/windowPinned/历史设置。
全部运行数据、子进程、截图与报告只落在临时目录与本脚本指定证据目录，不操作真实桌面、
系统剪贴板、注册表、系统设置或正式用户数据。
#>

param(
    [string]$EvidenceDir = '',
    [string]$Report = '',
    [switch]$KeepTemp
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'

$script:RepoRoot = [System.IO.Path]::GetFullPath((Join-Path $PSScriptRoot '..\..'))
. (Join-Path $script:RepoRoot 'tests\release\windows\lib\native.ps1')
. (Join-Path $script:RepoRoot 'tests\release\windows\lib\common.ps1')
Initialize-RunbaNative

$script:PrepareScript = Join-Path $PSScriptRoot 'prepare-preview.ps1'
$script:PwshExe = (Get-Command pwsh.exe).Source
$script:PythonExe = (Get-Command python.exe).Source
$script:CmdExe = Join-Path $env:SystemRoot 'System32\cmd.exe'
$script:ReadStateHelper = Join-Path $script:RepoRoot 'tests\release\windows\lib\read_state.py'
$script:Profile = 'runba-preview'
$script:TempRoot = Join-Path ([System.IO.Path]::GetTempPath()) ('Runba P25search 测试 ' + $PID + '-' + [Guid]::NewGuid().ToString('N').Substring(0, 8))
$script:Evidence = if ($EvidenceDir -eq '') { Join-Path $script:TempRoot 'evidence' } else { [System.IO.Path]::GetFullPath($EvidenceDir) }
$script:LogDir = Join-Path $script:TempRoot 'logs'
$script:LogCounter = 0
$script:Checks = [System.Collections.Generic.List[object]]::new()
$script:Processes = [System.Collections.Generic.List[object]]::new()
$script:Desktop = $null
$script:DesktopName = ''
$script:DesktopBefore = ''
$script:ChildEnv = @{}
$script:Utf8NoBom = New-Object System.Text.UTF8Encoding($false)

# 输出并记录单项检查结果；失败立即抛出中文诊断，保证 finally 仍清理桌面与进程。
function Add-SearchCheck([string]$Name, [bool]$Pass, [string]$Detail) {
    $script:Checks.Add([ordered]@{ name = $Name; pass = $Pass; detail = $Detail })
    if ($Pass) {
        Write-Host "PASS $Name：$Detail"
    } else {
        Write-Host "FAIL $Name：$Detail"
        throw "检查失败 $Name：$Detail"
    }
}

# 写 UTF-8 无 BOM 文本到临时/证据文件，报告与旧版快照字节可复现。
function Write-Utf8NoBom([string]$Path, [string]$Text) {
    $parent = Split-Path -Parent $Path
    if ($parent -and -not (Test-Path -LiteralPath $parent)) { [void](New-Item -ItemType Directory -Path $parent -Force) }
    [System.IO.File]::WriteAllText($Path, $Text, $script:Utf8NoBom)
}

# 读取 JSON 文件并按需保持宽松深度，用于索引快照、清单与状态核对。
function Read-SearchJson([string]$Path) {
    return ([System.IO.File]::ReadAllText($Path, [System.Text.Encoding]::UTF8) | ConvertFrom-Json -Depth 40)
}

# 为每次子进程启动生成独立日志路径，避免 stdout/stderr 相互覆盖。
function New-SearchLogPair([string]$Name) {
    $script:LogCounter++
    $stem = '{0:D3}-{1}' -f $script:LogCounter, $Name
    return [pscustomobject]@{
        Stdout = Join-Path $script:LogDir ($stem + '.stdout.log')
        Stderr = Join-Path $script:LogDir ($stem + '.stderr.log')
    }
}

# 构造验收子进程环境：保留真实 APPDATA/USERPROFILE 供标准应用来源只读发现，
# 仅把 TEMP/TMP 指向临时目录、清空 RUNBA_* 正式环境注入并放入无效测试值验证
# --test-market 仍生效；不写系统或用户注册表/设置。
function New-SearchChildEnvironment {
    $overrides = @{}
    foreach ($name in @([Environment]::GetEnvironmentVariables('Process').Keys)) {
        if ([string]$name -like 'RUNBA_*') { $overrides[[string]$name] = $null }
    }
    $temp = Join-Path $script:TempRoot 'temp'
    [void](New-Item -ItemType Directory -Path $temp -Force)
    $overrides['TEMP'] = $temp
    $overrides['TMP'] = $temp
    $overrides['RUNBA_PREVIEW_NO_PAUSE'] = '1'
    $overrides['RUNBA_MARKET_URL'] = 'http://127.0.0.1:9/never-used'
    $overrides['RUNBA_MARKET_PUBLIC_KEY'] = 'invalid-test-placeholder-key'
    return $overrides
}

# 在私有桌面启动子进程并加入独立 Job；环境覆盖只在创建期间临时生效。
function Start-SearchChild([string]$ExePath, [string[]]$Arguments, [string]$WorkingDirectory, [string]$StdoutPath, [string]$StderrPath) {
    $old = @{}
    try {
        foreach ($key in $script:ChildEnv.Keys) {
            $old[$key] = [Environment]::GetEnvironmentVariable([string]$key, 'Process')
            $value = $script:ChildEnv[$key]
            if ($null -eq $value) {
                [Environment]::SetEnvironmentVariable([string]$key, $null, 'Process')
            } else {
                [Environment]::SetEnvironmentVariable([string]$key, [string]$value, 'Process')
            }
        }
        $proc = [RunbaP25.Native]::LaunchOnDesktop($script:DesktopName, $ExePath, [string[]]$Arguments, $WorkingDirectory, $StdoutPath, $StderrPath)
    } finally {
        foreach ($key in $script:ChildEnv.Keys) {
            [Environment]::SetEnvironmentVariable([string]$key, $old[$key], 'Process')
        }
    }
    $script:Processes.Add($proc)
    return $proc
}

# 在私有桌面同步执行短命令并回收自有 Job/句柄，返回退出码与重定向输出。
function Invoke-SearchChild([string]$ExePath, [string[]]$Arguments, [string]$WorkingDirectory, [int]$TimeoutMs = 30000) {
    $logs = New-SearchLogPair 'child'
    $proc = Start-SearchChild $ExePath $Arguments $WorkingDirectory $logs.Stdout $logs.Stderr
    $wait = $proc.WaitForExit($TimeoutMs)
    if (-not $wait.Exited) {
        [void]$proc.TerminateJob()
        [void]$proc.WaitForExit(5000)
    }
    $jobPids = @()
    try { $jobPids = @($proc.QueryJobPids()) } catch { $jobPids = @() }
    $close = $proc.CloseResources()
    [void]$script:Processes.Remove($proc)
    $stdout = if (Test-Path -LiteralPath $logs.Stdout) { [System.IO.File]::ReadAllText($logs.Stdout, [System.Text.Encoding]::UTF8) } else { '' }
    $stderr = if (Test-Path -LiteralPath $logs.Stderr) { [System.IO.File]::ReadAllText($logs.Stderr, [System.Text.Encoding]::UTF8) } else { '' }
    return [pscustomobject]@{
        Exited = [bool]$wait.Exited
        ExitCode = if ($wait.Exited) { [int]$wait.ExitCode } else { -1 }
        Stdout = $stdout
        Stderr = $stderr
        JobPids = $jobPids
        HandlesClosed = [bool]$close.AllClosed
    }
}

# 通过预览入口批处理执行命令，始终在私有桌面与沙箱临时目录中运行。
function Invoke-PreviewEntry([string]$TrialRoot, [string[]]$EntryArguments, [int]$TimeoutMs = 30000) {
    $args = @('/d', '/c', ((@('Runba-Preview.cmd') + $EntryArguments) -join ' '))
    return Invoke-SearchChild $script:CmdExe $args $TrialRoot $TimeoutMs
}

# 查询当前试用 profile 状态 JSON，用于等待窗口、显示、隐藏和退出。
function Get-PreviewStatus([string]$TrialRoot) {
    $runba = Join-Path $TrialRoot 'app\runba.exe'
    $res = Invoke-SearchChild $runba @('status', '--profile', $script:Profile) (Join-Path $TrialRoot 'app') 12000
    $status = $null
    if ($res.ExitCode -eq 0) {
        try { $status = $res.Stdout | ConvertFrom-Json -Depth 20 } catch { $status = $null }
    }
    return [pscustomobject]@{ Result = $res; Status = $status }
}

# 轮询状态直到谓词成立；超时输出最后状态与 stderr，避免静默失败。
function Wait-PreviewStatus([string]$TrialRoot, [scriptblock]$Predicate, [int]$TimeoutSeconds = 40, [string]$Label = '状态就绪') {
    $deadline = (Get-MonotonicSeconds) + $TimeoutSeconds
    $last = '尚无响应'
    while ((Get-MonotonicSeconds) -lt $deadline) {
        $probe = Get-PreviewStatus $TrialRoot
        if ($null -ne $probe.Status) {
            $last = ($probe.Status | ConvertTo-Json -Compress -Depth 6)
            if (& $Predicate $probe.Status) { return $probe.Status }
        } else {
            $last = "exit=$($probe.Result.ExitCode) stderr=$($probe.Result.Stderr.Trim())"
        }
        Start-Sleep -Milliseconds 250
    }
    throw "等待${Label}超时：$last"
}

# 等待试用索引快照记录系统来源范围并包含正数条目；返回解析后的快照文本与对象。
function Wait-PreviewIndexSnapshot([string]$Workspace, [int]$TimeoutSeconds = 60) {
    $snapshotPath = Join-Path $Workspace 'runba-test\data\index\apps.v1.json'
    $deadline = (Get-MonotonicSeconds) + $TimeoutSeconds
    $last = '快照尚未生成'
    while ((Get-MonotonicSeconds) -lt $deadline) {
        if (Test-Path -LiteralPath $snapshotPath -PathType Leaf) {
            try {
                $raw = [System.IO.File]::ReadAllText($snapshotPath, [System.Text.Encoding]::UTF8)
                $snapshot = $raw | ConvertFrom-Json -Depth 30
                $scope = $snapshot.payload.PSObject.Properties['include_system_sources']
                $count = @($snapshot.payload.entries).Count
                if ($null -ne $scope -and [bool]$scope.Value -eq $true -and $count -gt 0) {
                    return [pscustomobject]@{
                        Path = $snapshotPath
                        Raw = $raw
                        Sha256 = (Get-Sha256Hex $snapshotPath)
                        Entries = @($snapshot.payload.entries)
                        Count = $count
                    }
                }
                $last = "scope=$(if ($null -ne $scope) { $scope.Value } else { 'missing' }) entries=$count"
            } catch {
                $last = "解析失败：$($_.Exception.Message)"
            }
        }
        Start-Sleep -Milliseconds 250
    }
    throw "等待本机应用索引快照超时：$last"
}

# 在索引条目的安全候选列表中选出真实中文应用、英文应用与无害 cmd 启动快捷方式，
# 只记录选中的测试目标，不枚举或输出其他私密应用名称；不存在时给出明确原因。
function Select-SearchTargets([object]$Entries) {
    $titleToPinyin = [ordered]@{
        '飞书' = @('feishu', 'fs')
        '微信' = @('weixin', 'wx')
        '记事本' = @('jishiben', 'jsb')
        '腾讯会议' = @('tengxunhuiyi', 'txhy')
        '豆包' = @('doubao', 'db')
    }
    $chinese = $null
    $pinyin = ''
    $initials = ''
    foreach ($title in $titleToPinyin.Keys) {
        $match = @($Entries | Where-Object { [string]$_.title -eq $title }) | Select-Object -First 1
        if ($null -ne $match) {
            $chinese = $match
            $pinyin = $titleToPinyin[$title][0]
            $initials = $titleToPinyin[$title][1]
            break
        }
    }
    if ($null -eq $chinese) { throw '真实索引未发现预设的中文测试应用（飞书/微信/记事本/腾讯会议/豆包）' }
    $englishQuery = ''
    $english = $null
    foreach ($title in @('Figma', 'Obsidian', 'Google Chrome', 'Microsoft Edge')) {
        $match = @($Entries | Where-Object { [string]$_.title -eq $title }) | Select-Object -First 1
        if ($null -ne $match) {
            $english = $match
            $englishQuery = $title.ToLowerInvariant().Split(' ')[0]
            break
        }
    }
    if ($null -eq $english) { throw '真实索引未发现预设的英文测试应用（Figma/Obsidian/Google Chrome/Microsoft Edge）' }
    $launch = $null
    foreach ($entry in $Entries) {
        $title = [string]$entry.title
        if ($title -notmatch '^(Developer Command Prompt|x64 Native Tools Command Prompt|x64_x86 Cross Tools Command Prompt)') { continue }
        if ($entry.launch.kind -ne 'program') { continue }
        if (-not ([string]$entry.launch.path).EndsWith('\System32\cmd.exe', [System.StringComparison]::OrdinalIgnoreCase)) { continue }
        $launch = $entry
        break
    }
    if ($null -eq $launch) { throw '真实索引未发现指向 cmd.exe 的无害系统命令提示符快捷方式' }
    return [pscustomobject]@{
        ChineseTitle = [string]$chinese.title
        ChineseId = [string]$chinese.id
        PinyinQuery = $pinyin
        InitialsQuery = $initials
        EnglishTitle = [string]$english.title
        EnglishQuery = $englishQuery
        LaunchTitle = [string]$launch.title
        LaunchId = [string]$launch.id
        LaunchTarget = [string]$launch.launch.path
    }
}

# 清空搜索框并输入指定查询，返回刷新后的主窗口信息；使用消息输入，不碰系统剪贴板。
function Set-PreviewSearchQuery([object]$Desktop, [uint32]$HostPid, [string]$Text) {
    $window = Get-DesktopWindowByTitle -Desktop $Desktop -ProcessId $HostPid -Title 'Runba' -TimeoutSeconds 6
    if ($null -eq $window) { throw '未找到私有桌面中的 Runba 窗口' }
    Invoke-WindowClick -Window $window -LogicalX 160.0 -LogicalY 32.0
    Start-Sleep -Milliseconds 120
    for ($i = 0; $i -lt 48; $i++) {
        Send-WindowKey -Window $window -VirtualKey 0x08 -WaitMs 6
    }
    Send-WindowText -Window $window -Text $Text -WaitMs 700
    return Get-DesktopWindowByTitle -Desktop $Desktop -ProcessId $HostPid -Title 'Runba' -TimeoutSeconds 4
}

# 对真实窗口抓取非空截图并保存证据文件，返回尺寸/内容比/摘要，便于报告回查。
function Save-PreviewScreenshot([object]$Window, [string]$Name) {
    $path = Join-Path $script:Evidence $Name
    $capture = [RunbaP25.Native]::CaptureWindowToPng([IntPtr]$Window.Hwnd, $path)
    if (-not $capture.Ok) { throw "截图失败 $Name：$($capture.Error)" }
    $sha = Get-Sha256Hex $path
    return [ordered]@{
        file = $path
        sha256 = $sha
        width = $capture.Width
        height = $capture.Height
        uniqueColors = $capture.UniqueColors
        contentRatio = [double]$capture.ContentRatio
        method = $capture.Method
        logicalHeight = [double]$Window.ClientHeight / [double]$Window.Scale
    }
}

# 直接运行无窗口、仅命令行读写的 Python 辅助脚本（SQLite 状态读取/补丁），
# 不创建任何 GUI 窗口或桌面对象；输出统一按 UTF-8 读取，失败时保留 stderr 供诊断。
function Invoke-PreviewPython([string[]]$Arguments, [int]$TimeoutMs = 12000) {
    $psi = [System.Diagnostics.ProcessStartInfo]::new()
    $psi.FileName = $script:PythonExe
    foreach ($argument in $Arguments) { $psi.ArgumentList.Add($argument) }
    $psi.WorkingDirectory = $script:RepoRoot
    $psi.UseShellExecute = $false
    $psi.CreateNoWindow = $true
    $psi.RedirectStandardOutput = $true
    $psi.RedirectStandardError = $true
    $psi.StandardOutputEncoding = [System.Text.Encoding]::UTF8
    $psi.StandardErrorEncoding = [System.Text.Encoding]::UTF8
    $temp = Join-Path $script:TempRoot 'temp'
    if (Test-Path -LiteralPath $temp -PathType Container) {
        $psi.Environment['TEMP'] = $temp
        $psi.Environment['TMP'] = $temp
    }
    $proc = [System.Diagnostics.Process]::Start($psi)
    $outTask = $proc.StandardOutput.ReadToEndAsync()
    $errTask = $proc.StandardError.ReadToEndAsync()
    if (-not $proc.WaitForExit($TimeoutMs)) {
        try { $proc.Kill($true) } catch { }
        $proc.WaitForExit(3000) | Out-Null
    }
    $stdout = $outTask.GetAwaiter().GetResult()
    $stderr = $errTask.GetAwaiter().GetResult()
    $exit = if ($proc.HasExited) { $proc.ExitCode } else { -1 }
    $proc.Dispose()
    return [pscustomobject]@{ ExitCode = $exit; Stdout = $stdout; Stderr = $stderr }
}

# 读取 SQLite 中 app/launcher.state.v1 的 JSON，用于核对历史、最近、固定与窗口固定设置。
function Read-PreviewLauncherState([string]$Workspace) {
    $db = Join-Path $Workspace 'runba-test\data\runba.sqlite3'
    $res = Invoke-PreviewPython @($script:ReadStateHelper, $db, 'app', 'launcher.state.v1') 10000
    if ($res.ExitCode -ne 0 -or [string]::IsNullOrWhiteSpace($res.Stdout)) { return $null }
    try { return ($res.Stdout | ConvertFrom-Json -Depth 20) } catch { return $null }
}

# 等待启动历史中出现指定真实应用与查询，核对键盘回车确实执行了选中项；
# 允许要求最小匹配次数，用于重启后第二次启动必须等待新事件真正写入。
function Wait-PreviewLaunchHistory([string]$Workspace, [string]$ItemId, [string]$Query, [int]$MinCount = 1, [int]$TimeoutSeconds = 12) {
    $deadline = (Get-MonotonicSeconds) + $TimeoutSeconds
    while ((Get-MonotonicSeconds) -lt $deadline) {
        $state = Read-PreviewLauncherState $Workspace
        if ($null -ne $state) {
            $matches = @($state.history | Where-Object { [string]$_.id -eq $ItemId -and [string]$_.query -eq $Query }).Count
            if ($matches -ge $MinCount) {
                return $state
            }
        }
        Start-Sleep -Milliseconds 200
    }
    return $null
}

# 等待启动器隐藏并在自有 Job 中出现新的 cmd.exe 子进程，证明回车启动了真实系统快捷方式。
function Wait-PreviewLaunchedCommand([object]$HostProcess, [uint32[]]$BeforePids, [int]$TimeoutSeconds = 12) {
    $deadline = (Get-MonotonicSeconds) + $TimeoutSeconds
    while ((Get-MonotonicSeconds) -lt $deadline) {
        $pids = @($HostProcess.QueryJobPids() | ForEach-Object { [uint32]$_ })
        foreach ($childPid in $pids) {
            if ($BeforePids -contains $childPid) { continue }
            try {
                $proc = Get-Process -Id $childPid -ErrorAction Stop
                if ($proc.ProcessName -ieq 'cmd') {
                    return [pscustomobject]@{ Pid = $childPid; ProcessName = $proc.ProcessName; JobPids = $pids }
                }
            } catch { }
        }
        Start-Sleep -Milliseconds 200
    }
    return $null
}

# 写入只含 platform+entries 的旧版空索引快照（缺少 include_system_sources 字段），
# 精确模拟旧版试用留下的 0 条目 apps.v1.json，供升级兼容回归使用。
function Write-LegacyEmptyIndexSnapshot([string]$Path, [string]$Platform = 'windows') {
    $payload = '{"platform":"' + $Platform + '","entries":[]}'
    $sha = [System.Security.Cryptography.SHA256]::Create()
    try {
        $digest = $sha.ComputeHash([System.Text.Encoding]::UTF8.GetBytes($payload))
        $checksum = ([BitConverter]::ToString($digest) -replace '-', '').ToLowerInvariant()
    } finally {
        $sha.Dispose()
    }
    $envelope = '{"format":"runba-app-index","version":1,"checksum":"' + $checksum + '","payload":' + $payload + '}'
    Write-Utf8NoBom $Path $envelope
}

# 在临时工作区生成 Python 补丁脚本，为旧版试用状态添加 pinned/windowPinned 设置，
# 仅操作临时隔离 SQLite（应用已退出），用于验证升级保留真实用户设置。
function New-PreviewStatePatchScript {
    $path = Join-Path $script:TempRoot 'patch_state.py'
    $text = @'
import json
import sqlite3
import sys
import time

db, item_id = sys.argv[1], sys.argv[2]
con = sqlite3.connect(db, timeout=5.0)
row = con.execute(
    "SELECT value_json FROM settings WHERE namespace = 'app' AND key = 'launcher.state.v1'"
).fetchone()
state = json.loads(row[0]) if row and row[0] else {}
state.setdefault("version", 1)
state.setdefault("aliases", {})
state.setdefault("recentIds", [])
state.setdefault("history", [])
pinned = [str(x) for x in state.get("pinnedIds", [])]
if item_id not in pinned:
    pinned.insert(0, item_id)
state["pinnedIds"] = pinned[:24]
state["windowPinned"] = True
payload = json.dumps(state, ensure_ascii=False, separators=(",", ":"))
con.execute(
    "INSERT INTO settings(namespace, key, value_json, updated_at_ms) VALUES('app','launcher.state.v1',?,?) "
    "ON CONFLICT(namespace, key) DO UPDATE SET value_json=excluded.value_json, updated_at_ms=excluded.updated_at_ms",
    (payload, int(time.time() * 1000)),
)
con.commit()
con.close()
'@
    Write-Utf8NoBom $path $text
    return $path
}

# 启动/重启一次试用窗口并等待状态可见、主窗口存在、索引快照可用；返回本轮句柄与初始信息。
function Start-PreviewSession([string]$TrialRoot, [string]$Label, [int]$TimeoutSeconds = 70) {
    $logs = New-SearchLogPair $Label
    $proc = Start-SearchChild $script:CmdExe @('/d', '/c', 'Runba-Preview.cmd') $TrialRoot $logs.Stdout $logs.Stderr
    $status = Wait-PreviewStatus $TrialRoot { param($s) $s.running -eq $true -and $s.profile -eq 'runba-preview' -and $s.visible -eq $true } $TimeoutSeconds "$Label 显示"
    $deadline = (Get-MonotonicSeconds) + $TimeoutSeconds
    $window = $null
    while ((Get-MonotonicSeconds) -lt $deadline) {
        $window = Get-DesktopWindowByTitle -Desktop $script:Desktop -ProcessId ([uint32]$status.pid) -Title 'Runba' -TimeoutSeconds 2
        if ($null -ne $window) { break }
        Start-Sleep -Milliseconds 200
    }
    if ($null -eq $window) { throw "$Label 未找到 Runba 窗口" }
    $snapshot = Wait-PreviewIndexSnapshot (Join-Path $TrialRoot 'workspace') $TimeoutSeconds
    Start-Sleep -Milliseconds 700
    $window = Get-DesktopWindowByTitle -Desktop $script:Desktop -ProcessId ([uint32]$status.pid) -Title 'Runba' -TimeoutSeconds 4
    return [pscustomobject]@{
        Process = $proc
        Logs = $logs
        Status = $status
        Pid = [uint32]$status.pid
        Window = $window
        Snapshot = $snapshot
    }
}

# 通过入口有序退出一次试用会话，核对后台入口进程退出、Job 清理与状态失效。
function Stop-PreviewSession([object]$Session, [string]$TrialRoot, [string]$Label) {
    $quitRes = Invoke-PreviewEntry $TrialRoot @('quit') 20000
    $wait = $Session.Process.WaitForExit(20000)
    $close = $Session.Process.CloseResources()
    [void]$script:Processes.Remove($Session.Process)
    $after = Get-PreviewStatus $TrialRoot
    return [pscustomobject]@{
        QuitExit = $quitRes.ExitCode
        HostExited = [bool]$wait.Exited
        HostExit = if ($wait.Exited) { [int]$wait.ExitCode } else { -1 }
        HandlesClosed = [bool]$close.AllClosed
        StatusAfterExit = $after.Result.ExitCode
        Label = $Label
    }
}

# 主验收流程：新鲜副本首次运行、真实搜索与回车启动、重启、旧空索引升级保留设置。
function Invoke-PreviewSearchAcceptance {
    [void](New-Item -ItemType Directory -Path $script:TempRoot, $script:LogDir, $script:Evidence -Force)
    $script:ChildEnv = New-SearchChildEnvironment
    $script:DesktopBefore = [RunbaP25.Native]::GetCurrentDesktopName()
    $script:DesktopName = 'RunbaP25search-' + $PID + '-' + [Guid]::NewGuid().ToString('N').Substring(0, 8)
    $script:Desktop = [RunbaP25.Native]::CreatePrivateDesktop($script:DesktopName)

    # 记录用户在用 dist/preview 关键只读元数据，验收结束核对未被本脚本改动。
    $userPreviewManifest = Join-Path $script:RepoRoot 'dist\preview\preview-manifest.json'
    $userPreviewHashBefore = if (Test-Path -LiteralPath $userPreviewManifest -PathType Leaf) { Get-Sha256Hex $userPreviewManifest } else { '' }

    $trialRoot = Join-Path $script:TempRoot 'preview'
    $prepLogs = New-SearchLogPair 'prepare-preview'
    $prep = Invoke-SearchChild $script:PwshExe @('-NoProfile', '-File', $script:PrepareScript, '-OutDir', $trialRoot) $script:RepoRoot 120000
    Add-SearchCheck 'fresh_temp_preview_built_from_current_artifacts' (
        $prep.ExitCode -eq 0 -and (Test-Path -LiteralPath (Join-Path $trialRoot 'preview-manifest.json'))
    ) "exit=$($prep.ExitCode) temp=$trialRoot"
    if ($prep.ExitCode -ne 0) { throw "准备临时预览失败：$($prep.Stderr.Trim()) $($prep.Stdout.Trim())" }
    $workspace = Join-Path $trialRoot 'workspace'

    # 1. 首次启动：真实系统来源索引可用、首次推荐页面可见。
    $first = Start-PreviewSession $trialRoot 'first-launch'
    $targets = Select-SearchTargets $first.Snapshot.Entries
    $homeShot = Save-PreviewScreenshot $first.Window '01-preview-first-home.png'
    Add-SearchCheck 'first_launch_discovers_real_local_apps_and_usable_home' (
        $first.Snapshot.Count -gt 100 -and
        $first.Window.ClientHeight -gt 100 -and
        $homeShot.logicalHeight -gt 200 -and $homeShot.logicalHeight -lt 400 -and
        $homeShot.contentRatio -gt 0.5 -and
        $first.Snapshot.Raw -match '"include_system_sources":true'
    ) "entries=$($first.Snapshot.Count) scope=true homeLogicalH=$([Math]::Round($homeShot.logicalHeight,1)) screenshot=$($homeShot.sha256.Substring(0,12))"

    # 2. 真实中文/拼音/首字母/英文搜索：每条查询都产生结果窗口（高度低于无结果 370 逻辑像素）
    #    并保存非空截图；不点击启动联网应用，避免采集隐私或外发。
    $queryEvidence = [System.Collections.Generic.List[object]]::new()
    $queries = @(
        @{ label = 'chinese'; query = $targets.ChineseTitle; expectedTitle = $targets.ChineseTitle },
        @{ label = 'pinyin'; query = $targets.PinyinQuery; expectedTitle = $targets.ChineseTitle },
        @{ label = 'initials'; query = $targets.InitialsQuery; expectedTitle = $targets.ChineseTitle },
        @{ label = 'english'; query = $targets.EnglishQuery; expectedTitle = $targets.EnglishTitle }
    )
    foreach ($case in $queries) {
        $win = Set-PreviewSearchQuery $script:Desktop $first.Pid $case.query
        if ($null -eq $win) { throw "查询 $($case.label) 后窗口丢失" }
        $shot = Save-PreviewScreenshot $win ('02-preview-search-' + $case.label + '.png')
        $queryEvidence.Add([ordered]@{
            label = $case.label
            query = $case.query
            expectedTitle = $case.expectedTitle
            logicalHeight = [Math]::Round($shot.logicalHeight, 2)
            width = $shot.width
            height = $shot.height
            contentRatio = [Math]::Round($shot.contentRatio, 4)
            screenshotSha256 = $shot.sha256
        })
        if ($shot.logicalHeight -lt 150 -or $shot.logicalHeight -ge 365 -or $shot.contentRatio -le 0.5) {
            throw "查询 $($case.label) 未显示有效搜索结果：logicalH=$($shot.logicalHeight) content=$($shot.contentRatio)"
        }
    }
    Add-SearchCheck 'real_search_chinese_pinyin_initials_english_visible' ($queryEvidence.Count -eq 4) "chinese=$($targets.ChineseTitle) pinyin=$($targets.PinyinQuery) initials=$($targets.InitialsQuery) english=$($targets.EnglishQuery)"

    # 3. 键盘回车启动真实无害系统快捷方式（Developer Command Prompt -> cmd.exe）：
    #    核对选中项搜索、窗口隐藏、新 cmd 子进程、历史与最近使用落盘。
    $launchWin = Set-PreviewSearchQuery $script:Desktop $first.Pid $targets.LaunchTitle
    $launchShot = Save-PreviewScreenshot $launchWin '03-preview-search-launch-target.png'
    if ($launchShot.logicalHeight -lt 150 -or $launchShot.logicalHeight -ge 365) {
        throw "启动目标搜索未显示结果：logicalHeight=$($launchShot.logicalHeight)"
    }
    $beforePids = @($first.Process.QueryJobPids() | ForEach-Object { [uint32]$_ })
    Send-WindowKey -Window $launchWin -VirtualKey 0x0D -WaitMs 500
    $hiddenAfterLaunch = Wait-PreviewStatus $trialRoot { param($s) $s.visible -eq $false -and $s.pid -eq $first.Pid } 15 '回车启动后隐藏'
    $launched = Wait-PreviewLaunchedCommand $first.Process $beforePids 12
    if ($null -eq $launched) { throw '回车后自有 Job 中未出现 cmd.exe 子进程' }
    $launchHistory = Wait-PreviewLaunchHistory $workspace ("app:" + $targets.LaunchId) $targets.LaunchTitle 1 12
    $launchDebug = if ($null -eq $launchHistory) { 'history=null' } else { 'recent=' + (@($launchHistory.recentIds) -contains ("app:" + $targets.LaunchId)) + ' historyCount=' + @($launchHistory.history | Where-Object { [string]$_.id -eq ("app:" + $targets.LaunchId) }).Count + ' queries=' + (@($launchHistory.history | ForEach-Object { [string]$_.query } | Select-Object -Unique) -join '|') }
    Add-SearchCheck 'keyboard_enter_launches_real_local_app_and_records_history' (
        $hiddenAfterLaunch.visible -eq $false -and $null -ne $launched -and $null -ne $launchHistory -and
        $launched.ProcessName -ieq 'cmd' -and @($launchHistory.recentIds) -contains ("app:" + $targets.LaunchId)
    ) "title=$($targets.LaunchTitle) cmdPid=$($launched.Pid) visibleAfterLaunch=$($hiddenAfterLaunch.visible) item=app:$($targets.LaunchId) $launchDebug"

    $stopFirst = Stop-PreviewSession $first $trialRoot 'first'
    Add-SearchCheck 'first_session_quits_orderly_and_cleans_job' (
        $stopFirst.QuitExit -eq 0 -and $stopFirst.HostExited -and $stopFirst.HostExit -eq 0 -and
        $stopFirst.HandlesClosed -and $stopFirst.StatusAfterExit -ne 0
    ) "quit=$($stopFirst.QuitExit) host=$($stopFirst.HostExit) statusAfter=$($stopFirst.StatusAfterExit)"

    # 4. 重启：同一 workspace 恢复索引、搜索仍可用，并再次回车启动验证历史继续累积。
    $snapshotHashBeforeRestart = Get-Sha256Hex (Join-Path $workspace 'runba-test\data\index\apps.v1.json')
    $restart = Start-PreviewSession $trialRoot 'restart'
    $restartHome = Save-PreviewScreenshot $restart.Window '04-preview-restart-home.png'
    $restartSearchWin = Set-PreviewSearchQuery $script:Desktop $restart.Pid $targets.PinyinQuery
    $restartSearchShot = Save-PreviewScreenshot $restartSearchWin '05-preview-restart-search.png'
    if ($restartSearchShot.logicalHeight -lt 150 -or $restartSearchShot.logicalHeight -ge 365) {
        throw "重启后中文拼音搜索未显示结果：logicalHeight=$($restartSearchShot.logicalHeight)"
    }
    $launchWin2 = Set-PreviewSearchQuery $script:Desktop $restart.Pid $targets.LaunchTitle
    $beforePids2 = @($restart.Process.QueryJobPids() | ForEach-Object { [uint32]$_ })
    Send-WindowKey -Window $launchWin2 -VirtualKey 0x0D -WaitMs 500
    [void](Wait-PreviewStatus $trialRoot { param($s) $s.visible -eq $false -and $s.pid -eq $restart.Pid } 15 '重启后回车启动隐藏')
    $launched2 = Wait-PreviewLaunchedCommand $restart.Process $beforePids2 12
    $restartState = Wait-PreviewLaunchHistory $workspace ("app:" + $targets.LaunchId) $targets.LaunchTitle 2 12
    $historyCount = if ($null -ne $restartState) { @($restartState.history | Where-Object { [string]$_.id -eq ("app:" + $targets.LaunchId) -and [string]$_.query -eq $targets.LaunchTitle }).Count } else { 0 }
    Add-SearchCheck 'restart_restores_real_index_and_relaunches_local_app' (
        $restart.Snapshot.Count -gt 100 -and $restart.Snapshot.Raw -match '"include_system_sources":true' -and
        $null -ne $launched2 -and $launched2.ProcessName -ieq 'cmd' -and $historyCount -ge 2
    ) "entries=$($restart.Snapshot.Count) cmdPid=$($launched2.Pid) launchHistory=$historyCount snapshotShaBeforeRestart=$($snapshotHashBeforeRestart.Substring(0,12))"
    $stopRestart = Stop-PreviewSession $restart $trialRoot 'restart'
    Add-SearchCheck 'restart_session_quits_orderly' (
        $stopRestart.QuitExit -eq 0 -and $stopRestart.HostExited -and $stopRestart.HostExit -eq 0 -and
        $stopRestart.HandlesClosed -and $stopRestart.StatusAfterExit -ne 0
    ) "quit=$($stopRestart.QuitExit) host=$($stopRestart.HostExit)"

    # 5. 旧版试用空索引升级模拟：保留真实设置（pinned/windowPinned/history/recent），
    #    将 apps.v1.json 替换为旧格式空快照；重启新版本必须自动重建索引且不丢设置。
    $launchItemId = "app:" + $targets.LaunchId
    $patchScript = New-PreviewStatePatchScript
    $dbPath = Join-Path $workspace 'runba-test\data\runba.sqlite3'
    $patch = Invoke-PreviewPython @($patchScript, $dbPath, $launchItemId) 10000
    if ($patch.ExitCode -ne 0) { throw "注入旧版试用设置失败：$($patch.Stderr.Trim())" }
    $stateBeforeLegacy = Read-PreviewLauncherState $workspace
    if ($null -eq $stateBeforeLegacy) { throw '无法读取旧版试用升级前设置' }
    if (@($stateBeforeLegacy.pinnedIds) -notcontains $launchItemId -or [bool]$stateBeforeLegacy.windowPinned -ne $true) {
        throw '旧版试用设置写入未生效'
    }
    $historyBeforeLegacy = @($stateBeforeLegacy.history)
    $legacySentinel = Join-Path $workspace 'runba-test\data\legacy-user-sentinel.txt'
    Write-Utf8NoBom $legacySentinel 'LEGACY-USER-DATA-KEEP'
    $snapshotPath = Join-Path $workspace 'runba-test\data\index\apps.v1.json'
    $currentSnapshot = Read-SearchJson $snapshotPath
    $platformName = [string]$currentSnapshot.payload.platform
    Write-LegacyEmptyIndexSnapshot $snapshotPath $platformName
    $legacySnapshotSha = Get-Sha256Hex $snapshotPath
    $legacyCheck = Read-SearchJson $snapshotPath
    if ($null -ne $legacyCheck.payload.PSObject.Properties['include_system_sources']) {
        throw '旧版空快照夹具不应包含 include_system_sources 字段'
    }

    $legacy = Start-PreviewSession $trialRoot 'legacy-upgrade'
    $legacyHome = Save-PreviewScreenshot $legacy.Window '06-preview-legacy-upgrade-home.png'
    $legacySearchWin = Set-PreviewSearchQuery $script:Desktop $legacy.Pid $targets.PinyinQuery
    $legacySearchShot = Save-PreviewScreenshot $legacySearchWin '07-preview-legacy-upgrade-search.png'
    $stateAfterLegacy = Read-PreviewLauncherState $workspace
    $pinnedPreserved = $null -ne $stateAfterLegacy -and @($stateAfterLegacy.pinnedIds) -contains $launchItemId
    $windowPinnedPreserved = $null -ne $stateAfterLegacy -and [bool]$stateAfterLegacy.windowPinned -eq $true
    $historyPreserved = $false
    if ($null -ne $stateAfterLegacy) {
        foreach ($oldEvent in $historyBeforeLegacy) {
            if (@($stateAfterLegacy.history | Where-Object { [string]$_.id -eq [string]$oldEvent.id -and [string]$_.query -eq [string]$oldEvent.query }).Count -gt 0) {
                $historyPreserved = $true
            }
        }
    }
    $corruptBackup = Join-Path $workspace 'runba-test\data\index\apps.v1.json.corrupt'
    Add-SearchCheck 'legacy_empty_index_upgrade_rebuilds_and_preserves_user_settings' (
        $legacy.Snapshot.Count -gt 100 -and
        $legacy.Snapshot.Raw -match '"include_system_sources":true' -and
        $legacySnapshotSha -ne $legacy.Snapshot.Sha256 -and
        -not (Test-Path -LiteralPath $corruptBackup) -and
        $pinnedPreserved -and $windowPinnedPreserved -and $historyPreserved -and
        [System.IO.File]::ReadAllText($legacySentinel, [System.Text.Encoding]::UTF8) -eq 'LEGACY-USER-DATA-KEEP' -and
        $legacySearchShot.logicalHeight -ge 150 -and $legacySearchShot.logicalHeight -lt 365
    ) "entries=$($legacy.Snapshot.Count) legacySnap=$($legacySnapshotSha.Substring(0,12)) newSnap=$($legacy.Snapshot.Sha256.Substring(0,12)) pinned=$pinnedPreserved windowPinned=$windowPinnedPreserved history=$historyPreserved searchLogicalH=$([Math]::Round($legacySearchShot.logicalHeight,1))"

    $stopLegacy = Stop-PreviewSession $legacy $trialRoot 'legacy'
    Add-SearchCheck 'legacy_upgrade_session_quits_orderly' (
        $stopLegacy.QuitExit -eq 0 -and $stopLegacy.HostExited -and $stopLegacy.HostExit -eq 0 -and
        $stopLegacy.HandlesClosed -and $stopLegacy.StatusAfterExit -ne 0
    ) "quit=$($stopLegacy.QuitExit) host=$($stopLegacy.HostExit)"

    # 6. 隔离与财产核对：所有测试数据位于临时试用 workspace，Test 插件注册表为空，
    #    正式在用 dist/preview 清单与真实桌面未被本脚本改写。
    $userPreviewHashAfter = if (Test-Path -LiteralPath $userPreviewManifest -PathType Leaf) { Get-Sha256Hex $userPreviewManifest } else { '' }
    $registryCount = 0
    $registryPath = Join-Path $workspace 'runba-test\data\plugins\registry.json'
    if (Test-Path -LiteralPath $registryPath -PathType Leaf) {
        $reg = Read-SearchJson $registryPath
        if ($null -ne $reg.plugins) { $registryCount = @($reg.plugins.PSObject.Properties).Count }
    }
    Add-SearchCheck 'isolated_workspace_and_user_preview_untouched' (
        $registryCount -eq 0 -and
        -not (Test-Path -LiteralPath (Join-Path $workspace 'runba-production')) -and
        -not (Test-Path -LiteralPath (Join-Path $trialRoot 'app\data')) -and
        $userPreviewHashAfter -eq $userPreviewHashBefore
    ) "tempWorkspace=$workspace plugins=$registryCount userPreviewManifestUnchanged=$($userPreviewHashAfter -eq $userPreviewHashBefore)"

    return [ordered]@{
        trialRoot = $trialRoot
        workspace = $workspace
        firstEntries = $first.Snapshot.Count
        firstSnapshotSha256 = $first.Snapshot.Sha256
        targets = [ordered]@{
            chineseTitle = $targets.ChineseTitle
            pinyinQuery = $targets.PinyinQuery
            initialsQuery = $targets.InitialsQuery
            englishTitle = $targets.EnglishTitle
            englishQuery = $targets.EnglishQuery
            launchTitle = $targets.LaunchTitle
            launchTarget = $targets.LaunchTarget
        }
        homeScreenshot = $homeShot
        queries = @($queryEvidence)
        launchScreenshot = $launchShot
        launchCmdPid = $launched.Pid
        restartEntries = $restart.Snapshot.Count
        restartHomeScreenshot = $restartHome
        restartSearchScreenshot = $restartSearchShot
        restartCmdPid = $launched2.Pid
        legacyEntries = $legacy.Snapshot.Count
        legacySnapshotSha256 = $legacySnapshotSha
        legacyRebuiltSnapshotSha256 = $legacy.Snapshot.Sha256
        legacyHomeScreenshot = $legacyHome
        legacySearchScreenshot = $legacySearchShot
        legacyHistoryPreserved = $historyPreserved
        legacyPinnedPreserved = $pinnedPreserved
        legacyWindowPinnedPreserved = $windowPinnedPreserved
        firstSession = $stopFirst
        restartSession = $stopRestart
        legacySession = $stopLegacy
    }
}

$failure = $null
$summary = $null
try {
    $summary = Invoke-PreviewSearchAcceptance
} catch {
    $failure = $_
    Write-Host "FAIL $($_.Exception.Message)"
} finally {
    foreach ($proc in @($script:Processes)) {
        try {
            [void]$proc.TerminateJob()
            [void]$proc.WaitForExit(5000)
        } catch { }
        try { [void]$proc.CloseResources() } catch { }
    }
    $desktopClosed = $true
    if ($null -ne $script:Desktop) {
        try { $desktopClosed = [bool]$script:Desktop.Close() } catch { $desktopClosed = $false }
    }
    $desktopAfter = ''
    try { $desktopAfter = [RunbaP25.Native]::GetCurrentDesktopName() } catch { $desktopAfter = '' }
    $desktopUnchanged = ($script:DesktopBefore -eq '' -or $desktopAfter -eq $script:DesktopBefore)
    if ($null -ne $failure) {
        $script:Checks.Add([ordered]@{ name = 'private_desktop_closed_and_current_desktop_unchanged'; pass = ($desktopClosed -and $desktopUnchanged); detail = "closed=$desktopClosed before=$($script:DesktopBefore) after=$desktopAfter" })
    } else {
        Add-SearchCheck 'private_desktop_closed_and_current_desktop_unchanged' ($desktopClosed -and $desktopUnchanged) "closed=$desktopClosed before=$($script:DesktopBefore) after=$desktopAfter"
    }
    $kept = ''
    if ($KeepTemp) {
        $kept = $script:TempRoot
    } elseif (Test-Path -LiteralPath $script:TempRoot) {
        for ($attempt = 0; $attempt -lt 5; $attempt++) {
            try {
                Remove-Item -LiteralPath $script:TempRoot -Recurse -Force -ErrorAction Stop
                break
            } catch {
                Start-Sleep -Milliseconds 300
            }
        }
    }
    $result = [ordered]@{
        schemaVersion = 1
        task = 'P25search'
        verified = ($null -eq $failure)
        checks = @($script:Checks)
        summary = $summary
        keptTemp = $kept
        error = if ($null -ne $failure) { $failure.Exception.Message } else { $null }
    }
    $reportText = ($result | ConvertTo-Json -Depth 16) + [Environment]::NewLine
    if (-not (Test-Path -LiteralPath $script:Evidence -PathType Container)) {
        [void](New-Item -ItemType Directory -Path $script:Evidence -Force)
    }
    Write-Utf8NoBom (Join-Path $script:Evidence 'p25search-report.json') $reportText
    if ($Report -ne '') { Write-Utf8NoBom ([System.IO.Path]::GetFullPath($Report)) $reportText }
    if ($null -ne $failure) {
        exit 1
    }
    Write-Host "P25search 真实搜索/启动/重启/旧数据升级验收通过：$($script:Checks.Count) checks"
}
exit 0
