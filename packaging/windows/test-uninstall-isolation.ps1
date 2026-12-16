# @author kongweiguang
# Runba P24w4 测试模式卸载隔离验收（仅系统临时目录自建根 + 虚构哨兵 AppData）。
# - 只把现有 Release 三件当作安装包载荷（调用 ISCC 临时输出 setup），不编译、不启动 runba、不运行便携模式；
# - 所有 TEMP/TMP 均指向本次测试自建目录，包含安装时 TEMP 与变更后的虚构 fake-user 目录；
# - 虚构哨兵 AppData 仅位于自建测试根内，绝不使用真实用户 AppData/主目录作为 TEMP 或清理目标；
# - 只静默运行测试模式安装器/卸载器，不碰注册表、桌面、凭据、现有 dist 或 target/soak。

[CmdletBinding()]
param(
    [switch]$KeepTemp
)

#requires -Version 7.0
Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'

$script:TestRoot = $null
$script:Results = [System.Collections.Generic.List[object]]::new()

# 计算文件/字节 SHA-256，用于证明失败清理不会改动数据与虚构哨兵。
function Get-FileSha256([string]$Path) {
    if (-not (Test-Path -LiteralPath $Path -PathType Leaf)) { return '' }
    return (Get-FileHash -LiteralPath $Path -Algorithm SHA256).Hash.ToLowerInvariant()
}

# 写 UTF-8 无 BOM 文本，用于构造/篡改测试证明与标识文件。
function Write-Utf8NoBom([string]$Path, [string]$Text) {
    [System.IO.File]::WriteAllText($Path, $Text, [System.Text.UTF8Encoding]::new($false))
}

# 采集进程退出码与输出；子进程环境仅覆盖 TEMP/TMP 到测试自建目录。
function Invoke-Capture {
    param(
        [Parameter(Mandatory = $true)][string]$FilePath,
        [string[]]$Arguments = @(),
        [hashtable]$EnvOverrides = @{},
        [int]$TimeoutMs = 180000
    )
    $psi = [System.Diagnostics.ProcessStartInfo]::new()
    $psi.FileName = $FilePath
    $psi.UseShellExecute = $false
    $psi.CreateNoWindow = $true
    $psi.RedirectStandardOutput = $true
    $psi.RedirectStandardError = $true
    $psi.StandardOutputEncoding = [System.Text.Encoding]::UTF8
    $psi.StandardErrorEncoding = [System.Text.Encoding]::UTF8
    foreach ($a in $Arguments) { $psi.ArgumentList.Add($a) }
    foreach ($key in $EnvOverrides.Keys) { $psi.Environment[$key] = [string]$EnvOverrides[$key] }
    $p = [System.Diagnostics.Process]::Start($psi)
    try {
        $outTask = $p.StandardOutput.ReadToEndAsync()
        $errTask = $p.StandardError.ReadToEndAsync()
        if (-not $p.WaitForExit($TimeoutMs)) {
            try { $p.Kill($true) } catch { }
            throw "进程超时：$FilePath"
        }
        $p.WaitForExit()
        return [pscustomobject]@{ exitCode = $p.ExitCode; stdout = $outTask.GetAwaiter().GetResult(); stderr = $errTask.GetAwaiter().GetResult() }
    }
    finally {
        $p.Dispose()
    }
}

# 记录一项测试结果；失败时保留实际退出码/日志原因。
function Add-TestResult([string]$Name, [bool]$Pass, [string]$Detail) {
    $script:Results.Add([ordered]@{ name = $Name; pass = $Pass; detail = $Detail })
    $tag = if ($Pass) { 'PASS' } else { 'FAIL' }
    Write-Host "[$tag] $Name - $Detail"
}

# 确认路径严格位于本次自建测试根内，防止任何清理/写入意外指向根外或真实用户目录。
function Assert-UnderTestRoot([string]$Path, [string]$Label) {
    $root = [System.IO.Path]::GetFullPath($script:TestRoot).TrimEnd('\')
    $full = [System.IO.Path]::GetFullPath($Path).TrimEnd('\')
    if (-not ($full.Equals($root, [System.StringComparison]::OrdinalIgnoreCase) -or
        $full.StartsWith($root + '\', [System.StringComparison]::OrdinalIgnoreCase))) {
        throw "$Label 不在自建测试根内，拒绝继续：$full"
    }
    if ($full -match '\\target\\soak(\\|$)') { throw "$Label 禁止访问 target/soak" }
}

# 解析安装证明文件为键值/行列表，验证新版 v2 绑定字段。
function Read-ProofLines([string]$InstallDir) {
    $path = Join-Path $InstallDir '.runba-install-mode'
    if (-not (Test-Path -LiteralPath $path -PathType Leaf)) { return $null }
    return @(Get-Content -LiteralPath $path -Encoding UTF8)
}

# 从证明行中提取值；格式不符返回空字符串。
function Get-ProofValue([object]$Lines, [string]$Prefix) {
    if ($null -eq $Lines) { return '' }
    foreach ($line in @($Lines)) {
        if ($line.StartsWith($Prefix, [System.StringComparison]::Ordinal)) {
            return $line.Substring($Prefix.Length)
        }
    }
    return ''
}

# 创建独立测试用例目录（安装时 TEMP、虚构 fake-user 目录、安装目录与日志都在自建测试根内）。
function New-Case([string]$Name) {
    $caseDir = Join-Path $script:TestRoot $Name
    Assert-UnderTestRoot $caseDir '用例目录'
    $installTemp = Join-Path $caseDir 'install-temp'
    $fakeUser = Join-Path $caseDir 'fake-user'
    $installDir = Join-Path $installTemp 'inst'
    $logs = Join-Path $caseDir 'logs'
    New-Item -ItemType Directory -Path $installTemp, $fakeUser, $logs -Force | Out-Null
    return [pscustomobject]@{
        name = $Name
        dir = $caseDir
        installTemp = $installTemp
        fakeUser = $fakeUser
        installDir = $installDir
        logs = $logs
    }
}

# 用现有 Release 三件作载荷，在临时输出目录编译测试用 setup；不运行 Cargo/安装包之外的程序。
function Build-TestSetup {
    $iss = Join-Path $PSScriptRoot 'runba.iss'
    $repo = (Resolve-Path -LiteralPath (Join-Path $PSScriptRoot '..\..')).Path
    $binDir = Join-Path $repo 'target\release'
    foreach ($name in @('runba.exe', 'runba-script-worker.exe', 'runba-plugin-host.exe')) {
        if (-not (Test-Path -LiteralPath (Join-Path $binDir $name) -PathType Leaf)) {
            throw "缺少 Release 载荷：$(Join-Path $binDir $name)（本验收不编译）"
        }
    }
    $candidates = @()
    if ($env:ISCC -and $env:ISCC.Trim() -ne '') { $candidates += $env:ISCC.Trim() }
    if ($env:LOCALAPPDATA) { $candidates += (Join-Path $env:LOCALAPPDATA 'Programs\Inno Setup 6\ISCC.exe') }
    if (${env:ProgramFiles(x86)}) { $candidates += (Join-Path ${env:ProgramFiles(x86)} 'Inno Setup 6\ISCC.exe') }
    $iscc = $null
    foreach ($candidate in $candidates) {
        if (Test-Path -LiteralPath $candidate -PathType Leaf) { $iscc = $candidate; break }
    }
    if ($null -eq $iscc) { throw '找不到 ISCC.exe（Inno Setup 6）' }
    $outDir = Join-Path $script:TestRoot 'setup-out'
    Assert-UnderTestRoot $outDir 'setup 输出目录'
    New-Item -ItemType Directory -Path $outDir -Force | Out-Null
    $args = @(
        '/Q', '/DVersion=0.1.0', '/DVersionNumeric=0.1.0.0', '/DArch=x64',
        "/DSourceDir=$binDir", "/DOutputDir=$outDir", '/DOutputBaseFilename=Runba-0.1.0-windows-x64-setup', $iss
    )
    $result = Invoke-Capture -FilePath $iscc -Arguments $args -TimeoutMs 300000
    if ($result.exitCode -ne 0) {
        throw "临时测试安装包编译失败（$($result.exitCode)）：$($result.stdout.Trim()) $($result.stderr.Trim())"
    }
    $setup = Join-Path $outDir 'Runba-0.1.0-windows-x64-setup.exe'
    if (-not (Test-Path -LiteralPath $setup -PathType Leaf)) { throw "临时测试安装包未生成：$setup" }
    return $setup
}

# 以隔离测试模式静默安装到用例自建目录；TEMP/TMP 只指向用例 install-temp。
function Invoke-TestInstall([object]$Case, $SetupPath, [string]$LogSuffix = 'install') {
    Assert-UnderTestRoot $Case.installDir '安装目录'
    Assert-UnderTestRoot $Case.installTemp '安装时 TEMP'
    $log = Join-Path $Case.logs "$LogSuffix.log"
    $args = @(
        '/VERYSILENT', '/SUPPRESSMSGBOXES', '/NORESTART', '/SP-',
        "/DIR=$($Case.installDir)", '/TESTMODE=1', '/TESTDATA=AppData', "/LOG=$log"
    )
    return Invoke-Capture -FilePath $SetupPath -Arguments $args -EnvOverrides @{ TEMP = $Case.installTemp; TMP = $Case.installTemp }
}

# 运行测试模式卸载器；TEMP/TMP 显式指向用例内自建路径（可传安装时 TEMP 或虚构 fake-user），绝不使用真实用户路径。
function Invoke-TestUninstall {
    param(
        [object]$Case,
        [string]$TempPath,
        [string]$LogName,
        [switch]$ClearData,
        [switch]$TestMode = $true
    )
    $unins = Join-Path $Case.installDir 'unins000.exe'
    if (-not (Test-Path -LiteralPath $unins -PathType Leaf)) { throw "卸载器不存在：$unins" }
    Assert-UnderTestRoot $TempPath '卸载 TEMP'
    $log = Join-Path $Case.logs "$LogName.log"
    $args = @('/VERYSILENT', '/SUPPRESSMSGBOXES', '/NORESTART')
    if ($TestMode) { $args += '/TESTMODE=1' }
    if ($ClearData) { $args += '/CLEARDATA=1' }
    $args += "/LOG=$log"
    return Invoke-Capture -FilePath $unins -Arguments $args -EnvOverrides @{ TEMP = $TempPath; TMP = $TempPath }
}

# 等待卸载器第二阶段完成文件系统删除，避免只凭退出码误判。
function Wait-Until([scriptblock]$Condition, [int]$TimeoutMs = 15000) {
    $deadline = [DateTime]::UtcNow.AddMilliseconds($TimeoutMs)
    while ([DateTime]::UtcNow -lt $deadline) {
        if (& $Condition) { return $true }
        Start-Sleep -Milliseconds 200
    }
    return (& $Condition)
}

# 创建绑定隔离根下的测试数据与用例 fake-user/AppData 中的虚构哨兵文件；返回关键文件哈希。
function New-Sentinels([object]$Case, [string]$BoundRoot) {
    Assert-UnderTestRoot $BoundRoot '绑定隔离根'
    $boundBase = Join-Path $BoundRoot 'AppData'
    $boundRoam = Join-Path $boundBase 'Roaming\Runba\data'
    $boundLocal = Join-Path $boundBase 'Local\Runba\logs'
    $fakeRoam = Join-Path $Case.fakeUser 'AppData\Roaming\Runba\data'
    $fakeLocal = Join-Path $Case.fakeUser 'AppData\Local\Runba\logs'
    foreach ($p in @($boundRoam, $boundLocal, $fakeRoam, $fakeLocal)) {
        Assert-UnderTestRoot $p '哨兵目录'
        New-Item -ItemType Directory -Path $p -Force | Out-Null
    }
    $boundRoamSentinel = Join-Path $boundRoam 'bound-roam.txt'
    $boundLocalSentinel = Join-Path $boundLocal 'bound-local.txt'
    $fakeRoamSentinel = Join-Path $fakeRoam 'fake-roam.txt'
    $fakeLocalSentinel = Join-Path $fakeLocal 'fake-local.txt'
    Write-Utf8NoBom $boundRoamSentinel "bound-roam`n"
    Write-Utf8NoBom $boundLocalSentinel "bound-local`n"
    Write-Utf8NoBom $fakeRoamSentinel "fake-roam-sentinel`n"
    Write-Utf8NoBom $fakeLocalSentinel "fake-local-sentinel`n"
    return [pscustomobject]@{
        boundRoam = $boundRoamSentinel
        boundLocal = $boundLocalSentinel
        fakeRoam = $fakeRoamSentinel
        fakeLocal = $fakeLocalSentinel
        hashes = [ordered]@{
            boundRoam = Get-FileSha256 $boundRoamSentinel
            boundLocal = Get-FileSha256 $boundLocalSentinel
            fakeRoam = Get-FileSha256 $fakeRoamSentinel
            fakeLocal = Get-FileSha256 $fakeLocalSentinel
        }
    }
}

# 检查哨兵是否全部存在且哈希未变。
function Test-SentinelHashes([object]$Sentinels) {
    return (Test-Path -LiteralPath $Sentinels.boundRoam -PathType Leaf) -and
        (Test-Path -LiteralPath $Sentinels.boundLocal -PathType Leaf) -and
        (Test-Path -LiteralPath $Sentinels.fakeRoam -PathType Leaf) -and
        (Test-Path -LiteralPath $Sentinels.fakeLocal -PathType Leaf) -and
        ((Get-FileSha256 $Sentinels.boundRoam) -eq $Sentinels.hashes.boundRoam) -and
        ((Get-FileSha256 $Sentinels.boundLocal) -eq $Sentinels.hashes.boundLocal) -and
        ((Get-FileSha256 $Sentinels.fakeRoam) -eq $Sentinels.hashes.fakeRoam) -and
        ((Get-FileSha256 $Sentinels.fakeLocal) -eq $Sentinels.hashes.fakeLocal)
}

# 读取 proof 中的专用隔离根并验证目录名/标识文件/UTF-8 证明字段一致。
function Test-BoundProof([object]$Case, [object]$Lines) {
    if ($null -eq $Lines -or @($Lines).Count -ne 6) { return $false }
    if ($Lines[0] -ne 'RUNBA_MODE_PROOF=2' -or $Lines[1] -ne 'MODE=TEST') { return $false }
    $testTemp = Get-ProofValue $Lines 'TESTTEMP='
    $testRoot = Get-ProofValue $Lines 'TESTROOT='
    $testId = Get-ProofValue $Lines 'TESTID='
    $testData = Get-ProofValue $Lines 'TESTDATA='
    if (($testTemp -eq '') -or ($testRoot -eq '') -or ($testId -eq '') -or ($testData -ne 'AppData')) { return $false }
    if (-not $testTemp.Equals($Case.installTemp, [System.StringComparison]::OrdinalIgnoreCase)) { return $false }
    if (-not [System.IO.Path]::GetDirectoryName($testRoot).Equals($Case.installTemp, [System.StringComparison]::OrdinalIgnoreCase)) { return $false }
    if (-not [System.IO.Path]::GetFileName($testRoot).Equals("runba-isolated-$testId", [System.StringComparison]::OrdinalIgnoreCase)) { return $false }
    $idFile = Join-Path $testRoot '.runba-isolation-id'
    if (-not (Test-Path -LiteralPath $idFile -PathType Leaf)) { return $false }
    $idLines = @(Get-Content -LiteralPath $idFile -Encoding UTF8)
    if ($idLines.Count -ne 2 -or $idLines[0] -ne 'RUNBA_ISOLATION_ID=2' -or $idLines[1] -ne "TOKEN=$testId") { return $false }
    return $true
}

# 校验成功清除时：安装移除、绑定根内数据移除、专用根/标识保留、虚构哨兵 AppData 完整。
function Invoke-PositiveCase([string]$Name, [object]$Case, $SetupPath, [bool]$ClearData) {
    $install = Invoke-TestInstall $Case $SetupPath
    if ($install.exitCode -ne 0) { throw "安装失败：$($install.exitCode)" }
    $lines = Read-ProofLines $Case.installDir
    if (-not (Test-BoundProof $Case $lines)) { throw '安装证明不是预期的 v2 绑定格式' }
    $boundRoot = Get-ProofValue $lines 'TESTROOT='
    $sentinels = New-Sentinels $Case $boundRoot
    $uninstall = Invoke-TestUninstall -Case $Case -TempPath $Case.fakeUser -LogName "$Name-uninstall" -ClearData:$ClearData
    $removed = Wait-Until { -not (Test-Path -LiteralPath $Case.installDir) }
    $rootMarkerKept = Test-Path -LiteralPath (Join-Path $boundRoot '.runba-isolation-id') -PathType Leaf
    $fakeKept = (Get-FileSha256 $sentinels.fakeRoam) -eq $sentinels.hashes.fakeRoam -and
        (Get-FileSha256 $sentinels.fakeLocal) -eq $sentinels.hashes.fakeLocal
    $boundRoamDir = Join-Path $boundRoot 'AppData\Roaming\Runba'
    $boundLocalDir = Join-Path $boundRoot 'AppData\Local\Runba'
    if ($ClearData) {
        $dataRemoved = (-not (Test-Path -LiteralPath $boundRoamDir)) -and (-not (Test-Path -LiteralPath $boundLocalDir))
        $ok = ($uninstall.exitCode -eq 0) -and $removed -and $dataRemoved -and $rootMarkerKept -and $fakeKept
        $detail = "exit=$($uninstall.exitCode) installRemoved=$removed boundDataRemoved=$dataRemoved boundRootMarkerKept=$rootMarkerKept fakeAppDataKept=$fakeKept"
    }
    else {
        $dataKept = Test-SentinelHashes $sentinels
        $ok = ($uninstall.exitCode -eq 0) -and $removed -and $dataKept -and $rootMarkerKept -and $fakeKept
        $detail = "exit=$($uninstall.exitCode) installRemoved=$removed boundDataKept=$dataKept boundRootMarkerKept=$rootMarkerKept fakeAppDataKept=$fakeKept"
    }
    Add-TestResult $Name $ok $detail
}

# 损坏/冲突负测：证明或标识/路径被破坏后，测试模式卸载器必须非零中止且安装、绑定数据、虚构哨兵全部不变。
function Invoke-NegativeProofCase([string]$Name, [object]$Case, $SetupPath, [scriptblock]$Mutate) {
    $install = Invoke-TestInstall $Case $SetupPath
    if ($install.exitCode -ne 0) { throw "安装失败：$($install.exitCode)" }
    $lines = Read-ProofLines $Case.installDir
    if (-not (Test-BoundProof $Case $lines)) { throw '安装证明不是预期的 v2 绑定格式' }
    $boundRoot = Get-ProofValue $lines 'TESTROOT='
    $sentinels = New-Sentinels $Case $boundRoot
    & $Mutate $Case $lines $boundRoot
    $installSnapshot = @{}
    foreach ($file in Get-ChildItem -LiteralPath $Case.installDir -Force) {
        if (-not $file.PSIsContainer) { $installSnapshot[$file.Name] = Get-FileSha256 $file.FullName }
    }
    $uninstall = Invoke-TestUninstall -Case $Case -TempPath $Case.fakeUser -LogName "$Name-uninstall" -ClearData
    $installIntact = Test-Path -LiteralPath (Join-Path $Case.installDir 'unins000.exe') -PathType Leaf
    if ($installIntact) {
        foreach ($key in $installSnapshot.Keys) {
            if ((Get-FileSha256 (Join-Path $Case.installDir $key)) -ne $installSnapshot[$key]) { $installIntact = $false }
        }
    }
    $dataIntact = Test-SentinelHashes $sentinels
    $log = Join-Path $Case.logs "$Name-uninstall.log"
    $logText = if (Test-Path -LiteralPath $log) { [System.IO.File]::ReadAllText($log, [System.Text.Encoding]::Unicode) } else { '' }
    $ok = ($uninstall.exitCode -ne 0) -and $installIntact -and $dataIntact
    $detail = "exit=$($uninstall.exitCode) installIntact=$installIntact boundAndFakeSentinelsIntact=$dataIntact refusedLog=$($logText -match 'Uninstall aborted|Data cleanup refused')"
    Add-TestResult $Name $ok $detail
}

try {
    $script:TestRoot = Join-Path ([System.IO.Path]::GetTempPath()) ('runba-p24w4-uninstall-tests-' + [Guid]::NewGuid().ToString('N').Substring(0, 8))
    if ($script:TestRoot -match '\\target\\soak(\\|$)') { throw '禁止访问 target/soak' }
    New-Item -ItemType Directory -Path $script:TestRoot | Out-Null
    Assert-UnderTestRoot $script:TestRoot '自建测试根'

    $setup = Build-TestSetup

    # 正向 1：P24r3 5 复现场景——安装时 TEMP 在自建 install-temp，安装后把卸载器 TEMP 改为自建 fake-user，
    # 且 TESTDATA=AppData；卸载只清理安装时绑定的专属隔离根，绝不删除 fake-user/AppData 虚构哨兵（更不碰真实 AppData）。
    try {
        $case = New-Case 'positive-temp-change-clear'
        Invoke-PositiveCase 'positive_temp_change_clears_bound_root_not_fake_appdata' $case $setup $true
    }
    catch {
        Add-TestResult 'positive_temp_change_clears_bound_root_not_fake_appdata' $false ("异常：$($_.Exception.Message)")
    }

    # 正向 2：默认卸载（未传 /CLEARDATA=1）保留绑定隔离根数据；虚构哨兵不受影响。
    try {
        $case = New-Case 'positive-preserve-default'
        Invoke-PositiveCase 'positive_uninstall_default_preserves_bound_data' $case $setup $false
    }
    catch {
        Add-TestResult 'positive_uninstall_default_preserves_bound_data' $false ("异常：$($_.Exception.Message)")
    }

    # 正向 3：测试模式升级复用同一专属隔离根与标识，保留数据；随后 TEMP 改变卸载仍只清理绑定根。
    try {
        $case = New-Case 'positive-upgrade-reuse'
        $first = Invoke-TestInstall $case $setup 'install-first'
        if ($first.exitCode -ne 0) { throw "首次安装失败：$($first.exitCode)" }
        $lines1 = Read-ProofLines $case.installDir
        if (-not (Test-BoundProof $case $lines1)) { throw '首次安装证明非法' }
        $root1 = Get-ProofValue $lines1 'TESTROOT='
        $id1 = Get-ProofValue $lines1 'TESTID='
        $sentinels = New-Sentinels $case $root1
        $second = Invoke-TestInstall $case $setup 'install-second'
        if ($second.exitCode -ne 0) { throw "覆盖安装失败：$($second.exitCode)" }
        $lines2 = Read-ProofLines $case.installDir
        $root2 = Get-ProofValue $lines2 'TESTROOT='
        $id2 = Get-ProofValue $lines2 'TESTID='
        $reused = ($root1 -eq $root2) -and ($id1 -eq $id2) -and (Test-BoundProof $case $lines2)
        $dataPreserved = Test-SentinelHashes $sentinels
        $uninstall = Invoke-TestUninstall -Case $case -TempPath $case.fakeUser -LogName 'upgrade-uninstall' -ClearData
        $removed = Wait-Until { -not (Test-Path -LiteralPath $case.installDir) }
        $boundGone = (-not (Test-Path -LiteralPath (Join-Path $root2 'AppData\Roaming\Runba'))) -and
            (-not (Test-Path -LiteralPath (Join-Path $root2 'AppData\Local\Runba')))
        $fakeKept = ((Get-FileSha256 $sentinels.fakeRoam) -eq $sentinels.hashes.fakeRoam) -and
            ((Get-FileSha256 $sentinels.fakeLocal) -eq $sentinels.hashes.fakeLocal)
        $ok = $reused -and $dataPreserved -and ($uninstall.exitCode -eq 0) -and $removed -and $boundGone -and $fakeKept
        Add-TestResult 'positive_test_upgrade_reuses_bound_root' $ok "reused=$reused dataPreserved=$dataPreserved exit=$($uninstall.exitCode) removed=$removed boundGone=$boundGone fakeKept=$fakeKept"
    }
    catch {
        Add-TestResult 'positive_test_upgrade_reuses_bound_root' $false ("异常：$($_.Exception.Message)")
    }

    # 负向：证明缺失、旧版/损坏/额外行、TESTROOT 被篡改到虚构 AppData、TESTDATA 穿越、标识缺失/不匹配、旧标记冲突、
    # 真实 MODE=INSTALLED 配 /TESTMODE=1 冲突；全部必须非零中止且不改动安装/绑定数据/虚构哨兵。
    $negativeCases = @(
        [ordered]@{ name = 'negative_proof_missing'; mutate = { param($c, $l, $r) Remove-Item -LiteralPath (Join-Path $c.installDir '.runba-install-mode') -Force } },
        [ordered]@{ name = 'negative_proof_old_v1'; mutate = { param($c, $l, $r) Write-Utf8NoBom (Join-Path $c.installDir '.runba-install-mode') "RUNBA_MODE_PROOF=1`r`nMODE=TEST`r`nTESTDATA=AppData`r`n" } },
        [ordered]@{ name = 'negative_proof_extra_line'; mutate = { param($c, $l, $r) Write-Utf8NoBom (Join-Path $c.installDir '.runba-install-mode') ((@($l) + @('EXTRA=1') -join "`r`n") + "`r`n") } },
        [ordered]@{ name = 'negative_proof_testdata_traversal'; mutate = { param($c, $l, $r)
                $newLines = @($l)
                for ($i = 0; $i -lt $newLines.Count; $i++) { if ($newLines[$i].StartsWith('TESTDATA=')) { $newLines[$i] = 'TESTDATA=..\fake-user\AppData' } }
                Write-Utf8NoBom (Join-Path $c.installDir '.runba-install-mode') (($newLines -join "`r`n") + "`r`n")
            } },
        [ordered]@{ name = 'negative_proof_root_tampered_to_fake_appdata'; mutate = { param($c, $l, $r)
                $newLines = @($l)
                for ($i = 0; $i -lt $newLines.Count; $i++) { if ($newLines[$i].StartsWith('TESTROOT=')) { $newLines[$i] = 'TESTROOT=' + (Join-Path $c.fakeUser 'AppData') } }
                Write-Utf8NoBom (Join-Path $c.installDir '.runba-install-mode') (($newLines -join "`r`n") + "`r`n")
            } },
        [ordered]@{ name = 'negative_identity_marker_missing'; mutate = { param($c, $l, $r) Remove-Item -LiteralPath (Join-Path $r '.runba-isolation-id') -Force } },
        [ordered]@{ name = 'negative_identity_token_mismatch'; mutate = { param($c, $l, $r)
                $idPath = Join-Path $r '.runba-isolation-id'
                $idLines = @(Get-Content -LiteralPath $idPath -Encoding UTF8)
                $idLines[1] = 'TOKEN=wrong-token'
                Write-Utf8NoBom $idPath (($idLines -join "`r`n") + "`r`n")
            } },
        [ordered]@{ name = 'negative_legacy_marker_conflict'; mutate = { param($c, $l, $r) Write-Utf8NoBom (Join-Path $c.installDir '.runba-testmode') "TESTMODE=1`r`nTESTDATA=AppData`r`n" } },
        [ordered]@{ name = 'negative_installed_proof_with_testflag'; mutate = { param($c, $l, $r) Write-Utf8NoBom (Join-Path $c.installDir '.runba-install-mode') "RUNBA_MODE_PROOF=1`r`nMODE=INSTALLED`r`n" } }
    )
    foreach ($nc in $negativeCases) {
        try {
            $case = New-Case $nc.name
            Invoke-NegativeProofCase $nc.name $case $setup $nc.mutate
        }
        catch {
            Add-TestResult $nc.name $false ("异常：$($_.Exception.Message)")
        }
    }

    # 负向：绑定根内出现目录联接时拒绝清数据；安装卸载可完成，但绑定数据/虚构哨兵/联接目标均保留。
    try {
        $case = New-Case 'negative-reparse-in-bound-root'
        $install = Invoke-TestInstall $case $setup 'reparse-install'
        if ($install.exitCode -ne 0) { throw "安装失败：$($install.exitCode)" }
        $lines = Read-ProofLines $case.installDir
        if (-not (Test-BoundProof $case $lines)) { throw '安装证明非法' }
        $boundRoot = Get-ProofValue $lines 'TESTROOT='
        $sentinels = New-Sentinels $case $boundRoot
        $outsideTarget = Join-Path $case.dir 'reparse-target'
        Assert-UnderTestRoot $outsideTarget '重解析目标'
        New-Item -ItemType Directory -Path $outsideTarget -Force | Out-Null
        $outsideSentinel = Join-Path $outsideTarget 'outside.txt'
        Write-Utf8NoBom $outsideSentinel "outside`n"
        $junction = Join-Path $boundRoot 'AppData\Roaming\Runba\data\junction-out'
        New-Item -ItemType Junction -Path $junction -Target $outsideTarget | Out-Null
        $uninstall = Invoke-TestUninstall -Case $case -TempPath $case.fakeUser -LogName 'reparse-uninstall' -ClearData
        $removed = Wait-Until { -not (Test-Path -LiteralPath $case.installDir) }
        $boundKept = Test-SentinelHashes $sentinels
        $outsideKept = (Get-FileSha256 $outsideSentinel) -ne ''
        $log = Join-Path $case.logs 'reparse-uninstall.log'
        $logText = if (Test-Path -LiteralPath $log) { [System.IO.File]::ReadAllText($log, [System.Text.Encoding]::Unicode) } else { '' }
        [System.IO.Directory]::Delete($junction)
        $ok = ($uninstall.exitCode -eq 0) -and $removed -and $boundKept -and $outsideKept -and ($logText -match 'Data cleanup refused')
        Add-TestResult 'negative_reparse_blocks_bound_cleanup' $ok "exit=$($uninstall.exitCode) removed=$removed boundAndFakeKept=$boundKept outsideKept=$outsideKept refusedLog=$($logText -match 'Data cleanup refused')"
    }
    catch {
        Add-TestResult 'negative_reparse_blocks_bound_cleanup' $false ("异常：$($_.Exception.Message)")
    }

    $failed = @($script:Results | Where-Object { -not $_.pass })
    Write-Host ("[uninstall-isolation-tests] total={0} passed={1} failed={2} verdict={3}" -f $script:Results.Count, ($script:Results.Count - $failed.Count), $failed.Count, $(if ($failed.Count -eq 0) { 'pass' } else { 'fail' }))
    if ($failed.Count -eq 0) { exit 0 }
    exit 1
}
finally {
    if ($script:TestRoot -and (Test-Path -LiteralPath $script:TestRoot)) {
        if ($KeepTemp) {
            Write-Host "[uninstall-isolation-tests] 保留自建测试根：$($script:TestRoot)"
        }
        else {
            Remove-Item -LiteralPath $script:TestRoot -Recurse -Force -ErrorAction SilentlyContinue
        }
    }
}
