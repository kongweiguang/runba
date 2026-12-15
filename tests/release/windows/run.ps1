#requires -Version 7.0
# @author kongweiguang
<#
P25e Windows 成品黑盒验收（PowerShell 7）。
只读最终打包产物，以真实 runba.exe / runba-script-worker.exe / runba-plugin-host.exe 为黑盒；
在私有桌面与 Job 内运行隔离 Test 环境，支持：
  - 给定已隔离安装目录 -InstallDir；
  - 给定最终便携 ZIP -PortableZip；
  - 给定发行 v1 产物目录 -ArtifactsDir（校验后用安装包 TestMode 安装到隔离临时目录）。
解包 dist/developer 的签名测试市场，覆盖无预装、临时应用发现/拼音启动/固定重启、
六个原 ID 市场包安装与面板试用、剪贴板先授权且 Test 拒绝真实系统、本地第三方包
导入/升级/错误回滚/停用/卸载、离线重启与缓存代恢复。所有运行数据位于
target/p25/<runId> 与私有桌面；不触碰 target/soak、真实桌面/剪贴板/注册表/凭据/生产数据。
#>

param(
    [string]$RepoRoot = '',
    [string]$ArtifactsDir = '',
    [string]$InstallDir = '',
    [string]$PortableZip = '',
    [string]$TestMarketZip = '',
    [string]$Report = '',
    [string]$EvidenceDir = '',
    [ValidateSet('test', 'formal')][string]$ArtifactsMode = 'test',
    [ValidateSet('swapchain', 'default')][string]$RendererMode = 'swapchain',
    [string]$PythonExe = 'python',
    [string]$Shortcut = 'Ctrl+Alt+Shift+F10',
    [int]$StatusTimeoutSeconds = 35,
    [switch]$KeepTemp,
    [switch]$AllowScreenshotGap,
    [switch]$SkipHostUninstall
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'

. (Join-Path $PSScriptRoot 'lib\native.ps1')
. (Join-Path $PSScriptRoot 'lib\common.ps1')

# 注意：PowerShell 脚本作用域下 $Name 与 $script:Name 是同一变量，
# 不能在这里把与 param 同名的 RepoRoot / EvidenceDir / InstallDir 清空，
# 否则外部传入的 -RepoRoot / -EvidenceDir / -InstallDir 会在进入主流程前丢失。
$script:RunRoot = ''
$script:ReportPath = ''
$script:ScreenshotsDir = ''
$script:IsolatedRoot = ''
$script:InstallOwner = $false
$script:HostMode = ''
$script:Sandbox = $null
$script:Desktop = $null
$script:DesktopBefore = ''
$script:DesktopName = ''
$script:CurrentHost = $null
$script:Hosts = [System.Collections.Generic.List[object]]::new()
$script:CliEnv = @{}
$script:LauncherQuery = ''
$script:Screenshots = [System.Collections.Generic.List[object]]::new()
$script:MarketInfo = $null
$script:ArtifactInfo = $null
$script:PythonExe = $PythonExe
$script:RendererMode = $RendererMode
$script:RuntimeBases = @()
$script:ExpectedPluginOrder = @()
$script:StartedUtc = ''
$script:StartedMonotonic = 0.0
$script:ExecutionError = $null
$script:FinalCleanup = $null
$script:GivenInstallDir = ''
$script:GivenPortableZip = ''
$script:ArtifactsSourceDir = ''
$script:TestMarketZipPath = ''
$script:TestMarketExtract = ''
$script:MarketRoot = ''
$script:BinaryHashesBefore = @{}
$script:HostUninstallResult = $null
$script:LastDownloadSize = -1

# 定位主仓根目录：显式参数优先，否则从脚本位置向上查找 Cargo.toml 与桌面 crate。
function Resolve-RunbaRepoRoot {
    param([string]$Explicit)
    if ($Explicit -ne '') {
        $resolved = (Resolve-Path -LiteralPath $Explicit).Path
        if (-not (Test-Path -LiteralPath (Join-Path $resolved 'crates\desktop\Cargo.toml'))) {
            throw "指定主仓缺少 crates/desktop/Cargo.toml：$resolved"
        }
        return $resolved
    }
    $cursor = $PSScriptRoot
    for ($i = 0; $i -lt 8; $i++) {
        if ((Test-Path -LiteralPath (Join-Path $cursor 'Cargo.toml')) -and
            (Test-Path -LiteralPath (Join-Path $cursor 'crates\desktop\Cargo.toml'))) {
            return (Resolve-Path -LiteralPath $cursor).Path
        }
        $parent = Split-Path -Parent $cursor
        if ($parent -eq $cursor) { break }
        $cursor = $parent
    }
    throw '无法定位主仓根目录：请通过 -RepoRoot 指定'
}

# 确认预构建三件存在且为普通文件；验收不触发任何编译。
function Require-BinaryFile {
    param([string]$Path, [string]$Label)
    if (-not (Test-Path -LiteralPath $Path -PathType Leaf)) { throw "缺少${Label}：$Path" }
    $item = Get-Item -LiteralPath $Path -Force
    if ($item.Attributes -band [System.IO.FileAttributes]::ReparsePoint) { throw "${Label} 不能是重解析点：$Path" }
    return $item
}

# 确认宿主实际注册了全局快捷键且没有冲突提示卡；冲突卡会把首页整体下移 74px，
# 使所有固定逻辑坐标偏移，因此必须在进入交互前明确失败而不是带病继续。
function Assert-HostShortcutActive {
    param([object]$Status, [string]$Label)
    if ($null -eq $Status -or $null -eq $Status.shortcut) { throw "$Label 缺少快捷键状态字段" }
    if ([string]$Status.shortcut.state -ne 'active') {
        throw "$Label 全局快捷键未激活（requested=$([string]$Status.shortcut.requested) state=$([string]$Status.shortcut.state) reason=$([string]$Status.shortcut.reason)）；请用 -Shortcut 指定本机空闲快捷键"
    }
}

# 校验 P24w4 v2 TestMode 安装证明：六行绑定安装时 TEMP、专属隔离根、标识与数据相对目录，
# 防止仅看 MODE=TEST 字符串而漏掉旧/伪造证明；返回解析结果供报告记录。
function Assert-TestModeV2Proof {
    param([string]$ProofPath, [string]$ExpectedTemp, [string]$ExpectedDataRel = 'testdata')
    if (-not (Test-Path -LiteralPath $ProofPath -PathType Leaf)) { throw "缺少 TestMode 安装证明：$ProofPath" }
    $lines = @([System.IO.File]::ReadAllLines($ProofPath, [System.Text.Encoding]::UTF8))
    if ($lines.Count -ne 6) { throw "TestMode 证明应为 6 行 v2 格式，实际 $($lines.Count) 行：$ProofPath" }
    if ($lines[0] -ne 'RUNBA_MODE_PROOF=2' -or $lines[1] -ne 'MODE=TEST') { throw "TestMode 证明头不是 RUNBA_MODE_PROOF=2 / MODE=TEST：$ProofPath" }
    if (-not $lines[2].StartsWith('TESTTEMP=') -or -not $lines[3].StartsWith('TESTROOT=') -or -not $lines[4].StartsWith('TESTID=') -or -not $lines[5].StartsWith('TESTDATA=')) {
        throw "TestMode 证明缺少绑定字段：$ProofPath"
    }
    $proofTemp = [System.IO.Path]::GetFullPath($lines[2].Substring(9)).TrimEnd('\')
    $proofRoot = [System.IO.Path]::GetFullPath($lines[3].Substring(9)).TrimEnd('\')
    $proofId = $lines[4].Substring(7)
    $proofDataRel = $lines[5].Substring(9)
    $expectedTempFull = [System.IO.Path]::GetFullPath($ExpectedTemp).TrimEnd('\')
    if ($proofTemp -ine $expectedTempFull) { throw "TestMode 证明 TESTTEMP 与运行根不一致：$proofTemp / $expectedTempFull" }
    if ($proofId -notmatch '^[A-Za-z0-9_-]{1,64}$') { throw "TestMode 证明 TESTID 非法：$proofId" }
    if ($proofDataRel -ne $ExpectedDataRel) { throw "TestMode 证明 TESTDATA 不是约定相对目录：$proofDataRel" }
    if ([System.IO.Path]::GetDirectoryName($proofRoot) -ine $expectedTempFull) { throw "TestMode 证明 TESTROOT 不在运行根内：$proofRoot" }
    if ([System.IO.Path]::GetFileName($proofRoot) -ine "runba-isolated-$proofId") { throw "TestMode 证明 TESTROOT 命名与 TESTID 不绑定：$proofRoot / $proofId" }
    if (-not (Test-Path -LiteralPath $proofRoot -PathType Container)) { throw "TestMode 证明绑定的隔离根不存在：$proofRoot" }
    $idPath = Join-Path $proofRoot '.runba-isolation-id'
    if (-not (Test-Path -LiteralPath $idPath -PathType Leaf)) { throw "TestMode 绑定隔离根缺少标识文件：$idPath" }
    $idLines = @([System.IO.File]::ReadAllLines($idPath, [System.Text.Encoding]::UTF8))
    if ($idLines.Count -ne 2 -or $idLines[0] -ne 'RUNBA_ISOLATION_ID=2' -or $idLines[1] -ne "TOKEN=$proofId") {
        throw "TestMode 绑定隔离根标识不匹配：$idPath"
    }
    return [ordered]@{
        formatVersion = 2
        testTemp = $proofTemp
        testRoot = $proofRoot
        testId = $proofId
        testDataRel = $proofDataRel
        identityPath = $idPath
        proofPath = $ProofPath
    }
}

# 读取三件二进制信息并校验 x64 架构与版本；返回哈希供运行前后稳定性对比。
function Get-ReleaseBinaryInfo {
    param([string]$Root, [string]$Version = '', [hashtable]$ExpectedHashes = $null)
    $result = [ordered]@{ root = (Resolve-Path -LiteralPath $Root).Path; files = @(); version = ''; stableNames = @('runba.exe', 'runba-script-worker.exe', 'runba-plugin-host.exe') }
    foreach ($name in $result.stableNames) {
        $path = Join-Path $result.root $name
        $item = Require-BinaryFile -Path $path -Label "发布二进制 $name"
        $machine = Get-PeMachineHex $path
        if ($machine -ne '0x8664') { throw "$name PE 架构不是 x64：$machine" }
        $hash = Get-Sha256Hex $path
        if ($null -ne $ExpectedHashes -and $ExpectedHashes.ContainsKey($name)) {
            if ([string]$ExpectedHashes[$name] -ne $hash) { throw "$name 哈希与发行清单不一致：$hash / $($ExpectedHashes[$name])" }
        }
        $result.files += [ordered]@{ name = $name; path = $path; size = [int64]$item.Length; sha256 = $hash; peMachine = $machine; lastWriteUtc = $item.LastWriteTimeUtc.ToString('yyyy-MM-ddTHH:mm:ss.fffZ', $script:RunbaP25Invariant) }
    }
    $runbaPath = Join-Path $result.root 'runba.exe'
    if ($Version -ne '') {
        $probe = Invoke-ExternalCapture -FilePath $runbaPath -Arguments @('--version') -TimeoutMs 15000 -WorkingDirectory $result.root
        if ($probe.timedOut -or $probe.exitCode -ne 0) { throw "runba --version 失败：exit=$($probe.exitCode) stderr=$($probe.stderr.Trim())" }
        $actual = $probe.stdout.Trim()
        if ($actual -ne "runba $Version") { throw "runba --version 输出不是 runba $Version：$actual" }
        $result.version = $Version
    } else {
        $probe = Invoke-ExternalCapture -FilePath $runbaPath -Arguments @('--version') -TimeoutMs 15000 -WorkingDirectory $result.root
        if ($probe.timedOut -or $probe.exitCode -ne 0) { throw "runba --version 失败：exit=$($probe.exitCode)" }
        $actual = $probe.stdout.Trim()
        if ($actual -match '^runba\s+(\S+)$') { $result.version = $Matches[1] } else { throw "无法识别 runba --version 输出：$actual" }
    }
    return $result
}

# 校验发行 v1 目录（manifest/SHA256SUMS/三件/便携包与签名状态），返回产物信息。
function Test-ReleaseArtifactsDirectory {
    param([string]$Directory, [string]$Mode, [string]$EvidenceDir)
    $full = Assert-IsolatedInputPath -Path $Directory -Label '发行产物目录' -RepoRoot $script:RepoRoot
    if (-not (Test-Path -LiteralPath $full -PathType Container)) { throw "发行产物目录不存在：$full" }
    $manifestFiles = @(Get-ChildItem -LiteralPath $full -File -Filter '*-manifest.json')
    if ($manifestFiles.Count -ne 1) { throw "发行产物目录应恰有一个 *-manifest.json：$($manifestFiles.Count)" }
    $manifestPath = $manifestFiles[0].FullName
    $manifest = Read-JsonRetry $manifestPath
    if ([int]$manifest.schemaVersion -ne 1 -or [string]$manifest.product -ne 'Runba' -or [string]$manifest.arch -ne 'x64') {
        throw "发行清单头字段不符合发行 v1：$manifestPath"
    }
    $version = [string]$manifest.version
    if ($version -notmatch '^\d+\.\d+\.\d+$') { throw "发行清单版本非法：$version" }
    $setupPath = Join-Path $full ([string]$manifest.artifacts.setup.name)
    $portablePath = Join-Path $full ([string]$manifest.artifacts.portableZip.name)
    foreach ($pair in @(@{ path = $setupPath; label = '安装包'; entry = $manifest.artifacts.setup }, @{ path = $portablePath; label = '便携 ZIP'; entry = $manifest.artifacts.portableZip })) {
        $item = Require-BinaryFile -Path $pair.path -Label $pair.label
        if ([int64]$pair.entry.size -ne [int64]$item.Length) { throw "$($pair.label) 大小与清单不一致" }
        if ([string]$pair.entry.sha256 -ne (Get-Sha256Hex $pair.path)) { throw "$($pair.label) SHA-256 与清单不一致" }
    }
    $sumsPath = Join-Path $full 'SHA256SUMS.txt'
    if (-not (Test-Path -LiteralPath $sumsPath -PathType Leaf)) { throw "缺少 SHA256SUMS.txt：$full" }
    foreach ($line in @(Get-Content -LiteralPath $sumsPath -Encoding UTF8 | Where-Object { $_.Trim() -ne '' })) {
        if ($line -notmatch '^([0-9a-fA-F]{64})  ([^\\/:]+)$') { throw "SHA256SUMS.txt 行格式非法：$line" }
        $hash = $Matches[1].ToLowerInvariant()
        $name = $Matches[2]
        $target = Join-Path $full $name
        if (-not (Test-Path -LiteralPath $target -PathType Leaf)) { throw "SHA256SUMS.txt 指向缺失文件：$name" }
        if ((Get-Sha256Hex $target) -ne $hash) { throw "SHA256SUMS.txt 校验失败：$name" }
    }
    $expectedBinaryHashes = @{}
    $binaryInfo = [ordered]@{}
    foreach ($bin in @($manifest.binaries)) {
        $name = [string]$bin.name
        $expectedBinaryHashes[$name] = ([string]$bin.sha256).ToLowerInvariant()
        $binaryInfo[$name] = [ordered]@{ expectedSha256 = $expectedBinaryHashes[$name]; expectedPeMachine = [string]$bin.peMachine; expectedSize = [int64]$bin.size }
    }
    foreach ($name in @('runba.exe', 'runba-script-worker.exe', 'runba-plugin-host.exe')) {
        if (-not $expectedBinaryHashes.ContainsKey($name)) { throw "发行清单缺少二进制条目：$name" }
    }
    $releaseReportPath = Join-Path $EvidenceDir 'release-check.json'
    $releaseCheck = Invoke-ReleaseCheckArtifacts -RepoRoot $script:RepoRoot -ArtifactsDir $full -Mode $Mode -ReportPath $releaseReportPath
    if ($releaseCheck.timedOut -or $releaseCheck.exitCode -ne 0) {
        throw "发行 v1 回读工具失败（exit=$($releaseCheck.exitCode)）：$($releaseCheck.stderr.Trim()) $($releaseCheck.stdout.Trim())"
    }
    $signing = [ordered]@{
        performed = [bool]$manifest.signing.performed
        verified = [bool]$manifest.signing.verified
        setupAuthenticodeStatus = [string]$manifest.signing.setupAuthenticodeStatus
        expectedMode = $Mode
    }
    if ($Mode -eq 'formal' -and (-not $signing.performed -or -not $signing.verified)) {
        throw '正式模式要求发行清单签名已执行且验证通过'
    }
    return [ordered]@{
        directory = $full
        manifestPath = $manifestPath
        manifestSha256 = Get-Sha256Hex $manifestPath
        version = $version
        setupPath = (Resolve-Path -LiteralPath $setupPath).Path
        portablePath = (Resolve-Path -LiteralPath $portablePath).Path
        binaries = $binaryInfo
        binaryHashes = $expectedBinaryHashes
        signing = $signing
        releaseCheckReport = $releaseReportPath
        releaseCheckSha256 = if (Test-Path -LiteralPath $releaseReportPath) { Get-Sha256Hex $releaseReportPath } else { $null }
    }
}

# 用私有桌面 Job 运行安装包 TestMode 安装到隔离临时目录；绝不触碰真实注册表/快捷方式。
function Install-SetupTestMode {
    param([string]$SetupExe, [string]$TargetDir, [string]$Sandbox, [string]$RunRoot, [int]$TimeoutSeconds = 180)
    if (Test-Path -LiteralPath $TargetDir) { Remove-DirectoryStrict -Path $TargetDir | Out-Null }
    $logPath = Join-Path $RunRoot 'evidence\logs\host-setup-testmode.log'
    New-Item -ItemType Directory -Force -Path (Split-Path -Parent $logPath) | Out-Null
    $stdout = Join-Path $RunRoot 'evidence\logs\host-setup-testmode.stdout.log'
    $stderr = Join-Path $RunRoot 'evidence\logs\host-setup-testmode.stderr.log'
    $argList = @('/VERYSILENT', '/SUPPRESSMSGBOXES', '/NORESTART', '/SP-', "/DIR=$TargetDir", '/TESTMODE=1', '/TESTDATA=testdata', "/LOG=$logPath")
    # P24w4 v2 TestMode 要求 TEMP 及其隔离根不能是 USERPROFILE/AppData 的祖先；
    # 若把沙箱 USERPROFILE 放进运行根，installer 的 IsUnsafeIsolationPath(TEMP) 会拒绝。
    # TestMode 本身跳过快捷方式/注册表/真实 AppData 写入，这里与 verify.ps1 一致只绑定 TEMP/TMP。
    $envOverrides = @{ TEMP = $RunRoot; TMP = $RunRoot }
    $proc = Invoke-WithProcessEnvironment -Overrides $envOverrides -Action {
        [RunbaP25.Native]::LaunchOnDesktop($script:Desktop.Name, $SetupExe, [string[]]$argList, (Split-Path -Parent $SetupExe), $stdout, $stderr)
    }
    $wait = $proc.WaitForExit($TimeoutSeconds * 1000)
    $exitCode = if ($wait.Exited) { $wait.ExitCode } else { $null }
    if (-not $wait.Exited) { [void]$proc.TerminateJob(); [void]$proc.WaitForExit(5000) }
    # Inno 可能把实际安装交给同 Job 内的子进程；等待 Job 清空，避免把父进程退出误当安装完成。
    [void](Wait-Until -Condition {
        try { return (@($proc.QueryJobPids()).Count -eq 0) } catch { return $true }
    } -TimeoutSeconds 30 -Label '安装器 Job 清空')
    $jobPids = @()
    try { $jobPids = @($proc.QueryJobPids() | ForEach-Object { [uint32]$_ }) } catch { }
    $close = $proc.CloseResources()
    $fullLog = if (Test-Path -LiteralPath $logPath -PathType Leaf) { [System.IO.File]::ReadAllText($logPath, [System.Text.Encoding]::UTF8) } else { '' }
    # TestMode 必须不创建快捷方式/卸载注册表项；只看隔离日志关键字，不读取真实注册表。
    $skippedSystem = ($fullLog -notmatch 'Creating shortcuts') -and ($fullLog -notmatch 'Creating registry entries')
    return [ordered]@{
        setup = $SetupExe
        targetDir = $TargetDir
        logPath = $logPath
        logTail = Read-LogTail $logPath 3000
        testModeSkippedSystem = $skippedSystem
        stdoutTail = Read-LogTail $stdout 1500
        stderrTail = Read-LogTail $stderr 1500
        exited = $wait.Exited
        exitCode = $exitCode
        jobPidsAfter = $jobPids
        handlesClosed = $close.AllClosed
    }
}

# 运行安装包自带卸载器 TestMode；默认保留隔离数据，仅移除本次临时安装目录。
function Uninstall-SetupTestMode {
    param([string]$InstallDir, [string]$Sandbox, [string]$RunRoot, [int]$TimeoutSeconds = 120)
    $uninstaller = Join-Path $InstallDir 'unins000.exe'
    if (-not (Test-Path -LiteralPath $uninstaller -PathType Leaf)) { throw "缺少测试安装卸载器：$uninstaller" }
    $logPath = Join-Path $RunRoot 'evidence\logs\host-uninstall-testmode.log'
    $stdout = Join-Path $RunRoot 'evidence\logs\host-uninstall-testmode.stdout.log'
    $stderr = Join-Path $RunRoot 'evidence\logs\host-uninstall-testmode.stderr.log'
    $argList = @('/VERYSILENT', '/SUPPRESSMSGBOXES', '/NORESTART', '/TESTMODE=1', "/LOG=$logPath")
    # 与安装阶段一致只绑定 TEMP/TMP，避免运行根内沙箱 USERPROFILE 触发 v2 证明的 TEMP 安全检查。
    $envOverrides = @{ TEMP = $RunRoot; TMP = $RunRoot }
    $proc = Invoke-WithProcessEnvironment -Overrides $envOverrides -Action {
        [RunbaP25.Native]::LaunchOnDesktop($script:Desktop.Name, $uninstaller, [string[]]$argList, $InstallDir, $stdout, $stderr)
    }
    $wait = $proc.WaitForExit($TimeoutSeconds * 1000)
    $exitCode = if ($wait.Exited) { $wait.ExitCode } else { $null }
    if (-not $wait.Exited) { [void]$proc.TerminateJob(); [void]$proc.WaitForExit(5000) }
    [void](Wait-Until -Condition {
        return (-not (Test-Path -LiteralPath (Join-Path $InstallDir 'runba.exe'))) -and
            (-not (Test-Path -LiteralPath (Join-Path $InstallDir 'unins000.exe'))) -and
            (-not (Test-Path -LiteralPath (Join-Path $InstallDir '.runba-install-mode')))
    } -TimeoutSeconds 20 -Label '卸载安装文件移除')
    [void](Wait-Until -Condition {
        try { return (@($proc.QueryJobPids()).Count -eq 0) } catch { return $true }
    } -TimeoutSeconds 20 -Label '卸载器 Job 清空')
    Start-Sleep -Milliseconds 300
    $jobPids = @()
    try { $jobPids = @($proc.QueryJobPids() | ForEach-Object { [uint32]$_ }) } catch { }
    $close = $proc.CloseResources()
    $payloadRemoved = (-not (Test-Path -LiteralPath (Join-Path $InstallDir 'runba.exe'))) -and
        (-not (Test-Path -LiteralPath (Join-Path $InstallDir 'unins000.exe'))) -and
        (-not (Test-Path -LiteralPath (Join-Path $InstallDir '.runba-install-mode')))
    $fullUnLog = if (Test-Path -LiteralPath $logPath -PathType Leaf) { [System.IO.File]::ReadAllText($logPath, [System.Text.Encoding]::UTF8) } else { '' }
    $uninstallSkippedSystem = ($fullUnLog -notmatch 'Deleting shortcuts') -and ($fullUnLog -notmatch 'Deleting registry entries')
    return [ordered]@{
        uninstaller = $uninstaller
        logPath = $logPath
        logTail = Read-LogTail $logPath 2500
        testModeSkippedSystem = $uninstallSkippedSystem
        stdoutTail = Read-LogTail $stdout 1500
        stderrTail = Read-LogTail $stderr 1500
        exited = $wait.Exited
        exitCode = $exitCode
        installRemoved = $payloadRemoved
        installDirExists = (Test-Path -LiteralPath $InstallDir)
        jobPidsAfter = $jobPids
        handlesClosed = $close.AllClosed
    }
}

# 显示启动器窗口并返回当前私有桌面窗口句柄；必要时通过 CLI toggle 唤醒。
function Show-LauncherWindow {
    $hostInfo = $script:CurrentHost
    if ($null -eq $hostInfo) { throw '尚未启动待测宿主' }
    $probe = Get-RunbaStatus -HostInfo $hostInfo -CliEnv $script:CliEnv
    if ($null -eq $probe.status) { throw "无法读取宿主状态：$($probe.result.stderr.Trim())" }
    if ($probe.status.visible -ne $true) {
        $toggle = Invoke-RunbaCli -Exe $hostInfo.Exe -Arguments @('toggle', '--profile', $hostInfo.Profile) -EnvOverrides $script:CliEnv -TimeoutMs 10000 -WorkingDirectory $hostInfo.WorkingDirectory
        if ($toggle.timedOut -or $toggle.exitCode -ne 0) { throw "toggle 显示失败：exit=$($toggle.exitCode) stderr=$($toggle.stderr.Trim())" }
        $shown = Wait-ProductStatus -HostInfo $hostInfo -Predicate { param($s) $s.visible -eq $true } -TimeoutSeconds 12 -CliEnv $script:CliEnv
        if ($null -eq $shown) { throw "等待启动器显示超时：$($script:RunbaP25LastStatusProblem)" }
    }
    $window = Get-DesktopWindowByTitle -Desktop $script:Desktop -ProcessId $hostInfo.Pid -Title 'Runba' -TimeoutSeconds 12
    if ($null -eq $window) { throw "未找到启动器窗口：$(Get-DesktopWindowSummaries -Desktop $script:Desktop -ProcessId $hostInfo.Pid | ConvertTo-Json -Compress -Depth 6)" }
    return $window
}

# 等待启动器后端初始化完成：空态高度 370，初始化后首页首次推荐为 237、
# 已有固定/最近项时为 348；在数据未推送前发查询或点击会落入空态而无效。
function Wait-LauncherReady {
    param([int]$TimeoutSeconds = 40)
    $deadline = (Get-MonotonicSeconds) + $TimeoutSeconds
    $window = Show-LauncherWindow
    $lastHeight = -1.0
    while ((Get-MonotonicSeconds) -lt $deadline) {
        if ($null -ne $script:CurrentHost -and -not $script:CurrentHost.Process.HostAlive()) {
            $exit = $script:CurrentHost.Process.WaitForExit(0)
            throw "启动器在初始化期间退出：exitCode=$($exit.ExitCode)；stderr=$(Read-LogTail $script:CurrentHost.StderrPath 1500)"
        }
        $window = Get-DesktopWindowByTitle -Desktop $script:Desktop -ProcessId $script:CurrentHost.Pid -Title 'Runba' -TimeoutSeconds 1
        if ($null -eq $window) { $window = Show-LauncherWindow }
        $lastHeight = [double]$window.ClientHeight / [double]$window.Scale
        if ($lastHeight -lt 365.0) {
            # 再等一个短稳定窗口，确保视图数据/首帧已经应用后再截首图。
            Start-Sleep -Milliseconds 260
            return (Show-LauncherWindow)
        }
        Start-Sleep -Milliseconds 160
    }
    throw "启动器初始化超时：clientLogicalHeight=$lastHeight；windows=$(Get-DesktopWindowSummaries -Desktop $script:Desktop -ProcessId $script:CurrentHost.Pid | ConvertTo-Json -Compress -Depth 5)；stderr=$(Read-LogTail $script:CurrentHost.StderrPath 1500)"
}

# 清空启动器查询：仅在已跟踪查询非空时用 Esc 清空，避免空查询 Esc 误隐藏窗口。
function Clear-LauncherQuery {
    if ($script:LauncherQuery -eq '') { return }
    $window = Show-LauncherWindow
    Send-WindowKey -Window $window -VirtualKey 0x1B -WaitMs 180
    $script:LauncherQuery = ''
}

# 在启动器中输入查询并等待结果刷新；调用方负责按场景等待异步搜索/即时结果。
function Set-LauncherQueryText {
    param([string]$Text, [int]$SettleMs = 300)
    Clear-LauncherQuery
    $window = Show-LauncherWindow
    # 先点输入框确保这个 GPUI 窗口重新持有焦点并定位光标，再投递 WM_CHAR。
    Invoke-WindowClick -Window $window -LogicalX 160.0 -LogicalY 32.0
    Start-Sleep -Milliseconds 120
    Send-WindowText -Window $window -Text $Text -WaitMs 120
    $script:LauncherQuery = $Text
    Start-Sleep -Milliseconds $SettleMs
    return $window
}

# 点击右上角品牌按钮并通过键盘选择菜单项：0=插件中心，1=设置。
function Invoke-BrandMenuAction {
    param([int]$MenuIndex)
    $launcher = Show-LauncherWindow
    $logicalWidth = [double]$launcher.ClientWidth / [double]$launcher.Scale
    Invoke-WindowClick -Window $launcher -LogicalX ($logicalWidth - 35.0) -LogicalY 35.0
    Start-Sleep -Milliseconds 180
    for ($i = 0; $i -lt $MenuIndex; $i++) { Send-WindowKey -Window $launcher -VirtualKey 0x28 -WaitMs 90 }
    Send-WindowKey -Window $launcher -VirtualKey 0x0D -WaitMs 160
}

# 打开插件中心独立窗口并等待本地测试快照刷新稳定。
function Open-PluginCenterWindow {
    $cacheStatePath = Join-Path $script:IsolatedRoot 'runba-test\cache\plugin-center\state.json'
    $oldGeneration = ''
    try {
        $oldState = Read-JsonRetry -Path $cacheStatePath -Attempts 1 -DelayMs 1
        $oldGeneration = [string]$oldState.cacheGeneration
    } catch { $oldGeneration = '' }
    Invoke-BrandMenuAction -MenuIndex 0
    $window = Get-DesktopWindowByTitle -Desktop $script:Desktop -ProcessId $script:CurrentHost.Pid -Title 'Runba 插件中心' -TimeoutSeconds 12
    if ($null -eq $window) { throw "插件中心窗口未打开：$(Get-DesktopWindowSummaries -Desktop $script:Desktop -ProcessId $script:CurrentHost.Pid | ConvertTo-Json -Compress -Depth 6)" }
    # 每次打开中心都会在 attach_window 后自动刷新本地测试市场；等新缓存代提交，
    # 既证明刷新后台任务已结束，也避免在刷新中点击安装/导入被拒绝。
    $refreshed = Wait-Until -Condition {
        try {
            $now = Read-JsonRetry -Path $cacheStatePath -Attempts 1 -DelayMs 1
            $gen = [string]$now.cacheGeneration
            if ([string]::IsNullOrWhiteSpace($gen)) { return $false }
            if ($oldGeneration -ne '' -and $gen -eq $oldGeneration) { return $false }
            return (Test-Path -LiteralPath (Join-Path $script:IsolatedRoot "runba-test\cache\plugin-center\catalog.json") -PathType Leaf)
        } catch { return $false }
    } -TimeoutSeconds 15 -Label '插件中心市场刷新完成'
    if (-not $refreshed) { throw '插件中心打开后市场缓存刷新未完成' }
    Start-Sleep -Milliseconds 260
    $ready = Get-DesktopWindowByTitle -Desktop $script:Desktop -ProcessId $script:CurrentHost.Pid -Title 'Runba 插件中心' -TimeoutSeconds 2
    if ($null -eq $ready) { throw '插件中心窗口在初始化后消失' }
    return $ready
}

# 用 Escape 关闭插件中心/设置窗口并等待启动器窗口重新显示。
function Close-AuxiliaryWindowToLauncher {
    param([object]$Window, [string]$ExpectedTitle)
    Send-WindowKey -Window $Window -VirtualKey 0x1B -WaitMs 220
    $gone = Wait-Until -Condition { $null -eq (Get-DesktopWindowByTitle -Desktop $script:Desktop -ProcessId $script:CurrentHost.Pid -Title $ExpectedTitle -TimeoutSeconds 1) } -TimeoutSeconds 8 -Label '关闭独立窗口'
    if (-not $gone) { throw "关闭 $ExpectedTitle 超时" }
    $launcher = Get-DesktopWindowByTitle -Desktop $script:Desktop -ProcessId $script:CurrentHost.Pid -Title 'Runba' -TimeoutSeconds 10
    if ($null -eq $launcher) { throw '关闭独立窗口后启动器未恢复显示' }
    Start-Sleep -Milliseconds 150
    return $launcher
}

# 打开设置窗口独立视图并等待初始快照就绪。
function Open-SettingsWindow {
    Invoke-BrandMenuAction -MenuIndex 1
    $window = Get-DesktopWindowByTitle -Desktop $script:Desktop -ProcessId $script:CurrentHost.Pid -Title 'Runba 设置' -TimeoutSeconds 12
    if ($null -eq $window) { throw "设置窗口未打开：$(Get-DesktopWindowSummaries -Desktop $script:Desktop -ProcessId $script:CurrentHost.Pid | ConvertTo-Json -Compress -Depth 6)" }
    Start-Sleep -Milliseconds 500
    return $window
}

# 等待插件面板在启动器窗口内出现（窗口逻辑高度达到面板高度附近）。
function Wait-PluginPanelWindow {
    param([int]$TimeoutSeconds = 10)
    $deadline = (Get-MonotonicSeconds) + $TimeoutSeconds
    while ((Get-MonotonicSeconds) -lt $deadline) {
        $win = Get-DesktopWindowByTitle -Desktop $script:Desktop -ProcessId $script:CurrentHost.Pid -Title 'Runba' -TimeoutSeconds 1
        if ($null -ne $win) {
            $logicalHeight = [double]$win.ClientHeight / [double]$win.Scale
            # 面板激活时 LauncherView 固定请求 600 逻辑高度；避免把较高普通搜索结果误认作面板。
            if ($logicalHeight -ge 560.0 -and $logicalHeight -le 640.0) { return $win }
        }
        Start-Sleep -Milliseconds 120
    }
    return $null
}

# 等待插件面板通过 Esc 关闭并恢复启动器普通高度。
function Close-PluginPanelAndWait {
    param([object]$PanelWindow, [int]$TimeoutSeconds = 8)
    $win = if ($null -ne $PanelWindow) { $PanelWindow } else { Get-DesktopWindowByTitle -Desktop $script:Desktop -ProcessId $script:CurrentHost.Pid -Title 'Runba' -TimeoutSeconds 2 }
    if ($null -eq $win) { throw '关闭面板前找不到启动器窗口' }
    Send-WindowKey -Window $win -VirtualKey 0x1B -WaitMs 260
    $closed = Wait-Until -Condition {
        $current = Get-DesktopWindowByTitle -Desktop $script:Desktop -ProcessId $script:CurrentHost.Pid -Title 'Runba' -TimeoutSeconds 1
        if ($null -eq $current) { return $false }
        return (([double]$current.ClientHeight / [double]$current.Scale) -lt 580.0)
    } -TimeoutSeconds $TimeoutSeconds -Label '面板关闭'
    if (-not $closed) { throw 'Esc 关闭插件面板后窗口高度未恢复' }
    Start-Sleep -Milliseconds 180
    return (Show-LauncherWindow)
}

# 等待启动器持久历史中出现指定插件事件（可按稳定 ID 前缀/精确值与查询过滤）。
function Wait-LauncherHistoryEvent {
    param(
        [string]$ExactId = '',
        [string]$IdPrefix = '',
        [string]$Query = '',
        [int]$MinHistoryCount = 0,
        [int]$TimeoutSeconds = 12,
        [string]$Label = '启动器历史事件'
    )
    return Wait-LauncherState -RepoRoot $script:RepoRoot -IsolatedRoot $script:IsolatedRoot -PythonExe $script:PythonExe -TimeoutSeconds $TimeoutSeconds -Label $Label -Predicate {
        param($state)
        $history = @($state.history)
        if ($history.Count -lt $MinHistoryCount) { return $false }
        foreach ($event in $history) {
            if ($ExactId -ne '' -and [string]$event.id -ne $ExactId) { continue }
            if ($IdPrefix -ne '' -and -not ([string]$event.id).StartsWith($IdPrefix, [System.StringComparison]::Ordinal)) { continue }
            if ($Query -ne '' -and (Get-HistoryQueryText -Event $event) -ne $Query) { continue }
            return $true
        }
        return $false
    }
}

# 获取当前注册表插件记录并断言常见字段，失败时返回明确原因。
function Get-PluginRecordOrThrow {
    param([string]$PluginId, [int]$TimeoutSeconds = 2)
    $registry = $null
    if ($TimeoutSeconds -gt 0) {
        $registry = Wait-RegistryState -IsolatedRoot $script:IsolatedRoot -Predicate { param($reg) $null -ne (Get-RegistryPlugin -Registry $reg -PluginId $PluginId) } -TimeoutSeconds $TimeoutSeconds -Label "$PluginId 记录"
    }
    if ($null -eq $registry) { $registry = Read-PluginRegistry -IsolatedRoot $script:IsolatedRoot }
    if ($null -eq $registry) { throw '无法读取插件注册表' }
    $record = Get-RegistryPlugin -Registry $registry -PluginId $PluginId
    if ($null -eq $record) { throw "插件注册表缺少 $PluginId" }
    return $record
}

# 市场安装：选择列表行、等待预检弹层、确认并等待注册表 Active；返回插件中心窗口。
function Install-MarketPlugin {
    param(
        [string]$PluginId,
        [int]$RowIndex,
        [string]$ConfirmScreenshotName = '',
        [string]$ConfirmScenario = ''
    )
    $center = Open-PluginCenterWindow
    if ($null -eq $center) { throw '插件中心窗口丢失' }
    $rowY = 197.0 + (60.0 * $RowIndex)
    Invoke-WindowClick -Window $center -LogicalX 364.0 -LogicalY $rowY
    Start-Sleep -Milliseconds 180
    Invoke-WindowClick -Window $center -LogicalX 611.0 -LogicalY 227.0
    $downloads = Join-Path $script:IsolatedRoot 'runba-test\cache\plugin-center\downloads'
    $script:LastDownloadSize = -1
    # 等待下载临时文件非空且大小稳定，避免刚创建 0 字节文件就截屏/点击确认。
    $downloadReady = Wait-Until -Condition {
        $files = @(Get-ChildItem -LiteralPath $downloads -File -ErrorAction SilentlyContinue)
        if ($files.Count -eq 0) { return $false }
        $size = [int64](($files | Measure-Object -Property Length -Sum).Sum)
        if ($size -le 0) { return $false }
        if ($script:LastDownloadSize -ne $size) {
            $script:LastDownloadSize = $size
            return $false
        }
        return $true
    } -TimeoutSeconds 10 -Label "下载临时包 $PluginId"
    if (-not $downloadReady) { throw "未观察到 $PluginId 下载临时包" }
    Start-Sleep -Milliseconds 550
    if ($ConfirmScreenshotName -ne '') {
        [void](Save-WindowScreenshot -Window $center -Directory $script:ScreenshotsDir -Name $ConfirmScreenshotName -Scenario $ConfirmScenario -Manifest $script:Screenshots)
    }
    Invoke-WindowClick -Window $center -LogicalX 821.0 -LogicalY 624.0
    $predicate = {
        param($registry)
        $record = Get-RegistryPlugin -Registry $registry -PluginId $PluginId
        return ($null -ne $record -and [string]$record.version -eq '1.0.0' -and [string]$record.state -eq 'active')
    }
    $registry = Wait-RegistryState -IsolatedRoot $script:IsolatedRoot -Predicate $predicate -TimeoutSeconds 5 -Label "$PluginId 安装"
    if ($null -eq $registry) {
        Invoke-WindowClick -Window $center -LogicalX 821.0 -LogicalY 624.0
        $registry = Wait-RegistryState -IsolatedRoot $script:IsolatedRoot -Predicate $predicate -TimeoutSeconds 8 -Label "$PluginId 安装重试"
    }
    if ($null -eq $registry) {
        throw "插件中心安装 $PluginId 超时；registry=$(Read-PluginRegistry -IsolatedRoot $script:IsolatedRoot | ConvertTo-Json -Compress -Depth 8)"
    }
    return [pscustomobject]@{ Center = $center; Registry = $registry }
}

# 点击成功提示中的“立即使用”，等待面板打开与历史记录写入，并保存面板截图。
function Open-MarketPluginPanelFromToast {
    param([object]$CenterWindow, [string]$PluginId, [string]$ViewCommandId, [string]$ScreenshotName)
    # 注册表先落盘、界面提示条稍后渲染；留出完成回调到 toast 出现的稳定窗口。
    Start-Sleep -Milliseconds 650
    Invoke-WindowClick -Window $CenterWindow -LogicalX 1057.0 -LogicalY 697.0
    $eventId = "plugin:${PluginId}:${ViewCommandId}"
    $state = Wait-LauncherHistoryEvent -ExactId $eventId -TimeoutSeconds 14 -Label "$PluginId 面板历史"
    if ($null -eq $state) { throw "立即使用 $PluginId 未写入历史事件 $eventId" }
    $panel = Wait-PluginPanelWindow -TimeoutSeconds 10
    if ($null -eq $panel) { throw "立即使用 $PluginId 未观察到面板窗口高度" }
    Start-Sleep -Milliseconds 350
    [void](Save-WindowScreenshot -Window $panel -Directory $script:ScreenshotsDir -Name $ScreenshotName -Scenario "plugin-panel-$PluginId" -Manifest $script:Screenshots)
    return $panel
}

# 本地 .runba 导入：点击导入按钮，填写原生文件对话框，等待并按需确认预检弹层。
function Invoke-LocalPackageImport {
    param(
        [object]$CenterWindow,
        [string]$PackagePath,
        [string]$ConfirmScreenshotName = '',
        [string]$ConfirmScenario = '',
        [string]$ExpectedPluginId = ''
    )
    Invoke-WindowClick -Window $CenterWindow -LogicalX 98.0 -LogicalY 698.5
    Start-Sleep -Milliseconds 350
    $submitted = $false
    $submitDetail = ''
    $deadline = (Get-MonotonicSeconds) + 10
    while ((Get-MonotonicSeconds) -lt $deadline) {
        $detail = ''
        $ok = [RunbaP25.Native]::TrySubmitFileDialog($script:Desktop, [uint32]$script:CurrentHost.Pid, $PackagePath, [ref]$detail)
        if ($ok) { $submitted = $true; $submitDetail = $detail; break }
        $submitDetail = $detail
        Start-Sleep -Milliseconds 160
    }
    if (-not $submitted) { throw "未能定位/填写本地导入文件对话框：$submitDetail" }
    Write-Event -Kind 'local-file-dialog' -Data @{ package = $PackagePath; detail = $submitDetail }
    $dialogClosed = Wait-Until -Condition {
        return (-not [RunbaP25.Native]::HasVisibleEditDialog($script:Desktop))
    } -TimeoutSeconds 6 -Label '文件对话框关闭'
    if (-not $dialogClosed) {
        # 某些原生对话框点击后需要再确认一次；仍不关闭则明确失败而不继续点坏状态。
        $detail2 = ''
        [void][RunbaP25.Native]::TrySubmitFileDialog($script:Desktop, [uint32]$script:CurrentHost.Pid, $PackagePath, [ref]$detail2)
        Start-Sleep -Milliseconds 500
        if ([RunbaP25.Native]::HasVisibleEditDialog($script:Desktop)) {
            throw "文件对话框点击后仍未关闭，无法继续导入：$detail2"
        }
    }
    Start-Sleep -Milliseconds 1000
    if ($ConfirmScreenshotName -ne '') {
        [void](Save-WindowScreenshot -Window $CenterWindow -Directory $script:ScreenshotsDir -Name $ConfirmScreenshotName -Scenario $ConfirmScenario -Manifest $script:Screenshots)
    }
    Invoke-WindowClick -Window $CenterWindow -LogicalX 821.0 -LogicalY 624.0
}

# 合并上报截图不通过项；默认计入 fail，-AllowScreenshotGap 时记为 pending。
function Add-ScreenshotCheck {
    param([int]$MinimumCount = 10)
    $entries = @($script:Screenshots)
    $failed = @($entries | Where-Object { $_.pass -ne $true })
    $manifestPath = Join-Path $script:ScreenshotsDir 'manifest.json'
    $manifest = [ordered]@{
        tool = 'P25e Windows release acceptance private desktop PrintWindow capture'
        task = 'P25e'
        capturedUtc = Get-UtcNowText
        windowDesktop = $script:DesktopName
        rendererMode = $script:RendererMode
        count = $entries.Count
        failed = $failed.Count
        screenshots = @($entries)
    }
    Write-JsonFile -Path $manifestPath -Value $manifest
    $good = ($entries.Count -ge $MinimumCount) -and ($failed.Count -eq 0)
    $status = if ($good) { 'pass' } elseif ($AllowScreenshotGap) { 'pending' } else { 'fail' }
    $detail = "screenshots=$($entries.Count) nonblankPassed=$($entries.Count - $failed.Count) failed=$($failed.Count) manifest=$manifestPath"
    if ($failed.Count -gt 0) {
        $detail += '；失败：' + (@($failed | ForEach-Object { "$($_.file)($($_.error))" }) -join '; ')
    }
    Add-Check -Name 'screenshots_real_binary_nonblank' -Status $status -Detail $detail -Evidence @{ manifest = $manifestPath; manifestSha256 = (Get-Sha256Hex $manifestPath) }
}

# 写入最终报告并返回退出码：0=pass，1=fail，2=pass_with_pending 或前置失败。
function Write-FinalReport {
    param([int]$ExitCode)
    $summary = Get-CheckSummary
    $reportObject = [ordered]@{
        schemaVersion = 1
        kind = 'runba-windows-p25-release-acceptance'
        task = 'P25e'
        verdict = $summary.verdict
        pass = ($summary.verdict -eq 'pass')
        exitCode = $ExitCode
        startedUtc = $script:StartedUtc
        finishedUtc = Get-UtcNowText
        elapsedSeconds = [Math]::Round(((Get-MonotonicSeconds) - $script:StartedMonotonic), 3)
        mode = $script:HostMode
        environment = [ordered]@{
            os = 'windows'
            architecture = $env:PROCESSOR_ARCHITECTURE
            osVersion = [Environment]::OSVersion.VersionString
            pwshVersion = $PSVersionTable.PSVersion.ToString()
            repoRoot = $script:RepoRoot
            script = (Resolve-Path -LiteralPath $PSCommandPath).Path
            scriptSha256 = Get-Sha256Hex (Resolve-Path -LiteralPath $PSCommandPath).Path
            python = $script:PythonExe
            rendererMode = $script:RendererMode
            privateDesktop = $script:DesktopName
            currentDesktopBefore = $script:DesktopBefore
            targetSoakTouched = $false
            startedUtc = $script:StartedUtc
        }
        inputs = [ordered]@{
            artifactsDir = $script:ArtifactsSourceDir
            installDir = $script:GivenInstallDir
            portableZip = $script:GivenPortableZip
            testMarketZip = $script:TestMarketZipPath
        }
        artifacts = $script:ArtifactInfo
        testMarket = if ($null -ne $script:MarketInfo) {
            [ordered]@{
                zipPath = $script:MarketInfo.zipPath
                zipSha256 = $script:MarketInfo.zipSha256
                snapshotRoot = $script:MarketInfo.snapshotRoot
                sequence = $script:MarketInfo.sequence
                keyIdHex = $script:MarketInfo.keyIdHex
                catalogSha256 = $script:MarketInfo.catalogSha256
                signatureSha256 = $script:MarketInfo.signatureSha256
                digest = $script:MarketInfo.digest
                fileCount = $script:MarketInfo.fileCount
                pluginOrder = $script:MarketInfo.pluginOrder
                packages = $script:MarketInfo.packages
            }
        } else { $null }
        binaries = if ($null -ne $script:ArtifactInfo) { $script:ArtifactInfo.binaries } else { $null }
        checks = @($script:RunbaP25Checks)
        summary = $summary
        hostUninstall = $script:HostUninstallResult
        finalCleanup = $script:FinalCleanup
        error = $script:ExecutionError
        reportPath = $script:ReportPath
        evidenceDir = $script:EvidenceDir
        screenshotsManifest = Join-Path $script:ScreenshotsDir 'manifest.json'
    }
    Write-JsonFile -Path $script:ReportPath -Value $reportObject
    Write-Event -Kind 'report' -Data @{ path = $script:ReportPath; verdict = $summary.verdict; exitCode = $ExitCode }
    return $reportObject
}

$exitCode = 2
$script:StartedMonotonic = Get-MonotonicSeconds
$script:StartedUtc = Get-UtcNowText
try {
    Initialize-RunbaNative
    $script:RepoRoot = Resolve-RunbaRepoRoot -Explicit $RepoRoot
    if ($PythonExe -eq 'python') {
        $pythonCmd = Get-Command python -ErrorAction SilentlyContinue
        if ($null -eq $pythonCmd) { throw '缺少 Python 3（只读 SQLite 状态检查需要）' }
        $script:PythonExe = $pythonCmd.Source
    }
    if ((Test-Path -LiteralPath (Join-Path $script:RepoRoot 'target\soak'))) {
        # 只拒绝把本次运行/输入指向 target/soak；绝不枚举其内容或进程。
        $script:TargetSoakRoot = (Join-Path $script:RepoRoot 'target\soak')
    }
    $runId = 'p25e-' + [DateTime]::UtcNow.ToString('yyyyMMddHHmmss', $script:RunbaP25Invariant) + '-pid' + $PID + '-' + [Guid]::NewGuid().ToString('N').Substring(0, 8)
    $script:RunRoot = Join-Path $script:RepoRoot "target\p25\$runId"
    if (Test-Path -LiteralPath $script:RunRoot) { throw "运行目录已存在：$($script:RunRoot)" }
    New-Item -ItemType Directory -Force -Path $script:RunRoot | Out-Null
    $script:EvidenceDir = if ($EvidenceDir -ne '') { [System.IO.Path]::GetFullPath($EvidenceDir) } else { Join-Path $script:RunRoot 'evidence' }
    $script:ScreenshotsDir = Join-Path $script:EvidenceDir 'screenshots'
    $script:ReportPath = if ($Report -ne '') { [System.IO.Path]::GetFullPath($Report) } else { Join-Path $script:RunRoot 'report.json' }
    foreach ($checkPath in @($script:ReportPath, $script:EvidenceDir)) {
        foreach ($forbidden in @((Join-Path $script:RepoRoot 'target\soak'), (Join-Path $env:APPDATA 'Runba'), (Join-Path $env:LOCALAPPDATA 'Runba'))) {
            if (Test-PathWithin -Child $checkPath -Parent $forbidden -AllowEqual) { throw "报告/证据路径不得位于受保护目录：$checkPath" }
        }
    }
    New-Item -ItemType Directory -Force -Path $script:EvidenceDir, $script:ScreenshotsDir, (Join-Path $script:EvidenceDir 'logs'), (Join-Path $script:EvidenceDir 'state') | Out-Null
    Initialize-RunbaP25EventLog -Path (Join-Path $script:EvidenceDir 'events.ndjson')
    Write-Event -Kind 'manifest' -Data @{ runId = $runId; runRoot = $script:RunRoot; report = $script:ReportPath; evidence = $script:EvidenceDir; repo = $script:RepoRoot }

    if ($InstallDir -ne '' -and $PortableZip -ne '') { throw '不能同时指定 -InstallDir 与 -PortableZip' }
    if ($ArtifactsDir -eq '' -and $InstallDir -eq '' -and $PortableZip -eq '') {
        # 不隐式回退到 dist/windows-x64，避免在未明确指示时误跑当前旧产物或正式产物。
        throw '请显式指定 -ArtifactsDir、-InstallDir 或 -PortableZip 之一'
    }
    if ($TestMarketZip -eq '') { $TestMarketZip = Join-Path $script:RepoRoot 'dist\developer\runba-offline-test-market-1.0.0.zip' }
    $script:TestMarketZipPath = Assert-IsolatedInputPath -Path $TestMarketZip -Label '离线测试市场 ZIP' -RepoRoot $script:RepoRoot
    if (-not (Test-Path -LiteralPath $script:TestMarketZipPath -PathType Leaf)) { throw "缺少离线测试市场 ZIP：$($script:TestMarketZipPath)" }

    $script:DesktopBefore = [RunbaP25.Native]::GetCurrentDesktopName()
    $script:DesktopName = 'RunbaP25-' + $PID + '-' + [Guid]::NewGuid().ToString('N').Substring(0, 8)
    $script:Desktop = [RunbaP25.Native]::CreatePrivateDesktop($script:DesktopName)
    Add-Check -Name 'private_desktop_created_without_switch' -Status 'pass' -Detail "privateDesktop=$($script:DesktopName) currentDesktop=$([RunbaP25.Native]::GetCurrentDesktopName()) windowStation=$([RunbaP25.Native]::GetCurrentWindowStationName())"

    $script:Sandbox = New-IsolatedSandbox -RunRoot $script:RunRoot
    $script:IsolatedRoot = Join-Path $script:RunRoot 'isolated'
    New-Item -ItemType Directory -Force -Path (Join-Path $script:IsolatedRoot 'apps') | Out-Null
    $script:RuntimeBases = @(Get-RuntimePermissionBases -RepoRoot $script:RepoRoot)
    $script:HostMode = ''
    $script:ArtifactInfo = $null
    $expectedBinaryHashes = $null
    $expectedVersion = ''

    if ($ArtifactsDir -ne '') {
        $script:ArtifactsSourceDir = Assert-IsolatedInputPath -Path $ArtifactsDir -Label '发行产物目录' -RepoRoot $script:RepoRoot
        $artifactInfo = Test-ReleaseArtifactsDirectory -Directory $script:ArtifactsSourceDir -Mode $ArtifactsMode -EvidenceDir $script:EvidenceDir
        $script:ArtifactInfo = $artifactInfo
        $expectedBinaryHashes = $artifactInfo.binaryHashes
        $expectedVersion = $artifactInfo.version
        Add-Check -Name 'release_v1_artifacts_integrity' -Status 'pass' -Detail "version=$($artifactInfo.version) setupSha256=$((Get-Sha256Hex $artifactInfo.setupPath)) portableSha256=$((Get-Sha256Hex $artifactInfo.portablePath)) manifestSha256=$($artifactInfo.manifestSha256) releaseCheck=$($artifactInfo.releaseCheckReport) signing.performed=$($artifactInfo.signing.performed)"
    }
    if ($InstallDir -ne '') {
        $script:GivenInstallDir = Assert-IsolatedInputPath -Path $InstallDir -Label '给定隔离安装目录' -RepoRoot $script:RepoRoot
        $script:HostMode = 'install-dir'
        $script:InstallDir = $script:GivenInstallDir
        $script:InstallOwner = $false
        $priorArtifacts = $script:ArtifactInfo
        $script:ArtifactInfo = [ordered]@{
            mode = 'install-dir'
            directory = $script:GivenInstallDir
            sourceArtifacts = $priorArtifacts
            version = ''
            binaries = $null
            binaryHashes = $expectedBinaryHashes
            signing = if ($null -ne $priorArtifacts) { $priorArtifacts.signing } else { $null }
        }
    } elseif ($PortableZip -ne '') {
        $script:GivenPortableZip = Assert-IsolatedInputPath -Path $PortableZip -Label '给定便携 ZIP' -RepoRoot $script:RepoRoot
        $script:HostMode = 'portable-zip'
        $portableRoot = Join-Path $script:RunRoot 'portable'
        $portableInfo = Expand-And-ValidatePortableZip -ZipPath $script:GivenPortableZip -ExtractDir $portableRoot
        $script:InstallDir = $portableInfo.root
        $script:InstallOwner = $true
        $portableHashes = @{}
        foreach ($bin in $portableInfo.binaries) { $portableHashes[$bin.name] = $bin.sha256 }
        $portableBinInfo = Get-ReleaseBinaryInfo -Root $script:InstallDir -Version $expectedVersion -ExpectedHashes $portableHashes
        $priorArtifacts = $script:ArtifactInfo
        $script:ArtifactInfo = [ordered]@{
            mode = 'portable-zip'
            directory = $portableInfo.root
            sourceArtifacts = $priorArtifacts
            version = $portableBinInfo.version
            binaries = $portableBinInfo
            binaryHashes = $portableHashes
            portableZip = $portableInfo
            signing = if ($null -ne $priorArtifacts) { $priorArtifacts.signing } else { $null }
        }
        Add-Check -Name 'portable_zip_layout_and_integrity' -Status 'pass' -Detail "portableZip=$($portableInfo.zipPath) entries=$(@($portableInfo.entries) -join ',') markerBytes=0 noBundledPlugins=true"
    } else {
        # 默认路径：校验最终安装包并在隔离临时目录执行 Inno TestMode 安装。
        $script:HostMode = 'artifacts-testmode-install'
        $script:InstallOwner = $true
        $installTarget = Join-Path $script:RunRoot 'install'
        $installResult = Install-SetupTestMode -SetupExe $artifactInfo.setupPath -TargetDir $installTarget -Sandbox $script:RunRoot -RunRoot $script:RunRoot
        if ((-not $installResult.exited) -or ($installResult.exitCode -ne 0)) {
            throw "安装包 TestMode 安装失败：exit=$($installResult.exitCode) log=$($installResult.logPath) tail=$($installResult.logTail)"
        }
        if (-not $installResult.testModeSkippedSystem) { throw 'TestMode 安装器日志出现快捷方式/注册表集成，拒绝继续' }
        $script:InstallDir = $installTarget
        $script:ArtifactInfo.mode = 'artifacts-testmode-install'
        $proofInfo = Assert-TestModeV2Proof -ProofPath (Join-Path $installTarget '.runba-install-mode') -ExpectedTemp $script:RunRoot -ExpectedDataRel 'testdata'
        $script:ArtifactInfo.installResult = [ordered]@{ exitCode = $installResult.exitCode; logPath = $installResult.logPath; testModeSkippedSystem = $installResult.testModeSkippedSystem; jobPidsAfter = $installResult.jobPidsAfter; handlesClosed = $installResult.handlesClosed; proof = $proofInfo }
        Add-Check -Name 'installer_testmode_isolated_install' -Status 'pass' -Detail "exit=$($installResult.exitCode) target=$installTarget log=$($installResult.logPath) proof=v2-bound testRoot=$($proofInfo.testRoot) testId=$($proofInfo.testId) testData=$($proofInfo.testDataRel) skippedSystemIntegration=true jobPidsAfter=$(@($installResult.jobPidsAfter) -join ',')"
    }

    # 统一校验安装/便携目录三件、零预装与安装模式证明。
    $binaryInfo = Get-ReleaseBinaryInfo -Root $script:InstallDir -Version $expectedVersion -ExpectedHashes $expectedBinaryHashes
    $bundled = @(Find-BundledPluginArtifacts -Path $script:InstallDir)
    if ($bundled.Count -gt 0) { throw "发布目录含预装插件载荷：$($bundled -join ',')" }
    $proofPath = Join-Path $script:InstallDir '.runba-install-mode'
    $proofText = if (Test-Path -LiteralPath $proofPath -PathType Leaf) { [System.IO.File]::ReadAllText($proofPath, [System.Text.Encoding]::UTF8) } else { $null }
    if ($script:HostMode -eq 'artifacts-testmode-install') {
        # 安装后再次校验 v2 证明（Assert-TestModeV2Proof 已在安装分支执行，防安装后文件被误改）。
        [void](Assert-TestModeV2Proof -ProofPath $proofPath -ExpectedTemp $script:RunRoot -ExpectedDataRel 'testdata')
    }
    $script:BinaryHashesBefore = @{}
    foreach ($bin in $binaryInfo.files) { $script:BinaryHashesBefore[$bin.name] = $bin.sha256 }
    $script:ArtifactInfo.version = $binaryInfo.version
    $script:ArtifactInfo.binaries = $binaryInfo
    $script:ArtifactInfo.installDir = $script:InstallDir
    Add-Check -Name 'three_binaries_arch_version_and_zero_preinstall' -Status 'pass' -Detail "root=$($script:InstallDir) version=$($binaryInfo.version) hashes=$(($binaryInfo.files | ForEach-Object { "$($_.name)=$($_.sha256.Substring(0,12))" }) -join ';') bundledPlugins=0 installModeProof=$(if ($null -eq $proofText) { 'none' } elseif ($script:HostMode -eq 'artifacts-testmode-install') { 'v2-bound' } else { 'present' })"

    $script:TestMarketExtract = Join-Path $script:RunRoot 'market-unpacked'
    $script:MarketInfo = Expand-And-ValidateTestMarketZip -ZipPath $script:TestMarketZipPath -ExtractDir $script:TestMarketExtract
    $script:MarketRoot = $script:MarketInfo.snapshotRoot
    $script:ExpectedPluginOrder = @($script:MarketInfo.pluginOrder)
    Add-Check -Name 'test_market_signed_snapshot_integrity' -Status 'pass' -Detail "snapshotRoot=$($script:MarketRoot) sequence=$($script:MarketInfo.sequence) keyId=$($script:MarketInfo.keyIdHex) catalogSha256=$($script:MarketInfo.catalogSha256) packages=$($script:MarketInfo.packages.Count) digest=$($script:MarketInfo.digest) testOnly=true official=false"

    # 在隔离 apps 目录写入临时应用快捷方式；仅指向系统 cmd 并写测试标记文件。
    $markerPath = Join-Path $script:Sandbox.Root 'app-launch-marker.txt'
    $appsDir = Join-Path $script:IsolatedRoot 'apps'
    $lnkPath = [RunbaP25.Native]::WriteLnk($appsDir, '计算器验收应用', (Join-Path $env:SystemRoot 'System32\cmd.exe'), "/c echo RUNBA_P25_APP_OK> `"$markerPath`"")
    Add-Check -Name 'temporary_app_fixture_created' -Status 'pass' -Detail "shortcut=$lnkPath target=cmd.exe title=计算器验收应用"

    $profile = 'p25e-' + [DateTime]::UtcNow.ToString('yyyyMMddHHmmss', $script:RunbaP25Invariant) + '-' + [Guid]::NewGuid().ToString('N').Substring(0, 6)
    $shortcutKey = $Shortcut
    $workerExe = Join-Path $script:InstallDir 'runba-script-worker.exe'
    $runbaExe = Join-Path $script:InstallDir 'runba.exe'
    $script:CliEnv = Get-IsolatedEnvironmentOverrides -Sandbox $script:Sandbox -WorkerExe $workerExe -IsolatedRoot $script:IsolatedRoot -RendererMode $script:RendererMode
    $script:CurrentHost = Start-ProductHost -Desktop $script:Desktop -Exe $runbaExe -WorkerExe $workerExe -IsolatedRoot $script:IsolatedRoot -MarketDir $script:MarketRoot -Profile $profile -Shortcut $shortcutKey -Sandbox $script:Sandbox -RunRoot $script:RunRoot -Label 'host-main' -RendererMode $script:RendererMode
    $script:Hosts.Add($script:CurrentHost)
    $status = Wait-ProductStatus -HostInfo $script:CurrentHost -Predicate { param($s) $s.running -eq $true } -TimeoutSeconds $StatusTimeoutSeconds -CliEnv $script:CliEnv
    if ($null -eq $status) { throw "宿主首次启动未就绪：$($script:RunbaP25LastStatusProblem)；stderr=$(Read-LogTail $script:CurrentHost.StderrPath 2000)" }
    Assert-HostShortcutActive -Status $status -Label '首次启动'
    # 先等启动器后端完成存储/索引/插件宿主初始化，再核对目录、数据库与零插件。
    $launcher = Wait-LauncherReady -TimeoutSeconds $StatusTimeoutSeconds
    $expectedDirs = @('apps', 'runba-test\config', 'runba-test\data', 'runba-test\cache', 'runba-test\logs')
    $missingDirs = @($expectedDirs | Where-Object { -not (Test-Path -LiteralPath (Join-Path $script:IsolatedRoot $_) -PathType Container) })
    $dbPath = Join-Path $script:IsolatedRoot 'runba-test\data\runba.sqlite3'
    $registryFresh = Read-PluginRegistry -IsolatedRoot $script:IsolatedRoot
    $freshPlugins = @()
    if ($null -ne $registryFresh -and $null -ne $registryFresh.plugins) { $freshPlugins = @($registryFresh.plugins.PSObject.Properties) }
    $freshPlugins = @($freshPlugins)
    $freshOk = ($status.running -eq $true) -and ([uint32]$status.pid -eq [uint32]$script:CurrentHost.Pid) -and ($status.profile -eq $profile) -and ($status.visible -eq $false) -and ($missingDirs.Count -eq 0) -and (Test-Path -LiteralPath $dbPath -PathType Leaf) -and ($freshPlugins.Count -eq 0)
    if (-not $freshOk) { throw "首次隐藏启动/零插件/隔离布局未达预期：pid=$($status.pid) visible=$($status.visible) missingDirs=$($missingDirs -join ',') db=$(Test-Path -LiteralPath $dbPath) plugins=$($freshPlugins.Count)" }
    [void](Save-WindowScreenshot -Window $launcher -Directory $script:ScreenshotsDir -Name '01-home-zero-plugins.png' -Scenario 'fresh-launcher-zero-plugins' -Manifest $script:Screenshots)
    Add-Check -Name 'fresh_start_zero_plugins_isolated_layout' -Status 'pass' -Detail "pid=$($script:CurrentHost.Pid) profile=$profile visibleInitially=false appsDir=1 tempApp registryPlugins=0 sqlite=true dirs=ok"
    Write-Event -Kind 'fresh-status' -Data @{ pid = $status.pid; profile = $status.profile; version = $status.version; visible = $status.visible }

    # 发现与拼音启动临时应用：输入首字母 jsqysyy，回车后核对 marker 与历史持久化。
    $searchWindow = Set-LauncherQueryText -Text 'jsqysyy' -SettleMs 650
    [void](Save-WindowScreenshot -Window $searchWindow -Directory $script:ScreenshotsDir -Name '02-pinyin-search.png' -Scenario 'pinyin-search-temp-app' -Manifest $script:Screenshots)
    Send-WindowKey -Window $searchWindow -VirtualKey 0x0D -WaitMs 160
    $markerOk = Wait-Until -Condition {
        if (-not (Test-Path -LiteralPath $markerPath -PathType Leaf)) { return $false }
        return ([System.IO.File]::ReadAllText($markerPath, [System.Text.Encoding]::UTF8).Trim() -match 'RUNBA_P25_APP_OK')
    } -TimeoutSeconds 12 -Label '临时应用 marker'
    if (-not $markerOk) { throw "拼音搜索回车后临时应用未写出 marker：$markerPath" }
    $hiddenAfterLaunch = Wait-ProductStatus -HostInfo $script:CurrentHost -Predicate { param($s) $s.visible -eq $false } -TimeoutSeconds 10 -CliEnv $script:CliEnv
    if ($null -eq $hiddenAfterLaunch) { throw "应用启动后启动器未隐藏：$($script:RunbaP25LastStatusProblem)" }
    $eventState = Wait-LauncherHistoryEvent -IdPrefix 'app:' -Query 'jsqysyy' -MinHistoryCount 1 -TimeoutSeconds 10 -Label '临时应用启动历史'
    if ($null -eq $eventState) { throw '临时应用启动未写入历史' }
    $appEvent = @($eventState.history | Where-Object { ([string]$_.id).StartsWith('app:') -and (Get-HistoryQueryText -Event $_) -eq 'jsqysyy' })[-1]
    $appId = [string]$appEvent.id
    Write-Event -Kind 'app-launched' -Data @{ appId = $appId; marker = $markerPath; query = 'jsqysyy' }
    Add-Check -Name 'discover_pinyin_launch_temporary_app' -Status 'pass' -Detail "query=jsqysyy appId=$appId marker=RUNBA_P25_APP_OK launcherHidden=true historyRecorded=true"

    # 重新显示并固定临时应用，验证固定状态与重启后保留。
    [void](Show-LauncherWindow)
    Start-Sleep -Milliseconds 300
    $launcher = Show-LauncherWindow
    Clear-LauncherQuery
    $launcher = Show-LauncherWindow
    $logicalWidth = [double]$launcher.ClientWidth / [double]$launcher.Scale
    $cellWidth = ($logicalWidth - 40.0) / 8.0
    Write-Event -Kind 'pin-debug' -Data @{ clientWidth = $launcher.ClientWidth; clientHeight = $launcher.ClientHeight; logicalWidth = $logicalWidth; cellX = 20.0 + $cellWidth / 2.0; cellY = 66.0 + 32.0 + 46.0; scale = $launcher.Scale }
    [void](Save-WindowScreenshot -Window $launcher -Directory $script:ScreenshotsDir -Name '03a-home-before-pin.png' -Scenario 'home-before-pin-menu' -Manifest $script:Screenshots)
    Invoke-WindowClick -Window $launcher -LogicalX (20.0 + $cellWidth / 2.0) -LogicalY (66.0 + 32.0 + 46.0) -RightButton
    Start-Sleep -Milliseconds 240
    $launcherAfterRight = Get-DesktopWindowByTitle -Desktop $script:Desktop -ProcessId $script:CurrentHost.Pid -Title 'Runba' -TimeoutSeconds 3
    if ($null -ne $launcherAfterRight) { [void](Save-WindowScreenshot -Window $launcherAfterRight -Directory $script:ScreenshotsDir -Name '03b-pin-menu.png' -Scenario 'home-pin-context-menu' -Manifest $script:Screenshots) }
    Send-WindowKey -Window $launcher -VirtualKey 0x28 -WaitMs 90
    Send-WindowKey -Window $launcher -VirtualKey 0x28 -WaitMs 90
    Send-WindowKey -Window $launcher -VirtualKey 0x0D -WaitMs 200
    Start-Sleep -Milliseconds 250
    $launcherAfterPin = Get-DesktopWindowByTitle -Desktop $script:Desktop -ProcessId $script:CurrentHost.Pid -Title 'Runba' -TimeoutSeconds 3
    if ($null -ne $launcherAfterPin) { [void](Save-WindowScreenshot -Window $launcherAfterPin -Directory $script:ScreenshotsDir -Name '03c-after-pin-keys.png' -Scenario 'home-after-pin-keys' -Manifest $script:Screenshots) }
    $pinnedState = Wait-LauncherState -RepoRoot $script:RepoRoot -IsolatedRoot $script:IsolatedRoot -PythonExe $script:PythonExe -TimeoutSeconds 3 -Label '固定状态写入' -Predicate {
        param($state) return (@($state.pinnedIds) -contains $appId)
    }
    if ($null -eq $pinnedState) {
        $dbg = Read-LauncherState -RepoRoot $script:RepoRoot -IsolatedRoot $script:IsolatedRoot -PythonExe $script:PythonExe
        throw "右键菜单固定失败：appId=$appId state=$(if ($null -ne $dbg) { $dbg | ConvertTo-Json -Compress -Depth 8 } else { 'null' })"
    }
    $launcher = Show-LauncherWindow
    Send-WindowKey -Window $launcher -VirtualKey 0x1B -WaitMs 180
    $script:LauncherQuery = ''
    Start-Sleep -Milliseconds 250
    $launcher = Show-LauncherWindow
    [void](Save-WindowScreenshot -Window $launcher -Directory $script:ScreenshotsDir -Name '03-home-pinned.png' -Scenario 'home-pinned-app' -Manifest $script:Screenshots)
    $quitRestart = Stop-ProductHostGraceful -HostInfo $script:CurrentHost -CliEnv $script:CliEnv -TimeoutSeconds 20
    $quitRestartOk = ($quitRestart.quitExitCode -eq 0) -and $quitRestart.hostExited -and ($quitRestart.hostExitCode -eq 0) -and $quitRestart.cleanMarker -and (-not $quitRestart.fallbackTerminateUsed) -and (@($quitRestart.jobPidsAfterQuit).Count -eq 0) -and $quitRestart.handlesAllClosed
    if (-not $quitRestartOk) { throw "固定重启前有序退出未达预期：$(ConvertTo-Json $quitRestart -Compress -Depth 6)" }
    $script:CurrentHost = Start-ProductHost -Desktop $script:Desktop -Exe $runbaExe -WorkerExe $workerExe -IsolatedRoot $script:IsolatedRoot -MarketDir $script:MarketRoot -Profile $profile -Shortcut $shortcutKey -Sandbox $script:Sandbox -RunRoot $script:RunRoot -Label 'host-after-pin-restart' -RendererMode $script:RendererMode
    $script:Hosts.Add($script:CurrentHost)
    $restartStatus = Wait-ProductStatus -HostInfo $script:CurrentHost -Predicate { param($s) $s.running -eq $true } -TimeoutSeconds $StatusTimeoutSeconds -CliEnv $script:CliEnv
    if ($null -eq $restartStatus) { throw "固定重启后宿主未就绪：$($script:RunbaP25LastStatusProblem)" }
    Assert-HostShortcutActive -Status $restartStatus -Label '固定重启'
    $launcher = Wait-LauncherReady -TimeoutSeconds $StatusTimeoutSeconds
    $restartState = Wait-LauncherState -RepoRoot $script:RepoRoot -IsolatedRoot $script:IsolatedRoot -PythonExe $script:PythonExe -TimeoutSeconds 8 -Label '重启后固定状态' -Predicate {
        param($state) return (@($state.pinnedIds) -contains $appId)
    }
    if ($null -eq $restartState) { throw '重启后固定项丢失' }
    [void](Save-WindowScreenshot -Window $launcher -Directory $script:ScreenshotsDir -Name '04-home-pinned-after-restart.png' -Scenario 'home-pinned-after-fixed-restart' -Manifest $script:Screenshots)
    Add-Check -Name 'pin_persists_fixed_restart' -Status 'pass' -Detail "appId=$appId pinnedBefore=true pinnedAfter=true oldPid=$($script:Hosts[0].Pid) newPid=$($script:CurrentHost.Pid) cleanQuit=true jobPids=0"

    # 插件中心路径：每个插件安装后立即使用并核对真实面板/历史，再返回启动器。
    $viewCommands = @{
        'runba.calculator' = 'worksheet'
        'runba.clipboard' = 'open'
        'runba.code-helper' = 'batch'
        'runba.json-editor' = 'format'
        'runba.password' = 'generate'
        'runba.qrcode' = 'generate'
    }
    $shortNames = @{
        'runba.calculator' = 'calculator'
        'runba.clipboard' = 'clipboard'
        'runba.code-helper' = 'code-helper'
        'runba.json-editor' = 'json-editor'
        'runba.password' = 'password'
        'runba.qrcode' = 'qrcode'
    }
    $installedSummaries = [ordered]@{}
    $trialDetails = [System.Collections.Generic.List[string]]::new()
    for ($i = 0; $i -lt $script:ExpectedPluginOrder.Count; $i++) {
        $pluginId = $script:ExpectedPluginOrder[$i]
        $shortName = $shortNames[$pluginId]
        $confirmShot = if ($i -eq 0) { '05-confirm-install-calculator.png' } else { '' }
        $confirmScenario = if ($i -eq 0) { 'market-confirm-install-first-plugin' } else { '' }
        $install = Install-MarketPlugin -PluginId $pluginId -RowIndex $i -ConfirmScreenshotName $confirmShot -ConfirmScenario $confirmScenario
        $record = Get-RegistryPlugin -Registry $install.Registry -PluginId $pluginId
        $summary = Get-PluginRecordSummary -Record $record -RuntimeBases $script:RuntimeBases
        $installedSummaries[$pluginId] = $summary
        $expectedPkg = $script:MarketInfo.packages[$pluginId]
        if ([string]$summary.sourceKind -ne 'market-test') { throw "$pluginId 来源不是 market-test：$($summary.sourceKind)" }
        if ([bool]$summary.sourceOfficial) { throw "$pluginId 测试市场来源被错误标记为 official=true" }
        if ([string]$record.package_sha256 -ne $expectedPkg.sha256) { throw "$pluginId 安装包摘要与测试市场目录不一致" }
        if ([string]$summary.state -ne 'active' -or [string]$summary.version -ne '1.0.0') { throw "$pluginId 未 Active 1.0.0：$($summary.state)/$($summary.version)" }
        $panelShot = "06-plugin-$shortName-panel.png"
        if ($pluginId -eq 'runba.clipboard') { $panelShot = '06-plugin-clipboard-panel-before-grant.png' }
        $panel = Open-MarketPluginPanelFromToast -CenterWindow $install.Center -PluginId $pluginId -ViewCommandId $viewCommands[$pluginId] -ScreenshotName $panelShot
        if ($pluginId -eq 'runba.clipboard') {
            $clipboardPre = Save-StateSnapshot -Label 'clipboard-before-grant' -IsolatedRoot $script:IsolatedRoot -EvidenceDir $script:EvidenceDir -RepoRoot $script:RepoRoot -PythonExe $script:PythonExe
            Write-Event -Kind 'clipboard-pre-grant' -Data @{ summary = $summary; snapshot = $clipboardPre }
        }
        [void](Close-PluginPanelAndWait -PanelWindow $panel -TimeoutSeconds 8)
        $script:LauncherQuery = ''
        $trialDetail = "${pluginId}:panel=open"
        if ($pluginId -in @('runba.calculator', 'runba.code-helper')) {
            $expression = if ($pluginId -eq 'runba.calculator') { '0.1 + 0.2' } else { 'SGVsbG8=' }
            $beforeHistory = @((Read-LauncherState -RepoRoot $script:RepoRoot -IsolatedRoot $script:IsolatedRoot -PythonExe $script:PythonExe).history).Count
            $queryWindow = Set-LauncherQueryText -Text $expression -SettleMs 1200
            [void](Save-WindowScreenshot -Window $queryWindow -Directory $script:ScreenshotsDir -Name "07-plugin-$shortName-instant.png" -Scenario "plugin-instant-$pluginId" -Manifest $script:Screenshots)
            Send-WindowKey -Window $queryWindow -VirtualKey 0x0D -WaitMs 170
            $instantState = Wait-LauncherState -RepoRoot $script:RepoRoot -IsolatedRoot $script:IsolatedRoot -PythonExe $script:PythonExe -TimeoutSeconds 14 -Label "$pluginId 即时命令执行" -Predicate {
                param($state)
                $history = @($state.history)
                if ($history.Count -le $beforeHistory) { return $false }
                foreach ($event in $history) {
                    if (([string]$event.id).StartsWith("plugin:${pluginId}:", [System.StringComparison]::Ordinal) -and (Get-HistoryQueryText -Event $event) -eq $expression) { return $true }
                }
                return $false
            }
            if ($null -eq $instantState) { throw "$pluginId 即时命令回车未执行成功" }
            Start-Sleep -Milliseconds 450
            $afterEnterWindow = Get-DesktopWindowByTitle -Desktop $script:Desktop -ProcessId $script:CurrentHost.Pid -Title 'Runba' -TimeoutSeconds 3
            if ($null -ne $afterEnterWindow -and (([double]$afterEnterWindow.ClientHeight / [double]$afterEnterWindow.Scale) -ge 560.0)) {
                [void](Close-PluginPanelAndWait -PanelWindow $afterEnterWindow -TimeoutSeconds 8)
            }
            $currentLauncher = Show-LauncherWindow
            Send-WindowKey -Window $currentLauncher -VirtualKey 0x1B -WaitMs 180
            $script:LauncherQuery = ''
            $trialDetail += ";instant=$expression;historyQueryRecorded=true"
        }
        $trialDetails.Add($trialDetail)
        Write-Event -Kind 'plugin-trial' -Data @{ pluginId = $pluginId; detail = $trialDetail }
        if ($pluginId -eq 'runba.clipboard') {
            $clipboardRecord = Get-PluginRecordOrThrow -PluginId $pluginId -TimeoutSeconds 1
            $clipAuth = Get-AuthorizationSummary -Record $clipboardRecord -RuntimeBases $script:RuntimeBases
            $historyFile = Join-Path $script:IsolatedRoot 'runba-test\data\clipboard-history\history.v1.enc'
            $preOk = ($clipAuth.installApproved -contains 'clipboard.read') -and ($clipAuth.installApproved -contains 'clipboard.watch') -and ($clipAuth.installApproved -contains 'clipboard.write') -and
                ($clipAuth.runtimeGranted -notcontains 'clipboard.read') -and ($clipAuth.runtimeGranted -notcontains 'clipboard.watch') -and
                ($clipAuth.effectiveGranted -notcontains 'clipboard.read') -and ($clipAuth.effectiveGranted -notcontains 'clipboard.watch') -and
                (-not (Test-Path -LiteralPath $historyFile))
            if (-not $preOk) { throw "剪贴板插件授权前状态不符合预期：$(ConvertTo-Json $clipAuth -Compress -Depth 8) historyFile=$(Test-Path -LiteralPath $historyFile)" }
            $script:ClipboardPreAuth = $clipAuth
        }
    }
    $marketSnapshot = Save-StateSnapshot -Label 'six-market-plugins-installed' -IsolatedRoot $script:IsolatedRoot -EvidenceDir $script:EvidenceDir -RepoRoot $script:RepoRoot -PythonExe $script:PythonExe
    Add-Check -Name 'install_six_original_id_market_plugins' -Status 'pass' -Detail "ids=$($script:ExpectedPluginOrder -join ',') source=isolated-test-market active=6 packageHashesMatch=true stateSnapshot=$($script:EvidenceDir)\state\six-market-plugins-installed-summary.json"
    Add-Check -Name 'trial_six_original_plugins_real_panels' -Status 'pass' -Detail ($trialDetails -join ' | ') -Evidence @{ registrySnapshot = $marketSnapshot.registry.path; screenshots = @($script:Screenshots | Where-Object { $_.scenario -like 'plugin-*' } | ForEach-Object { $_.file }) }

    # 剪贴板先授权：在设置 -> 插件权限显式授予 clipboard.read/watch，再核对 Test 环境仍拒绝真实系统监听。
    $settings = Open-SettingsWindow
    Invoke-WindowClick -Window $settings -LogicalX 106.0 -LogicalY 288.0
    Start-Sleep -Milliseconds 350
    [void](Save-WindowScreenshot -Window $settings -Directory $script:ScreenshotsDir -Name '08-settings-plugins-before-grant.png' -Scenario 'settings-plugins-before-clipboard-grant' -Manifest $script:Screenshots)
    $beforeGrantEpoch = [int64]$script:ClipboardPreAuth.epoch
    Invoke-WindowClick -Window $settings -LogicalX 1042.0 -LogicalY 564.0
    $readGranted = Wait-RegistryState -IsolatedRoot $script:IsolatedRoot -TimeoutSeconds 6 -Label 'clipboard.read 授权' -Predicate {
        param($reg)
        $rec = Get-RegistryPlugin -Registry $reg -PluginId 'runba.clipboard'
        if ($null -eq $rec) { return $false }
        return (@($rec.authorization.runtime_granted) -contains 'clipboard.read')
    }
    if ($null -eq $readGranted) { throw '设置页授予 clipboard.read 失败' }
    # 授权成功会弹出 50px 提示条并把内容下移 62px；先等提示条渲染并点击其右上角
    # 关闭按钮（提示条不存在时该点位于卡片右侧留白，不命中开关），恢复行坐标后再授权 watch。
    Start-Sleep -Milliseconds 650
    Invoke-WindowClick -Window $settings -LogicalX 1076.0 -LogicalY 167.0
    Start-Sleep -Milliseconds 260
    Invoke-WindowClick -Window $settings -LogicalX 1076.0 -LogicalY 167.0
    Start-Sleep -Milliseconds 280
    Invoke-WindowClick -Window $settings -LogicalX 1042.0 -LogicalY 624.0
    $watchGranted = Wait-RegistryState -IsolatedRoot $script:IsolatedRoot -TimeoutSeconds 6 -Label 'clipboard.watch 授权' -Predicate {
        param($reg)
        $rec = Get-RegistryPlugin -Registry $reg -PluginId 'runba.clipboard'
        if ($null -eq $rec) { return $false }
        return (@($rec.authorization.runtime_granted) -contains 'clipboard.watch')
    }
    if ($null -eq $watchGranted) { throw '设置页授予 clipboard.watch 失败' }
    Start-Sleep -Milliseconds 650
    [void](Save-WindowScreenshot -Window $settings -Directory $script:ScreenshotsDir -Name '09-settings-clipboard-granted.png' -Scenario 'settings-clipboard-watch-granted' -Manifest $script:Screenshots)
    $clipboardRecord = Get-PluginRecordOrThrow -PluginId 'runba.clipboard' -TimeoutSeconds 1
    $clipAuth = Get-AuthorizationSummary -Record $clipboardRecord -RuntimeBases $script:RuntimeBases
    $clipboardState = Save-StateSnapshot -Label 'clipboard-granted' -IsolatedRoot $script:IsolatedRoot -EvidenceDir $script:EvidenceDir -RepoRoot $script:RepoRoot -PythonExe $script:PythonExe
    if (($clipAuth.runtimeGranted -notcontains 'clipboard.read') -or ($clipAuth.runtimeGranted -notcontains 'clipboard.watch') -or
        ($clipAuth.effectiveGranted -notcontains 'clipboard.read') -or ($clipAuth.effectiveGranted -notcontains 'clipboard.watch') -or
        $clipAuth.epoch -le $beforeGrantEpoch) {
        throw "剪贴板授权后回读不符合预期：$(ConvertTo-Json $clipAuth -Compress -Depth 8) beforeEpoch=$beforeGrantEpoch"
    }
    $launcher = Close-AuxiliaryWindowToLauncher -Window $settings -ExpectedTitle 'Runba 设置'
    $center = Open-PluginCenterWindow
    $clipboardIndex = [Array]::IndexOf([string[]]$script:ExpectedPluginOrder, 'runba.clipboard')
    Invoke-WindowClick -Window $center -LogicalX 364.0 -LogicalY (197.0 + 60.0 * $clipboardIndex)
    Start-Sleep -Milliseconds 200
    Invoke-WindowClick -Window $center -LogicalX 611.0 -LogicalY 227.0
    Start-Sleep -Milliseconds 900
    $clipPanel = Wait-PluginPanelWindow -TimeoutSeconds 10
    if ($null -eq $clipPanel) { throw '授权后剪贴板面板未打开' }
    Start-Sleep -Milliseconds 500
    [void](Save-WindowScreenshot -Window $clipPanel -Directory $script:ScreenshotsDir -Name '10-plugin-clipboard-panel-authorized.png' -Scenario 'plugin-clipboard-authorized-session-only-test' -Manifest $script:Screenshots)
    Start-Sleep -Milliseconds 400
    $clipboardHistoryFile = Join-Path $script:IsolatedRoot 'runba-test\data\clipboard-history\history.v1.enc'
    $clipboardHistoryDir = Join-Path $script:IsolatedRoot 'runba-test\data\clipboard-history'
    $clipboardTestOk = (-not (Test-Path -LiteralPath $clipboardHistoryFile)) -and (-not (Test-Path -LiteralPath (Join-Path $script:IsolatedRoot 'runba-test\data\runba-production')))
    if (-not $clipboardTestOk) { throw "Test 环境出现真实剪贴板持久化文件：$clipboardHistoryFile" }
    [void](Close-PluginPanelAndWait -PanelWindow $clipPanel -TimeoutSeconds 8)
    $script:LauncherQuery = ''
    Add-Check -Name 'clipboard_explicit_authorization_and_test_system_isolation' -Status 'pass' -Detail "beforeGrant: declared=clipboard.read+watch+write installApproved=all runtimeGranted=0 effective=write-only historyFile=false; afterGrant: runtimeGranted=$($clipAuth.runtimeGranted -join '+') effective=$($clipAuth.effectiveGranted -join '+') epoch=$($clipAuth.epoch) historyFile=false historyDirExists=$(Test-Path -LiteralPath $clipboardHistoryDir) testMode=denied" -Evidence @{ preAuth = $script:ClipboardPreAuth; postAuth = $clipAuth; stateSnapshot = $clipboardState }

    # 本地第三方包：v1 导入运行 -> v2 升级保留数据 -> v3 错误升级回滚 -> 停用/启用/卸载保留与清数据。
    $fixturesRoot = Join-Path $PSScriptRoot 'fixtures\thirdparty'
    $packagesDir = Join-Path $script:RunRoot 'packages'
    $pkgV1 = Build-ThirdPartyPackage -FixturesRoot $fixturesRoot -Variant 'v1' -DestinationDir $packagesDir -FileName 'dev.runba.p25.thirdparty-1.0.0.runba'
    $pkgV2 = Build-ThirdPartyPackage -FixturesRoot $fixturesRoot -Variant 'v2' -DestinationDir $packagesDir -FileName 'dev.runba.p25.thirdparty-2.0.0.runba'
    $pkgV3 = Build-ThirdPartyPackage -FixturesRoot $fixturesRoot -Variant 'v3-bad' -DestinationDir $packagesDir -FileName 'dev.runba.p25.thirdparty-3.0.0.runba'
    $thirdPartyId = 'dev.runba.p25.thirdparty'
    $thirdPartyDataDir = Join-Path $script:IsolatedRoot "runba-test\data\plugins\$thirdPartyId\data"
    $thirdPartyStorage = Join-Path $thirdPartyDataDir 'runtime-host\storage.json'
    $center = Open-PluginCenterWindow
    Invoke-LocalPackageImport -CenterWindow $center -PackagePath $pkgV1.path -ConfirmScreenshotName '11-thirdparty-v1-confirm.png' -ConfirmScenario 'thirdparty-v1-confirm-permission' -ExpectedPluginId $thirdPartyId
    $v1Registry = Wait-RegistryState -IsolatedRoot $script:IsolatedRoot -TimeoutSeconds 5 -Label 'v1 安装' -Predicate {
        param($reg) $rec = Get-RegistryPlugin -Registry $reg -PluginId $thirdPartyId; return ($null -ne $rec -and [string]$rec.version -eq '1.0.0' -and [string]$rec.state -eq 'active')
    }
    if ($null -eq $v1Registry) {
        Invoke-WindowClick -Window $center -LogicalX 821.0 -LogicalY 624.0
        $v1Registry = Wait-RegistryState -IsolatedRoot $script:IsolatedRoot -TimeoutSeconds 8 -Label 'v1 安装重试' -Predicate {
            param($reg) $rec = Get-RegistryPlugin -Registry $reg -PluginId $thirdPartyId; return ($null -ne $rec -and [string]$rec.version -eq '1.0.0' -and [string]$rec.state -eq 'active')
        }
    }
    if ($null -eq $v1Registry) { throw '本地第三方 v1 安装失败' }
    $v1Rec = Get-RegistryPlugin -Registry $v1Registry -PluginId $thirdPartyId
    $v1Summary = Get-PluginRecordSummary -Record $v1Rec -RuntimeBases $script:RuntimeBases
    $v1InstallOk = ([string]$v1Rec.source.kind -eq 'local') -and ([string]$v1Summary.version -eq '1.0.0') -and ([string]$v1Summary.state -eq 'active') -and ($v1Summary.authorization.installApproved -contains 'storage') -and ($v1Summary.authorization.declared -contains 'storage')
    if (-not $v1InstallOk) { throw "本地第三方面包 v1 来源/版本/权限不符合预期：$(ConvertTo-Json $v1Summary -Compress -Depth 8)" }
    [void](Save-WindowScreenshot -Window $center -Directory $script:ScreenshotsDir -Name '12-thirdparty-v1-installed.png' -Scenario 'thirdparty-v1-installed-center' -Manifest $script:Screenshots)
    $v1Snap = Save-StateSnapshot -Label 'thirdparty-v1-installed' -IsolatedRoot $script:IsolatedRoot -EvidenceDir $script:EvidenceDir -RepoRoot $script:RepoRoot -PythonExe $script:PythonExe
    $launcher = Close-AuxiliaryWindowToLauncher -Window $center -ExpectedTitle 'Runba 插件中心'
    $script:LauncherQuery = ''
    $probeWindow = Set-LauncherQueryText -Text 'p25probe' -SettleMs 1200
    [void](Save-WindowScreenshot -Window $probeWindow -Directory $script:ScreenshotsDir -Name '13-thirdparty-v1-instant.png' -Scenario 'thirdparty-v1-instant-probe' -Manifest $script:Screenshots)
    Send-WindowKey -Window $probeWindow -VirtualKey 0x0D -WaitMs 170
    $storageV1Ok = Wait-Until -Condition {
        if (-not (Test-Path -LiteralPath $thirdPartyStorage -PathType Leaf)) { return $false }
        try {
            $map = Read-JsonRetry $thirdPartyStorage
            return ([string]$map.seed -eq 'v1')
        } catch { return $false }
    } -TimeoutSeconds 12 -Label 'v1 存储写入'
    if (-not $storageV1Ok) { throw "本地第三方面包 v1 未通过公开存储接口写入 seed：$thirdPartyStorage" }
    $v1RunEvent = Wait-LauncherHistoryEvent -ExactId "plugin:${thirdPartyId}:probe" -Query 'p25probe' -TimeoutSeconds 10 -Label 'v1 探针历史'
    if ($null -eq $v1RunEvent) { throw '本地第三方面包 v1 探针未写入历史' }
    $hiddenAfterProbe = Wait-ProductStatus -HostInfo $script:CurrentHost -Predicate { param($s) $s.visible -eq $false } -TimeoutSeconds 10 -CliEnv $script:CliEnv
    if ($null -eq $hiddenAfterProbe) { throw '本地探针执行后启动器未隐藏' }
    $v1RunSnap = Save-StateSnapshot -Label 'thirdparty-v1-run' -IsolatedRoot $script:IsolatedRoot -EvidenceDir $script:EvidenceDir -RepoRoot $script:RepoRoot -PythonExe $script:PythonExe
    Add-Check -Name 'local_thirdparty_import_permission_and_run' -Status 'pass' -Detail "id=$thirdPartyId version=1.0.0 source=local permissions=storage approved=storage packageSha256=$($pkgV1.sha256) storage.seed=v1 history=plugin:${thirdPartyId}:probe launcherHidden=true" -Evidence @{ registrySnapshot = $v1Snap.registry.path; runSnapshot = $v1RunSnap.registry.path; package = $pkgV1.path }

    # v2 升级：确认前后 storage.json 字节不变，升级后运行读取旧 seed 并写 last。
    [void](Show-LauncherWindow)
    Clear-LauncherQuery
    $storageBeforeUpgrade = Get-Sha256Hex $thirdPartyStorage
    $center = Open-PluginCenterWindow
    Invoke-LocalPackageImport -CenterWindow $center -PackagePath $pkgV2.path -ConfirmScreenshotName '14-thirdparty-v2-confirm.png' -ConfirmScenario 'thirdparty-v2-upgrade-confirm' -ExpectedPluginId $thirdPartyId
    $v2Predicate = { param($reg) $rec = Get-RegistryPlugin -Registry $reg -PluginId $thirdPartyId; return ($null -ne $rec -and [string]$rec.version -eq '2.0.0' -and [string]$rec.state -eq 'active') }
    $v2Registry = Wait-RegistryState -IsolatedRoot $script:IsolatedRoot -Predicate $v2Predicate -TimeoutSeconds 5 -Label 'v2 升级'
    if ($null -eq $v2Registry) {
        Invoke-WindowClick -Window $center -LogicalX 821.0 -LogicalY 624.0
        $v2Registry = Wait-RegistryState -IsolatedRoot $script:IsolatedRoot -Predicate $v2Predicate -TimeoutSeconds 8 -Label 'v2 升级重试'
    }
    if ($null -eq $v2Registry) { throw '本地第三方升级 v2.0.0 失败' }
    $storageAfterUpgrade = if (Test-Path -LiteralPath $thirdPartyStorage -PathType Leaf) { Get-Sha256Hex $thirdPartyStorage } else { '' }
    if ($storageAfterUpgrade -ne $storageBeforeUpgrade) { throw "v2 升级改动了既有插件数据：$storageBeforeUpgrade -> $storageAfterUpgrade" }
    [void](Save-WindowScreenshot -Window $center -Directory $script:ScreenshotsDir -Name '15-thirdparty-v2-upgraded.png' -Scenario 'thirdparty-v2-upgraded-center' -Manifest $script:Screenshots)
    $v2Snap = Save-StateSnapshot -Label 'thirdparty-v2-upgraded' -IsolatedRoot $script:IsolatedRoot -EvidenceDir $script:EvidenceDir -RepoRoot $script:RepoRoot -PythonExe $script:PythonExe
    $launcher = Close-AuxiliaryWindowToLauncher -Window $center -ExpectedTitle 'Runba 插件中心'
    $script:LauncherQuery = ''
    $probeWindow2 = Set-LauncherQueryText -Text 'p25probe' -SettleMs 1200
    [void](Save-WindowScreenshot -Window $probeWindow2 -Directory $script:ScreenshotsDir -Name '16-thirdparty-v2-instant.png' -Scenario 'thirdparty-v2-instant-probe' -Manifest $script:Screenshots)
    $historyBeforeV2Run = @((Read-LauncherState -RepoRoot $script:RepoRoot -IsolatedRoot $script:IsolatedRoot -PythonExe $script:PythonExe).history).Count
    Send-WindowKey -Window $probeWindow2 -VirtualKey 0x0D -WaitMs 170
    $storageV2Ok = Wait-Until -Condition {
        try {
            $map = Read-JsonRetry $thirdPartyStorage
            return (([string]$map.seed -eq 'v1') -and ([string]$map.last -eq 'p25probe'))
        } catch { return $false }
    } -TimeoutSeconds 12 -Label 'v2 存储追加'
    if (-not $storageV2Ok) { throw "v2 执行后未保留 seed=v1 或未写入 last：$(Read-LogTail $thirdPartyStorage 500)" }
    $v2RunEvent = Wait-LauncherState -RepoRoot $script:RepoRoot -IsolatedRoot $script:IsolatedRoot -PythonExe $script:PythonExe -TimeoutSeconds 10 -Label 'v2 探针历史' -Predicate {
        param($state) return (@($state.history).Count -gt $historyBeforeV2Run)
    }
    if ($null -eq $v2RunEvent) { throw 'v2 探针未写入历史' }
    $hiddenV2 = Wait-ProductStatus -HostInfo $script:CurrentHost -Predicate { param($s) $s.visible -eq $false } -TimeoutSeconds 10 -CliEnv $script:CliEnv
    if ($null -eq $hiddenV2) { throw 'v2 探针执行后启动器未隐藏' }
    $storageV2Digest = Get-Sha256Hex $thirdPartyStorage
    $v2RunSnap = Save-StateSnapshot -Label 'thirdparty-v2-run' -IsolatedRoot $script:IsolatedRoot -EvidenceDir $script:EvidenceDir -RepoRoot $script:RepoRoot -PythonExe $script:PythonExe
    Add-Check -Name 'local_upgrade_preserves_plugin_data' -Status 'pass' -Detail "id=$thirdPartyId version=2.0.0 source=local storageSeedKept=v1 storageLast=p25probe storageDigestUnchangedAcrossUpgrade=true packageSha256=$($pkgV2.sha256)" -Evidence @{ registrySnapshot = $v2Snap.registry.path; runSnapshot = $v2RunSnap.registry.path; storageSha256 = $storageV2Digest }

    # v3 坏升级：健康检查失败回滚 v2.0.0，保留 last_failure 与数据。
    [void](Show-LauncherWindow)
    Clear-LauncherQuery
    $center = Open-PluginCenterWindow
    Invoke-LocalPackageImport -CenterWindow $center -PackagePath $pkgV3.path -ConfirmScreenshotName '17-thirdparty-v3-confirm.png' -ConfirmScenario 'thirdparty-v3-bad-upgrade-confirm' -ExpectedPluginId $thirdPartyId
    $v3Predicate = {
        param($reg)
        $rec = Get-RegistryPlugin -Registry $reg -PluginId $thirdPartyId
        return ($null -ne $rec -and [string]$rec.version -eq '2.0.0' -and [string]$rec.state -eq 'active' -and $null -ne $rec.last_failure)
    }
    $v3Rollback = Wait-RegistryState -IsolatedRoot $script:IsolatedRoot -Predicate $v3Predicate -TimeoutSeconds 5 -Label '坏升级回滚'
    if ($null -eq $v3Rollback) {
        Invoke-WindowClick -Window $center -LogicalX 821.0 -LogicalY 624.0
        $v3Rollback = Wait-RegistryState -IsolatedRoot $script:IsolatedRoot -Predicate $v3Predicate -TimeoutSeconds 12 -Label '坏升级回滚重试'
    }
    if ($null -eq $v3Rollback) {
        $recNow = $null
        try { $recNow = Get-PluginRecordOrThrow -PluginId $thirdPartyId -TimeoutSeconds 1 } catch { }
        throw "v3 坏升级未回滚到 v2.0.0 Active + last_failure：$(if ($null -ne $recNow) { ConvertTo-Json $recNow -Compress -Depth 8 } else { 'missing' })"
    }
    Start-Sleep -Milliseconds 450
    [void](Save-WindowScreenshot -Window $center -Directory $script:ScreenshotsDir -Name '18-thirdparty-v3-rollback.png' -Scenario 'thirdparty-v3-bad-upgrade-rollback-notice' -Manifest $script:Screenshots)
    $storageAfterBad = Get-Sha256Hex $thirdPartyStorage
    if ($storageAfterBad -ne $storageV2Digest) { throw '坏升级回滚后插件数据发生变化' }
    $downloadsAfterBad = @(Get-ChildItem -LiteralPath (Join-Path $script:IsolatedRoot 'runba-test\cache\plugin-center\downloads') -File -ErrorAction SilentlyContinue).Count
    $v3Snap = Save-StateSnapshot -Label 'thirdparty-bad-upgrade-rollback' -IsolatedRoot $script:IsolatedRoot -EvidenceDir $script:EvidenceDir -RepoRoot $script:RepoRoot -PythonExe $script:PythonExe
    $rollbackRec = Get-RegistryPlugin -Registry $v3Rollback -PluginId $thirdPartyId
    Add-Check -Name 'bad_upgrade_rolls_back_old_version_and_data' -Status 'pass' -Detail "version=2.0.0 state=active lastFailure=$([string]$rollbackRec.last_failure.code) storageDigestUnchanged=true tempDownloads=$downloadsAfterBad packageSha256=$($pkgV3.sha256)" -Evidence @{ registrySnapshot = $v3Snap.registry.path; storageSha256 = $storageAfterBad }

    # 停用插件：命令与实例停止、数据保留，随后启动器搜索不再出现该本地命令。
    Invoke-WindowClick -Window $center -LogicalX 98.0 -LogicalY 121.5
    Start-Sleep -Milliseconds 400
    $localRowIndex = 6
    Invoke-WindowClick -Window $center -LogicalX 364.0 -LogicalY (197.0 + 60.0 * $localRowIndex)
    Start-Sleep -Milliseconds 220
    Invoke-WindowClick -Window $center -LogicalX 1032.5 -LogicalY 227.0
    $disabledReg = Wait-RegistryState -IsolatedRoot $script:IsolatedRoot -TimeoutSeconds 8 -Label '第三方插件禁用' -Predicate {
        param($reg) $rec = Get-RegistryPlugin -Registry $reg -PluginId $thirdPartyId; return ($null -ne $rec -and [string]$rec.state -eq 'disabled')
    }
    if ($null -eq $disabledReg) { throw '本地第三方插件禁用失败' }
    Start-Sleep -Milliseconds 250
    [void](Save-WindowScreenshot -Window $center -Directory $script:ScreenshotsDir -Name '19-thirdparty-disabled.png' -Scenario 'thirdparty-disabled-center' -Manifest $script:Screenshots)
    $disabledSnap = Save-StateSnapshot -Label 'thirdparty-disabled' -IsolatedRoot $script:IsolatedRoot -EvidenceDir $script:EvidenceDir -RepoRoot $script:RepoRoot -PythonExe $script:PythonExe
    $dataKeptOnDisable = Test-Path -LiteralPath $thirdPartyStorage -PathType Leaf
    $launcher = Close-AuxiliaryWindowToLauncher -Window $center -ExpectedTitle 'Runba 插件中心'
    $script:LauncherQuery = ''
    $stateBeforeDisabledQuery = Read-LauncherState -RepoRoot $script:RepoRoot -IsolatedRoot $script:IsolatedRoot -PythonExe $script:PythonExe
    $targetHistoryBefore = @($stateBeforeDisabledQuery.history | Where-Object { ([string]$_.id) -eq "plugin:${thirdPartyId}:probe" -and (Get-HistoryQueryText -Event $_) -eq 'p25probe' }).Count
    $storageDigestBeforeDisabled = Get-Sha256Hex $thirdPartyStorage
    $disabledQueryWindow = Set-LauncherQueryText -Text 'p25probe' -SettleMs 900
    [void](Save-WindowScreenshot -Window $disabledQueryWindow -Directory $script:ScreenshotsDir -Name '20-thirdparty-disabled-no-command.png' -Scenario 'thirdparty-disabled-command-absent' -Manifest $script:Screenshots)
    # 停用后 p25probe 仍会命中内置编码助手的即时结果（任意文本都触发），但不应再出现
    # 本地插件的"可直接处理当前输入"匹配组：窗口高度会从约 314 逻辑像素降到约 200。
    $disabledQuerySized = Get-DesktopWindowByTitle -Desktop $script:Desktop -ProcessId $script:CurrentHost.Pid -Title 'Runba' -TimeoutSeconds 3
    $sizeWindow = if ($null -ne $disabledQuerySized) { $disabledQuerySized } else { $disabledQueryWindow }
    $disabledLogicalHeight = [double]$sizeWindow.ClientHeight / [double]$sizeWindow.Scale
    $noMatchGroup = ($disabledLogicalHeight -lt 260.0)
    Send-WindowKey -Window $disabledQueryWindow -VirtualKey 0x0D -WaitMs 170
    Start-Sleep -Milliseconds 700
    $stateAfterDisabledQuery = Read-LauncherState -RepoRoot $script:RepoRoot -IsolatedRoot $script:IsolatedRoot -PythonExe $script:PythonExe
    $targetHistoryAfter = @($stateAfterDisabledQuery.history | Where-Object { ([string]$_.id) -eq "plugin:${thirdPartyId}:probe" -and (Get-HistoryQueryText -Event $_) -eq 'p25probe' }).Count
    $targetHistoryAbsent = ($targetHistoryAfter -eq $targetHistoryBefore)
    $storageDigestAfterDisabled = if (Test-Path -LiteralPath $thirdPartyStorage -PathType Leaf) { Get-Sha256Hex $thirdPartyStorage } else { '' }
    $storageUnchangedAfterDisabled = ($storageDigestAfterDisabled -eq $storageDigestBeforeDisabled)
    $afterDisabledEnter = Get-DesktopWindowByTitle -Desktop $script:Desktop -ProcessId $script:CurrentHost.Pid -Title 'Runba' -TimeoutSeconds 2
    if ($null -ne $afterDisabledEnter -and (([double]$afterDisabledEnter.ClientHeight / [double]$afterDisabledEnter.Scale) -ge 560.0)) {
        [void](Close-PluginPanelAndWait -PanelWindow $afterDisabledEnter -TimeoutSeconds 8)
    }
    if (-not ($dataKeptOnDisable -and $noMatchGroup -and $targetHistoryAbsent -and $storageUnchangedAfterDisabled)) {
        throw "停用后数据保留/命令消失校验失败：dataKept=$dataKeptOnDisable noMatchGroup=$noMatchGroup logicalHeight=$disabledLogicalHeight targetHistoryAdded=$(-not $targetHistoryAbsent) storageUnchanged=$storageUnchangedAfterDisabled"
    }
    $disabledLauncher = Show-LauncherWindow
    Send-WindowKey -Window $disabledLauncher -VirtualKey 0x1B -WaitMs 180
    $script:LauncherQuery = ''
    Add-Check -Name 'disable_stops_plugin_commands_and_keeps_data' -Status 'pass' -Detail "id=$thirdPartyId state=disabled noMatchGroup=true disabledQueryLogicalHeight=$([Math]::Round($disabledLogicalHeight,1)) targetHistoryAdded=false storageFileKept=true storageUnchanged=true" -Evidence @{ registrySnapshot = $disabledSnap.registry.path }

    # 启用 -> 卸载（默认保留数据）-> 清除保留数据。
    $center = Open-PluginCenterWindow
    Invoke-WindowClick -Window $center -LogicalX 98.0 -LogicalY 121.5
    Start-Sleep -Milliseconds 400
    Invoke-WindowClick -Window $center -LogicalX 364.0 -LogicalY (197.0 + 60.0 * $localRowIndex)
    Start-Sleep -Milliseconds 220
    Invoke-WindowClick -Window $center -LogicalX 611.0 -LogicalY 227.0
    $enabledReg = Wait-RegistryState -IsolatedRoot $script:IsolatedRoot -TimeoutSeconds 8 -Label '第三方插件启用' -Predicate {
        param($reg) $rec = Get-RegistryPlugin -Registry $reg -PluginId $thirdPartyId; return ($null -ne $rec -and [string]$rec.state -eq 'active' -and [string]$rec.version -eq '2.0.0')
    }
    if ($null -eq $enabledReg) { throw '本地第三方插件启用失败' }
    Invoke-WindowClick -Window $center -LogicalX 1077.5 -LogicalY 227.0
    $uninstalledReg = Wait-RegistryState -IsolatedRoot $script:IsolatedRoot -TimeoutSeconds 8 -Label '第三方插件卸载' -Predicate {
        param($reg) return ($null -eq (Get-RegistryPlugin -Registry $reg -PluginId $thirdPartyId))
    }
    if ($null -eq $uninstalledReg) { throw '本地第三方插件卸载失败' }
    $dataRetainedAfterUninstall = Test-Path -LiteralPath $thirdPartyStorage -PathType Leaf
    Start-Sleep -Milliseconds 250
    [void](Save-WindowScreenshot -Window $center -Directory $script:ScreenshotsDir -Name '21-thirdparty-uninstalled-retained.png' -Scenario 'thirdparty-uninstalled-data-retained' -Manifest $script:Screenshots)
    $uninstallSnap = Save-StateSnapshot -Label 'thirdparty-uninstalled' -IsolatedRoot $script:IsolatedRoot -EvidenceDir $script:EvidenceDir -RepoRoot $script:RepoRoot -PythonExe $script:PythonExe
    if (-not $dataRetainedAfterUninstall) { throw '卸载后独立数据目录未按默认策略保留' }
    # 已卸载记录在“已安装”列表六行之后显示保留数据行与清除按钮；清理数据需二次确认弹层。
    $dataCleared = $false
    for ($clearAttempt = 1; $clearAttempt -le 2 -and -not $dataCleared; $clearAttempt++) {
        Invoke-WindowClick -Window $center -LogicalX 490.0 -LogicalY 556.0
        Start-Sleep -Milliseconds 320
        if ($clearAttempt -eq 1) {
            [void](Save-WindowScreenshot -Window $center -Directory $script:ScreenshotsDir -Name '22-thirdparty-clear-confirm.png' -Scenario 'thirdparty-clear-data-confirmation' -Manifest $script:Screenshots)
        }
        # 清除数据弹层 560×300 居中，底部 64px 操作栏内的确认按钮中心为 (754, 498)。
        Invoke-WindowClick -Window $center -LogicalX 754.0 -LogicalY 498.0
        $dataCleared = Wait-Until -Condition { -not (Test-Path -LiteralPath $thirdPartyDataDir) } -TimeoutSeconds 4 -Label '清除保留数据'
        if (-not $dataCleared) {
            Invoke-WindowClick -Window $center -LogicalX 754.0 -LogicalY 498.0
            $dataCleared = Wait-Until -Condition { -not (Test-Path -LiteralPath $thirdPartyDataDir) } -TimeoutSeconds 3 -Label '清除保留数据重试'
        }
    }
    Start-Sleep -Milliseconds 300
    [void](Save-WindowScreenshot -Window $center -Directory $script:ScreenshotsDir -Name '23-thirdparty-data-cleared.png' -Scenario 'thirdparty-retained-data-cleared' -Manifest $script:Screenshots)
    $clearedSnap = Save-StateSnapshot -Label 'thirdparty-data-cleared' -IsolatedRoot $script:IsolatedRoot -EvidenceDir $script:EvidenceDir -RepoRoot $script:RepoRoot -PythonExe $script:PythonExe
    $launcher = Close-AuxiliaryWindowToLauncher -Window $center -ExpectedTitle 'Runba 插件中心'
    $script:LauncherQuery = ''
    Add-Check -Name 'uninstall_removes_plugin_retains_then_clears_data' -Status 'pass' -Detail "enabledVersion=2.0.0 uninstallRemovedRecord=true dataRetainedOnUninstall=$dataRetainedAfterUninstall dataCleared=$dataCleared retainedEntryCleared=true" -Evidence @{ uninstallSnapshot = $uninstallSnap.registry.path; clearedSnapshot = $clearedSnap.registry.path }
    if (-not $dataCleared) { throw '保留数据清除按钮未清除独立数据目录（检查坐标/界面布局变化）' }

    # 离线重启与市场缓存代恢复：先确保有两代缓存，再破坏当前代目录文件，重启验证回退上一个有效代并离线修复。
    $cacheDir = Join-Path $script:IsolatedRoot 'runba-test\cache\plugin-center'
    $generationsDir = Join-Path $cacheDir 'generations'
    $genCount = @(Get-ChildItem -LiteralPath $generationsDir -Directory -ErrorAction SilentlyContinue).Count
    if ($genCount -lt 2) {
        # Open-PluginCenterWindow 已等待一次自动刷新提交，再打开一次即可生成第二代。
        $center = Open-PluginCenterWindow
        $genCount = @(Get-ChildItem -LiteralPath $generationsDir -Directory -ErrorAction SilentlyContinue).Count
        [void](Close-AuxiliaryWindowToLauncher -Window $center -ExpectedTitle 'Runba 插件中心')
    }
    if ($genCount -lt 2) { throw "缓存代目录不足 2 个（$genCount），无法验证上一代恢复" }
    $quitBeforeOffline = Stop-ProductHostGraceful -HostInfo $script:CurrentHost -CliEnv $script:CliEnv -TimeoutSeconds 20
    if (-not (($quitBeforeOffline.quitExitCode -eq 0) -and $quitBeforeOffline.hostExited -and ($quitBeforeOffline.hostExitCode -eq 0) -and $quitBeforeOffline.cleanMarker -and (@($quitBeforeOffline.jobPidsAfterQuit).Count -eq 0) -and $quitBeforeOffline.handlesAllClosed)) {
        throw "离线重启前有序退出不干净：$(ConvertTo-Json $quitBeforeOffline -Compress -Depth 6)"
    }
    $cacheStatePath = Join-Path $cacheDir 'state.json'
    $cacheStateBefore = Read-JsonRetry $cacheStatePath
    $currentGeneration = [string]$cacheStateBefore.cacheGeneration
    if ([string]::IsNullOrWhiteSpace($currentGeneration)) { throw '市场根 state.json 缺少 cacheGeneration' }
    $currentGenerationDir = Join-Path $generationsDir $currentGeneration
    $corruptedCatalog = Join-Path $currentGenerationDir 'catalog.json'
    if (-not (Test-Path -LiteralPath $corruptedCatalog -PathType Leaf)) { throw "当前缓存代缺少 catalog.json：$corruptedCatalog" }
    $backupCorrupt = Join-Path $script:EvidenceDir 'state\corrupted-cache-catalog.json'
    Copy-Item -LiteralPath $corruptedCatalog -Destination $backupCorrupt -Force
    [System.IO.File]::WriteAllText($corruptedCatalog, '{"corrupted":', $script:RunbaP25Utf8NoBom)
    Write-Event -Kind 'cache-corrupted' -Data @{ generation = $currentGeneration; file = $corruptedCatalog; backup = $backupCorrupt }
    $script:CurrentHost = Start-ProductHost -Desktop $script:Desktop -Exe $runbaExe -WorkerExe $workerExe -IsolatedRoot $script:IsolatedRoot -MarketDir $script:MarketRoot -Profile $profile -Shortcut $shortcutKey -Sandbox $script:Sandbox -RunRoot $script:RunRoot -Label 'host-offline-recovery' -RendererMode $script:RendererMode
    $script:Hosts.Add($script:CurrentHost)
    $offlineStatus = Wait-ProductStatus -HostInfo $script:CurrentHost -Predicate { param($s) $s.running -eq $true } -TimeoutSeconds $StatusTimeoutSeconds -CliEnv $script:CliEnv
    if ($null -eq $offlineStatus) { throw "离线恢复重启未就绪：$($script:RunbaP25LastStatusProblem)" }
    Assert-HostShortcutActive -Status $offlineStatus -Label '离线恢复重启'
    $launcher = Wait-LauncherReady -TimeoutSeconds $StatusTimeoutSeconds
    $afterOfflineState = Read-LauncherState -RepoRoot $script:RepoRoot -IsolatedRoot $script:IsolatedRoot -PythonExe $script:PythonExe
    if ($null -eq $afterOfflineState) { throw '离线重启后无法读取启动器持久状态' }
    $pinnedKept = (@($afterOfflineState.pinnedIds) -contains $appId)
    $historyKept = (@($afterOfflineState.history).Count -ge 4)
    $offlineRegistry = Read-PluginRegistry -IsolatedRoot $script:IsolatedRoot
    $offlineMarketRecordsOk = $true
    foreach ($pluginId in $script:ExpectedPluginOrder) {
        $rec = Get-RegistryPlugin -Registry $offlineRegistry -PluginId $pluginId
        if ($null -eq $rec -or [string]$rec.state -ne 'active' -or [string]$rec.version -ne '1.0.0') { $offlineMarketRecordsOk = $false }
    }
    $offlineClipRecord = Get-RegistryPlugin -Registry $offlineRegistry -PluginId 'runba.clipboard'
    $offlineClipAuth = Get-AuthorizationSummary -Record $offlineClipRecord -RuntimeBases $script:RuntimeBases
    $offlineClipKept = (($offlineClipAuth.runtimeGranted -contains 'clipboard.read') -and ($offlineClipAuth.runtimeGranted -contains 'clipboard.watch'))
    if (-not ($pinnedKept -and $historyKept -and $offlineMarketRecordsOk -and $offlineClipKept)) {
        throw "离线重启持久化丢失：pinned=$pinnedKept history=$historyKept market6=$offlineMarketRecordsOk clipboardGrants=$offlineClipKept"
    }
    Clear-LauncherQuery
    Start-Sleep -Milliseconds 200
    [void](Save-WindowScreenshot -Window $launcher -Directory $script:ScreenshotsDir -Name '24-home-after-offline-restart.png' -Scenario 'home-after-offline-restart' -Manifest $script:Screenshots)
    $offlineQueryWindow = Set-LauncherQueryText -Text '0.1 + 0.2' -SettleMs 1200
    $historyBeforeOfflineRun = @($afterOfflineState.history).Count
    Send-WindowKey -Window $offlineQueryWindow -VirtualKey 0x0D -WaitMs 170
    $offlineRunState = Wait-LauncherState -RepoRoot $script:RepoRoot -IsolatedRoot $script:IsolatedRoot -PythonExe $script:PythonExe -TimeoutSeconds 14 -Label '离线计算插件执行' -Predicate {
        param($state)
        $history = @($state.history)
        if ($history.Count -le $historyBeforeOfflineRun) { return $false }
        foreach ($event in $history) {
            if (([string]$event.id).StartsWith('plugin:runba.calculator:', [System.StringComparison]::Ordinal) -and (Get-HistoryQueryText -Event $event) -eq '0.1 + 0.2') { return $true }
        }
        return $false
    }
    if ($null -eq $offlineRunState) { throw '离线重启后计算插件命令执行失败' }
    Start-Sleep -Milliseconds 400
    $offlinePanel = Get-DesktopWindowByTitle -Desktop $script:Desktop -ProcessId $script:CurrentHost.Pid -Title 'Runba' -TimeoutSeconds 3
    if ($null -ne $offlinePanel -and (([double]$offlinePanel.ClientHeight / [double]$offlinePanel.Scale) -ge 560.0)) {
        [void](Close-PluginPanelAndWait -PanelWindow $offlinePanel -TimeoutSeconds 8)
    }
    $launcher = Show-LauncherWindow
    Send-WindowKey -Window $launcher -VirtualKey 0x1B -WaitMs 180
    $script:LauncherQuery = ''
    $center = Open-PluginCenterWindow
    # 打开插件中心触发自动刷新；等到提交指针切换到新的有效代，而不是固定睡眠后抢读旧指针。
    $recoveryWait = Wait-Until -Condition {
        try {
            $stateNow = Read-JsonRetry $cacheStatePath
            $genNow = [string]$stateNow.cacheGeneration
            if ([string]::IsNullOrWhiteSpace($genNow) -or $genNow -eq $currentGeneration) { return $false }
            $catNow = Join-Path (Join-Path $generationsDir $genNow) 'catalog.json'
            if (-not (Test-Path -LiteralPath $catNow -PathType Leaf)) { return $false }
            return ((Get-Sha256Hex $catNow) -eq $script:MarketInfo.catalogSha256)
        } catch { return $false }
    } -TimeoutSeconds 10 -Label '离线市场缓存代恢复'
    $rootCatalogHash = if (Test-Path -LiteralPath (Join-Path $cacheDir 'catalog.json') -PathType Leaf) { Get-Sha256Hex (Join-Path $cacheDir 'catalog.json') } else { $null }
    $cacheStateAfter = Read-JsonRetry $cacheStatePath
    $genAfter = [string]$cacheStateAfter.cacheGeneration
    $genAfterValid = $false
    if ($genAfter -ne '' -and (Test-Path -LiteralPath (Join-Path (Join-Path $generationsDir $genAfter) 'catalog.json') -PathType Leaf)) {
        $genAfterValid = ((Get-Sha256Hex (Join-Path (Join-Path $generationsDir $genAfter) 'catalog.json')) -eq $script:MarketInfo.catalogSha256)
    }
    $cacheRecovered = $recoveryWait -and ($genAfter -ne $currentGeneration) -and ($rootCatalogHash -eq $script:MarketInfo.catalogSha256) -and $genAfterValid -and (-not [string]::IsNullOrWhiteSpace($genAfter))
    [void](Save-WindowScreenshot -Window $center -Directory $script:ScreenshotsDir -Name '25-offline-market-cache-recovered.png' -Scenario 'offline-market-cache-recovered' -Manifest $script:Screenshots)
    $offlineSnap = Save-StateSnapshot -Label 'offline-recovered' -IsolatedRoot $script:IsolatedRoot -EvidenceDir $script:EvidenceDir -RepoRoot $script:RepoRoot -PythonExe $script:PythonExe
    Add-Check -Name 'offline_restart_preserves_pin_history_plugins_permissions' -Status 'pass' -Detail "pinnedKept=$pinnedKept historyKept=$historyKept marketPluginsActive=6 clipboardGrantsKept=$offlineClipKept offlineCalculatorRan=true newPid=$($script:CurrentHost.Pid)"
    $cacheRecoveryStatus = if ($cacheRecovered) { 'pass' } else { 'fail' }
    Add-Check -Name 'offline_market_cache_generation_recovery' -Status $cacheRecoveryStatus -Detail "corruptedGeneration=$currentGeneration recoveredGeneration=$genAfter rootCatalogMatchesSnapshot=$($rootCatalogHash -eq $script:MarketInfo.catalogSha256) generationCatalogValid=$genAfterValid generationsBefore=$genCount generationsAfter=$(@(Get-ChildItem -LiteralPath $generationsDir -Directory -ErrorAction SilentlyContinue).Count)" -Evidence @{ corruptedCatalog = $corruptedCatalog; backup = $backupCorrupt; stateSnapshot = $offlineSnap.registry.path }
    if (-not $cacheRecovered) { throw '市场目录缓存代恢复失败' }
    $launcher = Close-AuxiliaryWindowToLauncher -Window $center -ExpectedTitle 'Runba 插件中心'
    Start-Sleep -Milliseconds 200
    [void](Save-WindowScreenshot -Window $launcher -Directory $script:ScreenshotsDir -Name '26-final-launcher.png' -Scenario 'final-launcher-after-offline-recovery' -Manifest $script:Screenshots)

    # 最终有序退出与产物/环境核对。
    $finalQuit = Stop-ProductHostGraceful -HostInfo $script:CurrentHost -CliEnv $script:CliEnv -TimeoutSeconds 20
    $finalQuitOk = ($finalQuit.quitExitCode -eq 0) -and $finalQuit.hostExited -and ($finalQuit.hostExitCode -eq 0) -and $finalQuit.cleanMarker -and (-not $finalQuit.fallbackTerminateUsed) -and (@($finalQuit.jobPidsAfterQuit).Count -eq 0) -and $finalQuit.handlesAllClosed
    if (-not $finalQuitOk) { throw "最终有序退出不干净：$(ConvertTo-Json $finalQuit -Compress -Depth 6)" }
    $statusAfterQuit = Get-RunbaStatus -HostInfo $script:CurrentHost -CliEnv $script:CliEnv
    if ($statusAfterQuit.result.exitCode -eq 0) { throw '宿主退出后 status 仍返回 0' }
    $binaryStable = $true
    foreach ($bin in $binaryInfo.files) {
        $pathNow = Join-Path $script:InstallDir $bin.name
        if (-not (Test-Path -LiteralPath $pathNow -PathType Leaf)) { $binaryStable = $false; continue }
        if ((Get-Sha256Hex $pathNow) -ne $script:BinaryHashesBefore[$bin.name]) { $binaryStable = $false }
    }
    if (-not $binaryStable) { throw '运行前后发布三件哈希发生变化' }
    Add-Check -Name 'graceful_quit_job_and_binary_hash_cleanup' -Status 'pass' -Detail "quitExit=$($finalQuit.quitExitCode) hostExit=$($finalQuit.hostExitCode) cleanMarker=$($finalQuit.cleanMarker) jobPidsAfter=0 handlesClosed=true statusAfterQuitNonZero=true binaryHashesUnchanged=true"

    $marketDigestAfter = Get-DirectoryDigest -Path $script:MarketRoot
    $snapshotUnchanged = ($marketDigestAfter.digest -eq $script:MarketInfo.digest)
    if (-not $snapshotUnchanged) { throw '测试市场快照在运行期间被修改' }
    $sandboxLeaks = @()
    foreach ($dir in @($script:Sandbox.Roaming, $script:Sandbox.Local)) {
        foreach ($name in @('Runba', 'RunbaTest', 'RunbaDevelopment')) {
            $candidate = Join-Path $dir $name
            if (Test-Path -LiteralPath $candidate) { $sandboxLeaks += $candidate }
        }
    }
    if ($sandboxLeaks.Count -gt 0) { throw "宿主写入真实/沙箱外生产目录痕迹：$($sandboxLeaks -join ',')" }
    $isolatedLeak = Test-Path -LiteralPath (Join-Path $script:IsolatedRoot 'runba-production')
    if ($isolatedLeak) { throw 'Test 隔离根出现 runba-production 目录' }
    Add-Check -Name 'snapshot_unchanged_and_no_production_writes' -Status 'pass' -Detail "testMarketDigestUnchanged=true sandboxProductionDirs=0 isolatedProductionDirs=0 isolatedRoot=$($script:IsolatedRoot)"

    # 安装包 TestMode 卸载：仅移除本次临时安装目录，隔离数据保留。
    $script:HostUninstallResult = [ordered]@{ applicable = $false; reason = '非本次安装包安装模式，跳过宿主卸载' }
    if ($script:HostMode -eq 'artifacts-testmode-install' -and -not $SkipHostUninstall) {
        $beforeUninstallIsolated = Test-Path -LiteralPath $dbPath -PathType Leaf
        $uninst = Uninstall-SetupTestMode -InstallDir $script:InstallDir -Sandbox $script:RunRoot -RunRoot $script:RunRoot
        $uninstOk = ($uninst.exited -and $uninst.exitCode -eq 0 -and $uninst.installRemoved -and $uninst.testModeSkippedSystem -and $uninst.handlesClosed -and (@($uninst.jobPidsAfter).Count -eq 0) -and $beforeUninstallIsolated -and (Test-Path -LiteralPath $dbPath -PathType Leaf))
        $script:HostUninstallResult = $uninst
        $script:HostUninstallResult.applicable = $true
        $uninstStatus = if ($uninstOk) { 'pass' } else { 'fail' }
        Add-Check -Name 'host_uninstall_testmode_removes_install_preserves_isolated_data' -Status $uninstStatus -Detail "exit=$($uninst.exitCode) installRemoved=$($uninst.installRemoved) skippedSystemIntegration=$($uninst.testModeSkippedSystem) jobPidsAfter=$(@($uninst.jobPidsAfter) -join ',') handlesClosed=$($uninst.handlesClosed) isolatedDataPreserved=$(Test-Path -LiteralPath $dbPath)"
        if (-not $uninstOk) { throw '主程序 TestMode 卸载未通过' }
    } elseif ($script:HostMode -eq 'artifacts-testmode-install' -and $SkipHostUninstall) {
        $script:HostUninstallResult = [ordered]@{ applicable = $false; reason = '调用方指定 -SkipHostUninstall' }
        Add-Check -Name 'host_uninstall_testmode_removes_install_preserves_isolated_data' -Status 'pending' -Detail '调用方指定 -SkipHostUninstall，未验证主程序卸载'
    } else {
        Add-Check -Name 'host_uninstall_testmode_removes_install_preserves_isolated_data' -Status 'skip' -Detail "调用方提供 $($script:HostMode) 输入，不卸载既有目录"
    }

    Add-ScreenshotCheck -MinimumCount 10
    $summaryNow = Get-CheckSummary
    if ($summaryNow.failed -gt 0) { $exitCode = 1 }
    elseif ($summaryNow.pending -gt 0) { $exitCode = 2 }
    else { $exitCode = 0 }
} catch {
    $script:ExecutionError = [ordered]@{ message = $_.Exception.Message; stack = $_.ScriptStackTrace }
    Add-Check -Name 'acceptance_aborted_on_error' -Status 'fail' -Detail $_.Exception.Message
    $exitCode = 1
} finally {
    # 关闭所有本次宿主、私有桌面并清理临时运行目录，同时保留证据目录与报告。
    $cleanupHosts = @()
    foreach ($hostInfo in $script:Hosts) {
        if ($null -eq $hostInfo) { continue }
        if (-not $hostInfo.Closed) {
            $stop = if ($hostInfo.Process.HostAlive()) { Stop-ProductHostGraceful -HostInfo $hostInfo -CliEnv $script:CliEnv -TimeoutSeconds 12 } else { Stop-ProductHostForce -HostInfo $hostInfo }
            $cleanupHosts += [ordered]@{ label = $hostInfo.Label; closed = $hostInfo.Closed; kind = $hostInfo.CloseKind; exitCode = $stop.hostExitCode }
        } else {
            $cleanupHosts += [ordered]@{ label = $hostInfo.Label; closed = $true; kind = $hostInfo.CloseKind; exitCode = $null }
        }
    }
    $desktopClosed = $true
    if ($null -ne $script:Desktop) { $desktopClosed = $script:Desktop.Close() }
    $desktopAfter = ''
    if ($script:DesktopBefore -ne '') {
        try { $desktopAfter = [RunbaP25.Native]::GetCurrentDesktopName() } catch { $desktopAfter = '' }
    }
    $binaryStableFinal = $true
    if ($null -ne $script:ArtifactInfo -and $script:HostMode -ne 'artifacts-testmode-install' -and $script:InstallDir -ne '') {
        $finalBinaries = @()
        if ($null -ne $script:ArtifactInfo.binaries -and $null -ne $script:ArtifactInfo.binaries.files) {
            $finalBinaries = @($script:ArtifactInfo.binaries.files)
        }
        foreach ($bin in $finalBinaries) {
            if ($null -eq $bin) { continue }
            $pathNow = Join-Path $script:InstallDir ([string]$bin.name)
            $expectedHash = if ($script:BinaryHashesBefore.ContainsKey([string]$bin.name)) { [string]$script:BinaryHashesBefore[[string]$bin.name] } else { '' }
            if ($expectedHash -eq '' -or -not (Test-Path -LiteralPath $pathNow -PathType Leaf) -or (Get-Sha256Hex $pathNow) -ne $expectedHash) { $binaryStableFinal = $false }
        }
    }
    $removedPaths = @()
    $keptPaths = @()
    if ($script:RunRoot -ne '' -and (Test-Path -LiteralPath $script:RunRoot)) {
        $runtimeDirs = @(
            @{ label = 'isolated'; path = $script:IsolatedRoot },
            @{ label = 'market'; path = $script:TestMarketExtract },
            @{ label = 'portable'; path = (Join-Path $script:RunRoot 'portable') },
            @{ label = 'sandbox'; path = (Join-Path $script:RunRoot 'sandbox') },
            @{ label = 'testdata'; path = (Join-Path $script:RunRoot 'testdata') },
            @{ label = 'packages'; path = (Join-Path $script:RunRoot 'packages') }
        )
        if ($script:HostMode -eq 'artifacts-testmode-install') {
            $runtimeDirs += @{ label = 'install'; path = $script:InstallDir }
            # P24w4 v2 TestMode 安装会在绑定 TEMP(本次运行根) 下创建 runba-isolated-*；
            # 卸载器未 /CLEARDATA 时会保留，由本次一次性清理统一移除，绝不枚举真实 TEMP。
            foreach ($boundRoot in @(Get-ChildItem -LiteralPath $script:RunRoot -Directory -Filter 'runba-isolated-*' -Force -ErrorAction SilentlyContinue)) {
                $runtimeDirs += @{ label = 'install-test-root'; path = $boundRoot.FullName }
            }
            # Inno 卸载器可能在本次运行根留下 is-*.tmp（含卸载暂存/延迟清理文件），同样属于测试临时目录。
            foreach ($tempDir in @(Get-ChildItem -LiteralPath $script:RunRoot -Directory -Filter 'is-*.tmp' -Force -ErrorAction SilentlyContinue)) {
                $runtimeDirs += @{ label = 'installer-temp'; path = $tempDir.FullName }
            }
        }
        foreach ($entry in $runtimeDirs) {
            if ([string]::IsNullOrWhiteSpace($entry.path)) { continue }
            if ($entry.label -eq 'install' -and $script:GivenInstallDir -ne '') { continue }
            if ($entry.label -eq 'install' -and $script:HostMode -eq 'portable-zip') { continue }
            if ($KeepTemp) {
                if (Test-Path -LiteralPath $entry.path) { $keptPaths += $entry.path }
            } else {
                $ok = Remove-DirectoryStrict -Path $entry.path
                $removedPaths += [ordered]@{ label = $entry.label; path = $entry.path; removed = $ok }
            }
        }
    }
    $desktopOk = ($null -eq $script:Desktop -or $desktopClosed) -and ($desktopAfter -eq $script:DesktopBefore)
    $cleanupOk = $desktopOk -and $binaryStableFinal -and (@($removedPaths | Where-Object { -not $_.removed }).Count -eq 0)
    $script:FinalCleanup = [ordered]@{
        hosts = $cleanupHosts
        desktopClosed = $desktopClosed
        currentDesktopBefore = $script:DesktopBefore
        currentDesktopAfter = $desktopAfter
        currentDesktopUnchanged = ($desktopAfter -eq $script:DesktopBefore)
        runtimePathsRemoved = $removedPaths
        keptPaths = $keptPaths
        keepTemp = [bool]$KeepTemp
        binaryHashesUnchanged = $binaryStableFinal
        runRoot = $script:RunRoot
        reportPath = $script:ReportPath
        evidenceDir = $script:EvidenceDir
        targetSoakTouched = $false
    }
    if ($script:RunRoot -ne '' -and $script:ReportPath -ne '') {
        $cleanupStatus = if ($cleanupOk) { 'pass' } else { 'fail' }
        Add-Check -Name 'final_cleanup_desktop_and_working_dirs' -Status $cleanupStatus -Detail "desktopClosed=$desktopClosed currentDesktop=$($script:DesktopBefore)->$($desktopAfter) removed=$(@($removedPaths | Where-Object { $_.removed }).Count)/$($removedPaths.Count) kept=$($keptPaths.Count) binaryHashesUnchanged=$binaryStableFinal targetSoakTouched=false"
        try {
            $summaryFinal = Get-CheckSummary
            if ($summaryFinal.failed -gt 0) { $exitCode = 1 }
            elseif ($exitCode -eq 0 -and $summaryFinal.pending -gt 0) { $exitCode = 2 }
            $reportPathToWrite = $script:ReportPath
            if ($reportPathToWrite -ne '') {
                $report = Write-FinalReport -ExitCode $exitCode
            }
        } catch {
            Write-Host "写出最终报告失败：$($_.Exception.Message)" -ForegroundColor Red
            if ($exitCode -eq 0) { $exitCode = 1 }
        }
    }
    Close-RunbaP25EventLog
}

if ($script:ReportPath) { Write-Host "P25e 报告：$($script:ReportPath)" }
exit $exitCode
