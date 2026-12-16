#requires -Version 7.0
# @author kongweiguang
<#
P25search 试用入口真实搜索/启动/重启/旧空索引升级验收（Windows 私有桌面）。
从当前 dist/windows-x64 与 dist/developer 生成独立临时预览（不触碰在用 dist/preview
及其 workspace），以真实本机应用来源（仅只读读取开始菜单/桌面/App Paths/Store）
验证：首次可用推荐、中文/拼音/首字母/英文搜索、键盘回车启动真实无害系统快捷方式、
重启后再搜索启动、旧版空索引快照升级自动重建且保留 pinned/windowPinned/历史设置。
全部运行数据、子进程、截图与报告只落在临时目录与本脚本指定证据目录，不操作真实桌面、
系统剪贴板、注册表、系统设置或正式用户数据。截图判读依赖 Python OpenCV 和 NumPy；
为了隔离在用实例，只在新建的临时试用副本中替换入口 profile 和快捷键。
#>

param(
    [string]$EvidenceDir = '',
    [string]$Report = '',
    [string]$Shortcut = 'Ctrl+Alt+Shift+F7',
    [switch]$KeepTemp
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'

$script:RepoRoot = [System.IO.Path]::GetFullPath((Join-Path $PSScriptRoot '..\..'))
. (Join-Path $script:RepoRoot 'tests\release\windows\lib\native.ps1')
. (Join-Path $script:RepoRoot 'tests\release\windows\lib\common.ps1')
Initialize-RunbaNative

# 商店版 pwsh 可保留私有桌面却脱离 cmd 的 Job。仅在核对宿主身份后为它和之后启动的
# 子进程建立新 Job，沿用原有 QueryJobPids/TerminateJob 语义，关闭句柄时回收整棵测试进程树。
if (-not ('RunbaPreview.SearchJob' -as [type])) {
    Add-Type -TypeDefinition @'
using System;
using System.ComponentModel;
using System.Runtime.InteropServices;
using Microsoft.Win32.SafeHandles;

namespace RunbaPreview
{
    public sealed class SearchJob : IDisposable
    {
        // 此脚本验收 Windows x64 便携包。按 Win32 结构布局声明，避免固定指针宽度。
        [StructLayout(LayoutKind.Sequential)]
        private struct ExtendedLimits
        {
            public long ProcessTime, JobTime;
            public uint Flags;
            public UIntPtr MinWorkingSet, MaxWorkingSet;
            public uint ActiveProcesses;
            public UIntPtr Affinity;
            public uint Priority, Scheduling;
            public ulong Reads, Writes, Other, ReadBytes, WrittenBytes, OtherBytes;
            public UIntPtr ProcessMemory, JobMemory, PeakProcessMemory, PeakJobMemory;
        }

        [DllImport("kernel32.dll", SetLastError = true)]
        private static extern SafeFileHandle CreateJobObjectW(IntPtr attributes, IntPtr name);
        [DllImport("kernel32.dll", SetLastError = true)]
        private static extern bool SetInformationJobObject(SafeFileHandle job, int kind, ref ExtendedLimits limits, int size);
        [DllImport("kernel32.dll", SetLastError = true)]
        private static extern bool AssignProcessToJobObject(SafeFileHandle job, SafeProcessHandle process);
        [DllImport("kernel32.dll", SetLastError = true)]
        private static extern bool QueryInformationJobObject(SafeFileHandle job, int kind, [Out] byte[] data, int size, IntPtr returned);
        [DllImport("kernel32.dll", SetLastError = true)]
        private static extern bool TerminateJobObject(SafeFileHandle job, uint code);
        [DllImport("shell32.dll", CharSet = CharSet.Unicode, SetLastError = true)]
        private static extern IntPtr CommandLineToArgvW(string line, out int count);
        [DllImport("kernel32.dll")]
        private static extern IntPtr LocalFree(IntPtr memory);

        private readonly SafeFileHandle job;

        // 持有已验证进程的句柄，避免在检查身份和加入 Job 之间按 PID 重新打开进程。
        public SearchJob(SafeProcessHandle process)
        {
            job = CreateJobObjectW(IntPtr.Zero, IntPtr.Zero);
            if (job.IsInvalid) throw new Win32Exception();
            var limits = new ExtendedLimits { Flags = 0x2000 }; // JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE
            if (!SetInformationJobObject(job, 9, ref limits, Marshal.SizeOf<ExtendedLimits>()) ||
                !AssignProcessToJobObject(job, process))
            {
                var error = new Win32Exception();
                job.Dispose();
                throw error;
            }
        }

        // Windows 路径可含空格，按真实 argv 逐项比较，禁止靠命令行子串判断归属。
        public static string[] Arguments(string line)
        {
            IntPtr argv = CommandLineToArgvW(line, out int count);
            if (argv == IntPtr.Zero) throw new Win32Exception();
            try
            {
                var result = new string[count];
                for (int i = 0; i < count; i++)
                    result[i] = Marshal.PtrToStringUni(Marshal.ReadIntPtr(argv, i * IntPtr.Size));
                return result;
            }
            finally { LocalFree(argv); }
        }

        // 试用只启动命令提示符，超过容量或查询失败都报错，避免把截断的列表当作已清空。
        public uint[] QueryJobPids()
        {
            var data = new byte[8 + 256 * IntPtr.Size];
            if (!QueryInformationJobObject(job, 3, data, data.Length, IntPtr.Zero)) throw new Win32Exception();
            var ids = new uint[BitConverter.ToUInt32(data, 4)];
            for (int i = 0; i < ids.Length; i++)
                ids[i] = BitConverter.ToUInt32(data, 8 + i * IntPtr.Size);
            return ids;
        }

        // 宿主优先有序退出，随后只收尾本 Job 中仍在等待输入的命令提示符。
        public bool TerminateJob() => TerminateJobObject(job, 137);

        // 异常路径也要关闭专属 Job 句柄，以兑现 KILL_ON_JOB_CLOSE 的回收约定。
        public void Dispose() => job.Dispose();
    }
}
'@
}

$script:PrepareScript = Join-Path $PSScriptRoot 'prepare-preview.ps1'
$script:PwshExe = (Get-Command pwsh.exe).Source
$script:PythonExe = (Get-Command python.exe).Source
$script:CmdExe = Join-Path $env:SystemRoot 'System32\cmd.exe'
$script:ReadStateHelper = Join-Path $script:RepoRoot 'tests\release\windows\lib\read_state.py'
# 试用入口固定 runba-preview；每轮只在临时副本改为独立 profile，避免 status/quit 命中用户实例。
$script:Profile = 'p25search-' + $PID + '-' + [Guid]::NewGuid().ToString('N').Substring(0, 8)
$script:TempRoot = Join-Path ([System.IO.Path]::GetTempPath()) ('Runba P25search 测试 ' + $PID + '-' + [Guid]::NewGuid().ToString('N').Substring(0, 8))
# 独立证据与临时副本分开，避免清理后为了写报告又创建空的临时工作目录。
$script:Evidence = if ($EvidenceDir -eq '') { Join-Path $script:RepoRoot ('target\p25\' + $script:Profile) } else { [System.IO.Path]::GetFullPath($EvidenceDir) }
$script:LogDir = Join-Path $script:TempRoot 'logs'
$script:LogCounter = 0
$script:Checks = [System.Collections.Generic.List[object]]::new()
$script:Processes = [System.Collections.Generic.List[object]]::new()
$script:ActiveSession = $null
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

# 记录窗口截图及真实客户区/DPI，供同轮判读裁去系统边框，避免阴影与缩放影响图标和文字判断。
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
        clientWidth = [int]$Window.ClientWidth
        clientHeight = [int]$Window.ClientHeight
        scale = [double]$Window.Scale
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

# 将窗口 PNG 按实际客户区和 DPI 还原为 800 逻辑像素，再核对每格图标、文字及选中底色；
# 搜索用精确名称查询的图标作同轮对照，输入区比较用于证明重新唤起后键入替换旧文本。
function Measure-PreviewFrame([object]$Shot, [string]$Mode, [string]$Reference = '') {
    $code = @'
import json, sys
import cv2
import numpy as np

path, width, height, scale, mode, reference = sys.argv[1:]
width, height, scale = int(width), int(height), float(scale)
def load(path, client_height):
    """按客户区裁去系统边框并还原逻辑像素，避免 DPI 缩放和透明边缘影响判读。"""
    raw = cv2.imdecode(np.fromfile(path, dtype=np.uint8), cv2.IMREAD_COLOR)
    if raw is None or raw.shape[1] < width or raw.shape[0] < client_height:
        raise ValueError('missing or clipped window capture')
    x = (raw.shape[1] - width) // 2
    img = raw[:client_height, x:x + width]
    return cv2.resize(img, (800, round(client_height / scale)), interpolation=cv2.INTER_AREA)
if abs(width / scale - 800) > 1:
    raise ValueError('expected 800 logical-pixel window')
img = load(path, height)
gray = cv2.cvtColor(img, cv2.COLOR_BGR2GRAY)
if mode in ('home', 'search'):
    count = 8 if mode == 'home' else 1
    if mode == 'home' and not (198 <= gray.shape[0] <= 202):
        raise ValueError('first home is not one compact row: %s' % gray.shape[0])
    if gray.shape[0] < 172:
        raise ValueError('grid row is clipped')
    icons, labels, selected = [], [], []
    for i in range(count):
        x, y = 16 + i * 96, 84
        cell = gray[y:y + 88, x:x + 96]
        fill = float(np.median(cell[14:42, 9:17]))
        background = float(np.median(gray[y + 14:y + 42, 5:11]))
        # 仅取图标中心 32×32，排除空壳边框。逐通道与本格底色比较，保留微小彩色原生图标。
        color = img[y:y + 88, x:x + 96]
        base = np.median(color[14:42, 9:17], axis=(0, 1))
        delta = np.max(np.abs(color[13:45, 32:64] - base), axis=2)
        icons.append(int(np.count_nonzero(delta > 20)))
        labels.append(int(np.count_nonzero(np.abs(cell[51:83, 6:90].astype(float) - fill) > 35)))
        if abs(fill - background) > 18:
            selected.append(i + 1)
    # 保持原先 60 / (38×48) 的最低覆盖率，中心采样区向上取整到 34 个像素。
    if min(icons) < 34 or min(labels) < 20 or selected != [1]:
        raise ValueError('grid icon/text/selection mismatch: icons=%s labels=%s selected=%s' % (icons, labels, selected))
    result = {'icons': icons, 'labels': labels, 'selected': selected, 'height': gray.shape[0]}
    if reference:
        ref = cv2.imdecode(np.fromfile(reference, dtype=np.uint8), cv2.IMREAD_COLOR)
        ref = load(reference, min(ref.shape[0], height))
        diff = cv2.absdiff(img[94:132, 40:88], ref[94:132, 40:88])
        result['iconChangedRatio'] = round(float(np.mean(np.max(diff, axis=2) > 30)), 5)
        if result['iconChangedRatio'] > 0.08:
            raise ValueError('search first icon differs from exact-name reference: %s' % result['iconChangedRatio'])
        ref_gray = cv2.cvtColor(ref, cv2.COLOR_BGR2GRAY)
        current_cell, reference_cell = gray[84:172, 16:112], ref_gray[84:172, 16:112]
        current_fill = float(np.median(current_cell[14:42, 9:17]))
        reference_fill = float(np.median(reference_cell[14:42, 9:17]))
        current_text = np.abs(current_cell[51:83, 6:90].astype(float) - current_fill) > 35
        reference_text = np.abs(reference_cell[51:83, 6:90].astype(float) - reference_fill) > 35
        union = int(np.count_nonzero(current_text | reference_text))
        result['labelIntersectionOverUnion'] = round(float(np.count_nonzero(current_text & reference_text)) / union, 5) if union else 0
        if result['labelIntersectionOverUnion'] < 0.7:
            raise ValueError('search first label differs from exact-name reference: %s' % result['labelIntersectionOverUnion'])
elif mode == 'input':
    ref = cv2.imdecode(np.fromfile(reference, dtype=np.uint8), cv2.IMREAD_COLOR)
    ref = load(reference, min(ref.shape[0], height))
    diff = cv2.absdiff(img[8:52, 16:400], ref[8:52, 16:400])
    changed = float(np.mean(np.max(diff, axis=2) > 30))
    if changed > 0.025:
        raise ValueError('reopened query does not match replacement reference: %.5f' % changed)
    result = {'inputChangedRatio': round(changed, 5)}
else:
    raise ValueError('unknown frame mode')
print(json.dumps(result))
'@
    $res = Invoke-PreviewPython @('-B', '-c', $code, [string]$Shot.file, [string]$Shot.clientWidth,
        [string]$Shot.clientHeight, $Shot.scale.ToString([Globalization.CultureInfo]::InvariantCulture), $Mode, $Reference) 12000
    if ($res.ExitCode -ne 0) { throw "截图 $($Shot.file) 判读失败：$($res.Stderr.Trim())" }
    return ($res.Stdout | ConvertFrom-Json -Depth 10)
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

# 仅向 CIM 查询随机副本的精确映像路径，不按进程名枚举。即便 Job 不继承，也不能仅凭 status 认领。
function Get-PreviewImageProcesses([string]$TrialRoot) {
    if ($TrialRoot -cne (Join-Path $script:TempRoot 'preview')) { throw '拒绝查询本轮临时副本以外的实例' }
    $exe = (Join-Path $TrialRoot 'app\runba.exe').Replace('\', '\\')
    Get-CimInstance -ClassName Win32_Process -Filter ('ExecutablePath = "' + $exe + '"') -Property ProcessId, ExecutablePath, CommandLine -ErrorAction Stop
}

# 精确比对可执行文件、独立 profile 和隔离根，并固定真实进程句柄，防止 PID 复用或参数前缀误认。
function Confirm-PreviewHost([object]$Session) {
    $exe = Join-Path $Session.Root 'app\runba.exe'
    $info = @(Get-PreviewImageProcesses $Session.Root | Where-Object { $_.ProcessId -eq $Session.Pid })
    if ($info.Count -ne 1 -or $info[0].ExecutablePath -ne $exe -or -not $info[0].CommandLine) {
        throw "$($Session.Label) 宿主映像与本轮副本不一致，拒绝操作"
    }
    $argv = [RunbaPreview.SearchJob]::Arguments($info[0].CommandLine)
    $expected = @($exe, 'start', '--profile', $script:Profile, '--shortcut', $Shortcut,
        '--isolated-root', (Join-Path $Session.Root 'workspace'), '--test-market', (Join-Path $Session.Root 'market'), '--include-system-apps')
    if ($argv.Length -ne $expected.Count) { throw "$($Session.Label) 宿主启动参数数量不符，拒绝操作" }
    for ($i = 0; $i -lt $expected.Count; $i++) {
        if ($argv[$i] -cne $expected[$i]) { throw "$($Session.Label) 宿主启动参数第 $i 项不符，拒绝操作" }
    }
    if ($Session.HostProcess.HasExited -or $Session.HostProcess.Id -ne $Session.Pid -or $Session.HostProcess.Path -ne $exe) {
        throw "$($Session.Label) 宿主句柄已失效，拒绝操作"
    }
}

# 先固定真实宿主句柄，再逐项核验命令行和映像。仅在入口 Job 未覆盖宿主时补建专属 Job。
function Connect-PreviewHost([object]$Session, [uint32]$HostPid) {
    $Session.Pid = $HostPid
    $Session.HostProcess = [System.Diagnostics.Process]::GetProcessById($Session.Pid)
    [void]$Session.HostProcess.SafeHandle
    Confirm-PreviewHost $Session
    $Session.InEntryJob = @($Session.Process.QueryJobPids()) -contains $Session.Pid
    if (-not $Session.InEntryJob) {
        $Session.HostJob = [RunbaPreview.SearchJob]::new($Session.HostProcess.SafeHandle)
    }
    if (@($Session.HostJob.QueryJobPids()) -notcontains $Session.Pid) { throw '本轮宿主未受专属 Job 管理' }
    Write-Host "$($Session.Label) pid=$($Session.Pid) profile=$($script:Profile) imageAndArgsVerified=true inEntryJob=$($Session.InEntryJob) managed=true"
}

# 启动前登记入口，窗口可见性和首帧判定放在身份核验之后，失败时可由 finally 回收宿主。
function Start-PreviewSession([string]$TrialRoot, [string]$Label, [int]$TimeoutSeconds = 70) {
    # 在创建进程前确认可查询映像且没有上轮残留，否则不能安全认领脱离 Job 的进程。
    if (@(Get-PreviewImageProcesses $TrialRoot).Count) { throw "$Label 启动前副本仍有进程，拒绝启动" }
    $logs = New-SearchLogPair $Label
    $proc = Start-SearchChild $script:CmdExe @('/d', '/c', 'Runba-Preview.cmd') $TrialRoot $logs.Stdout $logs.Stderr
    $session = [pscustomobject]@{
        Root = $TrialRoot; Label = $Label; Process = $proc; HostJob = $proc; InEntryJob = $true
        HostProcess = $null; Pid = 0; Window = $null; Snapshot = $null
    }
    $script:ActiveSession = $session
    $status = Wait-PreviewStatus $TrialRoot { param($s) $s.running -and $s.profile -ceq $script:Profile } $TimeoutSeconds "$Label 就绪"
    Connect-PreviewHost $session $status.pid
    $status = Wait-PreviewStatus $TrialRoot { param($s) $s.profile -ceq $script:Profile -and $s.pid -eq $session.Pid -and $s.visible } $TimeoutSeconds "$Label 显示"
    if ($status.shortcut.state -ne 'active' -or $status.shortcut.active -ne $Shortcut) { throw "$Label 独立热键不可用：$($status.shortcut | ConvertTo-Json -Compress)" }
    $session.Snapshot = Wait-PreviewIndexSnapshot (Join-Path $TrialRoot 'workspace') $TimeoutSeconds
    Start-Sleep -Milliseconds 700
    $session.Window = Get-DesktopWindowByTitle -Desktop $script:Desktop -ProcessId $session.Pid -Title 'Runba' -TimeoutSeconds 30
    if ($null -eq $session.Window) { throw "$Label 未找到本轮私有桌面的 Runba 窗口" }
    return $session
}

# 先按独立 profile 正常 quit，分别等待 runba.exe 和入口 cmd，再回收本轮 Job 中等待输入的命令提示符。
# 首次状态查询超时时也只认领临时目录内唯一且参数完全匹配的宿主，发送 quit 前仍需状态核验。
function Stop-PreviewSession([object]$Session) {
    $root = $Session.Root
    try {
        if ($null -eq $Session.HostProcess) {
            $candidates = @(Get-PreviewImageProcesses $root)
            if ($candidates.Count -ne 1) { throw '副本没有唯一可核验的宿主，拒绝退出其他进程' }
            Connect-PreviewHost $Session $candidates[0].ProcessId
        }
        $status = (Get-PreviewStatus $root).Status
        if ($null -eq $status -or $status.profile -cne $script:Profile -or $status.pid -ne $Session.Pid) { throw '退出前宿主 PID 或 profile 不符，拒绝发送 quit' }
        Confirm-PreviewHost $Session
        $quitRes = Invoke-PreviewEntry $root @('quit') 20000
        if (-not $Session.HostProcess.WaitForExit(20000)) { throw 'quit 后试用宿主未退出' }
        $wait = $Session.Process.WaitForExit(20000)
        if (-not $wait.Exited -or $wait.ExitCode -ne 0) { throw '试用入口未正常退出' }
        if (@($Session.HostJob.QueryJobPids()).Count -and -not $Session.HostJob.TerminateJob()) { throw '无法回收本轮命令提示符' }
        $deadline = (Get-MonotonicSeconds) + 5
        while (@($Session.HostJob.QueryJobPids()).Count -gt 0 -and (Get-MonotonicSeconds) -lt $deadline) { Start-Sleep -Milliseconds 100 }
        $remaining = @($Session.HostJob.QueryJobPids())
        $after = Get-PreviewStatus $root
        if ($remaining.Count -or @(Get-PreviewImageProcesses $root).Count) { throw '退出后本轮 Job 或副本进程未清空' }
        $result = [pscustomobject]@{
            Label = $Session.Label; Pid = $Session.Pid; InEntryJob = $Session.InEntryJob
            ImageAndArgsVerified = $true; QuitExit = $quitRes.ExitCode; EntryExit = [int]$wait.ExitCode
            HostExited = $Session.HostProcess.HasExited; HostExit = $Session.HostProcess.ExitCode
            JobPidsAfterQuit = $remaining; StatusAfterExit = $after.Result.ExitCode; HandlesClosed = $false
        }
    } finally {
        if ($Session.HostJob -is [RunbaPreview.SearchJob]) { $Session.HostJob.Dispose() }
        if ($null -ne $Session.HostProcess) { $Session.HostProcess.Dispose() }
        $close = $Session.Process.CloseResources()
        [void]$script:Processes.Remove($Session.Process)
        $script:ActiveSession = $null
    }
    $result.HandlesClosed = $close.AllClosed
    return $result
}


# 串行复用本轮临时工作区覆盖首次、重启与旧版迁移，使状态保留有前后对照且不依赖用户目录。
function Invoke-PreviewSearchAcceptance {
    [void](New-Item -ItemType Directory -Path $script:TempRoot, $script:LogDir, $script:Evidence -Force)
    $script:ChildEnv = New-SearchChildEnvironment
    $script:DesktopBefore = [RunbaP25.Native]::GetCurrentDesktopName()
    $script:DesktopName = 'RunbaP25search-' + $PID + '-' + [Guid]::NewGuid().ToString('N').Substring(0, 8)
    $script:Desktop = [RunbaP25.Native]::CreatePrivateDesktop($script:DesktopName)

    $trialRoot = Join-Path $script:TempRoot 'preview'
    $prepLogs = New-SearchLogPair 'prepare-preview'
    $prep = Invoke-SearchChild $script:PwshExe @('-NoProfile', '-File', $script:PrepareScript, '-OutDir', $trialRoot) $script:RepoRoot 120000
    Add-SearchCheck 'fresh_temp_preview_built_from_current_artifacts' (
        $prep.ExitCode -eq 0 -and (Test-Path -LiteralPath (Join-Path $trialRoot 'preview-manifest.json'))
    ) "exit=$($prep.ExitCode) temp=$trialRoot"
    if ($prep.ExitCode -ne 0) { throw "准备临时预览失败：$($prep.Stderr.Trim()) $($prep.Stdout.Trim())" }
    # 入口的 profile/热键是固定值：仅改本轮新建副本与清单的 profile，保留成品载荷校验。
    # 根入口文件本身不参与运行时载荷校验，用户的 dist/preview 与 workspace 不会被访问。
    $entryPath = Join-Path $trialRoot 'Runba-Preview.ps1'
    $entry = [System.IO.File]::ReadAllText($entryPath, [System.Text.Encoding]::UTF8)
    $profileLine = '$PreviewProfile = ''runba-preview'''
    $shortcutLine = '$PreviewShortcut = ''Ctrl+Alt+Shift+F10'''
    if (@([regex]::Matches($entry, [regex]::Escape($profileLine))).Count -ne 1 -or
        @([regex]::Matches($entry, [regex]::Escape($shortcutLine))).Count -ne 1 -or
        $Shortcut -notmatch '^Ctrl\+Alt\+Shift\+F(?:[1-6]|7|1[1-2])$') {
        throw '试用副本入口配置不符合预期，或独立热键与其他任务冲突'
    }
    $entry = $entry.Replace($profileLine, ('$PreviewProfile = ''' + $script:Profile + ''''))
    $entry = $entry.Replace($shortcutLine, ('$PreviewShortcut = ''' + $Shortcut + ''''))
    Write-Utf8NoBom $entryPath $entry
    $manifestPath = Join-Path $trialRoot 'preview-manifest.json'
    $manifest = Read-SearchJson $manifestPath
    $manifest.profile = $script:Profile
    Write-Utf8NoBom $manifestPath (($manifest | ConvertTo-Json -Depth 40) + [Environment]::NewLine)
    $workspace = Join-Path $trialRoot 'workspace'

    # 1. 首次启动：真实系统来源索引可用、首次推荐页面可见。
    $first = Start-PreviewSession $trialRoot 'first-launch'
    $targets = Select-SearchTargets $first.Snapshot.Entries
    $homeShot = Save-PreviewScreenshot $first.Window '01-preview-first-home.png'
    $homeFrame = Measure-PreviewFrame $homeShot 'home'
    Add-SearchCheck 'first_launch_discovers_real_local_apps_and_usable_home' (
        $first.Snapshot.Count -gt 100 -and
        $first.Window.ClientHeight -gt 100 -and
        $homeShot.logicalHeight -ge 198 -and $homeShot.logicalHeight -le 202 -and
        $homeShot.contentRatio -gt 0.5 -and @($homeFrame.icons).Count -eq 8 -and @($homeFrame.labels).Count -eq 8 -and
        $first.Snapshot.Raw -match '"include_system_sources":true'
    ) "entries=$($first.Snapshot.Count) scope=true homeLogicalH=$([Math]::Round($homeShot.logicalHeight,1)) icons=$($homeFrame.icons -join ',') text=$($homeFrame.labels -join ',') selected=$($homeFrame.selected -join ',') screenshot=$($homeShot.sha256.Substring(0,12))"

    # 2. 真实中文/拼音/首字母/英文搜索：每条查询都产生结果窗口（高度低于无结果 370 逻辑像素）
    #    并保存非空截图；不点击启动联网应用，避免采集隐私或外发。
    $queryEvidence = [System.Collections.Generic.List[object]]::new()
    # 中文精确名称及英文完整名称分别作为同轮图标基准，避免只有窗口变高就误判搜索成功。
    $englishRefWin = Set-PreviewSearchQuery $script:Desktop $first.Pid $targets.EnglishTitle
    $englishRef = Save-PreviewScreenshot $englishRefWin '02-preview-search-english-exact.png'
    [void](Measure-PreviewFrame $englishRef 'search')
    $chineseRef = $null
    $englishShot = $null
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
        $reference = if ($case.label -eq 'english') { $englishRef.file } elseif ($null -ne $chineseRef) { $chineseRef.file } else { '' }
        $frame = Measure-PreviewFrame $shot 'search' $reference
        if ($case.label -eq 'chinese') { $chineseRef = $shot }
        if ($case.label -eq 'english') { $englishShot = $shot }
        $queryEvidence.Add([ordered]@{
            label = $case.label
            query = $case.query
            expectedTitle = $case.expectedTitle
            logicalHeight = [Math]::Round($shot.logicalHeight, 2)
            width = $shot.width
            height = $shot.height
            contentRatio = [Math]::Round($shot.contentRatio, 4)
            frame = $frame
            screenshotSha256 = $shot.sha256
        })
        if ($shot.logicalHeight -lt 150 -or $shot.logicalHeight -ge 365 -or $shot.contentRatio -le 0.5) {
            throw "查询 $($case.label) 未显示有效搜索结果：logicalH=$($shot.logicalHeight) content=$($shot.contentRatio)"
        }
    }
    Add-SearchCheck 'real_search_chinese_pinyin_initials_english_visible' ($queryEvidence.Count -eq 4) "chinese=$($targets.ChineseTitle) pinyin=$($targets.PinyinQuery) initials=$($targets.InitialsQuery) english=$($targets.EnglishQuery) firstIconAndLabelCompared=true"

    # 唤起前保留不同的旧查询，隐藏/显示后不点击也不清空，直接键入新查询；输入区与同轮基准必须一致。
    [void](Set-PreviewSearchQuery $script:Desktop $first.Pid $targets.InitialsQuery)
    $runba = Join-Path $trialRoot 'app\runba.exe'
    $toggle1 = Invoke-SearchChild $runba @('toggle', '--profile', $script:Profile) (Join-Path $trialRoot 'app') 12000
    [void](Wait-PreviewStatus $trialRoot { param($s) $s.visible -eq $false -and $s.pid -eq $first.Pid } 12 '隐藏后重唤起')
    $toggle2 = Invoke-SearchChild $runba @('toggle', '--profile', $script:Profile) (Join-Path $trialRoot 'app') 12000
    [void](Wait-PreviewStatus $trialRoot { param($s) $s.visible -eq $true -and $s.pid -eq $first.Pid } 12 '重唤起后显示')
    $reopened = Get-DesktopWindowByTitle -Desktop $script:Desktop -ProcessId $first.Pid -Title 'Runba' -TimeoutSeconds 6
    if ($null -eq $reopened) { throw '重唤起后未找到本轮主窗口' }
    Send-WindowText -Window $reopened -Text $targets.EnglishQuery -WaitMs 900
    $reopened = Get-DesktopWindowByTitle -Desktop $script:Desktop -ProcessId $first.Pid -Title 'Runba' -TimeoutSeconds 6
    $reopenedShot = Save-PreviewScreenshot $reopened '02-preview-reopen-replaced-query.png'
    $reopenedInput = Measure-PreviewFrame $reopenedShot 'input' $englishShot.file
    [void](Measure-PreviewFrame $reopenedShot 'search' $englishRef.file)
    Add-SearchCheck 'reopen_selects_old_query_and_typing_replaces_it' (
        $toggle1.ExitCode -eq 0 -and $toggle2.ExitCode -eq 0
    ) "old=$($targets.InitialsQuery) replacement=$($targets.EnglishQuery) inputChangedRatio=$($reopenedInput.inputChangedRatio)"

    # 3. 键盘回车启动真实无害系统快捷方式（Developer Command Prompt -> cmd.exe）：
    #    核对选中项搜索、窗口隐藏、新 cmd 子进程、历史与最近使用落盘。
    $launchWin = Set-PreviewSearchQuery $script:Desktop $first.Pid $targets.LaunchTitle
    $launchShot = Save-PreviewScreenshot $launchWin '03-preview-search-launch-target.png'
    if ($launchShot.logicalHeight -lt 150 -or $launchShot.logicalHeight -ge 365) {
        throw "启动目标搜索未显示结果：logicalHeight=$($launchShot.logicalHeight)"
    }
    $beforePids = @($first.HostJob.QueryJobPids() | ForEach-Object { [uint32]$_ })
    Send-WindowKey -Window $launchWin -VirtualKey 0x0D -WaitMs 500
    $hiddenAfterLaunch = Wait-PreviewStatus $trialRoot { param($s) $s.visible -eq $false -and $s.pid -eq $first.Pid } 15 '回车启动后隐藏'
    $launched = Wait-PreviewLaunchedCommand $first.HostJob $beforePids 12
    if ($null -eq $launched) { throw '回车后自有 Job 中未出现 cmd.exe 子进程' }
    $launchHistory = Wait-PreviewLaunchHistory $workspace ("app:" + $targets.LaunchId) $targets.LaunchTitle 1 12
    $launchDebug = if ($null -eq $launchHistory) { 'history=null' } else { 'recent=' + (@($launchHistory.recentIds) -contains ("app:" + $targets.LaunchId)) + ' historyCount=' + @($launchHistory.history | Where-Object { [string]$_.id -eq ("app:" + $targets.LaunchId) }).Count + ' queries=' + (@($launchHistory.history | ForEach-Object { [string]$_.query } | Select-Object -Unique) -join '|') }
    Add-SearchCheck 'keyboard_enter_launches_real_local_app_and_records_history' (
        $hiddenAfterLaunch.visible -eq $false -and $null -ne $launched -and $null -ne $launchHistory -and
        $launched.ProcessName -ieq 'cmd' -and @($launchHistory.recentIds) -contains ("app:" + $targets.LaunchId)
    ) "title=$($targets.LaunchTitle) cmdPid=$($launched.Pid) visibleAfterLaunch=$($hiddenAfterLaunch.visible) item=app:$($targets.LaunchId) $launchDebug"

    $stopFirst = Stop-PreviewSession $first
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
    $beforePids2 = @($restart.HostJob.QueryJobPids() | ForEach-Object { [uint32]$_ })
    Send-WindowKey -Window $launchWin2 -VirtualKey 0x0D -WaitMs 500
    [void](Wait-PreviewStatus $trialRoot { param($s) $s.visible -eq $false -and $s.pid -eq $restart.Pid } 15 '重启后回车启动隐藏')
    $launched2 = Wait-PreviewLaunchedCommand $restart.HostJob $beforePids2 12
    $restartState = Wait-PreviewLaunchHistory $workspace ("app:" + $targets.LaunchId) $targets.LaunchTitle 2 12
    $historyCount = if ($null -ne $restartState) { @($restartState.history | Where-Object { [string]$_.id -eq ("app:" + $targets.LaunchId) -and [string]$_.query -eq $targets.LaunchTitle }).Count } else { 0 }
    Add-SearchCheck 'restart_restores_real_index_and_relaunches_local_app' (
        $restart.Snapshot.Count -gt 100 -and $restart.Snapshot.Raw -match '"include_system_sources":true' -and
        $null -ne $launched2 -and $launched2.ProcessName -ieq 'cmd' -and $historyCount -ge 2
    ) "entries=$($restart.Snapshot.Count) cmdPid=$($launched2.Pid) launchHistory=$historyCount snapshotShaBeforeRestart=$($snapshotHashBeforeRestart.Substring(0,12))"
    $stopRestart = Stop-PreviewSession $restart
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

    $stopLegacy = Stop-PreviewSession $legacy
    Add-SearchCheck 'legacy_upgrade_session_quits_orderly' (
        $stopLegacy.QuitExit -eq 0 -and $stopLegacy.HostExited -and $stopLegacy.HostExit -eq 0 -and
        $stopLegacy.HandlesClosed -and $stopLegacy.StatusAfterExit -ne 0
    ) "quit=$($stopLegacy.QuitExit) host=$($stopLegacy.HostExit)"

    # 6. 隔离核对：全部测试数据位于新建临时副本，不读取用户在用预览或工作区。
    $userPreviewPath = [System.IO.Path]::GetFullPath((Join-Path $script:RepoRoot 'dist\preview')).TrimEnd('\') + '\'
    $trialOutsideUserPreview = -not ([System.IO.Path]::GetFullPath($trialRoot).TrimEnd('\') + '\').StartsWith($userPreviewPath, [StringComparison]::OrdinalIgnoreCase)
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
        $trialOutsideUserPreview -and $script:Profile -ne 'runba-preview'
    ) "tempWorkspace=$workspace plugins=$registryCount independentProfile=$($script:Profile) trialOutsideUserPreview=$trialOutsideUserPreview"

    return [ordered]@{
        trialRoot = $trialRoot
        profile = $script:Profile
        shortcut = $Shortcut
        entryIsolation = 'profile and shortcut changed only in temporary preview copy'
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
    $failure = $_.Exception.Message
    Write-Host "FAIL $failure"
} finally {
    # 中途失败也按相同身份校验和 quit 路径收尾。仅关闭入口 Job 会遗漏 MSIX 启动的宿主。
    if ($null -ne $script:ActiveSession) {
        try {
            $cleanup = Stop-PreviewSession $script:ActiveSession
            Write-Host "cleanup pid=$($cleanup.Pid) quit=$($cleanup.QuitExit) host=$($cleanup.HostExit) remaining=$($cleanup.JobPidsAfterQuit.Count)"
        } catch {
            Write-Host "FAIL 试用宿主清理失败：$($_.Exception.Message)"
            $failure = @($failure, $_.Exception.Message) -join [Environment]::NewLine
        }
    }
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
    $tempRemoved = -not (Test-Path -LiteralPath $script:TempRoot)
    if (-not $KeepTemp -and -not $tempRemoved) {
        $kept = $script:TempRoot
        Write-Host "FAIL 本轮临时目录未清空：$kept"
        $failure = @($failure, "本轮临时目录未清空：$kept") -join [Environment]::NewLine
    }
    $result = [ordered]@{
        schemaVersion = 1
        task = 'P25search'
        tempRemoved = $tempRemoved
        verified = ($null -eq $failure)
        checks = @($script:Checks)
        summary = $summary
        keptTemp = $kept
        error = $failure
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
