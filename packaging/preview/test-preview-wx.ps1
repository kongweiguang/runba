#requires -Version 7.0
# @author kongweiguang
<#
P25wx 真实试用窗口验收（Windows 私有桌面）。
只使用指定 AppDir（默认 target/debug 当前源码构建的 runba.exe、worker、host）和隔离
Test 临时目录/离线测试市场快照，不读取或改写 dist/preview 用户 workspace、不改 dist。
在私有桌面验证：真实 wx 搜索、实际窗口坐标居中、搜索结果/匹配结果分组与截图；无插件时
点击“插件中心搜一搜”打开插件中心并携带 wx；通过插件中心从测试市场真实安装并启用
二维码工具；wx 下看到可点击“生成二维码”，点击后打开面板并带入 wx；方向键跨组导航；
禁用后二维码动作消失；关闭重开窗口与进程重启后状态保持。不启动微信或真实用户程序，
不访问真实桌面、系统剪贴板、系统设置或系统跟踪；所有产物/证据只写 target/p25wx 或指定路径。
截图网格判读与二维码解码依赖 Python OpenCV 和 NumPy。
#>

param(
    [string]$RepoRoot = '',
    [string]$AppDir = '',
    [string]$TestMarketZip = '',
    [string]$EvidenceDir = '',
    [string]$Report = '',
    [string]$ProfileName = '',
    [string]$Shortcut = 'Ctrl+Alt+Shift+F8',
    [switch]$KeepWork
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'

$script:RepoRoot = if ($RepoRoot -eq '') {
    [System.IO.Path]::GetFullPath((Join-Path $PSScriptRoot '..\..'))
} else {
    [System.IO.Path]::GetFullPath($RepoRoot)
}
. (Join-Path $script:RepoRoot 'tests\release\windows\lib\native.ps1')
. (Join-Path $script:RepoRoot 'tests\release\windows\lib\common.ps1')
Initialize-RunbaNative

# 读取窗口真实 Win32 外框与包含它的显示器工作区/DPI，供“按实际内容居中”验收使用；
# 只查询本进程在私有桌面自建窗口，不修改显示设置或用户桌面。
if (-not ('RunbaP25wx.Native' -as [type])) {
    Add-Type -TypeDefinition @'
using System;
using System.Runtime.InteropServices;

namespace RunbaP25wx
{
    [StructLayout(LayoutKind.Sequential)]
    public struct RECT
    {
        public int Left;
        public int Top;
        public int Right;
        public int Bottom;
    }

    [StructLayout(LayoutKind.Sequential)]
    public struct MONITORINFO
    {
        public int cbSize;
        public RECT rcMonitor;
        public RECT rcWork;
        public uint dwFlags;
    }

    /// <summary>窗口外框与工作区的物理像素测量结果。</summary>
    public sealed class WindowMetrics
    {
        public bool Ok;
        public string Error = "";
        public int Left;
        public int Top;
        public int Right;
        public int Bottom;
        public int WorkLeft;
        public int WorkTop;
        public int WorkRight;
        public int WorkBottom;
        public int MonitorLeft;
        public int MonitorTop;
        public int MonitorRight;
        public int MonitorBottom;
        public uint Dpi;
        public string Desktop = "";
    }

    public static class Native
    {
        [DllImport("user32.dll", SetLastError = true)]
        private static extern bool GetWindowRect(IntPtr hWnd, out RECT rect);

        [DllImport("user32.dll")]
        private static extern IntPtr MonitorFromWindow(IntPtr hWnd, uint flags);

        [DllImport("user32.dll", CharSet = CharSet.Unicode)]
        private static extern bool GetMonitorInfoW(IntPtr hMonitor, ref MONITORINFO info);

        [DllImport("user32.dll")]
        private static extern uint GetDpiForWindow(IntPtr hWnd);

        /// <summary>一次读取窗口外框、工作区与 DPI；任何 Win32 失败都在结果中返回错误。</summary>
        public static WindowMetrics Measure(IntPtr hWnd)
        {
            WindowMetrics result = new WindowMetrics();
            RECT rect;
            if (!GetWindowRect(hWnd, out rect))
            {
                result.Error = "GetWindowRect 失败";
                return result;
            }
            IntPtr monitor = MonitorFromWindow(hWnd, 2);
            if (monitor == IntPtr.Zero)
            {
                result.Error = "MonitorFromWindow 失败";
                return result;
            }
            MONITORINFO info = new MONITORINFO();
            info.cbSize = Marshal.SizeOf(typeof(MONITORINFO));
            if (!GetMonitorInfoW(monitor, ref info))
            {
                result.Error = "GetMonitorInfoW 失败";
                return result;
            }
            result.Ok = true;
            result.Left = rect.Left;
            result.Top = rect.Top;
            result.Right = rect.Right;
            result.Bottom = rect.Bottom;
            result.WorkLeft = info.rcWork.Left;
            result.WorkTop = info.rcWork.Top;
            result.WorkRight = info.rcWork.Right;
            result.WorkBottom = info.rcWork.Bottom;
            result.MonitorLeft = info.rcMonitor.Left;
            result.MonitorTop = info.rcMonitor.Top;
            result.MonitorRight = info.rcMonitor.Right;
            result.MonitorBottom = info.rcMonitor.Bottom;
            uint dpi = GetDpiForWindow(hWnd);
            result.Dpi = dpi == 0 ? 96u : dpi;
            return result;
        }
    }
}
'@ -Language CSharp -ErrorAction Stop
}

$script:AppDirSource = if ($AppDir -eq '') { Join-Path $script:RepoRoot 'target\debug' } else { [System.IO.Path]::GetFullPath($AppDir) }
$script:MarketZipPath = if ($TestMarketZip -eq '') {
    Join-Path $script:RepoRoot 'dist\developer\runba-offline-test-market-0.1.0.zip'
} else {
    [System.IO.Path]::GetFullPath($TestMarketZip)
}
$script:Root = Join-Path $script:RepoRoot 'target\p25wx'
$script:RunId = 'wx-' + [DateTime]::UtcNow.ToString('yyyyMMddTHHmmss', [System.Globalization.CultureInfo]::InvariantCulture) + '-' + $PID + '-' + [Guid]::NewGuid().ToString('N').Substring(0, 6)
# 独立 profile 避免 status/quit 触及用户预览，F8 由本任务独占且避开成品验收的 F9。
if ($ProfileName -eq '') { $ProfileName = 'p25wx-' + $PID + '-' + [Guid]::NewGuid().ToString('N').Substring(0, 8) }
if ($ProfileName -notmatch '^p25wx-[a-zA-Z0-9-]+$' -or $Shortcut -ne 'Ctrl+Alt+Shift+F8') {
    throw 'P25wx 仅允许独立 p25wx- profile 和 Ctrl+Alt+Shift+F8 热键'
}
$script:WorkRoot = Join-Path $script:Root ('work\' + $script:RunId)
$script:Trial = Join-Path $script:WorkRoot 'trial'
$script:TrialApp = Join-Path $script:Trial 'app'
$script:TrialMarket = Join-Path $script:Trial 'market'
$script:Workspace = Join-Path $script:Trial 'workspace'
$script:Logs = Join-Path $script:WorkRoot 'logs'
$script:SandboxRoot = Join-Path $script:WorkRoot 'sandbox'
$script:Evidence = if ($EvidenceDir -eq '') { Join-Path $script:Root 'evidence' } else { [System.IO.Path]::GetFullPath($EvidenceDir) }
$script:ReportPath = if ($Report -eq '') { Join-Path $script:Root 'report.json' } else { [System.IO.Path]::GetFullPath($Report) }
$script:PythonExe = (Get-Command python.exe).Source
$script:ReadStateHelper = Join-Path $script:RepoRoot 'tests\release\windows\lib\read_state.py'
$script:Utf8NoBom = New-Object System.Text.UTF8Encoding($false)
$script:Checks = [System.Collections.Generic.List[object]]::new()
$script:ProductDefects = [System.Collections.Generic.List[object]]::new()
$script:Processes = [System.Collections.Generic.List[object]]::new()
$script:ChildEnv = @{}
$script:LogCounter = 0
$script:Desktop = $null
$script:DesktopName = ''
$script:DesktopBefore = ''
$script:RunbaExe = ''
$script:CurrentHost = $null
$script:CurrentHostProcess = $null
$script:ObservedProcesses = [System.Collections.Generic.HashSet[string]]::new([System.StringComparer]::OrdinalIgnoreCase)
$script:ObservedPluginQueries = [System.Collections.Generic.List[string]]::new()
$script:Geometry = [ordered]@{}
$script:Screenshots = [ordered]@{}
$script:RegistrySnapshots = [ordered]@{}

# 写 UTF-8 无 BOM 文本到 target/p25wx 工作/证据目录，报告与截图摘要可复核。
function Write-WxUtf8([string]$Path, [string]$Text) {
    $parent = Split-Path -Parent $Path
    if ($parent -and -not (Test-Path -LiteralPath $parent)) { [void](New-Item -ItemType Directory -Path $parent -Force) }
    [System.IO.File]::WriteAllText($Path, $Text, $script:Utf8NoBom)
}

# 读取 JSON 文件并保留完整深度，用于插件注册表、快照与状态核对。
function Read-WxJson([string]$Path) {
    return ([System.IO.File]::ReadAllText($Path, [System.Text.Encoding]::UTF8) | ConvertFrom-Json -Depth 40)
}

# 记录单项检查结果；产品断言失败时单独加入 productDefects，并按需停止后续不安全步骤。
function Add-WxCheck([string]$Name, [bool]$Pass, [string]$Detail, [switch]$Fatal) {
    $script:Checks.Add([ordered]@{ name = $Name; pass = $Pass; detail = $Detail })
    if ($Pass) {
        Write-Host "PASS ${Name}：$Detail"
    } else {
        $script:ProductDefects.Add([ordered]@{ name = $Name; detail = $Detail })
        Write-Host "FAIL ${Name}：$Detail"
        if ($Fatal) { throw "产品检查失败（已停止后续依赖步骤）：$Name" }
    }
}

# 为每次子进程启动生成独立 stdout/stderr 日志路径。
function New-WxLogPair([string]$Name) {
    $script:LogCounter++
    $stem = '{0:D3}-{1}' -f $script:LogCounter, $Name
    return [pscustomobject]@{
        Stdout = Join-Path $script:Logs ($stem + '.stdout.log')
        Stderr = Join-Path $script:Logs ($stem + '.stderr.log')
    }
}

# 构造验收子进程环境：用户目录/TEMP 全部指向 target/p25wx 沙箱，清空 RUNBA_* 并
# 注入无效市场环境变量，验证 --test-market 离线 Test 隔离；不修改用户环境或系统设置。
function New-WxChildEnvironment {
    $overrides = @{}
    foreach ($name in @([Environment]::GetEnvironmentVariables('Process').Keys)) {
        if ([string]$name -like 'RUNBA_*') { $overrides[[string]$name] = $null }
    }
    $profileDir = Join-Path $script:SandboxRoot 'Profile'
    $roaming = Join-Path $script:SandboxRoot 'Roaming'
    $local = Join-Path $script:SandboxRoot 'Local'
    $temp = Join-Path $script:SandboxRoot 'Temp'
    foreach ($dir in @($profileDir, $roaming, $local, $temp,
            (Join-Path $profileDir 'Desktop'), (Join-Path $profileDir 'Documents'),
            (Join-Path $profileDir 'Downloads'), (Join-Path $profileDir 'Pictures'))) {
        [void](New-Item -ItemType Directory -Path $dir -Force)
    }
    $overrides['APPDATA'] = $roaming
    $overrides['LOCALAPPDATA'] = $local
    $overrides['USERPROFILE'] = $profileDir
    $overrides['TEMP'] = $temp
    $overrides['TMP'] = $temp
    $overrides['RUNBA_MARKET_URL'] = 'http://127.0.0.1:9/never-used'
    $overrides['RUNBA_MARKET_PUBLIC_KEY'] = 'invalid-test-placeholder-key'
    $overrides['RUNBA_UPDATE_URL'] = 'http://127.0.0.1:9/never-used'
    return $overrides
}

# 在私有桌面启动子进程并加入独立 Job；环境覆盖只在创建窗口期内有效。
function Start-WxChild([string]$ExePath, [string[]]$Arguments, [string]$WorkingDirectory, [string]$StdoutPath, [string]$StderrPath) {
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
function Invoke-WxChild([string]$ExePath, [string[]]$Arguments, [string]$WorkingDirectory, [int]$TimeoutMs = 30000) {
    $logs = New-WxLogPair 'child'
    $proc = Start-WxChild $ExePath $Arguments $WorkingDirectory $logs.Stdout $logs.Stderr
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

# 以无窗口命令行方式运行只读取状态的 Python 辅助脚本，TEMP/TMP 固定落在
# target/p25wx/work 内，避免向用户临时目录写入任何文件。
function Invoke-WxPython([string]$ScriptPath, [string[]]$Arguments, [int]$TimeoutMs = 12000) {
    $psi = [System.Diagnostics.ProcessStartInfo]::new()
    $psi.FileName = $script:PythonExe
    $psi.ArgumentList.Add($ScriptPath)
    foreach ($argument in $Arguments) { $psi.ArgumentList.Add($argument) }
    $psi.WorkingDirectory = $script:RepoRoot
    $psi.UseShellExecute = $false
    $psi.CreateNoWindow = $true
    $psi.RedirectStandardOutput = $true
    $psi.RedirectStandardError = $true
    $psi.StandardOutputEncoding = [System.Text.Encoding]::UTF8
    $psi.StandardErrorEncoding = [System.Text.Encoding]::UTF8
    $temp = Join-Path $script:WorkRoot 'temp'
    [void](New-Item -ItemType Directory -Path $temp -Force)
    $psi.Environment['TEMP'] = $temp
    $psi.Environment['TMP'] = $temp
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

# 查询试用 profile 状态 JSON，用于等待可见、隐藏与重启。
function Get-WxStatus {
    $res = Invoke-WxChild $script:RunbaExe @('status', '--profile', $ProfileName) $script:TrialApp 12000
    if ($res.ExitCode -ne 0) { return $null }
    try { return ($res.Stdout | ConvertFrom-Json -Depth 20) } catch { return $null }
}

# 轮询状态直到谓词成立；超时时明确报告最后状态。
function Wait-WxStatus([scriptblock]$Predicate, [int]$TimeoutSeconds = 40, [string]$Label = '状态就绪') {
    $deadline = (Get-MonotonicSeconds) + $TimeoutSeconds
    $last = '尚无响应'
    while ((Get-MonotonicSeconds) -lt $deadline) {
        $status = Get-WxStatus
        if ($null -ne $status) {
            $last = ($status | ConvertTo-Json -Compress -Depth 6)
            if (& $Predicate $status) { return $status }
        }
        Start-Sleep -Milliseconds 250
    }
    throw "等待${Label}超时：$last"
}

# 获取私有桌面中指定进程的可见主窗口/插件中心窗口，统一按标题与尺寸过滤。
function Get-WxWindow([uint32]$HostPid, [string]$Title = 'Runba', [int]$TimeoutSeconds = 8) {
    return Get-DesktopWindowByTitle -Desktop $script:Desktop -ProcessId $HostPid -Title $Title -TimeoutSeconds $TimeoutSeconds
}

# 读取窗口真实外框、工作区、DPI 与中心偏差，验证实际坐标居中与边界包含。
function Get-WxWindowGeometry([object]$Window) {
    $metrics = [RunbaP25wx.Native]::Measure([IntPtr]$Window.Hwnd)
    if (-not $metrics.Ok) { throw "读取窗口几何失败：$($metrics.Error)" }
    $rectW = $metrics.Right - $metrics.Left
    $rectH = $metrics.Bottom - $metrics.Top
    $workW = $metrics.WorkRight - $metrics.WorkLeft
    $workH = $metrics.WorkBottom - $metrics.WorkTop
    $centerX = [double]$metrics.Left + ($rectW / 2.0)
    $centerY = [double]$metrics.Top + ($rectH / 2.0)
    $workCenterX = [double]$metrics.WorkLeft + ($workW / 2.0)
    $workCenterY = [double]$metrics.WorkTop + ($workH / 2.0)
    return [ordered]@{
        rect = @($metrics.Left, $metrics.Top, $metrics.Right, $metrics.Bottom)
        size = @($rectW, $rectH)
        workArea = @($metrics.WorkLeft, $metrics.WorkTop, $metrics.WorkRight, $metrics.WorkBottom)
        monitor = @($metrics.MonitorLeft, $metrics.MonitorTop, $metrics.MonitorRight, $metrics.MonitorBottom)
        dpi = [int]$metrics.Dpi
        scale = [double]$Window.Scale
        center = @($centerX, $centerY)
        workCenter = @($workCenterX, $workCenterY)
        delta = @(($centerX - $workCenterX), ($centerY - $workCenterY))
        insideWorkArea = ($metrics.Left -ge $metrics.WorkLeft -and $metrics.Top -ge $metrics.WorkTop -and
            $metrics.Right -le $metrics.WorkRight -and $metrics.Bottom -le $metrics.WorkBottom)
        clientLogical = @(([double]$Window.ClientWidth / [double]$Window.Scale), ([double]$Window.ClientHeight / [double]$Window.Scale))
    }
}

# 记录私有窗口截图及真实客户区/DPI，供网格与二维码判读裁掉边框，避免缩放影响结果。
function Save-WxScreenshot([object]$Window, [string]$Name) {
    $path = Join-Path $script:Evidence $Name
    $capture = [RunbaP25.Native]::CaptureWindowToPng([IntPtr]$Window.Hwnd, $path)
    if (-not $capture.Ok) { throw "截图失败 $Name：$($capture.Error)" }
    $sha = Get-Sha256Hex $path
    $entry = [ordered]@{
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
    $script:Screenshots[$Name] = $entry
    return $entry
}

# 按真实客户区/DPI 判读截图，分别检查首屏八个图标和文字、wx 两组网格与唯一选中项；
# 输入区与同轮基准逐像素比较，证明重唤起后输入替换而非追加，不读取系统剪贴板。
function Measure-WxFrame([object]$Shot, [string]$Mode, [string]$Expected = '', [string]$Reference = '') {
    $code = @'
import json, sys
import cv2
import numpy as np

path, width, height, scale, mode, expected, reference = sys.argv[1:]
width, height, scale = int(width), int(height), float(scale)
def load(path, client_height):
    """按客户区裁去系统边框并还原逻辑像素，避免 DPI 缩放和透明边缘影响判读。"""
    raw = cv2.imdecode(np.fromfile(path, dtype=np.uint8), cv2.IMREAD_COLOR)
    if raw is None or raw.shape[1] < width or raw.shape[0] < client_height:
        raise ValueError('missing or clipped window capture')
    x = (raw.shape[1] - width) // 2
    return cv2.resize(raw[:client_height, x:x + width], (800, round(client_height / scale)), interpolation=cv2.INTER_AREA)
if abs(width / scale - 800) > 1:
    raise ValueError('expected 800 logical-pixel window')
img = load(path, height)
gray = cv2.cvtColor(img, cv2.COLOR_BGR2GRAY)
if mode in ('home', 'grid'):
    groups = [('home', 84)] if mode == 'home' else [('result', 84), ('action', 210)]
    selected, cells = [], {}
    if mode == 'home' and not (198 <= gray.shape[0] <= 202):
        raise ValueError('first home is not one compact row: %s' % gray.shape[0])
    for group, y in groups:
        if gray.shape[0] < y + 88:
            raise ValueError('%s row is clipped' % group)
        present = []
        for i in range(8):
            cell = gray[y:y + 88, 16 + i * 96:112 + i * 96]
            fill = float(np.median(cell[14:42, 9:17]))
            bg = float(np.median(gray[y + 14:y + 42, 5:11]))
            # 仅取图标中心 32×32，排除空壳边框。逐通道与本格底色比较，保留微小彩色原生图标。
            color = img[y:y + 88, 16 + i * 96:112 + i * 96]
            base = np.median(color[14:42, 9:17], axis=(0, 1))
            delta = np.max(np.abs(color[13:45, 32:64] - base), axis=2)
            # 与搜索脚本一致，原先 60 / (38×48) 的最低覆盖率在中心区域向上取整到 34 个像素。
            has_icon = np.count_nonzero(delta > 20) >= 34
            labels = int(np.count_nonzero(np.abs(cell[51:83, 6:90].astype(float) - fill) > 35))
            if has_icon and labels >= 20:
                present.append(i + 1)
            elif has_icon or labels >= 20:
                raise ValueError('%s%s missing icon or text' % (group, i + 1))
            if abs(fill - bg) > 18:
                selected.append('%s%s' % (group, i + 1))
        if present != list(range(1, len(present) + 1)):
            raise ValueError('%s has incomplete cells: %s' % (group, present))
        cells[group] = len(present)
    if mode == 'home' and cells['home'] != 8:
        raise ValueError('expected eight home icons and labels: %s' % cells)
    if mode == 'grid' and cells['result'] < 2:
        raise ValueError('expected at least two real results: %s' % cells)
    if selected != [expected]:
        raise ValueError('expected selection %s, observed %s' % (expected, selected))
    result = {'cells': cells, 'selected': selected[0], 'height': gray.shape[0]}
elif mode == 'input':
    raw = cv2.imdecode(np.fromfile(reference, dtype=np.uint8), cv2.IMREAD_COLOR)
    ref = load(reference, min(raw.shape[0], height))
    diff = cv2.absdiff(img[8:52, 16:400], ref[8:52, 16:400])
    changed = float(np.mean(np.max(diff, axis=2) > 30))
    if changed > 0.025:
        raise ValueError('reopened query does not match replacement reference: %.5f' % changed)
    result = {'inputChangedRatio': round(changed, 5)}
else:
    raise ValueError('unknown frame mode')
print(json.dumps(result))
'@
    $res = Invoke-WxPython '-c' @($code, [string]$Shot.file, [string]$Shot.clientWidth, [string]$Shot.clientHeight,
        $Shot.scale.ToString([Globalization.CultureInfo]::InvariantCulture), $Mode, $Expected, $Reference) 12000
    if ($res.ExitCode -ne 0) { throw "截图 $($Shot.file) 判读失败：$($res.Stderr.Trim())" }
    return ($res.Stdout | ConvertFrom-Json -Depth 10)
}

# 从已捕获的私有窗口二维码中解码原始 wx，不能仅凭面板高度或非空图片冒充输入传递。
function Read-WxQrPayload([object]$Shot) {
    $reader = Join-Path $script:RepoRoot 'tests\release\windows\lib\check_frame.py'
    $args = @($Shot.file, [string]$Shot.clientWidth, [string]$Shot.clientHeight,
        $Shot.scale.ToString([Globalization.CultureInfo]::InvariantCulture), 'qr', 'wx')
    $res = Invoke-WxPython $reader $args 12000
    if ($res.ExitCode -ne 0) { throw "二维码解码失败：$($res.Stderr.Trim())" }
    return ($res.Stdout | ConvertFrom-Json -Depth 10)
}

# 输入先更新内容，异步搜索随后调整客户区。连续两次确认两组所需高度后再截图，
# 避免把尚未展开的首页当作最终帧。持续裁切仍由下游截图判定拒绝并保留证据。
function Set-WxQuery([object]$Window, [string]$Text) {
    Invoke-WindowClick -Window $Window -LogicalX 160.0 -LogicalY 32.0
    Start-Sleep -Milliseconds 120
    for ($i = 0; $i -lt 48; $i++) {
        Send-WindowKey -Window $Window -VirtualKey 0x08 -WaitMs 6
    }
    Send-WindowText -Window $Window -Text $Text -WaitMs 250
    $deadline = (Get-MonotonicSeconds) + 4
    $lastHeight = 0
    do {
        $current = Get-WxWindow ([uint32]$script:CurrentHost.Pid) 'Runba' 1
        if ($null -ne $current) {
            $height = $current.ClientHeight / $current.Scale
            if ($height -ge 300 -and $height -lt 400 -and $height -eq $lastHeight) { return $current }
            $lastHeight = $height
        }
        Start-Sleep -Milliseconds 120
    } while ((Get-MonotonicSeconds) -lt $deadline)
    if ($null -eq $current) { throw '输入 wx 后主窗口不可见' }
    return $current
}

# 读取隔离插件注册表（runba-test/data/plugins/registry.json）并返回 qrcode 记录。
function Get-WxQrRecord {
    $path = Join-Path $script:Workspace 'runba-test\data\plugins\registry.json'
    if (-not (Test-Path -LiteralPath $path -PathType Leaf)) { return $null }
    $registry = Read-WxJson $path
    if ($null -eq $registry.plugins) { return $null }
    $prop = $registry.plugins.PSObject.Properties['runba.qrcode']
    if ($null -eq $prop) { return $null }
    return $prop.Value
}

# 读取隔离注册表中的插件总数，验证无预装或仅安装/禁用目标插件。
function Get-WxPluginCount {
    $path = Join-Path $script:Workspace 'runba-test\data\plugins\registry.json'
    if (-not (Test-Path -LiteralPath $path -PathType Leaf)) { return 0 }
    $registry = Read-WxJson $path
    if ($null -eq $registry.plugins) { return 0 }
    return @($registry.plugins.PSObject.Properties).Count
}

# 保存注册表关键状态快照到证据目录，报告记录每阶段插件真实状态。
function Save-WxRegistrySnapshot([string]$Label) {
    $path = Join-Path $script:Workspace 'runba-test\data\plugins\registry.json'
    $copy = Join-Path $script:Evidence ("registry-$Label.json")
    if (Test-Path -LiteralPath $path -PathType Leaf) {
        Copy-Item -LiteralPath $path -Destination $copy -Force
        $script:RegistrySnapshots[$Label] = [ordered]@{ file = $copy; sha256 = Get-Sha256Hex $copy }
    } else {
        $script:RegistrySnapshots[$Label] = [ordered]@{ file = $null; sha256 = $null }
    }
}

# 通过复制式只读 SQLite 状态读取器获取 launcher.state.v1，避免占用运行中数据库。
function Read-WxLauncherState {
    $db = Join-Path $script:Workspace 'runba-test\data\runba.sqlite3'
    if (-not (Test-Path -LiteralPath $db -PathType Leaf)) { return $null }
    $res = Invoke-WxPython $script:ReadStateHelper @($db, 'app', 'launcher.state.v1') 12000
    if ($res.ExitCode -ne 0 -or [string]::IsNullOrWhiteSpace($res.Stdout)) { return $null }
    try { return ($res.Stdout | ConvertFrom-Json -Depth 20) } catch { return $null }
}

# 插件历史为隐私省略 query；只等待目标命令 ID，再由实际二维码解码证明输入。
function Wait-WxHistoryEvent([string]$ExactId, [int]$TimeoutSeconds = 12) {
    $deadline = (Get-MonotonicSeconds) + $TimeoutSeconds
    while ((Get-MonotonicSeconds) -lt $deadline) {
        $state = Read-WxLauncherState
        if ($null -ne $state) {
            foreach ($event in @($state.history)) {
                if ([string]$event.id -eq $ExactId) { return $state }
            }
        }
        Start-Sleep -Milliseconds 250
    }
    return $null
}

# 采集自有 Job 当前进程名并断言没有任何微信/第三方用户应用被启动；只查询自有 PID。
function Get-WxJobProcessNames([object]$HostProcess) {
    $names = [System.Collections.Generic.List[string]]::new()
    foreach ($childPid in @($HostProcess.QueryJobPids() | ForEach-Object { [uint32]$_ })) {
        try {
            $proc = Get-Process -Id $childPid -ErrorAction Stop
            $name = $proc.ProcessName
            $names.Add($name)
            [void]$script:ObservedProcesses.Add($name)
        } catch { }
    }
    return @($names)
}

# 断言自有 Job 进程集合没有微信/企业微信等真实用户程序，确保未误启动搜索结果应用。
function Assert-NoWechatProcess([object]$HostProcess, [string]$Label) {
    $names = @(Get-WxJobProcessNames $HostProcess)
    $bad = @($names | Where-Object { $_ -match '(?i)^(weixin|wechat|wechatappex|wxwork|wework|wecom)$' })
    Add-WxCheck "no_wechat_process_$Label" ($bad.Count -eq 0) "jobProcesses=$($names -join ',')"
}

# 启动指定 AppDir 的试用宿主：独立隔离根/测试市场/独立 profile，环境全部落沙箱。
function Start-WxHost([string]$Label) {
    $logs = New-WxLogPair $Label
    $args = @(
        'start',
        '--profile', $ProfileName,
        '--shortcut', $Shortcut,
        '--isolated-root', $script:Workspace,
        '--test-market', $script:TrialMarket,
        '--include-system-apps'
    )
    $proc = Start-WxChild $script:RunbaExe $args $script:TrialApp $logs.Stdout $logs.Stderr
    $status = Wait-WxStatus { param($s) $s.running -eq $true -and $s.visible -eq $true -and $s.profile -eq $ProfileName } 70 "$Label 首次显示"
    if (@($proc.QueryJobPids()) -notcontains [uint32]$status.pid) { throw "$Label 状态 PID 不属于本轮 Job，拒绝操作" }
    if ($status.shortcut.state -ne 'active' -or $status.shortcut.active -ne $Shortcut) { throw "$Label 独立热键不可用：$($status.shortcut | ConvertTo-Json -Compress)" }
    $window = $null
    $deadline = (Get-MonotonicSeconds) + 30
    while ((Get-MonotonicSeconds) -lt $deadline) {
        $window = Get-WxWindow ([uint32]$status.pid) 'Runba' 2
        if ($null -ne $window) { break }
        Start-Sleep -Milliseconds 200
    }
    if ($null -eq $window) { throw "$Label 未找到可见 Runba 窗口" }
    $snapshotPath = Join-Path $script:Workspace 'runba-test\data\index\apps.v1.json'
    $deadline = (Get-MonotonicSeconds) + 40
    $entries = 0
    while ((Get-MonotonicSeconds) -lt $deadline) {
        if (Test-Path -LiteralPath $snapshotPath -PathType Leaf) {
            try {
                $snap = Read-WxJson $snapshotPath
                $scope = $snap.payload.PSObject.Properties['include_system_sources']
                $entries = @($snap.payload.entries).Count
                if ($null -ne $scope -and [bool]$scope.Value -eq $true -and $entries -gt 0) { break }
            } catch { }
        }
        Start-Sleep -Milliseconds 250
    }
    if ($entries -le 0) { throw "$Label 等待真实应用索引超时" }
    Start-Sleep -Milliseconds 700
    $window = Get-WxWindow ([uint32]$status.pid) 'Runba' 4
    $script:CurrentHost = $status
    $script:CurrentHostProcess = $proc
    return [pscustomobject]@{
        Process = $proc
        Status = $status
        Pid = [uint32]$status.pid
        Window = $window
        SnapshotEntries = $entries
        Snapshot = (Read-WxJson $snapshotPath)
    }
}

# 通过 CLI 有序退出本轮自有宿主；再次核对 Job 归属，避免向其他实例发送退出命令。
function Stop-WxHost([string]$Label) {
    $hostProcess = $script:CurrentHostProcess
    if ($null -eq $hostProcess) { return [pscustomobject]@{ Exited = $true; ExitCode = 0; QuitExit = 0; JobPids = @(); HandlesClosed = $true } }
    if (@($hostProcess.QueryJobPids()) -notcontains [uint32]$script:CurrentHost.Pid) { throw "$Label 宿主不属于本轮 Job，拒绝发送 quit" }
    $quitRes = Invoke-WxChild $script:RunbaExe @('quit', '--profile', $ProfileName) $script:TrialApp 20000
    $wait = $hostProcess.WaitForExit(20000)
    if (-not $wait.Exited) {
        [void]$hostProcess.TerminateJob()
        [void]$hostProcess.WaitForExit(5000)
    }
    $jobPids = @()
    try { $jobPids = @($hostProcess.QueryJobPids() | ForEach-Object { [uint32]$_ }) } catch { $jobPids = @() }
    $close = $hostProcess.CloseResources()
    [void]$script:Processes.Remove($hostProcess)
    $statusAfter = Get-WxStatus
    $script:CurrentHost = $null
    $script:CurrentHostProcess = $null
    return [pscustomobject]@{
        QuitExit = $quitRes.ExitCode
        Exited = [bool]$wait.Exited
        ExitCode = if ($wait.Exited) { [int]$wait.ExitCode } else { -1 }
        JobPids = $jobPids
        HandlesClosed = [bool]$close.AllClosed
        StatusAfterExit = if ($null -eq $statusAfter) { 1 } else { 0 }
    }
}

# 等待插件中心窗口打开并从当前 plugin center state 读取窗口逻辑尺寸；只操作私有桌面窗口。
function Wait-WxPluginCenter([uint32]$HostPid, [int]$TimeoutSeconds = 12) {
    $center = Get-WxWindow $HostPid 'Runba 插件中心' $TimeoutSeconds
    if ($null -eq $center) { return $null }
    return $center
}

# 关闭当前插件中心窗口并等待启动器主窗口恢复；插件中心 Esc 先在查询非空时清空
# 查询、再次 Esc 才返回，因此最多重试三次直到中心窗口真正消失。
function Close-WxPluginCenter([object]$CenterWindow, [uint32]$HostPid) {
    for ($attempt = 0; $attempt -lt 3; $attempt++) {
        $still = Get-WxWindow $HostPid 'Runba 插件中心' 1
        if ($null -eq $still) { break }
        Send-WindowKey -Window $still -VirtualKey 0x1B -WaitMs 320
        Start-Sleep -Milliseconds 220
    }
    $remaining = Get-WxWindow $HostPid 'Runba 插件中心' 2
    if ($null -ne $remaining) { throw '多次 Esc 后插件中心窗口仍未关闭' }
    $status = Wait-WxStatus { param($s) $s.visible -eq $true -and $s.running -eq $true } 12 '关闭插件中心后显示启动器'
    $window = Get-WxWindow $HostPid 'Runba' 6
    if ($null -eq $window) { throw '关闭插件中心后未恢复 Runba 主窗口' }
    return $window
}

# 在插件中心按逻辑坐标点击搜索框并清空查询，显示测试市场的完整插件列表。
function Clear-WxPluginCenterSearch([object]$CenterWindow) {
    $logicalW = [double]$CenterWindow.ClientWidth / [double]$CenterWindow.Scale
    Invoke-WindowClick -Window $CenterWindow -LogicalX ($logicalW - 215.0) -LogicalY 29.0
    Start-Sleep -Milliseconds 180
    for ($i = 0; $i -lt 8; $i++) {
        Send-WindowKey -Window $CenterWindow -VirtualKey 0x08 -WaitMs 60
    }
    Start-Sleep -Milliseconds 450
}

# 等待插件中心下载临时包非空且大小稳定，再点击确认安装；避免抢在预检弹层绘制前点击。
function Wait-WxMarketDownloadReady([int]$TimeoutSeconds = 12) {
    $downloads = Join-Path $script:Workspace 'runba-test\cache\plugin-center\downloads'
    $deadline = (Get-MonotonicSeconds) + $TimeoutSeconds
    $lastSize = -1
    while ((Get-MonotonicSeconds) -lt $deadline) {
        $files = @(Get-ChildItem -LiteralPath $downloads -File -ErrorAction SilentlyContinue)
        if ($files.Count -gt 0) {
            $size = [int64](($files | Measure-Object -Property Length -Sum).Sum)
            if ($size -gt 0) {
                if ($lastSize -eq $size) { return $true }
                $lastSize = $size
            }
        }
        Start-Sleep -Milliseconds 180
    }
    return $false
}

# 核对窗口实际外框中心与工作区中心偏差不超过 2 物理像素且完整位于工作区。
function Test-WxCentered([object]$Geometry, [double]$Tolerance = 2.0) {
    return ($Geometry.insideWorkArea -and
        [Math]::Abs([double]$Geometry.delta[0]) -le $Tolerance -and
        [Math]::Abs([double]$Geometry.delta[1]) -le $Tolerance)
}

# 组装并写入 target/p25wx 报告：检查项、单列产品缺陷、证据、几何、注册表快照与说明。
function Write-WxReport([bool]$Verified, [string]$ErrorText) {
    $report = [ordered]@{
        schemaVersion = 1
        task = 'P25wx'
        verified = $Verified
        runId = $script:RunId
        environment = [ordered]@{
            appDirSource = $script:AppDirSource
            trialApp = $script:TrialApp
            workspace = $script:Workspace
            marketZip = $script:MarketZipPath
            marketCatalogSha256 = if (Test-Path -LiteralPath (Join-Path $script:TrialMarket 'catalog.json')) { Get-Sha256Hex (Join-Path $script:TrialMarket 'catalog.json') } else { $null }
            appBinaries = @(
                foreach ($name in @('runba.exe', 'runba-script-worker.exe', 'runba-plugin-host.exe')) {
                    $p = Join-Path $script:TrialApp $name
                    if (Test-Path -LiteralPath $p -PathType Leaf) { [ordered]@{ name = $name; size = (Get-Item -LiteralPath $p).Length; sha256 = Get-Sha256Hex $p } }
                }
            )
            profile = $ProfileName
            shortcut = $Shortcut
            desktopBefore = $script:DesktopBefore
            desktopAfter = try { [RunbaP25.Native]::GetCurrentDesktopName() } catch { '' }
        }
        geometry = $script:Geometry
        checks = @($script:Checks)
        productDefects = @($script:ProductDefects)
        evidence = [ordered]@{
            directory = $script:Evidence
            screenshots = $script:Screenshots
            registrySnapshots = $script:RegistrySnapshots
        }
        observedJobProcesses = @($script:ObservedProcesses)
        error = $ErrorText
        limitations = @(
            '二维码面板截图通过 OpenCV 解码实际二维码，必须还原小写 wx；插件历史只核对命令 ID 并验证未保存输入正文。',
            '仅使用指定 AppDir 的二进制与隔离 Test 临时目录/测试市场快照；未修改 dist、未触碰真实用户 dist/preview/workspace、系统剪贴板、真实桌面、注册表或系统设置。',
            '未启动微信/企业微信或任何真实用户程序；只点击/回车选择匹配结果组中的插件动作或插件中心动作，所有子进程位于私有桌面独立 Job。'
        )
    }
    $json = ($report | ConvertTo-Json -Depth 20) + [Environment]::NewLine
    Write-WxUtf8 $script:ReportPath $json
    Write-WxUtf8 (Join-Path $script:Evidence 'p25wx-report.json') $json
}

# 串行复用隔离工作区完成安装、输入传递、禁用与重启，才能比较同一插件前后状态。
# 安装结果与选定离线快照核对，插件内容版本独立于试用 ZIP 文件名。
function Invoke-WxAcceptance {
    [void](New-Item -ItemType Directory -Path $script:WorkRoot, $script:Logs, $script:Evidence -Force)
    foreach ($name in @('runba.exe', 'runba-script-worker.exe', 'runba-plugin-host.exe')) {
        $src = Join-Path $script:AppDirSource $name
        if (-not (Test-Path -LiteralPath $src -PathType Leaf)) { throw "缺少应用二进制：$src" }
        [void](New-Item -ItemType Directory -Path $script:TrialApp -Force)
        Copy-Item -LiteralPath $src -Destination (Join-Path $script:TrialApp $name) -Force
    }
    if (-not (Test-Path -LiteralPath $script:MarketZipPath -PathType Leaf)) { throw "缺少离线测试市场 ZIP：$($script:MarketZipPath)" }
    $marketExtract = Join-Path $script:WorkRoot 'market-extract'
    Expand-Archive -LiteralPath $script:MarketZipPath -DestinationPath $marketExtract -Force
    $marketInner = Get-ChildItem -LiteralPath $marketExtract -Directory | Select-Object -First 1
    if ($null -eq $marketInner) { throw '测试市场 ZIP 缺少根目录' }
    [void](New-Item -ItemType Directory -Path $script:TrialMarket -Force)
    Copy-Item -Path (Join-Path $marketInner.FullName '*') -Destination $script:TrialMarket -Recurse -Force
    $marketInfo = Read-WxJson (Join-Path $script:TrialMarket 'test-market.json')
    if ([bool]$marketInfo.testOnly -ne $true -or [bool]$marketInfo.official -ne $false) { throw '测试市场快照不是仅测试、非正式来源' }
    $qrPackages = @($marketInfo.artifacts | Where-Object { $_.id -eq 'runba.qrcode' })
    if ($qrPackages.Count -ne 1 -or -not $qrPackages[0].version) { throw '测试市场缺少唯一二维码插件版本' }
    $qrVersion = [string]$qrPackages[0].version

    $script:ChildEnv = New-WxChildEnvironment
    $script:DesktopBefore = [RunbaP25.Native]::GetCurrentDesktopName()
    $script:DesktopName = 'RunbaP25wx-' + $PID + '-' + [Guid]::NewGuid().ToString('N').Substring(0, 8)
    $script:Desktop = [RunbaP25.Native]::CreatePrivateDesktop($script:DesktopName)
    $script:RunbaExe = Join-Path $script:TrialApp 'runba.exe'

    # 1. 首次启动：真实 wx 搜索、窗口实际居中、搜索结果/匹配结果两组、无预装插件。
    $hostInfo = Start-WxHost 'first-launch'
    $homeGeometry = Get-WxWindowGeometry $hostInfo.Window
    $script:Geometry['home'] = $homeGeometry
    $homeShot = Save-WxScreenshot $hostInfo.Window '01-home-centered.png'
    $homeFrame = Measure-WxFrame $homeShot 'home' 'home1'
    Add-WxCheck 'window_actually_centered_in_monitor_work_area' (Test-WxCentered $homeGeometry) "rect=$($homeGeometry.rect -join ',') work=$($homeGeometry.workArea -join ',') center=$($homeGeometry.center -join ',') workCenter=$($homeGeometry.workCenter -join ',') delta=$($homeGeometry.delta -join ',') dpi=$($homeGeometry.dpi) scale=$($homeGeometry.scale)"
    Add-WxCheck 'first_home_screenshot_nonblank' ($homeShot.contentRatio -gt 0.5 -and $homeShot.logicalHeight -ge 198 -and $homeShot.logicalHeight -le 202 -and $homeFrame.cells.home -eq 8) "file=$($homeShot.file) sha256=$($homeShot.sha256) logicalH=$([Math]::Round($homeShot.logicalHeight,1)) iconsAndLabels=$($homeFrame.cells.home) selected=$($homeFrame.selected)"

    $wxWindow = Set-WxQuery $hostInfo.Window 'wx'
    $wxNoPluginShot = Save-WxScreenshot $wxWindow '02-wx-no-plugin.png'
    $wxNoPluginFrame = Measure-WxFrame $wxNoPluginShot 'grid' 'result1'
    $wxNoPluginGeometry = Get-WxWindowGeometry $wxWindow
    $script:Geometry['wxNoPlugin'] = $wxNoPluginGeometry
    $wxTitles = @($hostInfo.Snapshot.payload.entries | Where-Object { [string]$_.title -match '微信' } | ForEach-Object { [string]$_.title } | Select-Object -Unique)
    Add-WxCheck 'real_wx_search_shows_search_results_and_matches_groups' (
        $wxNoPluginShot.logicalHeight -ge 300 -and $wxNoPluginShot.logicalHeight -lt 400 -and
        $wxNoPluginShot.contentRatio -gt 0.5 -and $wxTitles.Count -ge 2 -and
        $wxNoPluginFrame.cells.result -ge 2 -and $wxNoPluginFrame.cells.action -eq 1 -and (Get-WxPluginCount) -eq 0
    ) "logicalH=$([Math]::Round($wxNoPluginShot.logicalHeight,1)) entries=$($hostInfo.SnapshotEntries) realWxTitles=$($wxTitles -join ',') resultCells=$($wxNoPluginFrame.cells.result) actionCells=$($wxNoPluginFrame.cells.action) selected=$($wxNoPluginFrame.selected) plugins=0 screenshot=$($wxNoPluginShot.sha256.Substring(0,12))"
    Add-WxCheck 'no_plugin_wx_has_plugin_center_search_action' (
        $wxNoPluginFrame.cells.action -eq 1 -and $wxNoPluginShot.contentRatio -gt 0.5
    ) "wx 下匹配组恰有一格图标和文字，点击后由插件中心窗口验证其动作"
    Add-WxCheck 'wx_search_keeps_top_anchor_and_horizontal_center' (
        $wxNoPluginGeometry.rect[0] -eq $homeGeometry.rect[0] -and
        $wxNoPluginGeometry.rect[1] -eq $homeGeometry.rect[1] -and
        [Math]::Abs([double]$wxNoPluginGeometry.delta[0]) -le 2.0
    ) "homeRect=$($homeGeometry.rect -join ',') wxRect=$($wxNoPluginGeometry.rect -join ',') horizontalDelta=$($wxNoPluginGeometry.delta[0])"
    Assert-NoWechatProcess $hostInfo.Process 'after_wx_search'

    # 2. 无插件时点击“插件中心搜一搜”：真实鼠标点击匹配结果组第一格（x=67.5,y=252 逻辑）。
    Invoke-WindowClick -Window $wxWindow -LogicalX 67.5 -LogicalY 252.0
    $center = Wait-WxPluginCenter $hostInfo.Pid 12
    Add-WxCheck 'plugin_center_search_click_opens_plugin_center_with_wx' ($null -ne $center) "centerOpened=$($null -ne $center) click=67.5,252" -Fatal
    $centerShot = Save-WxScreenshot $center '03-plugin-center-search-wx.png'
    $centerLogicalW = [double]$center.ClientWidth / [double]$center.Scale
    $centerLogicalH = [double]$center.ClientHeight / [double]$center.Scale
    # 插件中心有查询时首次 Esc 只清空输入；空查询则会返回，借此验证查询确实带入。
    Send-WindowKey -Window $center -VirtualKey 0x1B -WaitMs 350
    $centerAfterClear = Get-WxWindow $hostInfo.Pid 'Runba 插件中心' 3
    if ($null -eq $centerAfterClear) { throw '插件中心首次 Esc 即关闭，未承接 wx 查询' }
    $centerClearShot = Save-WxScreenshot $centerAfterClear '03b-plugin-center-query-cleared.png'
    Add-WxCheck 'plugin_center_search_screenshot_prefills_wx' (
        $centerShot.contentRatio -gt 0.5 -and
        [Math]::Abs($centerLogicalW - 1120.0) -le 2.0 -and
        [Math]::Abs($centerLogicalH - 760.0) -le 2.0 -and $centerShot.sha256 -ne $centerClearShot.sha256
    ) "logical=$([Math]::Round($centerLogicalW,1))x$([Math]::Round($centerLogicalH,1)) firstEscClearedWithoutClosing=true before=$($centerShot.sha256.Substring(0,12)) after=$($centerClearShot.sha256.Substring(0,12))"
    $center = $centerAfterClear

    # 3. 插件中心清空 wx 查询，选中测试市场二维码工具并真实安装启用。
    Clear-WxPluginCenterSearch $center
    $discoverShot = Save-WxScreenshot $center '04-plugin-center-discover-six.png'
    Invoke-WindowClick -Window $center -LogicalX 364.0 -LogicalY 497.0
    Start-Sleep -Milliseconds 350
    $detailShot = Save-WxScreenshot $center '05-plugin-center-qrcode-detail.png'
    Invoke-WindowClick -Window $center -LogicalX 611.0 -LogicalY 227.0
    $downloadReady = Wait-WxMarketDownloadReady 12
    if ($downloadReady) {
        Start-Sleep -Milliseconds 300
        [void](Save-WxScreenshot $center '06-plugin-center-qrcode-confirm.png')
        Invoke-WindowClick -Window $center -LogicalX 821.0 -LogicalY 624.0
    }
    $qrRecord = $null
    $deadline = (Get-MonotonicSeconds) + 12
    while ((Get-MonotonicSeconds) -lt $deadline) {
        $qrRecord = Get-WxQrRecord
        if ($null -ne $qrRecord -and [string]$qrRecord.state -eq 'active' -and [string]$qrRecord.version -eq $qrVersion) { break }
        Start-Sleep -Milliseconds 400
    }
    $installedShot = Save-WxScreenshot $center '07-plugin-center-qrcode-installed.png'
    Save-WxRegistrySnapshot 'qrcode-active'
    $qrSourceKind = if ($null -ne $qrRecord -and $null -ne $qrRecord.source) { [string]$qrRecord.source.kind } else { '' }
    Add-WxCheck 'qrcode_plugin_really_installed_and_enabled_from_test_market' (
        $downloadReady -and $null -ne $qrRecord -and [string]$qrRecord.state -eq 'active' -and
        [string]$qrRecord.version -eq $qrVersion -and $qrSourceKind -eq 'market-test' -and
        (Get-WxPluginCount) -eq 1 -and $installedShot.contentRatio -gt 0.5
    ) "downloadReady=$downloadReady state=$(if($qrRecord){[string]$qrRecord.state}else{'missing'}) version=$(if($qrRecord){[string]$qrRecord.version}else{''}) source=$qrSourceKind plugins=$(Get-WxPluginCount) screenshot=$($installedShot.sha256.Substring(0,12))" -Fatal

    # 关闭插件中心回到启动器。
    $launcher = Close-WxPluginCenter $center $hostInfo.Pid
    $center = $null

    # 4. 已启用二维码后 wx 搜索：两组仍在，匹配组含生成二维码与插件中心搜一搜；方向键与点击验证。
    $launcher = Set-WxQuery $launcher 'wx'
    $wxActiveShot = Save-WxScreenshot $launcher '08-wx-qrcode-active.png'
    $wxActiveFrame = Measure-WxFrame $wxActiveShot 'grid' 'result1'
    Add-WxCheck 'wx_with_qrcode_shows_qrcode_and_center_match_actions' (
        $wxActiveShot.logicalHeight -ge 300 -and $wxActiveShot.logicalHeight -lt 400 -and
        $wxActiveShot.contentRatio -gt 0.5 -and $wxActiveFrame.cells.action -eq 2
    ) "logicalH=$([Math]::Round($wxActiveShot.logicalHeight,1)) resultCells=$($wxActiveFrame.cells.result) actionCells=$($wxActiveFrame.cells.action) screenshot=$($wxActiveShot.sha256.Substring(0,12))"
    Send-WindowKey -Window $launcher -VirtualKey 0x28 -WaitMs 300
    $downShot = Save-WxScreenshot $launcher '09-wx-down-selects-qrcode.png'
    $downFrame = Measure-WxFrame $downShot 'grid' 'action1'
    Send-WindowKey -Window $launcher -VirtualKey 0x27 -WaitMs 300
    $rightShot = Save-WxScreenshot $launcher '10-wx-right-selects-center-search.png'
    $rightFrame = Measure-WxFrame $rightShot 'grid' 'action2'
    Send-WindowKey -Window $launcher -VirtualKey 0x25 -WaitMs 300
    $leftShot = Save-WxScreenshot $launcher '11-wx-left-back-qrcode.png'
    $leftFrame = Measure-WxFrame $leftShot 'grid' 'action1'
    Add-WxCheck 'arrow_keys_move_selection_across_results_and_match_groups' (
        $downFrame.selected -eq 'action1' -and $rightFrame.selected -eq 'action2' -and $leftFrame.selected -eq 'action1'
    ) "initial=$($wxActiveFrame.selected) down=$($downFrame.selected) right=$($rightFrame.selected) left=$($leftFrame.selected)"
    Assert-NoWechatProcess $hostInfo.Process 'after_wx_arrow_keys'

    # 点击匹配结果组第一格“生成二维码”，打开嵌入式面板并验证带入 query=wx。
    $panelWindow = Get-WxWindow $hostInfo.Pid 'Runba' 4
    Invoke-WindowClick -Window $panelWindow -LogicalX 67.5 -LogicalY 252.0
    $panel = $null
    $deadline = (Get-MonotonicSeconds) + 12
    while ((Get-MonotonicSeconds) -lt $deadline) {
        $candidate = Get-WxWindow $hostInfo.Pid 'Runba' 2
        if ($null -ne $candidate) {
            $logicalH = [double]$candidate.ClientHeight / [double]$candidate.Scale
            if ($logicalH -ge 560.0 -and $logicalH -le 640.0) { $panel = $candidate; break }
        }
        Start-Sleep -Milliseconds 200
    }
    if ($null -eq $panel) { throw '点击生成二维码后未观察到嵌入式插件面板高度（560..640）' }
    Start-Sleep -Milliseconds 500
    $panelShot = Save-WxScreenshot $panel '12-wx-qrcode-panel-with-wx.png'
    $qrPayload = Read-WxQrPayload $panelShot
    # 精简面板有大块背景，固定 50% 非背景比例不再适用；真实二维码解码和尺寸共同证明内容存在。
    Add-WxCheck 'qrcode_action_clickable_opens_panel_and_carries_wx_content' (
        $null -ne $panel -and $panelShot.logicalHeight -ge 560 -and $panelShot.logicalHeight -le 640 -and
        $panelShot.uniqueColors -ge 10 -and $qrPayload.decoded -ceq 'wx'
    ) "panelLogicalH=$([Math]::Round($panelShot.logicalHeight,1)) colors=$($panelShot.uniqueColors) contentRatio=$([Math]::Round($panelShot.contentRatio,3)) decoded=$($qrPayload.decoded) screenshot=$($panelShot.file)"
    Assert-NoWechatProcess $hostInfo.Process 'after_qrcode_panel'

    # 5. 关闭面板后重开窗口：隐藏/显示启动器，验证重新按 wx 实际高度居中。
    Send-WindowKey -Window $panel -VirtualKey 0x1B -WaitMs 300
    $afterClose = $null
    $deadline = (Get-MonotonicSeconds) + 10
    while ((Get-MonotonicSeconds) -lt $deadline) {
        $candidate = Get-WxWindow $hostInfo.Pid 'Runba' 2
        if ($null -ne $candidate) {
            $logicalH = [double]$candidate.ClientHeight / [double]$candidate.Scale
            if ($logicalH -lt 400.0) { $afterClose = $candidate; break }
        }
        Start-Sleep -Milliseconds 180
    }
    Add-WxCheck 'plugin_panel_escape_returns_to_wx_results' ($null -ne $afterClose) "afterClose=$($null -ne $afterClose)" -Fatal
    # 面板关闭后宿主才完成命令回执；此时检查命令历史及输入隐私，不能提前依赖落盘时序。
    $historyState = Wait-WxHistoryEvent 'plugin:runba.qrcode:generate' 12
    $appWxHistory = @()
    $pluginInputHistory = @()
    if ($null -ne $historyState) {
        $appWxHistory = @($historyState.history | Where-Object { ([string]$_.id).StartsWith('app:', [System.StringComparison]::Ordinal) -and (Get-HistoryQueryText $_) -eq 'wx' })
        $pluginInputHistory = @($historyState.history | Where-Object { ([string]$_.id).StartsWith('plugin:', [System.StringComparison]::Ordinal) -and (Get-HistoryQueryText $_).Contains('wx') })
    }
    Add-WxCheck 'qrcode_command_history_omits_input_and_no_wechat_launch' (
        $null -ne $historyState -and $pluginInputHistory.Count -eq 0 -and $appWxHistory.Count -eq 0
    ) "historyFound=$($null -ne $historyState) inputPersisted=$($pluginInputHistory.Count) appWxHistory=$($appWxHistory.Count)"
    [void](Invoke-WxChild $script:RunbaExe @('toggle', '--profile', $ProfileName) $script:TrialApp 12000)
    [void](Wait-WxStatus { param($s) $s.visible -eq $false } 10 '隐藏启动器')
    [void](Invoke-WxChild $script:RunbaExe @('toggle', '--profile', $ProfileName) $script:TrialApp 12000)
    $shownStatus = Wait-WxStatus { param($s) $s.visible -eq $true } 12 '重新显示启动器'
    $reopened = Get-WxWindow ([uint32]$shownStatus.pid) 'Runba' 8
    if ($null -eq $reopened) { throw '重开启动器后未找到主窗口' }
    Start-Sleep -Milliseconds 500
    $reopenedShot = Save-WxScreenshot $reopened '13-wx-reopened-window-centered.png'
    $reopenedGeometry = Get-WxWindowGeometry $reopened
    $script:Geometry['wxReopened'] = $reopenedGeometry
    Add-WxCheck 'hide_show_reopens_window_centered_with_actual_wx_size' (
        (Test-WxCentered $reopenedGeometry) -and
        $reopenedShot.logicalHeight -ge 300.0 -and $reopenedShot.logicalHeight -lt 400.0 -and
        $reopenedShot.contentRatio -gt 0.5
    ) "rect=$($reopenedGeometry.rect -join ',') work=$($reopenedGeometry.workArea -join ',') delta=$($reopenedGeometry.delta -join ',') logicalH=$([Math]::Round($reopenedShot.logicalHeight,1)) screenshot=$($reopenedShot.sha256.Substring(0,12))"
    # 再次唤起应全选旧查询；不点击或清空，直接键入 wx 后与首次 wx 输入区逐像素对照。
    Send-WindowText -Window $reopened -Text 'wx' -WaitMs 850
    $reopened = Get-WxWindow ([uint32]$shownStatus.pid) 'Runba' 6
    $replacementShot = Save-WxScreenshot $reopened '13b-wx-reopen-replaced-query.png'
    $replacementFrame = Measure-WxFrame $replacementShot 'input' '' $wxNoPluginShot.file
    Add-WxCheck 'reopen_selects_old_query_and_typing_replaces_it' ($replacementFrame.inputChangedRatio -le 0.025) "old=wx replacement=wx inputChangedRatio=$($replacementFrame.inputChangedRatio)"
    $launcher = $reopened

    # 6. 从品牌菜单打开插件中心 -> 已安装 -> 禁用二维码工具（真实 UI 操作）。
    $launcherW = [double]$launcher.ClientWidth / [double]$launcher.Scale
    Invoke-WindowClick -Window $launcher -LogicalX ($launcherW - 35.0) -LogicalY 35.0
    Start-Sleep -Milliseconds 250
    Send-WindowKey -Window $launcher -VirtualKey 0x0D -WaitMs 220
    $center = Wait-WxPluginCenter $hostInfo.Pid 12
    if ($null -eq $center) { throw '品牌菜单未打开插件中心' }
    Start-Sleep -Milliseconds 500
    Invoke-WindowClick -Window $center -LogicalX 98.0 -LogicalY 121.5
    Start-Sleep -Milliseconds 450
    Invoke-WindowClick -Window $center -LogicalX 364.0 -LogicalY 197.0
    Start-Sleep -Milliseconds 350
    Invoke-WindowClick -Window $center -LogicalX 1032.5 -LogicalY 227.0
    $deadline = (Get-MonotonicSeconds) + 10
    $disabledRecord = $null
    while ((Get-MonotonicSeconds) -lt $deadline) {
        $disabledRecord = Get-WxQrRecord
        if ($null -ne $disabledRecord -and [string]$disabledRecord.state -eq 'disabled') { break }
        Start-Sleep -Milliseconds 400
    }
    Start-Sleep -Milliseconds 300
    $disabledShot = Save-WxScreenshot $center '14-plugin-center-qrcode-disabled.png'
    Save-WxRegistrySnapshot 'qrcode-disabled'
    Add-WxCheck 'qrcode_disabled_via_plugin_center' (
        $null -ne $disabledRecord -and [string]$disabledRecord.state -eq 'disabled' -and
        (Get-WxPluginCount) -eq 1 -and $disabledShot.contentRatio -gt 0.5
    ) "state=$(if($disabledRecord){[string]$disabledRecord.state}else{'missing'}) plugins=$(Get-WxPluginCount) screenshot=$($disabledShot.sha256.Substring(0,12))" -Fatal
    $launcher = Close-WxPluginCenter $center $hostInfo.Pid
    $center = $null

    # 7. 禁用后 wx 匹配组不再有生成二维码：截图、方向键下移并回车打开插件中心搜一搜。
    $launcher = Set-WxQuery $launcher 'wx'
    $afterDisableShot = Save-WxScreenshot $launcher '15-wx-after-disable.png'
    $afterDisableFrame = Measure-WxFrame $afterDisableShot 'grid' 'result1'
    Add-WxCheck 'wx_after_disable_removes_qrcode_action' (
        $afterDisableShot.logicalHeight -ge 300 -and $afterDisableShot.logicalHeight -lt 400 -and
        $afterDisableShot.contentRatio -gt 0.5 -and $afterDisableFrame.cells.action -eq 1 -and
        $afterDisableShot.sha256 -ne $wxActiveShot.sha256
    ) "logicalH=$([Math]::Round($afterDisableShot.logicalHeight,1)) actionCells=$($afterDisableFrame.cells.action) screenshot=$($afterDisableShot.sha256.Substring(0,12))"
    Send-WindowKey -Window $launcher -VirtualKey 0x28 -WaitMs 300
    $afterDisableDown = Save-WxScreenshot $launcher '16-wx-after-disable-down.png'
    $afterDisableDownFrame = Measure-WxFrame $afterDisableDown 'grid' 'action1'
    Add-WxCheck 'wx_after_disable_arrow_down_selects_center_search' ($afterDisableDownFrame.cells.action -eq 1) "selected=$($afterDisableDownFrame.selected) actions=$($afterDisableDownFrame.cells.action)"
    Send-WindowKey -Window $launcher -VirtualKey 0x0D -WaitMs 400
    $centerAfterDisable = Wait-WxPluginCenter $hostInfo.Pid 12
    Add-WxCheck 'wx_after_disable_keyboard_enter_opens_plugin_center_not_qrcode' ($null -ne $centerAfterDisable) "centerOpened=$($null -ne $centerAfterDisable)" -Fatal
    $centerAfterDisableShot = Save-WxScreenshot $centerAfterDisable '17-plugin-center-search-after-disable.png'
    Add-WxCheck 'plugin_center_after_disable_search_screenshot_nonblank' ($centerAfterDisableShot.contentRatio -gt 0.5) "screenshot=$($centerAfterDisableShot.sha256.Substring(0,12))"
    $launcher = Close-WxPluginCenter $centerAfterDisable $hostInfo.Pid
    Assert-NoWechatProcess $hostInfo.Process 'after_disable_search'

    # 8. 进程重启（同 workspace）后二维码仍禁用，wx 搜索/方向键/插件中心搜一搜仍可用且窗口居中。
    $firstStop = Stop-WxHost 'first'
    $stopOk = ($firstStop.QuitExit -eq 0 -and $firstStop.Exited -and $firstStop.ExitCode -eq 0 -and
        $firstStop.HandlesClosed -and $firstStop.StatusAfterExit -ne 0 -and @($firstStop.JobPids).Count -eq 0)
    Add-WxCheck 'first_process_quit_orderly_and_job_clean' $stopOk "quitExit=$($firstStop.QuitExit) hostExit=$($firstStop.ExitCode) jobPids=$(@($firstStop.JobPids) -join ',') statusAfter=$($firstStop.StatusAfterExit)" -Fatal
    $restartHost = Start-WxHost 'restart'
    $restartGeometry = Get-WxWindowGeometry $restartHost.Window
    $script:Geometry['homeAfterRestart'] = $restartGeometry
    $restartHomeShot = Save-WxScreenshot $restartHost.Window '18-home-centered-after-restart.png'
    Add-WxCheck 'restart_window_centered_in_work_area' ((Test-WxCentered $restartGeometry) -and $restartHomeShot.contentRatio -gt 0.5) "rect=$($restartGeometry.rect -join ',') work=$($restartGeometry.workArea -join ',') delta=$($restartGeometry.delta -join ',') screenshot=$($restartHomeShot.sha256.Substring(0,12))"
    $restartQr = Get-WxQrRecord
    Add-WxCheck 'restart_keeps_qrcode_disabled' ($null -ne $restartQr -and [string]$restartQr.state -eq 'disabled' -and (Get-WxPluginCount) -eq 1) "state=$(if($restartQr){[string]$restartQr.state}else{'missing'}) plugins=$(Get-WxPluginCount)"
    $launcher = Set-WxQuery $restartHost.Window 'wx'
    $restartWxShot = Save-WxScreenshot $launcher '19-wx-after-restart.png'
    $restartWxFrame = Measure-WxFrame $restartWxShot 'grid' 'result1'
    Send-WindowKey -Window $launcher -VirtualKey 0x28 -WaitMs 300
    $restartDownShot = Save-WxScreenshot $launcher '20-wx-after-restart-down.png'
    $restartDownFrame = Measure-WxFrame $restartDownShot 'grid' 'action1'
    Add-WxCheck 'restart_wx_search_and_arrow_keys_survive' (
        $restartWxShot.logicalHeight -ge 300 -and $restartWxShot.logicalHeight -lt 400 -and
        $restartWxFrame.cells.action -eq 1 -and $restartDownFrame.cells.action -eq 1
    ) "logicalH=$([Math]::Round($restartWxShot.logicalHeight,1)) initial=$($restartWxFrame.selected) down=$($restartDownFrame.selected) actionCells=$($restartDownFrame.cells.action)"
    Send-WindowKey -Window $launcher -VirtualKey 0x0D -WaitMs 400
    $restartCenter = Wait-WxPluginCenter $restartHost.Pid 12
    Add-WxCheck 'restart_wx_enter_opens_plugin_center' ($null -ne $restartCenter) "centerOpened=$($null -ne $restartCenter)" -Fatal
    [void](Save-WxScreenshot $restartCenter '21-plugin-center-search-after-restart.png')
    $launcher = Close-WxPluginCenter $restartCenter $restartHost.Pid
    Assert-NoWechatProcess $restartHost.Process 'after_restart'
    $secondStop = Stop-WxHost 'restart'
    Add-WxCheck 'restart_process_quit_orderly_and_job_clean' (
        $secondStop.QuitExit -eq 0 -and $secondStop.Exited -and $secondStop.ExitCode -eq 0 -and
        $secondStop.HandlesClosed -and $secondStop.StatusAfterExit -ne 0 -and @($secondStop.JobPids).Count -eq 0
    ) "quitExit=$($secondStop.QuitExit) hostExit=$($secondStop.ExitCode) jobPids=$(@($secondStop.JobPids) -join ',') statusAfter=$($secondStop.StatusAfterExit)" -Fatal

    # 9. 隔离核对：所有数据位于临时 workspace，无生产目录/真实微信进程，私有桌面未切换。
    $finalRecord = Get-WxQrRecord
    $isolationOk = (-not (Test-Path -LiteralPath (Join-Path $script:Workspace 'runba-production'))) -and
        (-not (Test-Path -LiteralPath (Join-Path $script:TrialApp 'data'))) -and
        (-not (Test-Path -LiteralPath (Join-Path $script:ChildEnv.APPDATA 'Runba'))) -and
        (-not (Test-Path -LiteralPath (Join-Path $script:ChildEnv.LOCALAPPDATA 'Runba')))
    $badObserved = @($script:ObservedProcesses | Where-Object { $_ -match '(?i)^(weixin|wechat|wechatappex|wxwork|wework|wecom)$' })
    Add-WxCheck 'isolated_test_workspace_and_no_real_wechat_launch' (
        $isolationOk -and $null -ne $finalRecord -and [string]$finalRecord.state -eq 'disabled' -and
        (Get-WxPluginCount) -eq 1 -and $badObserved.Count -eq 0
    ) "workspace=$($script:Workspace) finalQr=$(if($finalRecord){[string]$finalRecord.state}else{'missing'}) plugins=$(Get-WxPluginCount) observedProcesses=$(@($script:ObservedProcesses) -join ',')"
    $script:RegistrySnapshots['final'] = [ordered]@{ qrcodeState = if ($finalRecord) { [string]$finalRecord.state } else { '' }; pluginCount = Get-WxPluginCount }
}

$failure = $null
try {
    Invoke-WxAcceptance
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
    $desktopOk = ($desktopClosed -and ($script:DesktopBefore -eq '' -or $desktopAfter -eq $script:DesktopBefore))
    $script:Checks.Add([ordered]@{ name = 'private_desktop_closed_and_current_desktop_unchanged'; pass = $desktopOk; detail = "closed=$desktopClosed before=$($script:DesktopBefore) after=$desktopAfter" })
    if (-not $desktopOk) {
        $script:ProductDefects.Add([ordered]@{ name = 'private_desktop_closed_and_current_desktop_unchanged'; detail = "closed=$desktopClosed before=$($script:DesktopBefore) after=$desktopAfter" })
    }
    $verified = ($null -eq $failure) -and ($script:ProductDefects.Count -eq 0)
    if ($script:ProductDefects.Count -eq 0 -and $null -ne $failure) {
        $script:ProductDefects.Add([ordered]@{ name = 'harness_error'; detail = $failure.Exception.Message })
    }
    try {
        Write-WxReport $verified $(if ($null -ne $failure) { $failure.Exception.Message } else { '' })
    } catch {
        Write-Host "FAIL 写入报告失败：$($_.Exception.Message)"
        $verified = $false
    }
    if (-not $KeepWork -and (Test-Path -LiteralPath $script:WorkRoot)) {
        for ($attempt = 0; $attempt -lt 5; $attempt++) {
            try {
                Remove-Item -LiteralPath $script:WorkRoot -Recurse -Force -ErrorAction Stop
                break
            } catch {
                Start-Sleep -Milliseconds 300
            }
        }
    }
    if ($verified) {
        Write-Host "P25wx 验收通过：$($script:Checks.Count) 项；报告 $($script:ReportPath)"
    } else {
        $defectNames = ((@($script:ProductDefects) | ForEach-Object { $_.name }) -join ',')
        Write-Host "P25wx 未通过：产品缺陷 $defectNames；报告 $($script:ReportPath)"
    }
}
if ($verified) { exit 0 } else { exit 1 }
