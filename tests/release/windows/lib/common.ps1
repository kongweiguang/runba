# @author kongweiguang
# P25 成品验收共享工具：报告、隔离路径、安全解包、状态读取、插件夹具与截图清单。
# 只读写本次运行目录与目标文件；不调用构建工具，不触碰 target/soak、真实桌面、
# 剪贴板、注册表、凭据或生产目录。

try { Add-Type -AssemblyName System.IO.Compression.FileSystem -ErrorAction Stop } catch { }
try { Add-Type -AssemblyName System.IO.Compression -ErrorAction Stop } catch { }

$script:RunbaP25Invariant = [System.Globalization.CultureInfo]::InvariantCulture
$script:RunbaP25Utf8NoBom = [System.Text.UTF8Encoding]::new($false)
$script:RunbaP25Checks = [System.Collections.Generic.List[object]]::new()
$script:RunbaP25Events = $null
$script:RunbaP25RuntimeBases = $null
$script:RunbaP25LastStatusProblem = ''
$script:RunbaP25StatusParseSamplePath = ''
# 套件文件名跟随宿主版本；逐包版本取签名目录，本次默认防止退回序号 1 和旧插件。
$script:RunbaP25MinimumMarketVersion = [version]'1.0.1'
$script:RunbaP25MinimumMarketSequence = 2
$script:RunbaP25OfficialIds = @(
    'runba.calculator',
    'runba.clipboard',
    'runba.code-helper',
    'runba.json-editor',
    'runba.password',
    'runba.qrcode'
)

# 返回无 BOM UTF-8 编码，保证 JSON/清单与平台无关且可被其他工具直接解析。
function Get-RunbaP25Utf8NoBom {
    return $script:RunbaP25Utf8NoBom
}

# 计算单调秒数，避免系统时钟调整影响超时判断和耗时证据。
function Get-MonotonicSeconds {
    return [double][System.Diagnostics.Stopwatch]::GetTimestamp() / [double][System.Diagnostics.Stopwatch]::Frequency
}

# 按 UTC ISO-8601 毫秒输出时间，报告可跨时区复核。
function Get-UtcNowText {
    return [DateTimeOffset]::UtcNow.ToString('yyyy-MM-ddTHH:mm:ss.fffZ', $script:RunbaP25Invariant)
}

# 写 UTF-8 无 BOM 文本；机器可读报告和事件不使用系统默认编码。
function Write-Utf8Text([string]$Path, [string]$Text) {
    $parent = Split-Path -Parent $Path
    if ($parent -and -not (Test-Path -LiteralPath $parent)) { New-Item -ItemType Directory -Force -Path $parent | Out-Null }
    [System.IO.File]::WriteAllText($Path, $Text, $script:RunbaP25Utf8NoBom)
}

# 固定缩进写 JSON，统一 UTF-8 无 BOM 与末尾换行。
function Write-JsonFile([string]$Path, [object]$Value) {
    $json = $Value | ConvertTo-Json -Depth 32
    Write-Utf8Text -Path $Path -Text ($json + [Environment]::NewLine)
}

# 计算文件 SHA-256 小写十六进制；固定副本与快照核对共用同一口径。
function Get-Sha256Hex([string]$Path) {
    return (Get-FileHash -LiteralPath $Path -Algorithm SHA256).Hash.ToLowerInvariant()
}

# 计算字节数组 SHA-256 小写十六进制，供内存校验和密钥 ID 解析复用。
function Get-BytesSha256Hex([byte[]]$Bytes) {
    $sha = [System.Security.Cryptography.SHA256]::Create()
    try {
        $hash = $sha.ComputeHash($Bytes)
        return ([BitConverter]::ToString($hash) -replace '-', '').ToLowerInvariant()
    } finally {
        $sha.Dispose()
    }
}

# 读取文本尾部并共享只读句柄，兼容宿主或安装器仍在写入的日志。
function Read-LogTail([string]$Path, [int]$MaxChars = 4000) {
    if (-not (Test-Path -LiteralPath $Path -PathType Leaf)) { return '' }
    try {
        $stream = [System.IO.FileStream]::new(
            $Path, [System.IO.FileMode]::Open, [System.IO.FileAccess]::Read,
            [System.IO.FileShare]::ReadWrite, 4096, [System.IO.FileOptions]::SequentialScan)
        try {
            $reader = [System.IO.StreamReader]::new($stream, [System.Text.Encoding]::UTF8, $true)
            $text = $reader.ReadToEnd()
            if ($text.Length -gt $MaxChars) { return $text.Substring($text.Length - $MaxChars) }
            return $text
        } finally {
            $stream.Dispose()
        }
    } catch {
        return "<无法读取日志：$($_.Exception.Message)>"
    }
}

# 追加事件到 NDJSON 并立即 flush，异常中断时仍保留此前步骤证据。
function Write-Event([string]$Kind, [hashtable]$Data = @{}) {
    if ($null -eq $script:RunbaP25Events) { return }
    $record = [ordered]@{ utc = Get-UtcNowText; kind = $Kind }
    foreach ($key in $Data.Keys) { $record[$key] = $Data[$key] }
    $script:RunbaP25Events.WriteLine(($record | ConvertTo-Json -Compress -Depth 24))
    $script:RunbaP25Events.Flush()
}

# 初始化 NDJSON 事件文件；不存在目录时创建。
function Initialize-RunbaP25EventLog([string]$Path) {
    $parent = Split-Path -Parent $Path
    if ($parent) { New-Item -ItemType Directory -Force -Path $parent | Out-Null }
    if ($null -ne $script:RunbaP25Events) { try { $script:RunbaP25Events.Dispose() } catch { } }
    $script:RunbaP25Events = [System.IO.StreamWriter]::new($Path, $false, $script:RunbaP25Utf8NoBom)
    $script:RunbaP25Events.AutoFlush = $true
}

# 关闭事件文件句柄；退出或自测收尾时调用。
function Close-RunbaP25EventLog {
    if ($null -ne $script:RunbaP25Events) {
        try { $script:RunbaP25Events.Dispose() } catch { }
        $script:RunbaP25Events = $null
    }
}

# 记录单项验收结论；状态仅允许 pass/fail/pending/skip，避免未知状态被误计通过。
function Add-Check([string]$Name, [string]$Status, [string]$Detail, [object]$Evidence = $null) {
    if ($Status -notin @('pass', 'fail', 'pending', 'skip')) {
        throw "未知检查状态：$Status"
    }
    $entry = [ordered]@{ name = $Name; status = $Status; pass = ($Status -eq 'pass'); detail = $Detail; evidence = $Evidence }
    $script:RunbaP25Checks.Add($entry)
    Write-Host ("P25 [{0}] {1}：{2}" -f $Status.ToUpperInvariant(), $Name, $Detail)
    Write-Event -Kind 'check' -Data @{ name = $Name; status = $Status; detail = $Detail }
}

# 统计检查结果供最终报告与退出码使用；pending 与 fail 分开，不把缺口伪装成通过。
function Get-CheckSummary {
    $items = @($script:RunbaP25Checks)
    $failed = @($items | Where-Object { $_.status -eq 'fail' })
    $pending = @($items | Where-Object { $_.status -eq 'pending' })
    $skipped = @($items | Where-Object { $_.status -eq 'skip' })
    $passed = @($items | Where-Object { $_.status -eq 'pass' })
    $verdict = if ($failed.Count -gt 0) { 'fail' } elseif ($pending.Count -gt 0) { 'pass_with_pending' } elseif ($items.Count -gt 0) { 'pass' } else { 'fail' }
    return [ordered]@{
        total = $items.Count
        passed = $passed.Count
        failed = $failed.Count
        pending = $pending.Count
        skipped = $skipped.Count
        verdict = $verdict
        failedChecks = @($failed | ForEach-Object { $_.name })
        pendingChecks = @($pending | ForEach-Object { $_.name })
    }
}

# Rust、Node 和 Python 的管道输出按 UTF-8 读取；否则中文状态可能受父进程代码页影响。
# 双流异步收集，超时只终止本次创建的子进程树。
function Invoke-ExternalCapture {
    param(
        [Parameter(Mandatory = $true)][string]$FilePath,
        [string[]]$Arguments = @(),
        [int]$TimeoutMs = 30000,
        [string]$WorkingDirectory = '',
        [hashtable]$EnvOverrides = $null
    )
    $psi = [System.Diagnostics.ProcessStartInfo]::new()
    $psi.FileName = $FilePath
    if ($WorkingDirectory -ne '') { $psi.WorkingDirectory = $WorkingDirectory }
    $psi.UseShellExecute = $false
    $psi.CreateNoWindow = $true
    $psi.RedirectStandardOutput = $true
    $psi.RedirectStandardError = $true
    $psi.StandardOutputEncoding = [System.Text.Encoding]::UTF8
    $psi.StandardErrorEncoding = [System.Text.Encoding]::UTF8
    foreach ($arg in $Arguments) { [void]$psi.ArgumentList.Add([string]$arg) }
    if ($null -ne $EnvOverrides) {
        foreach ($key in $EnvOverrides.Keys) {
            $value = $EnvOverrides[$key]
            if ($null -eq $value) { [void]$psi.Environment.Remove([string]$key) }
            else { $psi.Environment[[string]$key] = [string]$value }
        }
    }
    $started = Get-MonotonicSeconds
    $proc = [System.Diagnostics.Process]::new()
    $proc.StartInfo = $psi
    try {
        [void]$proc.Start()
        $stdoutTask = $proc.StandardOutput.ReadToEndAsync()
        $stderrTask = $proc.StandardError.ReadToEndAsync()
        $timedOut = -not $proc.WaitForExit($TimeoutMs)
        if ($timedOut) {
            try { $proc.Kill($true) } catch { }
            [void]$proc.WaitForExit(3000)
        }
        $stdout = ''
        $stderr = ''
        try { $stdout = $stdoutTask.GetAwaiter().GetResult() } catch { }
        try { $stderr = $stderrTask.GetAwaiter().GetResult() } catch { }
        $elapsedMs = ((Get-MonotonicSeconds) - $started) * 1000.0
        return [ordered]@{
            timedOut = $timedOut
            exitCode = if ($timedOut) { $null } else { $proc.ExitCode }
            stdout = $stdout
            stderr = $stderr
            elapsedMs = [Math]::Round($elapsedMs, 3)
        }
    } catch {
        $elapsedMs = ((Get-MonotonicSeconds) - $started) * 1000.0
        return [ordered]@{
            timedOut = $false
            exitCode = $null
            stdout = ''
            stderr = $_.Exception.Message
            elapsedMs = [Math]::Round($elapsedMs, 3)
        }
    } finally {
        $proc.Dispose()
    }
}

# 判断 Child 是否位于 Parent 内（含相等时由 AllowEqual 控制），忽略 Windows 大小写。
function Test-PathWithin {
    param([string]$Child, [string]$Parent, [switch]$AllowEqual)
    $c = [System.IO.Path]::GetFullPath($Child).TrimEnd('\', '/')
    $p = [System.IO.Path]::GetFullPath($Parent).TrimEnd('\', '/')
    if ($c.Equals($p, [System.StringComparison]::OrdinalIgnoreCase)) { return [bool]$AllowEqual }
    $prefix = $p + [System.IO.Path]::DirectorySeparatorChar
    return $c.StartsWith($prefix, [System.StringComparison]::OrdinalIgnoreCase)
}

# 校验输入目录/归档不落在生产数据、系统目录或 target/soak，避免误触真实状态。
function Assert-IsolatedInputPath {
    param([string]$Path, [string]$Label, [string]$RepoRoot)
    if ([string]::IsNullOrWhiteSpace($Path)) { throw "$Label 路径为空" }
    if (-not (Test-Path -LiteralPath $Path)) { throw "$Label 不存在：$Path" }
    $full = (Resolve-Path -LiteralPath $Path).Path
    $forbidden = @()
    if ($RepoRoot -ne '') { $forbidden += (Join-Path $RepoRoot 'target\soak') }
    if ($env:APPDATA) { $forbidden += (Join-Path $env:APPDATA 'Runba') }
    if ($env:LOCALAPPDATA) { $forbidden += (Join-Path $env:LOCALAPPDATA 'Runba') }
    if ($env:USERPROFILE) {
        $forbidden += (Join-Path $env:USERPROFILE 'AppData\Roaming\Runba')
        $forbidden += (Join-Path $env:USERPROFILE 'AppData\Local\Runba')
    }
    $forbidden += $env:ProgramFiles
    if (${env:ProgramFiles(x86)}) { $forbidden += ${env:ProgramFiles(x86)} }
    $forbidden += $env:SystemRoot
    foreach ($item in $forbidden) {
        if ([string]::IsNullOrWhiteSpace($item)) { continue }
        if (Test-PathWithin -Child $full -Parent $item -AllowEqual) {
            throw "$Label 指向受保护路径（$item）：$full；拒绝在真实生产/系统/长测目录操作"
        }
    }
    return $full
}

# 读取 JSON 并在短暂并发写窗口内重试；最终失败抛出带路径的错误。
function Read-JsonRetry {
    param([string]$Path, [int]$Attempts = 8, [int]$DelayMs = 60)
    $lastError = $null
    for ($i = 0; $i -lt $Attempts; $i++) {
        try {
            if (-not (Test-Path -LiteralPath $Path -PathType Leaf)) { throw "文件不存在：$Path" }
            $text = [System.IO.File]::ReadAllText($Path, [System.Text.Encoding]::UTF8)
            if ([string]::IsNullOrWhiteSpace($text)) { throw '内容为空' }
            return ($text | ConvertFrom-Json -Depth 40)
        } catch {
            $lastError = $_.Exception.Message
            Start-Sleep -Milliseconds $DelayMs
        }
    }
    throw "无法解析 JSON ${Path}：$lastError"
}

# 轮询条件直到成立或超时；收到控制台中断时中止流程以进入清理。
function Wait-Until {
    param(
        [Parameter(Mandatory = $true)][scriptblock]$Condition,
        [int]$TimeoutSeconds = 10,
        [string]$Label = '条件',
        [int]$PollMs = 100
    )
    $deadline = (Get-MonotonicSeconds) + $TimeoutSeconds
    while ($true) {
        if ([RunbaP25.Native]::InterruptRequested) {
            throw [System.OperationCanceledException]::new('收到控制台中断')
        }
        try {
            if (& $Condition) { return $true }
        } catch {
            # 中间状态（原子替换、进程尚未退出）允许继续轮询，超时后由调用方记录细节
        }
        if ((Get-MonotonicSeconds) -ge $deadline) { return $false }
        Start-Sleep -Milliseconds $PollMs
    }
}

# 创建本次运行的隔离环境目录，所有宿主环境变量重定向到这些目录。
function New-IsolatedSandbox {
    param([string]$RunRoot)
    $sandbox = [ordered]@{
        Root = Join-Path $RunRoot 'sandbox'
        Roaming = Join-Path $RunRoot 'sandbox\roaming'
        Local = Join-Path $RunRoot 'sandbox\local'
        Profile = Join-Path $RunRoot 'sandbox\profile'
        Temp = Join-Path $RunRoot 'sandbox\temp'
    }
    foreach ($path in @($sandbox.Root, $sandbox.Roaming, $sandbox.Local, $sandbox.Profile, $sandbox.Temp)) {
        New-Item -ItemType Directory -Force -Path $path | Out-Null
    }
    # Windows 原生文件选择器会尝试打开当前 USERPROFILE 下的 Desktop/Documents 等已知目录；
    # 沙箱中只建空 profile 会让外壳弹出“位置不可用”模态框阻塞真实对话框。
    foreach ($name in @('Desktop', 'Documents', 'Downloads', 'Pictures')) {
        New-Item -ItemType Directory -Force -Path (Join-Path $sandbox.Profile $name) | Out-Null
    }
    return $sandbox
}

# 构造宿主/安装器使用的环境覆盖：隔离 APPDATA/LOCALAPPDATA/TEMP 并清空市场/更新运行时变量。
function Get-IsolatedEnvironmentOverrides {
    param(
        [object]$Sandbox,
        [string]$WorkerExe = '',
        [string]$IsolatedRoot = '',
        [string]$RendererMode = 'swapchain'
    )
    $env = @{
        APPDATA = $Sandbox.Roaming
        LOCALAPPDATA = $Sandbox.Local
        USERPROFILE = $Sandbox.Profile
        TEMP = $Sandbox.Temp
        TMP = $Sandbox.Temp
        RUNBA_MARKET_URL = $null
        RUNBA_MARKET_PUBLIC_KEY = $null
        RUNBA_MARKET_PUBLIC_KEY_SHA256 = $null
        RUNBA_MARKET_DIR = $null
        RUNBA_UPDATE_URL = $null
        RUNBA_UPDATE_PUBLIC_KEY = $null
        RUNBA_UPDATE_PUBLIC_KEY_SHA256 = $null
        RUNBA_UPDATE_PRIVATE_KEY_PATH = $null
        RUNBA_UPDATE_SEQUENCE = $null
        RUNBA_FORMAL_RELEASE_AUTHORIZATION = $null
        RUNBA_WINDOWS_SIGN_SUBJECT = $null
        RUNBA_WINDOWS_SIGN_THUMBPRINT = $null
        RUNBA_WINDOWS_SIGN_MACHINE_STORE = $null
        RUNBA_WINDOWS_SIGN_TOOL = $null
    }
    if ($WorkerExe -ne '') { $env['RUNBA_SCRIPT_WORKER'] = $WorkerExe }
    if ($IsolatedRoot -ne '') { $env['RUNBA_ISOLATED_ROOT'] = $IsolatedRoot }
    if ($RendererMode -eq 'swapchain') { $env['GPUI_DISABLE_DIRECT_COMPOSITION'] = '1' }
    else { $env['GPUI_DISABLE_DIRECT_COMPOSITION'] = $null }
    return $env
}

# 在临时进程环境中执行动作并恢复原值，避免修改用户长期环境或并行进程环境。
function Invoke-WithProcessEnvironment {
    param([hashtable]$Overrides, [scriptblock]$Action)
    $old = @{}
    foreach ($key in $Overrides.Keys) {
        $old[$key] = [Environment]::GetEnvironmentVariable([string]$key, 'Process')
    }
    try {
        foreach ($key in $Overrides.Keys) {
            $value = $Overrides[$key]
            if ($null -eq $value) { [Environment]::SetEnvironmentVariable([string]$key, $null, 'Process') }
            else { [Environment]::SetEnvironmentVariable([string]$key, [string]$value, 'Process') }
        }
        return (& $Action)
    } finally {
        foreach ($key in $Overrides.Keys) {
            [Environment]::SetEnvironmentVariable([string]$key, $old[$key], 'Process')
        }
    }
}

# 执行 runba CLI 短命令并隔离环境；返回退出码、stdout/stderr 与耗时。
function Invoke-RunbaCli {
    param(
        [string]$Exe,
        [string[]]$Arguments,
        [hashtable]$EnvOverrides,
        [int]$TimeoutMs = 10000,
        [string]$WorkingDirectory = ''
    )
    if ($WorkingDirectory -eq '') { $WorkingDirectory = Split-Path -Parent $Exe }
    return Invoke-ExternalCapture -FilePath $Exe -Arguments $Arguments -TimeoutMs $TimeoutMs -WorkingDirectory $WorkingDirectory -EnvOverrides $EnvOverrides
}

# 解析完整 UTF-8 状态；异常时只在本次隔离证据内保留一次原始输出以区分管道与产品错误。
function Get-RunbaStatus {
    param([object]$HostInfo, [hashtable]$CliEnv, [int]$TimeoutMs = 8000)
    $res = Invoke-RunbaCli -Exe $HostInfo.Exe -Arguments @('status', '--profile', $HostInfo.Profile) -EnvOverrides $CliEnv -TimeoutMs $TimeoutMs -WorkingDirectory $HostInfo.WorkingDirectory
    $parsed = $null
    $parseError = ''
    if (-not $res.timedOut -and $res.exitCode -eq 0 -and -not [string]::IsNullOrWhiteSpace($res.stdout)) {
        try { $parsed = $res.stdout | ConvertFrom-Json -Depth 24 } catch {
            $parseError = $_.Exception.Message
            if ($script:RunbaP25StatusParseSamplePath -eq '' -and $script:EvidenceDir -ne '') {
                $script:RunbaP25StatusParseSamplePath = Join-Path $script:EvidenceDir 'logs\status-invalid.stdout.txt'
                Write-Utf8Text -Path $script:RunbaP25StatusParseSamplePath -Text $res.stdout
                Write-Event -Kind 'status-json-parse-error' -Data @{ sample = $script:RunbaP25StatusParseSamplePath; chars = $res.stdout.Length; message = $parseError }
            }
        }
    }
    return [pscustomobject]@{ result = $res; status = $parsed; parseError = $parseError }
}

# 轮询 status 直到宿主 PID/profile 匹配且谓词成立；超时返回 $null 并保留最后原因。
function Wait-ProductStatus {
    param(
        [object]$HostInfo,
        [scriptblock]$Predicate,
        [int]$TimeoutSeconds = 30,
        [hashtable]$CliEnv
    )
    $deadline = (Get-MonotonicSeconds) + $TimeoutSeconds
    $script:RunbaP25LastStatusProblem = ''
    while ((Get-MonotonicSeconds) -lt $deadline) {
        if ([RunbaP25.Native]::InterruptRequested) { throw [System.OperationCanceledException]::new('收到控制台中断') }
        if (-not $HostInfo.Process.HostAlive()) {
            $exit = $HostInfo.Process.WaitForExit(0)
            $script:RunbaP25LastStatusProblem = "宿主已退出，exitCode=$($exit.ExitCode)；stderr=$(Read-LogTail $HostInfo.StderrPath 1000)"
            return $null
        }
        $probe = Get-RunbaStatus -HostInfo $HostInfo -CliEnv $CliEnv
        if ($null -ne $probe.status) {
            $s = $probe.status
            if (($s.running -eq $true) -and ([uint32]$s.pid -eq [uint32]$HostInfo.Process.HostPid) -and ([string]$s.profile -eq $HostInfo.Profile)) {
                if (& $Predicate $s) { return $s }
                $script:RunbaP25LastStatusProblem = "status 条件未满足：visible=$($s.visible) shortcut=$($s.shortcut.state)/$($s.shortcut.active)"
            } else {
                $script:RunbaP25LastStatusProblem = "status 字段不匹配：running=$($s.running) pid=$($s.pid) profile=$($s.profile)"
            }
        } elseif ($probe.result.timedOut) {
            $script:RunbaP25LastStatusProblem = 'status 命令超时'
        } elseif ($probe.parseError -ne '') {
            $script:RunbaP25LastStatusProblem = "status JSON 解析失败：$($probe.parseError)"
        } else {
            $script:RunbaP25LastStatusProblem = "status 退出码 $($probe.result.exitCode)：$($probe.result.stderr.Trim())"
        }
        Start-Sleep -Milliseconds 200
    }
    if ([string]::IsNullOrEmpty($script:RunbaP25LastStatusProblem)) { $script:RunbaP25LastStatusProblem = '等待超时' }
    return $null
}

# 在私有桌面启动真实成品宿主（Test 环境、唯一 profile、隔离根与测试市场）。
function Start-ProductHost {
    param(
        [object]$Desktop,
        [string]$Exe,
        [string]$WorkerExe,
        [string]$IsolatedRoot,
        [string]$MarketDir,
        [string]$Profile,
        [string]$Shortcut,
        [object]$Sandbox,
        [string]$RunRoot,
        [string]$Label,
        [string]$RendererMode = 'swapchain'
    )
    $logDir = Join-Path $RunRoot 'evidence\logs'
    New-Item -ItemType Directory -Force -Path $logDir | Out-Null
    $stdoutPath = Join-Path $logDir "$Label.stdout.log"
    $stderrPath = Join-Path $logDir "$Label.stderr.log"
    $argsList = @('start', '--hidden', '--profile', $Profile, '--shortcut', $Shortcut, '--isolated-root', $IsolatedRoot)
    if ($MarketDir -ne '') { $argsList += @('--test-market', $MarketDir) }
    $envOverrides = Get-IsolatedEnvironmentOverrides -Sandbox $Sandbox -WorkerExe $WorkerExe -IsolatedRoot $IsolatedRoot -RendererMode $RendererMode
    $proc = Invoke-WithProcessEnvironment -Overrides $envOverrides -Action {
        [RunbaP25.Native]::LaunchOnDesktop($Desktop.Name, $Exe, [string[]]$argsList, (Split-Path -Parent $Exe), $stdoutPath, $stderrPath)
    }
    $info = [pscustomobject]@{
        Label = $Label
        Exe = $Exe
        WorkerExe = $WorkerExe
        WorkingDirectory = (Split-Path -Parent $Exe)
        Profile = $Profile
        Shortcut = $Shortcut
        IsolatedRoot = $IsolatedRoot
        MarketDir = $MarketDir
        Process = $proc
        Pid = [uint32]$proc.HostPid
        StdoutPath = $stdoutPath
        StderrPath = $stderrPath
        Closed = $false
        CloseKind = ''
    }
    Write-Event -Kind 'host-launched' -Data @{ label = $Label; pid = $info.Pid; profile = $Profile; exe = $Exe; isolatedRoot = $IsolatedRoot; market = $MarketDir; args = $argsList }
    return $info
}

# 优雅停止本次宿主：先 CLI quit，再等待进程退出并核对 Job/句柄/清理标记。
function Stop-ProductHostGraceful {
    param([object]$HostInfo, [hashtable]$CliEnv, [int]$TimeoutSeconds = 20)
    $result = [ordered]@{
        label = $HostInfo.Label
        profile = $HostInfo.Profile
        quitTimedOut = $false
        quitExitCode = $null
        quitStdout = ''
        quitStderr = ''
        hostExited = $false
        hostExitCode = $null
        jobPidsAfterQuit = @()
        stdoutTail = ''
        stderrTail = ''
        cleanMarker = $false
        fallbackTerminateUsed = $false
        processHandleClosed = $false
        jobHandleClosed = $false
        handlesAllClosed = $false
    }
    $quit = Invoke-RunbaCli -Exe $HostInfo.Exe -Arguments @('quit', '--profile', $HostInfo.Profile) -EnvOverrides $CliEnv -TimeoutMs ($TimeoutSeconds * 1000) -WorkingDirectory $HostInfo.WorkingDirectory
    $result.quitTimedOut = $quit.timedOut
    $result.quitExitCode = $quit.exitCode
    $result.quitStdout = $quit.stdout.Trim()
    $result.quitStderr = $quit.stderr.Trim()
    $wait = $HostInfo.Process.WaitForExit($TimeoutSeconds * 1000)
    $result.hostExited = $wait.Exited
    if ($wait.Exited) { $result.hostExitCode = $wait.ExitCode }
    if (-not $wait.Exited) {
        $result.fallbackTerminateUsed = $true
        [void]$HostInfo.Process.TerminateJob()
        $after = $HostInfo.Process.WaitForExit(5000)
        $result.hostExited = $after.Exited
        if ($after.Exited) { $result.hostExitCode = $after.ExitCode }
    }
    try { $result.jobPidsAfterQuit = @($HostInfo.Process.QueryJobPids() | ForEach-Object { [uint32]$_ }) } catch { $result.jobPidsAfterQuit = @() }
    $close = $HostInfo.Process.CloseResources()
    $result.processHandleClosed = $close.ProcessHandleClosed
    $result.jobHandleClosed = $close.JobHandleClosed
    $result.handlesAllClosed = $close.AllClosed
    $HostInfo.Closed = $true
    $HostInfo.CloseKind = if ($result.fallbackTerminateUsed) { 'fallback-terminate' } else { 'graceful' }
    $result.stdoutTail = Read-LogTail $HostInfo.StdoutPath 3000
    $result.stderrTail = Read-LogTail $HostInfo.StderrPath 2000
    $result.cleanMarker = ($result.stdoutTail -match '会话已有序退出') -and ($result.stdoutTail -match '清理=true')
    Write-Event -Kind 'host-graceful-stop' -Data @{ label = $HostInfo.Label; exitCode = $result.hostExitCode; quitExitCode = $result.quitExitCode; cleanMarker = $result.cleanMarker }
    return $result
}

# 强制终止本次 Job 并关闭句柄；仅用于异常清理兜底与故障恢复验证。
function Stop-ProductHostForce {
    param([object]$HostInfo)
    $result = [ordered]@{
        label = $HostInfo.Label
        terminateOk = $false
        hostExited = $false
        hostExitCode = $null
        jobPidsAfterTerminate = @()
        processHandleClosed = $false
        jobHandleClosed = $false
        handlesAllClosed = $false
    }
    if ($HostInfo.Process.HostAlive()) { $result.terminateOk = $HostInfo.Process.TerminateJob() } else { $result.terminateOk = $true }
    $wait = $HostInfo.Process.WaitForExit(5000)
    $result.hostExited = $wait.Exited
    if ($wait.Exited) { $result.hostExitCode = $wait.ExitCode }
    try { $result.jobPidsAfterTerminate = @($HostInfo.Process.QueryJobPids() | ForEach-Object { [uint32]$_ }) } catch { $result.jobPidsAfterTerminate = @() }
    $close = $HostInfo.Process.CloseResources()
    $result.processHandleClosed = $close.ProcessHandleClosed
    $result.jobHandleClosed = $close.JobHandleClosed
    $result.handlesAllClosed = $close.AllClosed
    $HostInfo.Closed = $true
    $HostInfo.CloseKind = 'forced-terminate'
    Write-Event -Kind 'host-force-stop' -Data @{ label = $HostInfo.Label; exitCode = $result.hostExitCode }
    return $result
}

# 在私有桌面中按标题轮询目标窗口；只枚举本次桌面句柄与自有 PID。
function Get-DesktopWindowByTitle {
    param([object]$Desktop, [uint32]$ProcessId, [string]$Title, [int]$TimeoutSeconds = 10)
    $deadline = (Get-MonotonicSeconds) + $TimeoutSeconds
    while ((Get-MonotonicSeconds) -lt $deadline) {
        if ([RunbaP25.Native]::InterruptRequested) { throw [System.OperationCanceledException]::new('收到控制台中断') }
        $windows = @($Desktop.GetWindows($ProcessId, $true))
        foreach ($window in $windows) {
            if ($window.Title -eq $Title -and $window.ClientWidth -gt 50 -and $window.ClientHeight -gt 50) { return $window }
        }
        Start-Sleep -Milliseconds 100
    }
    return $null
}

# 列出私有桌面中某 PID 的可见窗口摘要，供日志与定位失败诊断。
function Get-DesktopWindowSummaries {
    param([object]$Desktop, [uint32]$ProcessId)
    return @($Desktop.GetWindows($ProcessId, $true) | ForEach-Object {
        [ordered]@{
            hwnd = [int64]$_.Hwnd
            title = $_.Title
            class = $_.ClassName
            x = $_.X; y = $_.Y; width = $_.Width; height = $_.Height
            clientWidth = $_.ClientWidth; clientHeight = $_.ClientHeight
            scale = $_.Scale
        }
    })
}

# 按逻辑坐标向指定窗口投递鼠标点击（物理坐标 = 逻辑坐标 * DPI 缩放）。
function Invoke-WindowClick {
    param([object]$Window, [double]$LogicalX, [double]$LogicalY, [switch]$RightButton)
    $physicalX = [int][Math]::Round($LogicalX * $Window.Scale)
    $physicalY = [int][Math]::Round($LogicalY * $Window.Scale)
    [RunbaP25.Native]::PostMouseClick([IntPtr]$Window.Hwnd, $physicalX, $physicalY, [bool]$RightButton)
    Start-Sleep -Milliseconds 90
}

# 向指定窗口投递无修饰键的虚拟键（Down/Up 导航或 Enter/Esc/Backspace）。
function Send-WindowKey {
    param([object]$Window, [int]$VirtualKey, [int]$WaitMs = 110)
    [RunbaP25.Native]::PostKey([IntPtr]$Window.Hwnd, $VirtualKey)
    Start-Sleep -Milliseconds $WaitMs
}

# 向指定窗口投递文本字符（WM_CHAR）；仅用于 ASCII/拼音查询与可预期文本输入。
function Send-WindowText {
    param([object]$Window, [string]$Text, [int]$WaitMs = 180)
    [RunbaP25.Native]::PostChars([IntPtr]$Window.Hwnd, $Text)
    Start-Sleep -Milliseconds $WaitMs
}

# 保存窗口截图并计算哈希/空白统计，加入清单供最终报告核对；失败不抛异常。
function Save-WindowScreenshot {
    param(
        [object]$Window,
        [string]$Directory,
        [string]$Name,
        [string]$Scenario,
        [System.Collections.Generic.List[object]]$Manifest
    )
    $path = Join-Path $Directory $Name
    New-Item -ItemType Directory -Force -Path $Directory | Out-Null
    $capture = $null
    $errorText = ''
    try {
        $capture = [RunbaP25.Native]::CaptureWindowToPng([IntPtr]$Window.Hwnd, $path)
    } catch {
        $errorText = $_.Exception.Message
    }
    $sha = $null
    $pngValid = $false
    if (Test-Path -LiteralPath $path -PathType Leaf) {
        $sha = Get-Sha256Hex $path
        $head = [System.IO.File]::ReadAllBytes($path)
        if ($head.Length -ge 24) {
            $signatureOk = ($head[0] -eq 0x89 -and $head[1] -eq 0x50 -and $head[2] -eq 0x4E -and $head[3] -eq 0x47)
            $pngValid = $signatureOk -and ($head.Length -gt 200)
        }
    }
    $ok = ($null -ne $capture) -and ($capture.Ok -eq $true) -and $pngValid -and ($capture.UniqueColors -ge 8) -and ($capture.ContentRatio -ge 0.003)
    if ($null -ne $capture -and -not $capture.Ok -and [string]::IsNullOrEmpty($errorText)) { $errorText = $capture.Error }
    if (-not $pngValid -and [string]::IsNullOrEmpty($errorText)) { $errorText = 'PNG 文件缺失或格式头无效' }
    if ($null -ne $capture -and $capture.Ok -and -not $ok -and [string]::IsNullOrEmpty($errorText)) {
        $errorText = "截图内容近似空白（unique=$($capture.UniqueColors)，contentRatio=$($capture.ContentRatio)）"
    }
    $entry = [ordered]@{
        file = $Name
        path = $path
        scenario = $Scenario
        windowTitle = if ($null -ne $Window) { $Window.Title } else { '' }
        clientWidth = if ($null -ne $Window) { $Window.ClientWidth } else { 0 }
        clientHeight = if ($null -ne $Window) { $Window.ClientHeight } else { 0 }
        scale = if ($null -ne $Window) { $Window.Scale } else { 0 }
        sha256 = $sha
        width = if ($null -ne $capture) { $capture.Width } else { 0 }
        height = if ($null -ne $capture) { $capture.Height } else { 0 }
        uniqueColors = if ($null -ne $capture) { $capture.UniqueColors } else { 0 }
        contentRatio = if ($null -ne $capture) { [Math]::Round([double]$capture.ContentRatio, 6) } else { 0 }
        method = if ($null -ne $capture) { $capture.Method } else { '' }
        pass = $ok
        error = $errorText
    }
    if ($null -ne $Manifest) { $Manifest.Add($entry) }
    Write-Event -Kind 'screenshot' -Data @{ file = $Name; pass = $ok; sha256 = $sha; width = $entry.width; height = $entry.height; uniqueColors = $entry.uniqueColors; contentRatio = $entry.contentRatio; method = $entry.method; error = $errorText }
    return $entry
}

# 安全解包 ZIP：拒绝绝对路径、反斜杠、盘符、穿越、符号链接、重复项和超限体积。
function Expand-ZipSafe {
    param(
        [string]$ZipPath,
        [string]$Destination,
        [int]$MaxEntries = 4096,
        [int64]$MaxBytes = 1073741824
    )
    $zipFull = (Resolve-Path -LiteralPath $ZipPath).Path
    $destFull = [System.IO.Path]::GetFullPath($Destination)
    if (Test-Path -LiteralPath $destFull) {
        $existing = @(Get-ChildItem -LiteralPath $destFull -Force)
        if ($existing.Count -gt 0) { throw "解包目标目录必须为空：$destFull" }
    } else {
        New-Item -ItemType Directory -Force -Path $destFull | Out-Null
    }
    $archive = [System.IO.Compression.ZipFile]::OpenRead($zipFull)
    try {
        if ($archive.Entries.Count -gt $MaxEntries) { throw "ZIP 条目数超过上限：$($archive.Entries.Count)" }
        $seen = [System.Collections.Generic.HashSet[string]]::new([System.StringComparer]::OrdinalIgnoreCase)
        $total = [int64]0
        $fileCount = 0
        $listing = [System.Collections.Generic.List[object]]::new()
        foreach ($entry in $archive.Entries) {
            $name = $entry.FullName
            if ([string]::IsNullOrWhiteSpace($name)) { throw 'ZIP 含空条目名' }
            if ($name.Contains('\')) { throw "ZIP 条目包含反斜杠：$name" }
            if ($name.StartsWith('/') -or $name.Contains(':')) { throw "ZIP 条目是绝对路径或含盘符：$name" }
            if ($name.Length -gt 240) { throw "ZIP 条目路径过长：$name" }
            foreach ($ch in $name.ToCharArray()) {
                if ([int]$ch -lt 32) { throw "ZIP 条目包含控制字符：$([int]$ch)" }
            }
            $isDir = $name.EndsWith('/')
            $trimmed = $name.TrimEnd('/')
            if ($trimmed -eq '') { throw "ZIP 条目名为空：$name" }
            $segments = $trimmed.Split('/')
            foreach ($seg in $segments) {
                if ($seg -eq '' -or $seg -eq '.' -or $seg -eq '..') { throw "ZIP 条目含空段或穿越：$name" }
            }
            $normalized = $trimmed.Replace('/', '\')
            if (-not $seen.Add($normalized)) { throw "ZIP 含重复条目（忽略大小写）：$name" }
            $mode = (($entry.ExternalAttributes -shr 16) -band 0xF000)
            if ($mode -eq 0xA000) { throw "ZIP 条目是符号链接：$name" }
            if ($entry.Length -lt 0) { throw "ZIP 条目长度非法：$name" }
            $total += [int64]$entry.Length
            if ($total -gt $MaxBytes) { throw "ZIP 解压总大小超过上限：$name" }
            $target = [System.IO.Path]::GetFullPath((Join-Path $destFull $normalized))
            $destPrefix = $destFull.TrimEnd('\') + '\'
            if (-not $target.StartsWith($destPrefix, [System.StringComparison]::OrdinalIgnoreCase)) {
                throw "ZIP 条目越出目标目录：$name"
            }
            $listing.Add([ordered]@{ name = $name; size = [int64]$entry.Length; directory = $isDir })
            if ($isDir) {
                New-Item -ItemType Directory -Force -Path $target | Out-Null
                continue
            }
            $parent = Split-Path -Parent $target
            if ($parent) { New-Item -ItemType Directory -Force -Path $parent | Out-Null }
            $inputStream = $entry.Open()
            $outputStream = [System.IO.File]::Open($target, [System.IO.FileMode]::CreateNew, [System.IO.FileAccess]::Write, [System.IO.FileShare]::None)
            try {
                $buffer = [byte[]]::new(65536)
                $written = [int64]0
                while (($read = $inputStream.Read($buffer, 0, $buffer.Length)) -gt 0) {
                    $written += $read
                    if ($written -gt $entry.Length) { throw "ZIP 条目实际大小超过中央目录声明：$name" }
                    $outputStream.Write($buffer, 0, $read)
                }
            } finally {
                $outputStream.Dispose()
                $inputStream.Dispose()
            }
            $fileCount += 1
        }
        return [ordered]@{ destination = $destFull; entries = $listing; fileCount = $fileCount; bytes = $total }
    } finally {
        $archive.Dispose()
    }
}

# 读取 ZIP 中央目录条目用于便携包/市场包清单核对，不执行解包。
function Get-ZipEntryList {
    param([string]$ZipPath)
    $archive = [System.IO.Compression.ZipFile]::OpenRead((Resolve-Path -LiteralPath $ZipPath).Path)
    try {
        return @($archive.Entries | ForEach-Object { [ordered]@{ name = $_.FullName; size = [int64]$_.Length } })
    } finally {
        $archive.Dispose()
    }
}

# 递归计算目录文件摘要（相对路径、大小与 SHA-256），用于证明测试快照未变。
function Get-DirectoryDigest {
    param([string]$Path)
    if (-not (Test-Path -LiteralPath $Path -PathType Container)) {
        return [ordered]@{ exists = $false; fileCount = 0; bytes = 0; digest = $null; files = @() }
    }
    $root = [System.IO.Path]::GetFullPath($Path).TrimEnd('\', '/')
    $files = @(Get-ChildItem -LiteralPath $root -Recurse -File -Force | Sort-Object FullName)
    $lines = [System.Text.StringBuilder]::new()
    $list = [System.Collections.Generic.List[object]]::new()
    $totalBytes = [int64]0
    foreach ($file in $files) {
        $rel = $file.FullName.Substring($root.Length).TrimStart('\', '/')
        $hash = Get-Sha256Hex $file.FullName
        $totalBytes += [int64]$file.Length
        [void]$lines.Append("$rel|$($file.Length)|$hash`n")
        if ($list.Count -lt 400) { $list.Add([ordered]@{ path = $rel; size = [int64]$file.Length; sha256 = $hash }) }
    }
    $digest = Get-BytesSha256Hex ([System.Text.Encoding]::UTF8.GetBytes($lines.ToString()))
    return [ordered]@{
        exists = $true
        fileCount = $files.Count
        bytes = $totalBytes
        digest = $digest
        files = @($list)
    }
}

# 删除本次运行创建的临时目录，有限重试处理日志/句柄延迟释放。
function Remove-DirectoryStrict {
    param([string]$Path)
    if ([string]::IsNullOrWhiteSpace($Path) -or -not (Test-Path -LiteralPath $Path)) { return $true }
    for ($attempt = 0; $attempt -lt 12; $attempt++) {
        try { Remove-Item -LiteralPath $Path -Recurse -Force -ErrorAction Stop } catch { Start-Sleep -Milliseconds 250 }
        if (-not (Test-Path -LiteralPath $Path)) { return $true }
    }
    return (-not (Test-Path -LiteralPath $Path))
}

# 读取 P03 v1 权限目录中首次使用（runtime）权限基名；用于计算有效授权快照。
function Get-RuntimePermissionBases {
    param([string]$RepoRoot)
    if ($null -ne $script:RunbaP25RuntimeBases) { return $script:RunbaP25RuntimeBases }
    $path = Join-Path $RepoRoot 'sdk\data\v1\permissions.json'
    if (-not (Test-Path -LiteralPath $path -PathType Leaf)) { throw "缺少权限目录：$path" }
    $data = Read-JsonRetry $path
    $bases = @($data.permissions | Where-Object { $_.grant -eq 'runtime' } | ForEach-Object { [string]$_.name })
    $script:RunbaP25RuntimeBases = $bases
    return $bases
}

# 读取历史事件的 query 字段；序列化会省略空 query，StrictMode 下必须按属性是否存在安全取值。
function Get-HistoryQueryText {
    param([object]$Event)
    if ($null -eq $Event) { return '' }
    $prop = $Event.PSObject.Properties['query']
    if ($null -eq $prop -or $null -eq $prop.Value) { return '' }
    return [string]$prop.Value
}

# 读取插件注册表原始 JSON；缺失视为全新状态，损坏/半写返回 $null 由轮询重试。
function Read-PluginRegistry {
    param([string]$IsolatedRoot)
    $path = Join-Path $IsolatedRoot 'runba-test\data\plugins\registry.json'
    if (-not (Test-Path -LiteralPath $path -PathType Leaf)) { return $null }
    try {
        $text = [System.IO.File]::ReadAllText($path, [System.Text.Encoding]::UTF8)
        if ([string]::IsNullOrWhiteSpace($text)) { return $null }
        return ($text | ConvertFrom-Json -Depth 40)
    } catch {
        return $null
    }
}

# 通过属性名取插件记录，正确处理含点号的插件 ID。
function Get-RegistryPlugin {
    param([object]$Registry, [string]$PluginId)
    if ($null -eq $Registry -or $null -eq $Registry.plugins) { return $null }
    $prop = $Registry.plugins.PSObject.Properties[$PluginId]
    if ($null -eq $prop) { return $null }
    return $prop.Value
}

# 根据注册表记录与契约权限策略计算授权摘要，供证据与断言核对。
function Get-AuthorizationSummary {
    param([object]$Record, [string[]]$RuntimeBases)
    if ($null -eq $Record) { return $null }
    $declared = @($Record.manifest.permissions | ForEach-Object { [string]$_ } | Sort-Object)
    $installApproved = @($Record.authorization.install_approved | ForEach-Object { [string]$_ } | Sort-Object)
    $runtimeGranted = @($Record.authorization.runtime_granted | ForEach-Object { [string]$_ } | Sort-Object)
    $revoked = @($Record.authorization.revoked | ForEach-Object { [string]$_ } | Sort-Object)
    $effective = @()
    if ([string]$Record.state -eq 'active') {
        foreach ($permission in $declared) {
            if ($installApproved -notcontains $permission) { continue }
            if ($revoked -contains $permission) { continue }
            $base = ($permission -split ':')[0]
            if ($RuntimeBases -contains $base -and $runtimeGranted -notcontains $permission) { continue }
            $effective += $permission
        }
    }
    return [ordered]@{
        declared = $declared
        installApproved = $installApproved
        runtimeGranted = $runtimeGranted
        revoked = $revoked
        effectiveGranted = @($effective | Sort-Object)
        epoch = if ($null -ne $Record.authorization.epoch) { [int64]$Record.authorization.epoch } else { 0 }
    }
}

# 生成插件记录的精简证据摘要，避免报告嵌入完整清单/无关字段。
function Get-PluginRecordSummary {
    param([object]$Record, [string[]]$RuntimeBases)
    if ($null -eq $Record) { return $null }
    return [ordered]@{
        id = [string]$Record.id
        name = [string]$Record.name
        version = [string]$Record.version
        state = [string]$Record.state
        sourceKind = [string]$Record.source.kind
        sourceOfficial = [bool]$Record.source.official
        packageSha256 = [string]$Record.package_sha256
        installDir = [string]$Record.install_dir
        lastFailure = if ($null -ne $Record.last_failure) { [ordered]@{ code = [string]$Record.last_failure.code; message = [string]$Record.last_failure.message } } else { $null }
        authorization = Get-AuthorizationSummary -Record $Record -RuntimeBases $RuntimeBases
    }
}

# 轮询注册表直到最新状态满足谓词；原子替换窗口与进程重启由重试吸收。
function Wait-RegistryState {
    param(
        [string]$IsolatedRoot,
        [Parameter(Mandatory = $true)][scriptblock]$Predicate,
        [int]$TimeoutSeconds = 10,
        [string]$Label = '插件状态'
    )
    $deadline = (Get-MonotonicSeconds) + $TimeoutSeconds
    while ((Get-MonotonicSeconds) -lt $deadline) {
        if ([RunbaP25.Native]::InterruptRequested) { throw [System.OperationCanceledException]::new('收到控制台中断') }
        $registry = Read-PluginRegistry -IsolatedRoot $IsolatedRoot
        if ($null -ne $registry) {
            try { if (& $Predicate $registry) { return $registry } } catch { }
        }
        Start-Sleep -Milliseconds 120
    }
    return $null
}

# 从隔离 SQLite 读取 launcher.state.v1，返回解析结果或 $null。
function Read-LauncherState {
    param([string]$RepoRoot, [string]$IsolatedRoot, [string]$PythonExe = 'python')
    $db = Join-Path $IsolatedRoot 'runba-test\data\runba.sqlite3'
    $helper = Join-Path $PSScriptRoot 'read_state.py'
    $res = Invoke-ExternalCapture -FilePath $PythonExe -Arguments @($helper, $db, 'app', 'launcher.state.v1') -TimeoutMs 12000
    if ($res.timedOut -or $res.exitCode -ne 0 -or [string]::IsNullOrWhiteSpace($res.stdout)) { return $null }
    try { return ($res.stdout | ConvertFrom-Json -Depth 24) } catch { return $null }
}

# 轮询 launcher 持久状态直到谓词成立；用于等待异步持久化写完再断言。
function Wait-LauncherState {
    param(
        [string]$RepoRoot,
        [string]$IsolatedRoot,
        [scriptblock]$Predicate,
        [string]$PythonExe = 'python',
        [int]$TimeoutSeconds = 10,
        [string]$Label = '启动器持久状态'
    )
    $deadline = (Get-MonotonicSeconds) + $TimeoutSeconds
    while ((Get-MonotonicSeconds) -lt $deadline) {
        if ([RunbaP25.Native]::InterruptRequested) { throw [System.OperationCanceledException]::new('收到控制台中断') }
        $state = Read-LauncherState -RepoRoot $RepoRoot -IsolatedRoot $IsolatedRoot -PythonExe $PythonExe
        if ($null -ne $state) {
            try { if (& $Predicate $state) { return $state } } catch { }
        }
        Start-Sleep -Milliseconds 150
    }
    return $null
}

# 保存某阶段注册表与启动器状态快照到证据目录，供报告引用与事后核对。
function Save-StateSnapshot {
    param([string]$Label, [string]$IsolatedRoot, [string]$EvidenceDir, [string]$RepoRoot, [string]$PythonExe = 'python')
    $stateDir = Join-Path $EvidenceDir 'state'
    New-Item -ItemType Directory -Force -Path $stateDir | Out-Null
    $result = [ordered]@{ label = $Label; registry = $null; launcher = $null; registrySummary = @(); launcherSummary = $null }
    $registryPath = Join-Path $IsolatedRoot 'runba-test\data\plugins\registry.json'
    if (Test-Path -LiteralPath $registryPath -PathType Leaf) {
        $target = Join-Path $stateDir "$Label-registry.json"
        Copy-Item -LiteralPath $registryPath -Destination $target -Force
        $result.registry = [ordered]@{ path = $target; sha256 = Get-Sha256Hex $target }
        $registry = Read-PluginRegistry -IsolatedRoot $IsolatedRoot
        if ($null -ne $registry -and $null -ne $registry.plugins) {
            $bases = Get-RuntimePermissionBases -RepoRoot $RepoRoot
            foreach ($prop in @($registry.plugins.PSObject.Properties)) {
                $result.registrySummary += (Get-PluginRecordSummary -Record $prop.Value -RuntimeBases $bases)
            }
        }
    }
    $launcher = Read-LauncherState -RepoRoot $RepoRoot -IsolatedRoot $IsolatedRoot -PythonExe $PythonExe
    if ($null -ne $launcher) {
        $targetLauncher = Join-Path $stateDir "$Label-launcher.json"
        Write-JsonFile -Path $targetLauncher -Value $launcher
        $result.launcher = [ordered]@{ path = $targetLauncher; sha256 = Get-Sha256Hex $targetLauncher }
        $result.launcherSummary = [ordered]@{
            pinnedIds = @($launcher.pinnedIds)
            recentIds = @($launcher.recentIds)
            recentCount = @($launcher.recentIds).Count
            historyCount = @($launcher.history).Count
            lastHistory = if (@($launcher.history).Count -gt 0) { @($launcher.history)[-1] } else { $null }
        }
    }
    Write-JsonFile -Path (Join-Path $stateDir "$Label-summary.json") -Value $result
    return $result
}

# 读取 PE 头中的 machine 字段，验证最终二进制架构与清单/目标一致。
function Get-PeMachineHex {
    param([string]$Path)
    $bytes = [System.IO.File]::ReadAllBytes($Path)
    if ($bytes.Length -lt 0x40 -or $bytes[0] -ne 0x4D -or $bytes[1] -ne 0x5A) { throw "不是 PE 文件：$Path" }
    $peOffset = [BitConverter]::ToInt32($bytes, 0x3C)
    if ($peOffset -lt 0 -or $peOffset + 6 -gt $bytes.Length) { throw "PE 头偏移越界：$Path" }
    if ($bytes[$peOffset] -ne 0x50 -or $bytes[$peOffset + 1] -ne 0x45 -or $bytes[$peOffset + 2] -ne 0 -or $bytes[$peOffset + 3] -ne 0) {
        throw "PE 签名无效：$Path"
    }
    $machine = [BitConverter]::ToUInt16($bytes, $peOffset + 4)
    return ('0x{0:X4}' -f $machine)
}

# 检查目录中是否存在预装插件或 plugins 目录；返回违反项列表。
function Find-BundledPluginArtifacts {
    param([string]$Path)
    $hits = [System.Collections.Generic.List[string]]::new()
    if (-not (Test-Path -LiteralPath $Path -PathType Container)) { return @() }
    $root = (Resolve-Path -LiteralPath $Path).Path
    foreach ($file in @(Get-ChildItem -LiteralPath $root -Recurse -File -Force -ErrorAction SilentlyContinue)) {
        if ($file.Extension -ieq '.runba') { $hits.Add($file.FullName.Substring($root.Length).TrimStart('\')) }
    }
    foreach ($dir in @(Get-ChildItem -LiteralPath $root -Recurse -Directory -Force -ErrorAction SilentlyContinue)) {
        if ($dir.Name -ieq 'plugins') { $hits.Add($dir.FullName.Substring($root.Length).TrimStart('\') + '\') }
    }
    return @($hits | Sort-Object -Unique)
}

# 用公开 SDK 的 ZIP 白名单结构打包本地第三方夹具（plugin.json + dist/main.js + README.md）。
function Build-ThirdPartyPackage {
    param(
        [string]$FixturesRoot,
        [string]$Variant,
        [string]$DestinationDir,
        [string]$FileName
    )
    $sourceDir = Join-Path $FixturesRoot $Variant
    if (-not (Test-Path -LiteralPath $sourceDir -PathType Container)) { throw "缺少第三方夹具目录：$sourceDir" }
    $files = @('plugin.json', 'dist/main.js', 'README.md')
    New-Item -ItemType Directory -Force -Path $DestinationDir | Out-Null
    $path = Join-Path $DestinationDir $FileName
    if (Test-Path -LiteralPath $path) { Remove-Item -LiteralPath $path -Force }
    $archive = [System.IO.Compression.ZipFile]::Open($path, [System.IO.Compression.ZipArchiveMode]::Create)
    try {
        foreach ($rel in $files) {
            $source = Join-Path $sourceDir ($rel.Replace('/', '\'))
            if (-not (Test-Path -LiteralPath $source -PathType Leaf)) { throw "第三方夹具缺少文件：$source" }
            $entry = $archive.CreateEntry($rel, [System.IO.Compression.CompressionLevel]::Optimal)
            $stream = $entry.Open()
            try {
                $bytes = [System.IO.File]::ReadAllBytes($source)
                $stream.Write($bytes, 0, $bytes.Length)
            } finally {
                $stream.Dispose()
            }
        }
    } finally {
        $archive.Dispose()
    }
    return [ordered]@{
        path = $path
        sha256 = Get-Sha256Hex $path
        size = (Get-Item -LiteralPath $path).Length
        entries = $files
    }
}

# 检查六个原 ID、单版本和最低版本，后续安装与重启逐包使用目录中的实际版本。
function Assert-TestMarketRelease {
    param([object]$Catalog)
    if ($Catalog.schemaVersion -ne 1 -or $Catalog.sequence -lt $script:RunbaP25MinimumMarketSequence) {
        throw "测试市场必须是 schemaVersion=1 且 sequence >= $script:RunbaP25MinimumMarketSequence，实际 $($Catalog.schemaVersion)/$($Catalog.sequence)"
    }
    $ids = @($Catalog.plugins | ForEach-Object { [string]$_.id } | Sort-Object)
    if (($ids -join ',') -cne (($script:RunbaP25OfficialIds | Sort-Object) -join ',')) {
        throw "测试市场必须恰含六个原 ID，实际 $($ids -join ',')"
    }
    foreach ($plugin in $Catalog.plugins) {
        $versions = @($plugin.versions)
        $parsed = $null
        if ($versions.Count -ne 1 -or [string]$versions[0].version -cnotmatch '^\d+\.\d+\.\d+$' -or
            -not [version]::TryParse([string]$versions[0].version, [ref]$parsed) -or $parsed -lt $script:RunbaP25MinimumMarketVersion) {
            throw "测试市场插件 $($plugin.id) 必须恰有一个版本，且版本不低于 $script:RunbaP25MinimumMarketVersion"
        }
    }
}

# 同时核对签名目录、两份离线清单及六个实际文件，避免套件升级后夹入旧版本包。
function Expand-And-ValidateTestMarketZip {
    param([string]$ZipPath, [string]$ExtractDir)
    $extractInfo = Expand-ZipSafe -ZipPath $ZipPath -Destination $ExtractDir
    $root = $ExtractDir
    if (-not (Test-Path -LiteralPath (Join-Path $root 'catalog.json') -PathType Leaf)) {
        $dirs = @(Get-ChildItem -LiteralPath $ExtractDir -Directory -Force)
        if ($dirs.Count -eq 1 -and (Test-Path -LiteralPath (Join-Path $dirs[0].FullName 'catalog.json') -PathType Leaf)) {
            $root = $dirs[0].FullName
        } else {
            throw "解包的测试市场缺少根 catalog.json：$ExtractDir"
        }
    }
    foreach ($required in @('catalog.json', 'catalog.json.minisig', 'public-key.txt', 'test-market.json', 'expected.json')) {
        if (-not (Test-Path -LiteralPath (Join-Path $root $required) -PathType Leaf)) { throw "测试市场缺少 $required" }
    }
    $digestBefore = Get-DirectoryDigest -Path $root
    $catalogText = [System.IO.File]::ReadAllText((Join-Path $root 'catalog.json'), [System.Text.Encoding]::UTF8)
    $catalog = $catalogText | ConvertFrom-Json -Depth 32
    Assert-TestMarketRelease -Catalog $catalog
    $testMarket = Read-JsonRetry (Join-Path $root 'test-market.json')
    $expected = Read-JsonRetry (Join-Path $root 'expected.json')
    $plugins = @($catalog.plugins)
    $actualIds = @($plugins | ForEach-Object { [string]$_.id })
    $catalogSha = Get-Sha256Hex (Join-Path $root 'catalog.json')
    $sigSha = Get-Sha256Hex (Join-Path $root 'catalog.json.minisig')
    $publicKeyLines = @(Get-Content -LiteralPath (Join-Path $root 'public-key.txt') -Encoding UTF8 | Where-Object { $_.Trim() -ne '' })
    if ($publicKeyLines.Count -lt 2) { throw '测试市场 public-key.txt 不是两行 Minisign 公钥' }
    $keyBytes = [Convert]::FromBase64String($publicKeyLines[1].Trim())
    if ($keyBytes.Length -lt 42 -or $keyBytes[0] -ne 0x45 -or $keyBytes[1] -ne 0x64) { throw '测试市场公钥不是 Ed 标签 Minisign 公钥' }
    $keyIdBytes = $keyBytes[2..9]
    [Array]::Reverse($keyIdBytes)
    $keyIdHex = ([BitConverter]::ToString($keyIdBytes) -replace '-', '').ToUpperInvariant()
    if ($keyIdHex -ne 'D5BE4E41EF38FB79') {
        throw "测试市场公钥不是约定的公开测试密钥（keyId=$keyIdHex）；拒绝把非约定测试来源当作隔离市场"
    }
    if ($testMarket.testOnly -ne $true -or $testMarket.official -ne $false) { throw 'test-market.json 必须声明 testOnly=true 且 official=false' }
    if ($testMarket.signatureSha256 -ne $sigSha) { throw 'test-market.json 签名摘要与文件不一致' }
    foreach ($meta in @($testMarket, $expected)) {
        if ($meta.schemaVersion -ne 1 -or $meta.sequence -ne $catalog.sequence -or
            $meta.catalogSha256 -ne $catalogSha -or $meta.keyIdHex -ne $keyIdHex) {
            throw '测试市场离线清单与目录的版本、序号、摘要或 keyId 不一致'
        }
    }
    $artifactDir = Join-Path $root 'artifacts'
    if (-not (Test-Path -LiteralPath $artifactDir -PathType Container)) { throw '测试市场缺少 artifacts 目录' }
    if (@($expected.plugins).Count -ne 6 -or @($testMarket.artifacts).Count -ne 6 -or
        @(Get-ChildItem -LiteralPath $artifactDir -File -Filter '*.runba').Count -ne 6) {
        throw '两份离线清单和实际包目录必须各含六包'
    }
    $packages = [ordered]@{}
    foreach ($plugin in $plugins) {
        $id = [string]$plugin.id
        $ver = $plugin.versions[0]
        $fileName = "$id-$($ver.version).runba"
        if ([string]$ver.download.url -cne "https://cdn.runba.test/packages/$fileName") { throw "测试市场插件 $id 下载地址不符合测试快照约定：$($ver.download.url)" }
        $artifactPath = Join-Path $artifactDir $fileName
        if (-not (Test-Path -LiteralPath $artifactPath -PathType Leaf)) { throw "测试市场缺少包文件：artifacts/$fileName" }
        $size = (Get-Item -LiteralPath $artifactPath).Length
        $sha = Get-Sha256Hex $artifactPath
        if ([int64]$ver.download.size -ne [int64]$size) { throw "测试市场包 $id 大小与目录不一致" }
        if ([string]$ver.download.sha256 -ne $sha) { throw "测试市场包 $id SHA-256 与目录不一致" }
        foreach ($items in @($expected.plugins, $testMarket.artifacts)) {
            $entries = @($items | Where-Object { $_.id -ceq $id })
            if ($entries.Count -ne 1 -or $entries[0].version -cne $ver.version -or $entries[0].artifact -cne "artifacts/$fileName" -or
                $entries[0].sha256 -ne $sha -or [int64]$entries[0].size -ne $size) {
                throw "测试市场包 $id 与 expected.json 或 test-market.json 不一致"
            }
        }
        $packages[$id] = [ordered]@{ id = $id; version = $ver.version; runtime = [string]$ver.runtime; permissions = @($ver.permissions); path = $artifactPath; size = $size; sha256 = $sha }
    }
    $digestAfter = Get-DirectoryDigest -Path $root
    if ($digestBefore.digest -ne $digestAfter.digest) { throw '读取验证过程改动了测试市场快照' }
    return [ordered]@{
        zipPath = (Resolve-Path -LiteralPath $ZipPath).Path
        zipSha256 = Get-Sha256Hex $ZipPath
        extractRoot = $ExtractDir
        snapshotRoot = $root
        sequence = [int]$catalog.sequence
        keyIdHex = $keyIdHex
        catalogSha256 = $catalogSha
        signatureSha256 = $sigSha
        digest = $digestBefore.digest
        fileCount = $digestBefore.fileCount
        packages = $packages
        pluginOrder = $actualIds
        unpack = $extractInfo
    }
}

# 验证便携 ZIP：条目白名单、空 Runba.portable、内部校验和、三件 PE 架构与零插件预装。
function Expand-And-ValidatePortableZip {
    param([string]$ZipPath, [string]$ExtractDir)
    $entries = @(Get-ZipEntryList -ZipPath $ZipPath)
    $expectedNames = @('runba.exe', 'runba-script-worker.exe', 'runba-plugin-host.exe', 'Runba.portable', 'README.txt', 'SHA256SUMS.txt')
    $actualNames = @($entries | ForEach-Object { $_.name } | Sort-Object)
    if (($actualNames -join ',') -ne (($expectedNames | Sort-Object) -join ',')) {
        throw "便携 ZIP 条目不符合发行 v1 约定：$($actualNames -join ',')"
    }
    $extract = Expand-ZipSafe -ZipPath $ZipPath -Destination $ExtractDir
    $portableMarker = Join-Path $ExtractDir 'Runba.portable'
    if (-not (Test-Path -LiteralPath $portableMarker -PathType Leaf)) { throw '便携目录缺少 Runba.portable' }
    $markerItem = Get-Item -LiteralPath $portableMarker -Force
    if ($markerItem.Length -ne 0 -or ($markerItem.Attributes -band [System.IO.FileAttributes]::ReparsePoint)) {
        throw 'Runba.portable 必须是零字节普通文件，不能是重解析点'
    }
    $sumsPath = Join-Path $ExtractDir 'SHA256SUMS.txt'
    $lines = @(Get-Content -LiteralPath $sumsPath -Encoding UTF8 | Where-Object { $_.Trim() -ne '' })
    if ($lines.Count -lt 3) { throw '便携 ZIP 内 SHA256SUMS.txt 行数不足' }
    foreach ($line in $lines) {
        if ($line -notmatch '^([0-9a-fA-F]{64})  ([^\\/:]+)$') { throw "便携 SHA256SUMS.txt 行格式非法：$line" }
        $hash = $Matches[1].ToLowerInvariant()
        $name = $Matches[2]
        $target = Join-Path $ExtractDir $name
        if (-not (Test-Path -LiteralPath $target -PathType Leaf)) { throw "便携校验和指向缺失文件：$name" }
        if ((Get-Sha256Hex $target) -ne $hash) { throw "便携文件哈希与内部 SHA256SUMS.txt 不一致：$name" }
    }
    foreach ($exeName in @('runba.exe', 'runba-script-worker.exe', 'runba-plugin-host.exe')) {
        $machine = Get-PeMachineHex (Join-Path $ExtractDir $exeName)
        if ($machine -ne '0x8664') { throw "便携 $exeName 架构不是 x64：$machine" }
    }
    $bundled = @(Find-BundledPluginArtifacts -Path $ExtractDir)
    if ($bundled.Count -gt 0) { throw "便携 ZIP 含预装插件载荷：$($bundled -join ',')" }
    return [ordered]@{
        zipPath = (Resolve-Path -LiteralPath $ZipPath).Path
        zipSha256 = Get-Sha256Hex $ZipPath
        root = $ExtractDir
        entries = $actualNames
        markerLength = 0
        binaries = @($entries | Where-Object { $_.name -in @('runba.exe', 'runba-script-worker.exe', 'runba-plugin-host.exe') } | ForEach-Object {
            $p = Join-Path $ExtractDir $_.name
            [ordered]@{ name = $_.name; size = (Get-Item -LiteralPath $p).Length; sha256 = Get-Sha256Hex $p; peMachine = (Get-PeMachineHex $p) }
        })
        bundle = $extract
    }
}

# 调用既有发行 v1 回读工具；只读检查产物目录并返回报告路径与退出结果。
function Invoke-ReleaseCheckArtifacts {
    param([string]$RepoRoot, [string]$ArtifactsDir, [string]$Mode, [string]$ReportPath)
    $script = Join-Path $RepoRoot 'packaging\release\release-check.mjs'
    if (-not (Test-Path -LiteralPath $script -PathType Leaf)) { throw "缺少发行回读脚本：$script" }
    $node = (Get-Command node -ErrorAction Stop).Source
    $args = @($script, 'artifacts', '--platform', 'windows', '--arch', 'x64', '--dir', $ArtifactsDir, '--mode', $Mode, '--report', $ReportPath)
    $envOverrides = $null
    if ($Mode -eq 'test') {
        # 测试模式显式清掉正式发布变量，避免外部环境影响本地候选包回读。
        $envOverrides = @{}
        foreach ($key in @('RUNBA_FORMAL_RELEASE_AUTHORIZATION', 'RUNBA_MARKET_URL', 'RUNBA_MARKET_PUBLIC_KEY', 'RUNBA_MARKET_PUBLIC_KEY_SHA256', 'RUNBA_UPDATE_URL', 'RUNBA_UPDATE_PUBLIC_KEY', 'RUNBA_WINDOWS_SIGN_SUBJECT', 'RUNBA_WINDOWS_SIGN_THUMBPRINT')) {
            $envOverrides[$key] = $null
        }
    }
    return Invoke-ExternalCapture -FilePath $node -Arguments $args -TimeoutMs 60000 -WorkingDirectory $RepoRoot -EnvOverrides $envOverrides
}
