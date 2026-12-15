#requires -Version 7.0
# @author kongweiguang
<#
P26t 独立试用入口本地验证（PowerShell 7）。
只读当前 dist/windows-x64 与 dist/developer，在系统临时目录含空格中文路径中构建
独立试用目录，并用私有桌面/Job 验证双击入口、隐藏启动、重复启动、插件中心测试市场
加载、退出、含用户文件时的更新保留、损坏输入拒绝与路径越界拒绝。
不触碰真实桌面、系统剪贴板、注册表、系统跟踪、正式用户数据、target/soak 或网络。
#>

param(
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
$script:CmdExe = Join-Path $env:SystemRoot 'System32\cmd.exe'
$script:Utf8NoBom = New-Object System.Text.UTF8Encoding($false)
$script:TempRoot = Join-Path ([System.IO.Path]::GetTempPath()) ('Runba 预览 测试 ' + $PID + '-' + [Guid]::NewGuid().ToString('N').Substring(0, 8))
$script:Checks = [System.Collections.Generic.List[object]]::new()
$script:Processes = [System.Collections.Generic.List[object]]::new()
$script:Desktop = $null
$script:DesktopName = ''
$script:DesktopBefore = ''
$script:ChildEnv = @{}
$script:LogDir = ''
$script:LogCounter = 0
$script:PwshProfile = 'runba-preview'
$script:ExpectedPluginIds = @('runba.calculator', 'runba.clipboard', 'runba.code-helper', 'runba.json-editor', 'runba.password', 'runba.qrcode')

# 输出并记录单项检查结果，失败时抛出含具体信息的中文断言，便于定位与写入报告。
function Add-PreviewCheck([string]$Name, [bool]$Pass, [string]$Detail) {
    $script:Checks.Add([ordered]@{ name = $Name; pass = $Pass; detail = $Detail })
    if ($Pass) {
        Write-Host "PASS $Name：$Detail"
    } else {
        Write-Host "FAIL $Name：$Detail"
        throw "检查失败 $Name：$Detail"
    }
}

# 计算文本 SHA-256 小写值，用于公开测试公钥与内容比对。
function Get-PreviewBytesSha256([byte[]]$Bytes) {
    $sha = [System.Security.Cryptography.SHA256]::Create()
    try { return ([BitConverter]::ToString($sha.ComputeHash($Bytes)) -replace '-', '').ToLowerInvariant() } finally { $sha.Dispose() }
}

# 读取 UTF-8 JSON，统一用于清单、缓存目录与测试市场核对。
function Read-PreviewJson([string]$Path) {
    return ([System.IO.File]::ReadAllText($Path, [System.Text.Encoding]::UTF8) | ConvertFrom-Json -Depth 40)
}

# 写 UTF-8 无 BOM 文本，测试夹具与报告保持稳定编码。
function Write-PreviewUtf8([string]$Path, [string]$Text) {
    $parent = Split-Path -Parent $Path
    if ($parent -and -not (Test-Path -LiteralPath $parent)) { [void](New-Item -ItemType Directory -Path $parent -Force) }
    [System.IO.File]::WriteAllText($Path, $Text, $script:Utf8NoBom)
}

# 返回临时日志路径，每次启动/状态查询使用独立 stdout/stderr，避免并发覆写。
function New-PreviewLogPair([string]$Name) {
    $script:LogCounter++
    $stem = '{0:D3}-{1}' -f $script:LogCounter, $Name
    return [pscustomobject]@{
        Stdout = Join-Path $script:LogDir ($stem + '.stdout.log')
        Stderr = Join-Path $script:LogDir ($stem + '.stderr.log')
    }
}

# 构造子进程环境隔离快照：移除可能影响正式目录/正式市场的 RUNBA_* 环境变量，
# 把用户目录与 TEMP 指向本次沙箱，并故意注入无效市场环境变量验证 --test-market 不受其影响。
function New-PreviewChildEnvironment([string]$SandboxRoot) {
    $overrides = @{}
    foreach ($name in @([Environment]::GetEnvironmentVariables('Process').Keys)) {
        if ([string]$name -like 'RUNBA_*') { $overrides[[string]$name] = $null }
    }
    $profileDir = Join-Path $SandboxRoot 'Profile'
    $roaming = Join-Path $SandboxRoot 'Roaming'
    $local = Join-Path $SandboxRoot 'Local'
    $temp = Join-Path $SandboxRoot 'Temp'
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
    $overrides['RUNBA_PREVIEW_NO_PAUSE'] = '1'
    $overrides['RUNBA_MARKET_URL'] = 'http://127.0.0.1:9/never-used'
    $overrides['RUNBA_MARKET_PUBLIC_KEY'] = 'invalid-test-placeholder-key'
    return $overrides
}

# 在私有桌面启动子进程并加入独立 Job；环境改动只围绕创建调用短暂生效后恢复，
# 不修改系统/用户环境，也不经当前真实桌面创建窗口。
function Start-PreviewChild([string]$ExePath, [string[]]$Arguments, [string]$WorkingDirectory, [string]$StdoutPath, [string]$StderrPath, [hashtable]$EnvOverrides) {
    $old = @{}
    try {
        foreach ($key in $EnvOverrides.Keys) {
            $old[$key] = [Environment]::GetEnvironmentVariable([string]$key, 'Process')
            $value = $EnvOverrides[$key]
            if ($null -eq $value) {
                [Environment]::SetEnvironmentVariable([string]$key, $null, 'Process')
            } else {
                [Environment]::SetEnvironmentVariable([string]$key, [string]$value, 'Process')
            }
        }
        $proc = [RunbaP25.Native]::LaunchOnDesktop($script:DesktopName, $ExePath, [string[]]$Arguments, $WorkingDirectory, $StdoutPath, $StderrPath)
    } finally {
        foreach ($key in $EnvOverrides.Keys) {
            [Environment]::SetEnvironmentVariable([string]$key, $old[$key], 'Process')
        }
    }
    $script:Processes.Add($proc)
    return $proc
}

# 在私有桌面同步执行短命令并回收自有 Job/句柄，返回退出码与重定向输出。
function Invoke-PreviewChild([string]$ExePath, [string[]]$Arguments, [string]$WorkingDirectory, [int]$TimeoutMs = 30000, [hashtable]$EnvOverrides = $null) {
    if ($null -eq $EnvOverrides) { $EnvOverrides = $script:ChildEnv }
    $logs = New-PreviewLogPair 'child'
    $proc = Start-PreviewChild $ExePath $Arguments $WorkingDirectory $logs.Stdout $logs.Stderr $EnvOverrides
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

# 通过预览入口批处理执行一次命令；测试始终在私有桌面与沙箱环境中运行。
function Invoke-PreviewEntry([string]$TrialRoot, [string[]]$EntryArguments, [int]$TimeoutMs = 30000) {
    $args = @('/d', '/c', ((@('Runba-Preview.cmd') + $EntryArguments) -join ' '))
    return Invoke-PreviewChild $script:CmdExe $args $TrialRoot $TimeoutMs $script:ChildEnv
}

# 调用便携副本自带 CLI 查询试用 profile 状态；用于轮询隐藏进程是否就绪。
function Get-PreviewStatus([string]$TrialRoot) {
    $runba = Join-Path $TrialRoot 'app\runba.exe'
    $res = Invoke-PreviewChild $runba @('status', '--profile', $script:PwshProfile) (Join-Path $TrialRoot 'app') 12000 $script:ChildEnv
    $status = $null
    if ($res.ExitCode -eq 0) {
        try { $status = $res.Stdout | ConvertFrom-Json -Depth 20 } catch { $status = $null }
    }
    return [pscustomobject]@{ Result = $res; Status = $status }
}

# 轮询状态直到谓词成立；进程提前退出或超时都给出 stderr/state 诊断信息。
function Wait-PreviewStatus([string]$TrialRoot, [scriptblock]$Predicate, [int]$TimeoutSeconds = 35, [string]$Label = '状态就绪') {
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
    throw "等待$Label 超时：$last"
}

# 读取隔离试用根下插件注册表并返回已安装插件数量；文件不存在视为 0 个。
function Get-PreviewPluginCount([string]$Workspace) {
    $path = Join-Path $Workspace 'runba-test\data\plugins\registry.json'
    if (-not (Test-Path -LiteralPath $path -PathType Leaf)) { return 0 }
    $registry = Read-PreviewJson $path
    if ($null -eq $registry.plugins) { return 0 }
    return @($registry.plugins.PSObject.Properties).Count
}

# 等待插件中心在隔离缓存中提交包含六款测试市场插件的目录；返回缓存状态与目录对象。
function Wait-PreviewMarketCatalog([string]$Workspace, [int]$TimeoutSeconds = 20) {
    $cacheDir = Join-Path $Workspace 'runba-test\cache\plugin-center'
    $statePath = Join-Path $cacheDir 'state.json'
    $catalogPath = Join-Path $cacheDir 'catalog.json'
    $deadline = (Get-MonotonicSeconds) + $TimeoutSeconds
    while ((Get-MonotonicSeconds) -lt $deadline) {
        if ((Test-Path -LiteralPath $statePath -PathType Leaf) -and (Test-Path -LiteralPath $catalogPath -PathType Leaf)) {
            try {
                $state = Read-PreviewJson $statePath
                $catalog = Read-PreviewJson $catalogPath
                if (-not [string]::IsNullOrWhiteSpace([string]$state.cacheGeneration) -and @($catalog.plugins).Count -eq 6) {
                    return [pscustomobject]@{ State = $state; Catalog = $catalog; CatalogPath = $catalogPath; StatePath = $statePath }
                }
            } catch { }
        }
        Start-Sleep -Milliseconds 250
    }
    throw '等待插件中心写入六款测试市场目录缓存超时'
}

# 在私有桌面点击品牌菜单打开插件中心窗口，只操作自有 PID 的窗口，不触碰真实桌面。
function Open-PreviewPluginCenter([object]$Desktop, [uint32]$HostPid) {
    $launcher = Get-DesktopWindowByTitle -Desktop $Desktop -ProcessId $HostPid -Title 'Runba' -TimeoutSeconds 12
    if ($null -eq $launcher) { throw '未找到私有桌面中的 Runba 主窗口' }
    $logicalWidth = [double]$launcher.ClientWidth / [double]$launcher.Scale
    Invoke-WindowClick -Window $launcher -LogicalX ($logicalWidth - 35.0) -LogicalY 35.0
    Start-Sleep -Milliseconds 220
    Send-WindowKey -Window $launcher -VirtualKey 0x0D -WaitMs 180
    $center = Get-DesktopWindowByTitle -Desktop $Desktop -ProcessId $HostPid -Title 'Runba 插件中心' -TimeoutSeconds 12
    if ($null -eq $center) { throw '插件中心窗口未打开' }
    return $center
}

# 核对生成/更新的试用目录：受管文件摘要、无预装、测试市场标记、公开测试公钥与无私钥材料。
function Test-PreviewDirectoryContent([string]$TrialRoot) {
    $manifestPath = Join-Path $TrialRoot 'preview-manifest.json'
    if (-not (Test-Path -LiteralPath $manifestPath -PathType Leaf)) { return '缺少 preview-manifest.json' }
    $manifest = Read-PreviewJson $manifestPath
    if ([bool]$manifest.testOnly -ne $true -or [bool]$manifest.official -ne $false -or [bool]$manifest.formalTrust -ne $false) {
        return '清单测试/正式信任标记不正确'
    }
    if ([string]$manifest.profile -ne $script:PwshProfile -or [string]$manifest.testKeyIdHex -ne 'D5BE4E41EF38FB79') {
        return '清单 profile 或测试密钥标识不正确'
    }
    if (@($manifest.files).Count -ne 21) { return "受管文件数不是 21：$(@($manifest.files).Count)" }
    foreach ($entry in @($manifest.files)) {
        $rel = [string]$entry.path
        if ($rel.StartsWith('workspace/')) { return '清单不应包含 workspace 路径' }
        $full = Join-Path $TrialRoot ($rel -replace '/', '\')
        if (-not (Test-Path -LiteralPath $full -PathType Leaf)) { return "缺少受管文件 $rel" }
        $hash = (Get-FileHash -LiteralPath $full -Algorithm SHA256).Hash.ToLowerInvariant()
        if ($hash -ne ([string]$entry.sha256).ToLowerInvariant()) { return "受管文件摘要不符 $rel" }
    }
    $appFiles = @(Get-ChildItem -LiteralPath (Join-Path $TrialRoot 'app') -Recurse -File -Force | ForEach-Object { $_.Name } | Sort-Object)
    $expectedApp = @(@('README.txt', 'Runba.portable', 'SHA256SUMS.txt', 'runba-script-worker.exe', 'runba-plugin-host.exe', 'runba.exe') | Sort-Object)
    if (($appFiles -join '|') -ne ($expectedApp -join '|')) { return "程序目录文件与白名单不符：$($appFiles -join ',')" }
    if ((Get-Item -LiteralPath (Join-Path $TrialRoot 'app\Runba.portable') -Force).Length -ne 0) { return 'Runba.portable 不是空文件' }
    $market = Read-PreviewJson (Join-Path $TrialRoot 'market\test-market.json')
    if ([bool]$market.testOnly -ne $true -or [bool]$market.official -ne $false -or [string]$market.keyIdHex -ne 'D5BE4E41EF38FB79') {
        return '测试市场标记或测试密钥标识不正确'
    }
    if (@($market.artifacts).Count -ne 6) { return '测试市场不是六个包' }
    $sums = Read-PreviewJson (Join-Path $script:RepoRoot 'dist\developer\verification.json')
    if ([bool]$sums.market.testOnly -ne $true -or [bool]$sums.market.official -ne $false -or [bool]$sums.market.signatureVerified -ne $true) {
        return '来源验证报告不再标记测试市场'
    }
    $keyLines = @([System.IO.File]::ReadAllLines((Join-Path $TrialRoot 'market\public-key.txt'), [System.Text.Encoding]::UTF8) | Where-Object { $_.Trim() -ne '' })
    if ($keyLines.Count -ne 2) { return '测试公钥格式行数不正确' }
    $blob = [Convert]::FromBase64String($keyLines[1].Trim())
    if ($blob.Length -ne 42) { return '测试公钥长度不正确' }
    $pubBytes = New-Object byte[] 32
    [Array]::Copy($blob, 10, $pubBytes, 0, 32)
    if ((Get-PreviewBytesSha256 $pubBytes) -ne [string]$manifest.testKeyFingerprintSha256) { return '测试公钥指纹与清单不符' }
    $fingerprints = @([System.IO.File]::ReadAllLines((Join-Path $script:RepoRoot 'packaging\test-key-fingerprints.txt'), [System.Text.Encoding]::UTF8) |
        ForEach-Object { $_.Trim().ToLowerInvariant() } | Where-Object { $_ -ne '' -and -not $_.StartsWith('#') })
    if ($fingerprints -notcontains [string]$manifest.testKeyFingerprintSha256) { return '测试公钥不在公开测试密钥清单' }
    foreach ($file in @(Get-ChildItem -LiteralPath $TrialRoot -Recurse -File -Force | Where-Object { $_.Extension -in @('.json', '.txt', '.md', '.minisig', '.ps1', '.cmd') })) {
        if ($file.Length -gt 2097152) { continue }
        $text = [System.IO.File]::ReadAllText($file.FullName, [System.Text.Encoding]::UTF8)
        if ($text -match '-----BEGIN [A-Z0-9 ]*PRIVATE KEY-----') { return "发现私钥标记：$($file.FullName)" }
        if ($file.Name -match '(?i)\.(pem|key|p12|pfx|seed|secret)$') { return "发现疑似密钥文件：$($file.FullName)" }
    }
    $catalogText = [System.IO.File]::ReadAllText((Join-Path $TrialRoot 'market\catalog.json'), [System.Text.Encoding]::UTF8)
    $urls = [regex]::Matches($catalogText, 'https://[^"]+') | ForEach-Object { $_.Value }
    foreach ($url in $urls) {
        if (-not $url.StartsWith('https://cdn.runba.test/')) { return "测试目录含非测试域 URL：$url" }
    }
    return 'ok'
}

# 运行准备脚本并返回退出码/stdout/stderr；始终在私有桌面执行，不写当前真实桌面。
function Invoke-PrepareForTest([string]$OutDirArg, [string]$WinArg = '', [string]$DevArg = '') {
    $args = @('-NoProfile', '-File', $script:PrepareScript, '-OutDir', $OutDirArg)
    if ($WinArg -ne '') { $args += @('-WindowsDistDir', $WinArg) }
    if ($DevArg -ne '') { $args += @('-DeveloperDistDir', $DevArg) }
    return Invoke-PreviewChild $script:PwshExe $args $script:RepoRoot 120000 $script:ChildEnv
}

# 创建含额外越界条目的 ZIP 副本；仅供负向测试证明解包器拒绝路径穿越。
function New-PreviewZipWithExtraEntry([string]$SourceZip, [string]$DestZip, [string]$ExtraName, [string]$ExtraText) {
    Copy-Item -LiteralPath $SourceZip -Destination $DestZip -Force
    $stream = [System.IO.File]::Open($DestZip, [System.IO.FileMode]::Open, [System.IO.FileAccess]::ReadWrite, [System.IO.FileShare]::None)
    try {
        $zip = [System.IO.Compression.ZipArchive]::new($stream, [System.IO.Compression.ZipArchiveMode]::Update, $false)
        try {
            $entry = $zip.CreateEntry($ExtraName)
            $writer = [System.IO.StreamWriter]::new($entry.Open(), [System.Text.Encoding]::UTF8)
            try { $writer.Write($ExtraText) } finally { $writer.Dispose() }
        } finally { $zip.Dispose() }
    } finally { $stream.Dispose() }
}

# 创建含便携白名单六项和额外穿越条目的最小 ZIP；其余内容无需真实二进制，路径校验应先行拒绝。
function New-PreviewSyntheticPortableZip([string]$DestZip, [string]$ExtraName) {
    $stream = [System.IO.File]::Open($DestZip, [System.IO.FileMode]::CreateNew, [System.IO.FileAccess]::ReadWrite, [System.IO.FileShare]::None)
    try {
        $zip = [System.IO.Compression.ZipArchive]::new($stream, [System.IO.Compression.ZipArchiveMode]::Create, $false)
        try {
            foreach ($name in @('runba.exe', 'runba-script-worker.exe', 'runba-plugin-host.exe', 'Runba.portable', 'README.txt', 'SHA256SUMS.txt', $ExtraName)) {
                $entry = $zip.CreateEntry($name)
                $output = $entry.Open()
                try {
                    if ($name -notin @('Runba.portable', $ExtraName)) {
                        $bytes = [System.Text.Encoding]::ASCII.GetBytes('fixture')
                        $output.Write($bytes, 0, $bytes.Length)
                    }
                } finally { $output.Dispose() }
            }
        } finally { $zip.Dispose() }
    } finally { $stream.Dispose() }
}

# 主验证流程：构建中文路径副本、损坏输入拒绝、私有桌面完整使用流程与更新保留。
function Invoke-PreviewTests {
    [void](New-Item -ItemType Directory -Path $script:TempRoot -Force)
    $script:LogDir = Join-Path $script:TempRoot 'logs'
    [void](New-Item -ItemType Directory -Path $script:LogDir -Force)
    $script:ChildEnv = New-PreviewChildEnvironment (Join-Path $script:TempRoot 'sandbox')
    $script:DesktopBefore = [RunbaP25.Native]::GetCurrentDesktopName()
    $script:DesktopName = 'RunbaPreview-' + $PID + '-' + [Guid]::NewGuid().ToString('N').Substring(0, 8)
    $script:Desktop = [RunbaP25.Native]::CreatePrivateDesktop($script:DesktopName)
    Add-PreviewCheck 'private_desktop_created_without_switch' ([RunbaP25.Native]::GetCurrentDesktopName() -eq $script:DesktopBefore) "desktop=$($script:DesktopName) current=$($script:DesktopBefore)"

    $trialRoot = Join-Path $script:TempRoot '输出 目录 试用 副本'
    $build = Invoke-PrepareForTest $trialRoot
    Add-PreviewCheck 'build_preview_with_spaces_chinese_path' ($build.ExitCode -eq 0 -and (Test-Path -LiteralPath (Join-Path $trialRoot 'preview-manifest.json'))) "exit=$($build.ExitCode) out=$trialRoot"
    if ($build.ExitCode -ne 0) { throw "构建失败：$($build.Stderr.Trim()) $($build.Stdout.Trim())" }
    $contentCheck = Test-PreviewDirectoryContent $trialRoot
    Add-PreviewCheck 'preview_manifest_test_only_six_market_no_keys_no_preinstall' ($contentCheck -eq 'ok') $contentCheck
    Add-PreviewCheck 'workspace_not_created_by_build' (-not (Test-Path -LiteralPath (Join-Path $trialRoot 'workspace'))) '构建后不应预置用户数据目录'
    $builtManifest = Read-PreviewJson (Join-Path $trialRoot 'preview-manifest.json')
    $manifestEntry = $builtManifest.sourceArtifacts
    Add-PreviewCheck 'source_artifacts_reused_by_current_checksums' (
        ([string]$manifestEntry.windowsPortableZip.sha256 -eq (Get-Sha256Hex (Join-Path $script:RepoRoot 'dist\windows-x64\Runba-1.0.0-windows-x64-portable.zip'))) -and
        ([string]$manifestEntry.offlineTestMarketZip.sha256 -eq (Get-Sha256Hex (Join-Path $script:RepoRoot 'dist\developer\runba-offline-test-market-1.0.0.zip')))
    ) '预览清单记录当前适配产物摘要'

    # 1. 已有未知文件的输出目录不得被覆盖。
    $existingDir = Join-Path $script:TempRoot '已有 文件 目录'
    [void](New-Item -ItemType Directory -Path $existingDir -Force)
    $userKeep = Join-Path $existingDir '我的文件.txt'
    Write-PreviewUtf8 $userKeep 'KEEP-ME'
    $conflictFresh = Invoke-PrepareForTest $existingDir
    $contentAfterConflict = [System.IO.File]::ReadAllText($userKeep, [System.Text.Encoding]::UTF8)
    Add-PreviewCheck 'existing_non_preview_directory_not_overwritten' (
        $conflictFresh.ExitCode -ne 0 -and $contentAfterConflict -eq 'KEEP-ME' -and
        -not (Test-Path -LiteralPath (Join-Path $existingDir 'preview-manifest.json')) -and
        -not (Test-Path -LiteralPath (Join-Path $existingDir 'app'))
    ) "exit=$($conflictFresh.ExitCode)"

    # 2. 损坏输入：校验和不匹配、损坏 ZIP、ZIP 路径穿越、测试市场路径越界均拒绝且不产出目录。
    $badWinSums = Join-Path $script:TempRoot '损坏 校验和 Windows'
    [void](New-Item -ItemType Directory -Path $badWinSums -Force)
    Write-PreviewUtf8 (Join-Path $badWinSums 'Runba-1.0.0-windows-x64-portable.zip') 'broken-zip'
    Write-PreviewUtf8 (Join-Path $badWinSums 'SHA256SUMS.txt') (('0' * 64) + '  Runba-1.0.0-windows-x64-portable.zip' + [Environment]::NewLine)
    $badOut1 = Join-Path $script:TempRoot '不应创建 1'
    $resBadWin = Invoke-PrepareForTest $badOut1 $badWinSums
    Add-PreviewCheck 'corrupt_windows_sha256sums_rejected' ($resBadWin.ExitCode -ne 0 -and -not (Test-Path -LiteralPath $badOut1) -and ($resBadWin.Stderr + $resBadWin.Stdout) -match 'SHA-256|校验和') "exit=$($resBadWin.ExitCode)"

    $badDev = Join-Path $script:TempRoot '损坏 校验和 Developer'
    [void](New-Item -ItemType Directory -Path $badDev -Force)
    Write-PreviewUtf8 (Join-Path $badDev 'runba-offline-test-market-1.0.0.zip') 'broken-market'
    Write-PreviewUtf8 (Join-Path $badDev 'SHA256SUMS') (('0' * 64) + '  runba-offline-test-market-1.0.0.zip' + [Environment]::NewLine)
    $badOut2 = Join-Path $script:TempRoot '不应创建 2'
    $resBadDev = Invoke-PrepareForTest $badOut2 '' $badDev
    Add-PreviewCheck 'corrupt_developer_sha256sums_rejected' ($resBadDev.ExitCode -ne 0 -and -not (Test-Path -LiteralPath $badOut2) -and ($resBadDev.Stderr + $resBadDev.Stdout) -match 'SHA-256|校验和') "exit=$($resBadDev.ExitCode)"

    $zipSlipWin = Join-Path $script:TempRoot '损坏 路径穿越 Windows'
    [void](New-Item -ItemType Directory -Path $zipSlipWin -Force)
    $syntheticZip = Join-Path $zipSlipWin 'Runba-1.0.0-windows-x64-portable.zip'
    New-PreviewSyntheticPortableZip $syntheticZip '../escape-portable.txt'
    $winManifestText = [System.IO.File]::ReadAllText((Join-Path $script:RepoRoot 'dist\windows-x64\Runba-1.0.0-windows-x64-manifest.json'), [System.Text.Encoding]::UTF8)
    $winManifestObj = $winManifestText | ConvertFrom-Json -Depth 30
    $winManifestObj.artifacts.portableZip.sha256 = Get-Sha256Hex $syntheticZip
    $winManifestObj.artifacts.portableZip.size = (Get-Item -LiteralPath $syntheticZip -Force).Length
    Write-PreviewUtf8 (Join-Path $zipSlipWin 'Runba-1.0.0-windows-x64-manifest.json') (($winManifestObj | ConvertTo-Json -Depth 30) + [Environment]::NewLine)
    Write-PreviewUtf8 (Join-Path $zipSlipWin 'SHA256SUMS.txt') ((Get-Sha256Hex $syntheticZip) + '  Runba-1.0.0-windows-x64-portable.zip' + [Environment]::NewLine)
    $badOut3 = Join-Path $script:TempRoot '不应创建 3'
    $resZipSlip = Invoke-PrepareForTest $badOut3 $zipSlipWin
    $escapedPortable = Join-Path $script:TempRoot 'escape-portable.txt'
    Add-PreviewCheck 'portable_zip_traversal_rejected_without_escape' (
        $resZipSlip.ExitCode -ne 0 -and -not (Test-Path -LiteralPath $badOut3) -and -not (Test-Path -LiteralPath $escapedPortable) -and
        ($resZipSlip.Stderr + $resZipSlip.Stdout) -match '越界|不得|反斜杠|父|\.\.|条目'
    ) "exit=$($resZipSlip.ExitCode)"

    $zipSlipMarket = Join-Path $script:TempRoot '损坏 路径穿越 Market'
    [void](New-Item -ItemType Directory -Path $zipSlipMarket -Force)
    $marketZipName = 'runba-offline-test-market-1.0.0.zip'
    $maliciousMarketZip = Join-Path $zipSlipMarket $marketZipName
    New-PreviewZipWithExtraEntry (Join-Path $script:RepoRoot ('dist\developer\' + $marketZipName)) $maliciousMarketZip 'runba-offline-test-market-1.0.0/../escape-market.txt' 'escape'
    $marketHash = Get-Sha256Hex $maliciousMarketZip
    $marketSize = (Get-Item -LiteralPath $maliciousMarketZip -Force).Length
    $devManifestObj = [System.IO.File]::ReadAllText((Join-Path $script:RepoRoot 'dist\developer\MANIFEST.json'), [System.Text.Encoding]::UTF8) | ConvertFrom-Json -Depth 40
    $devVerifyObj = [System.IO.File]::ReadAllText((Join-Path $script:RepoRoot 'dist\developer\verification.json'), [System.Text.Encoding]::UTF8) | ConvertFrom-Json -Depth 40
    $devManifestObj.offlineTestMarket.archive.sha256 = $marketHash
    $devManifestObj.offlineTestMarket.archive.size = $marketSize
    $devVerifyObj.market.archive.sha256 = $marketHash
    $devVerifyObj.market.archive.size = $marketSize
    $devManifestPath = Join-Path $zipSlipMarket 'MANIFEST.json'
    $devVerifyPath = Join-Path $zipSlipMarket 'verification.json'
    Write-PreviewUtf8 $devManifestPath (($devManifestObj | ConvertTo-Json -Depth 40) + [Environment]::NewLine)
    Write-PreviewUtf8 $devVerifyPath (($devVerifyObj | ConvertTo-Json -Depth 40) + [Environment]::NewLine)
    Write-PreviewUtf8 (Join-Path $zipSlipMarket 'SHA256SUMS') ((
        (Get-Sha256Hex $devManifestPath) + '  MANIFEST.json' + [Environment]::NewLine +
        (Get-Sha256Hex $devVerifyPath) + '  verification.json' + [Environment]::NewLine +
        $marketHash + '  ' + $marketZipName + [Environment]::NewLine))
    $badOut4 = Join-Path $script:TempRoot '不应创建 4'
    $resMarketSlip = Invoke-PrepareForTest $badOut4 '' $zipSlipMarket
    $escapedMarket = Join-Path $script:TempRoot 'escape-market.txt'
    Add-PreviewCheck 'market_zip_traversal_rejected_without_escape' (
        $resMarketSlip.ExitCode -ne 0 -and -not (Test-Path -LiteralPath $badOut4) -and -not (Test-Path -LiteralPath $escapedMarket) -and
        ($resMarketSlip.Stderr + $resMarketSlip.Stdout) -match '越界|不得|反斜杠|父|\.\.|条目'
    ) "exit=$($resMarketSlip.ExitCode)"

    # 3. 启动前损坏载荷拒绝：不改写 workspace 也不回落正式目录。
    $workspace = Join-Path $trialRoot 'workspace'
    $catalogPath = Join-Path $trialRoot 'market\catalog.json'
    $catalogBackup = [System.IO.File]::ReadAllBytes($catalogPath)
    [System.IO.File]::WriteAllBytes($catalogPath, [System.Text.Encoding]::UTF8.GetBytes('{"corrupted":true}'))
    $corruptStart = Invoke-PreviewEntry $trialRoot @('--hidden') 20000
    [System.IO.File]::WriteAllBytes($catalogPath, $catalogBackup)
    Add-PreviewCheck 'corrupt_catalog_rejected_before_launch' (
        $corruptStart.ExitCode -ne 0 -and ($corruptStart.Stderr + $corruptStart.Stdout) -match 'market/catalog\.json' -and
        -not (Test-Path -LiteralPath $workspace)
    ) "exit=$($corruptStart.ExitCode)"
    $manifestPath = Join-Path $trialRoot 'preview-manifest.json'
    $manifestBackup = [System.IO.File]::ReadAllBytes($manifestPath)
    [System.IO.File]::WriteAllBytes($manifestPath, [System.Text.Encoding]::UTF8.GetBytes('{not-json'))
    $corruptManifestStart = Invoke-PreviewEntry $trialRoot @('--hidden') 20000
    [System.IO.File]::WriteAllBytes($manifestPath, $manifestBackup)
    Add-PreviewCheck 'corrupt_manifest_rejected_before_launch' (
        $corruptManifestStart.ExitCode -ne 0 -and ($corruptManifestStart.Stderr + $corruptManifestStart.Stdout) -match 'preview-manifest\.json|JSON' -and
        -not (Test-Path -LiteralPath $workspace)
    ) "exit=$($corruptManifestStart.ExitCode)"

    # P26t2 回归：把 9 个必需条目前缀改为大写 APP/、MARKET/（其余 9 个载荷仍小写），
    # 同时损坏必需文件 market/catalog.json；旧实现会按小写键通过必需项检查、用大小写敏感
    # 前缀跳过这 9 条并用剩余 9 条满足数量，导致入口继续启动宿主。这里必须在启动
    # runba.exe 前非零退出且不创建 workspace。
    $caseManifestBackup = [System.IO.File]::ReadAllBytes($manifestPath)
    $caseCatalogBackup = [System.IO.File]::ReadAllBytes($catalogPath)
    $caseCatalogSha = (Get-FileHash -LiteralPath $catalogPath -Algorithm SHA256).Hash.ToLowerInvariant()
    $caseManifest = Read-PreviewJson $manifestPath
    $caseRequired = @(
        'app/runba.exe',
        'app/runba-script-worker.exe',
        'app/runba-plugin-host.exe',
        'app/Runba.portable',
        'app/SHA256SUMS.txt',
        'market/catalog.json',
        'market/catalog.json.minisig',
        'market/public-key.txt',
        'market/test-market.json'
    )
    $caseChanged = 0
    foreach ($entry in @($caseManifest.files)) {
        $rel = [string]$entry.path
        if ($caseRequired -ccontains $rel) {
            if ($rel.StartsWith('app/', [System.StringComparison]::Ordinal)) {
                $entry.path = 'APP/' + $rel.Substring(4)
            } elseif ($rel.StartsWith('market/', [System.StringComparison]::Ordinal)) {
                $entry.path = 'MARKET/' + $rel.Substring(7)
            }
            $caseChanged++
        }
    }
    if ($caseChanged -ne 9) { throw "大小写变体回归夹具应改写 9 个必需条目，实际 $caseChanged" }
    Write-PreviewUtf8 $manifestPath (($caseManifest | ConvertTo-Json -Depth 12) + [Environment]::NewLine)
    Write-PreviewUtf8 $catalogPath '{"caseVariantCorrupted":true}'
    $caseVariantStart = Invoke-PreviewEntry $trialRoot @('--hidden') 15000
    [System.IO.File]::WriteAllBytes($manifestPath, $caseManifestBackup)
    [System.IO.File]::WriteAllBytes($catalogPath, $caseCatalogBackup)
    Add-PreviewCheck 'uppercase_required_paths_with_corrupt_required_file_blocked_before_launch' (
        $caseVariantStart.Exited -and $caseVariantStart.ExitCode -ne 0 -and
        -not (Test-Path -LiteralPath $workspace) -and
        ($caseVariantStart.Stderr + $caseVariantStart.Stdout) -match 'preview-manifest\.json' -and
        (Get-FileHash -LiteralPath $catalogPath -Algorithm SHA256).Hash.ToLowerInvariant() -eq $caseCatalogSha
    ) "exit=$($caseVariantStart.ExitCode) exited=$($caseVariantStart.Exited)"

    # 4. 隐藏启动：验证独立 profile/Test 隔离布局、无预装、无正式目录写入。
    $hostLogs = New-PreviewLogPair 'host1'
    $hostProc = Start-PreviewChild $script:CmdExe @('/d', '/c', 'Runba-Preview.cmd --hidden') $trialRoot $hostLogs.Stdout $hostLogs.Stderr $script:ChildEnv
    $statusHidden = Wait-PreviewStatus $trialRoot { param($s) $s.running -eq $true -and $s.profile -eq 'runba-preview' -and $s.version -eq '1.0.0' } 35 '首次隐藏启动'
    Add-PreviewCheck 'hidden_launch_status_isolated_profile' (
        $statusHidden.running -eq $true -and $statusHidden.profile -eq 'runba-preview' -and
        $statusHidden.visible -eq $false -and $statusHidden.shortcut.state -eq 'active'
    ) "pid=$($statusHidden.pid) visible=$($statusHidden.visible) shortcut=$($statusHidden.shortcut.state)"
    $hostPid = [uint32]$statusHidden.pid
    $deadline = (Get-MonotonicSeconds) + 15
    while ((Get-MonotonicSeconds) -lt $deadline) {
        if ((Test-Path -LiteralPath (Join-Path $workspace 'runba-test\data\runba.sqlite3') -PathType Leaf) -and
            (Test-Path -LiteralPath (Join-Path $workspace 'runba-test\config') -PathType Container) -and
            (Test-Path -LiteralPath (Join-Path $workspace 'runba-test\logs') -PathType Container) -and
            (Test-Path -LiteralPath (Join-Path $workspace 'apps') -PathType Container)) { break }
        Start-Sleep -Milliseconds 200
    }
    $layoutOk = (Test-Path -LiteralPath (Join-Path $workspace 'runba-test\data\runba.sqlite3') -PathType Leaf) -and
        (Test-Path -LiteralPath (Join-Path $workspace 'runba-test\config') -PathType Container) -and
        (Test-Path -LiteralPath (Join-Path $workspace 'runba-test\cache') -PathType Container) -and
        (Test-Path -LiteralPath (Join-Path $workspace 'runba-test\logs') -PathType Container) -and
        (Test-Path -LiteralPath (Join-Path $workspace 'apps') -PathType Container)
    $productionFree = (-not (Test-Path -LiteralPath (Join-Path $workspace 'runba-production'))) -and
        (-not (Test-Path -LiteralPath (Join-Path $trialRoot 'app\data'))) -and
        (-not (Test-Path -LiteralPath (Join-Path $script:ChildEnv.APPDATA 'Runba'))) -and
        (-not (Test-Path -LiteralPath (Join-Path $script:ChildEnv.LOCALAPPDATA 'Runba'))) -and
        (-not (Test-Path -LiteralPath (Join-Path $script:ChildEnv.USERPROFILE 'AppData\Roaming\Runba')))
    Add-PreviewCheck 'isolated_test_storage_layout_no_production_dirs' ($layoutOk -and $productionFree) "workspace=$workspace"
    # 试用入口显式开启本机应用发现：隔离索引快照必须记录系统来源范围且有真实条目，
    # 同时沿袭 Test 隔离目录，不把索引写到正式用户目录。
    $indexSnapshotPath = Join-Path $workspace 'runba-test\data\index\apps.v1.json'
    $indexDeadline = (Get-MonotonicSeconds) + 30
    $indexSummary = $null
    while ((Get-MonotonicSeconds) -lt $indexDeadline) {
        if (Test-Path -LiteralPath $indexSnapshotPath -PathType Leaf) {
            try {
                $indexSnapshot = Read-PreviewJson $indexSnapshotPath
                $entryCount = @($indexSnapshot.payload.entries).Count
                $scopeField = $indexSnapshot.payload.PSObject.Properties['include_system_sources']
                if ($null -ne $scopeField -and [bool]$scopeField.Value -eq $true -and $entryCount -gt 0) {
                    $indexSummary = "scope=true entries=$entryCount"
                    break
                }
            } catch { }
        }
        Start-Sleep -Milliseconds 250
    }
    Add-PreviewCheck 'preview_explicitly_enables_local_app_index' ($null -ne $indexSummary) $(if ($indexSummary) { $indexSummary } else { '未观察到 include_system_sources=true 且含条目的应用索引快照' })
    Add-PreviewCheck 'fresh_start_zero_preinstalled_plugins' ((Get-PreviewPluginCount $workspace) -eq 0) '插件注册表为空'
    $appDataMarker = Join-Path $trialRoot 'app\data'
    Add-PreviewCheck 'app_payload_not_mutated_by_run' (
        -not (Test-Path -LiteralPath $appDataMarker) -and
        ((Get-FileHash -LiteralPath (Join-Path $trialRoot 'market\catalog.json') -Algorithm SHA256).Hash.ToLowerInvariant() -eq [string]($builtManifest.files | Where-Object { $_.path -eq 'market/catalog.json' }).sha256)
    ) '运行未改写市场或程序载荷'

    # 5. 重复双击/启动：第二个入口进程转发显示并退出，原 PID 不变，私有桌面出现窗口。
    $secondRes = Invoke-PreviewEntry $trialRoot @('--hidden') 15000
    Add-PreviewCheck 'second_launch_forwards_and_exits_zero' (
        $secondRes.Exited -and $secondRes.ExitCode -eq 0
    ) "exit=$($secondRes.ExitCode) stdout=$($secondRes.Stdout.Trim())"
    $statusShown = Wait-PreviewStatus $trialRoot { param($s) $s.visible -eq $true -and $s.pid -eq $hostPid } 20 '重复启动后显示'
    $window = Get-DesktopWindowByTitle -Desktop $script:Desktop -ProcessId $hostPid -Title 'Runba' -TimeoutSeconds 15
    Add-PreviewCheck 'repeat_launch_keeps_single_pid_and_shows_private_window' (
        $statusShown.pid -eq $hostPid -and $statusShown.visible -eq $true -and $null -ne $window
    ) "pid=$($statusShown.pid) window=$($window.ClientWidth)x$($window.ClientHeight)"

    # 6. 打开插件中心：测试市场签名目录刷新并缓存六款插件；不预装。
    $centerWindow = Open-PreviewPluginCenter $script:Desktop $hostPid
    $marketCache = Wait-PreviewMarketCatalog $workspace 25
    $cachedIds = @($marketCache.Catalog.plugins | ForEach-Object { [string]$_.id } | Sort-Object)
    $expectedIds = @($script:ExpectedPluginIds | Sort-Object)
    $cacheHash = (Get-FileHash -LiteralPath $marketCache.CatalogPath -Algorithm SHA256).Hash.ToLowerInvariant()
    $sourceCatalogHash = (Get-FileHash -LiteralPath (Join-Path $trialRoot 'market\catalog.json') -Algorithm SHA256).Hash.ToLowerInvariant()
    Add-PreviewCheck 'plugin_center_loads_six_test_market_packages_without_preinstall' (
        ($cachedIds -join '|') -eq ($expectedIds -join '|') -and $cacheHash -eq $sourceCatalogHash -and
        (Get-PreviewPluginCount $workspace) -eq 0 -and [bool]$marketCache.State.cacheGeneration
    ) "ids=$($cachedIds -join ',') generation=$($marketCache.State.cacheGeneration)"
    Send-WindowKey -Window $centerWindow -VirtualKey 0x1B -WaitMs 260
    Start-Sleep -Milliseconds 400

    # 7. 通过入口有序退出；状态失效、后台进程退出 0、Job 清空、桌面未切换。
    $quitRes = Invoke-PreviewEntry $trialRoot @('quit') 20000
    $hostWait = $hostProc.WaitForExit(20000)
    $hostClose = $hostProc.CloseResources()
    [void]$script:Processes.Remove($hostProc)
    $statusAfterQuit = Get-PreviewStatus $trialRoot
    Add-PreviewCheck 'entry_quit_orderly_exits_and_releases_job' (
        $quitRes.ExitCode -eq 0 -and $hostWait.Exited -and $hostWait.ExitCode -eq 0 -and
        $statusAfterQuit.Result.ExitCode -ne 0 -and $hostClose.AllClosed -and
        $quitRes.Stdout -match '已退出' -and [RunbaP25.Native]::GetCurrentDesktopName() -eq $script:DesktopBefore
    ) "quit_exit=$($quitRes.ExitCode) host_exit=$($hostWait.ExitCode) status_exit=$($statusAfterQuit.Result.ExitCode)"

    # 8. 更新保留：写入 workspace 与额外文件，篡改受管文件后更新应修复载荷且不覆盖用户文件。
    $workspaceSentinel = Join-Path $workspace 'runba-test\data\preview-user-sentinel.txt'
    $configSentinel = Join-Path $workspace 'runba-test\config\preview-user-settings.txt'
    $extraRoot = Join-Path $trialRoot '我的额外说明.txt'
    $extraApp = Join-Path $trialRoot 'app\user-extra.txt'
    $extraMarket = Join-Path $trialRoot 'market\user-extra.txt'
    Write-PreviewUtf8 $workspaceSentinel 'WORKSPACE-SENTINEL'
    Write-PreviewUtf8 $configSentinel 'CONFIG-SENTINEL'
    Write-PreviewUtf8 $extraRoot 'ROOT-EXTRA'
    Write-PreviewUtf8 $extraApp 'APP-EXTRA'
    Write-PreviewUtf8 $extraMarket 'MARKET-EXTRA'
    $cacheStateBefore = Get-Sha256Hex $marketCache.StatePath
    $sqliteHashBefore = Get-Sha256Hex (Join-Path $workspace 'runba-test\data\runba.sqlite3')
    $marketReadme = Join-Path $trialRoot 'market\README.md'
    Write-PreviewUtf8 $marketReadme 'TAMPERED-MANAGED-FILE'
    $updateRes = Invoke-PrepareForTest $trialRoot
    $updatedManifest = Read-PreviewJson $manifestPath
    $expectedReadme = ($updatedManifest.files | Where-Object { $_.path -eq 'market/README.md' }).sha256
    $preservedOk = (
        (Get-Sha256Hex $marketReadme) -eq [string]$expectedReadme -and
        [System.IO.File]::ReadAllText($workspaceSentinel, [System.Text.Encoding]::UTF8) -eq 'WORKSPACE-SENTINEL' -and
        [System.IO.File]::ReadAllText($configSentinel, [System.Text.Encoding]::UTF8) -eq 'CONFIG-SENTINEL' -and
        [System.IO.File]::ReadAllText($extraRoot, [System.Text.Encoding]::UTF8) -eq 'ROOT-EXTRA' -and
        [System.IO.File]::ReadAllText($extraApp, [System.Text.Encoding]::UTF8) -eq 'APP-EXTRA' -and
        [System.IO.File]::ReadAllText($extraMarket, [System.Text.Encoding]::UTF8) -eq 'MARKET-EXTRA' -and
        (Get-Sha256Hex $marketCache.StatePath) -eq $cacheStateBefore -and
        (Get-Sha256Hex (Join-Path $workspace 'runba-test\data\runba.sqlite3')) -eq $sqliteHashBefore
    )
    Add-PreviewCheck 'update_repairs_managed_payload_and_preserves_workspace_user_files' (
        $updateRes.ExitCode -eq 0 -and $preservedOk
    ) "exit=$($updateRes.ExitCode) detail=$($updateRes.Stderr.Trim())"

    # 9. 更新后再次使用同一目录：数据仍在、可隐藏启动并退出。
    $restartLogs = New-PreviewLogPair 'restart'
    $restartProc = Start-PreviewChild $script:CmdExe @('/d', '/c', 'Runba-Preview.cmd --hidden') $trialRoot $restartLogs.Stdout $restartLogs.Stderr $script:ChildEnv
    $statusRestart = Wait-PreviewStatus $trialRoot { param($s) $s.running -eq $true -and $s.profile -eq 'runba-preview' -and $s.visible -eq $false } 35 '更新后重启'
    $restartCheck = (
        $statusRestart.running -eq $true -and
        (Test-Path -LiteralPath $workspaceSentinel -PathType Leaf) -and
        (Test-Path -LiteralPath (Join-Path $workspace 'runba-test\data\runba.sqlite3') -PathType Leaf) -and
        (Test-Path -LiteralPath (Join-Path $workspace 'runba-test\cache\plugin-center\catalog.json') -PathType Leaf) -and
        (Get-PreviewPluginCount $workspace) -eq 0
    )
    $quit2 = Invoke-PreviewEntry $trialRoot @('quit') 20000
    $restartWait = $restartProc.WaitForExit(20000)
    $restartClose = $restartProc.CloseResources()
    [void]$script:Processes.Remove($restartProc)
    Add-PreviewCheck 'repeat_use_after_update_keeps_workspace_data' (
        $restartCheck -and $quit2.ExitCode -eq 0 -and $restartWait.Exited -and $restartWait.ExitCode -eq 0 -and $restartClose.AllClosed
    ) "pid=$($statusRestart.pid) quit_exit=$($quit2.ExitCode) host_exit=$($restartWait.ExitCode)"

    # 10. 未在旧清单管理的受管路径出现已有文件时拒绝覆盖，保持原文件与用户数据不变。
    $readmePath = Join-Path $trialRoot 'README.md'
    $manifestObj = Read-PreviewJson $manifestPath
    $manifestObj.files = @($manifestObj.files | Where-Object { [string]$_.path -ne 'README.md' })
    Write-PreviewUtf8 $manifestPath (($manifestObj | ConvertTo-Json -Depth 12) + [Environment]::NewLine)
    Write-PreviewUtf8 $readmePath 'USER-CUSTOM-README'
    $manifestHashBefore = Get-Sha256Hex $manifestPath
    $resConflictManaged = Invoke-PrepareForTest $trialRoot
    Add-PreviewCheck 'unmanaged_conflict_at_managed_path_not_overwritten' (
        $resConflictManaged.ExitCode -ne 0 -and
        [System.IO.File]::ReadAllText($readmePath, [System.Text.Encoding]::UTF8) -eq 'USER-CUSTOM-README' -and
        (Get-Sha256Hex $manifestPath) -eq $manifestHashBefore -and
        [System.IO.File]::ReadAllText($workspaceSentinel, [System.Text.Encoding]::UTF8) -eq 'WORKSPACE-SENTINEL' -and
        ($resConflictManaged.Stderr + $resConflictManaged.Stdout) -match 'README\.md'
    ) "exit=$($resConflictManaged.ExitCode)"
}

$failure = $null
try {
    Invoke-PreviewTests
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
        $script:Checks.Add([ordered]@{ name = 'private_desktop_cleanup_and_no_switch'; pass = ($desktopClosed -and $desktopUnchanged); detail = "closed=$desktopClosed before=$($script:DesktopBefore) after=$desktopAfter" })
    } else {
        Add-PreviewCheck 'private_desktop_closed_and_current_desktop_unchanged' ($desktopClosed -and $desktopUnchanged) "closed=$desktopClosed before=$($script:DesktopBefore) after=$desktopAfter"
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
        task = 'P26t-preview'
        verified = ($null -eq $failure)
        checks = @($script:Checks)
        keptTemp = $kept
        error = if ($null -ne $failure) { $failure.Exception.Message } else { $null }
    }
    if ($Report -ne '') {
        Write-PreviewUtf8 $Report (($result | ConvertTo-Json -Depth 12) + [Environment]::NewLine)
    }
    if ($null -ne $failure) {
        exit 1
    }
    Write-Host "P26t preview tests passed: $($script:Checks.Count) checks"
}
exit 0
