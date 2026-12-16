# @author kongweiguang
# Runba P24w3 签名门禁隔离正反测试。
# 只使用系统临时目录中的合成产物与测试签名夹具（模拟公开 Authenticode/时间戳记录），不接触真实密钥、
# 证书、签名工具、桌面、系统目录、注册表、旧安装包或 dist 产物；模拟封存结果不是正式签名证据。

[CmdletBinding()]
param(
    [switch]$KeepTemp
)

#requires -Version 7.0
Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
Add-Type -AssemblyName System.IO.Compression -ErrorAction Stop

$script:TempRoot = $null
$script:Results = [System.Collections.Generic.List[object]]::new()
$script:Subject = 'CN=Runba Formal Test Signer, O=Runba Test, C=CN'
$script:SignerThumbprint = ('11' * 20)
$script:TimestampSubject = 'CN=Runba Test Timestamp Authority, O=Runba Test, C=CN'
$script:TimestampThumbprint = ('22' * 20)
$script:WrongThumbprint = ('33' * 20)

# 计算字节数组小写 SHA-256，供合成 ZIP 内部校验和与清单摘要使用。
function Get-BytesSha256([byte[]]$Bytes) {
    $sha = [System.Security.Cryptography.SHA256]::Create()
    try {
        return ([BitConverter]::ToString($sha.ComputeHash($Bytes)) -replace '-', '').ToLowerInvariant()
    }
    finally {
        $sha.Dispose()
    }
}

# 写 UTF-8 无 BOM 文件，与清单/校验和/夹具编码保持一致。
function Write-Utf8NoBom([string]$Path, [string]$Text) {
    [System.IO.File]::WriteAllText($Path, $Text, [System.Text.UTF8Encoding]::new($false))
}

# 用固定条目顺序写一个最小 ZIP；仅用于合成便携包与负测篡改。
function New-SyntheticZip([string]$ZipPath, [System.Collections.Specialized.OrderedDictionary]$Entries) {
    $stream = [System.IO.File]::Open($ZipPath, [System.IO.FileMode]::CreateNew, [System.IO.FileAccess]::ReadWrite, [System.IO.FileShare]::None)
    try {
        $archive = [System.IO.Compression.ZipArchive]::new($stream, [System.IO.Compression.ZipArchiveMode]::Create, $false)
        try {
            foreach ($name in $Entries.Keys) {
                $entry = $archive.CreateEntry([string]$name, [System.IO.Compression.CompressionLevel]::Optimal)
                $entry.LastWriteTime = [DateTimeOffset]::new(2026, 12, 15, 0, 0, 0, [TimeSpan]::Zero)
                $output = $entry.Open()
                try {
                    $bytes = [byte[]]$Entries[$name]
                    if ($bytes.Length -gt 0) { $output.Write($bytes, 0, $bytes.Length) }
                }
                finally {
                    $output.Dispose()
                }
            }
        }
        finally {
            $archive.Dispose()
        }
    }
    finally {
        $stream.Dispose()
    }
}

# 调用子 pwsh 脚本并强制子进程控制台输出 UTF-8，确保中文失败原因可被测试正则可靠匹配。
function Invoke-PwshScript([string]$ScriptPath, [string[]]$Arguments, [int]$TimeoutMs = 60000) {
    $escapedScript = $ScriptPath.Replace("'", "''")
    $scriptText = "[Console]::OutputEncoding=[System.Text.Encoding]::UTF8; & '$escapedScript'"
    foreach ($arg in $Arguments) {
        $text = [string]$arg
        if ($text -match '^-[A-Za-z][A-Za-z0-9]*$') {
            $scriptText += " $text"
        }
        else {
            $escapedArg = $text.Replace("'", "''")
            $scriptText += " '$escapedArg'"
        }
    }
    $scriptText += '; exit $LASTEXITCODE'
    return Invoke-Capture -FilePath (Join-Path $PSHOME 'pwsh.exe') -Arguments @('-NoProfile', '-Command', $scriptText) -TimeoutMs $TimeoutMs
}

# 采集外部进程退出码与输出，测试失败时保留完整原因。
function Invoke-Capture([string]$FilePath, [string[]]$Arguments, [int]$TimeoutMs = 60000) {
    $psi = [System.Diagnostics.ProcessStartInfo]::new()
    $psi.FileName = $FilePath
    $psi.UseShellExecute = $false
    $psi.CreateNoWindow = $true
    $psi.RedirectStandardOutput = $true
    $psi.RedirectStandardError = $true
    $psi.StandardOutputEncoding = [System.Text.Encoding]::UTF8
    $psi.StandardErrorEncoding = [System.Text.Encoding]::UTF8
    foreach ($a in $Arguments) { $psi.ArgumentList.Add($a) }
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

# 创建一套合成“三件先签、打包、setup 后签”的临时发行目录与签名夹具；所有文件均为短小测试数据。
function New-SyntheticRelease([string]$CaseDir, [switch]$InstallerOnly) {
    $dist = Join-Path $CaseDir 'dist'
    $payload = Join-Path $CaseDir 'payload'
    New-Item -ItemType Directory -Path $dist, $payload -Force | Out-Null
    $setupName = 'Runba-0.1.0-windows-x64-setup.exe'
    $zipName = 'Runba-0.1.0-windows-x64-portable.zip'
    $manifestName = 'Runba-0.1.0-windows-x64-manifest.json'
    $payloadData = [ordered]@{
        'runba.exe' = [System.Text.Encoding]::UTF8.GetBytes("RUNBA-TEST-PAYLOAD-EXE-$CaseDir")
        'runba-script-worker.exe' = [System.Text.Encoding]::UTF8.GetBytes("RUNBA-TEST-PAYLOAD-WORKER-$CaseDir")
        'runba-plugin-host.exe' = [System.Text.Encoding]::UTF8.GetBytes("RUNBA-TEST-PAYLOAD-HOST-$CaseDir")
    }
    foreach ($name in $payloadData.Keys) {
        [System.IO.File]::WriteAllBytes((Join-Path $payload $name), $payloadData[$name])
    }
    # 合成便携 ZIP：三件与载荷目录一致，Runba.portable 为 0 字节，含内部 SHA256SUMS。
    $zipPath = ''
    $zipItem = $null
    $zipSha = ''
    if (-not $InstallerOnly) {
        $readmeBytes = [System.Text.Encoding]::UTF8.GetBytes("Runba synthetic README for signing gate tests`n")
        $innerLines = [System.Collections.Generic.List[string]]::new()
        foreach ($name in $payloadData.Keys) {
            $innerLines.Add("$(Get-BytesSha256 $payloadData[$name])  $name")
        }
        $emptyBytes = [byte[]]@()
        $innerLines.Add("$(Get-BytesSha256 $emptyBytes)  Runba.portable")
        $innerLines.Add("$(Get-BytesSha256 $readmeBytes)  README.txt")
        $innerSumsBytes = [System.Text.Encoding]::UTF8.GetBytes(($innerLines -join "`n") + "`n")
        $zipEntries = [ordered]@{}
        foreach ($name in $payloadData.Keys) { $zipEntries[$name] = $payloadData[$name] }
        $zipEntries['Runba.portable'] = $emptyBytes
        $zipEntries['README.txt'] = $readmeBytes
        $zipEntries['SHA256SUMS.txt'] = $innerSumsBytes
        $zipPath = Join-Path $dist $zipName
        New-SyntheticZip $zipPath $zipEntries
        $zipItem = Get-Item -LiteralPath $zipPath
        $zipSha = (Get-FileHash -LiteralPath $zipPath -Algorithm SHA256).Hash.ToLowerInvariant()
    }

    # 预签名 setup 与清单、SHA256SUMS 一致；随后把 setup 文件替换为“测试夹具中的签名后字节”，
    # 复现 package -> setup 外部签名 后清单仍记录签名前哈希的真实过渡状态。
    $setupPath = Join-Path $dist $setupName
    $preSignBytes = [System.Text.Encoding]::UTF8.GetBytes("RUNBA-TEST-SETUP-PRE-SIGN-$CaseDir")
    [System.IO.File]::WriteAllBytes($setupPath, $preSignBytes)
    $preSignSha = Get-BytesSha256 $preSignBytes
    $preSignSize = [int64]$preSignBytes.Length
    $binaries = @()
    $inputSigs = @()
    foreach ($name in @('runba.exe', 'runba-script-worker.exe', 'runba-plugin-host.exe')) {
        $bytes = $payloadData[$name]
        $binaries += [ordered]@{
            name = $name
            size = [int64]$bytes.Length
            sha256 = (Get-BytesSha256 $bytes)
            peMachine = '0x8664'
            authenticodeStatus = 'Valid'
        }
        $inputSigs += [ordered]@{ name = $name; authenticodeStatus = 'Valid' }
    }
    $artifacts = [ordered]@{
        setup = [ordered]@{ name = $setupName; size = $preSignSize; sha256 = $preSignSha; authenticodeStatus = 'NotSigned' }
    }
    if (-not $InstallerOnly) {
        $artifacts['portableZip'] = [ordered]@{
            name = $zipName; size = [int64]$zipItem.Length; sha256 = $zipSha
            entries = @('runba.exe', 'runba-script-worker.exe', 'runba-plugin-host.exe', 'Runba.portable', 'README.txt', 'SHA256SUMS.txt')
        }
    }
    $manifest = [ordered]@{
        schemaVersion = 1
        product = 'Runba'
        version = '0.1.0'
        arch = 'x64'
        generatedAtUtc = '2026-12-15T00:00:00.000Z'
        generator = 'packaging/windows/package.ps1'
        installerTool = 'Inno Setup 6'
        binaryVersionVerified = $true
        reportedBinaryVersion = '0.1.0'
        binaries = $binaries
        inputSignatureStatus = $inputSigs
        artifacts = $artifacts
        signing = [ordered]@{
            performed = $false
            verified = $false
            formalGate = 'packaging/windows/signing-gate.ps1'
            setupAuthenticodeStatus = 'NotSigned'
            note = 'package.ps1 不执行代码签名；正式签名由独立门禁 packaging/windows/signing-gate.ps1 验证，未签名构建不得称为已签名发行版。'
        }
    }
    $manifestPath = Join-Path $dist $manifestName
    Write-Utf8NoBom $manifestPath (($manifest | ConvertTo-Json -Depth 16) + "`n")
    $sumsPath = Join-Path $dist 'SHA256SUMS.txt'
    if ($InstallerOnly) {
        Write-Utf8NoBom $sumsPath ("$preSignSha  $setupName`n")
    }
    else {
        Write-Utf8NoBom $sumsPath ("$preSignSha  $setupName`n$zipSha  $zipName`n")
    }

    $signedBytes = [System.Text.Encoding]::UTF8.GetBytes("RUNBA-TEST-SETUP-SIGNED-$CaseDir")
    [System.IO.File]::WriteAllBytes($setupPath, $signedBytes)
    $signedSha = Get-BytesSha256 $signedBytes
    $signedSize = [int64]$signedBytes.Length

    $fixtureObject = [ordered]@{
        version = 1
        files = [ordered]@{}
    }
    foreach ($name in @('runba.exe', 'runba-script-worker.exe', 'runba-plugin-host.exe')) {
        $fixtureObject.files[(Join-Path $payload $name)] = [ordered]@{
            status = 'Valid'
            subject = $script:Subject
            thumbprint = $script:SignerThumbprint
            hasTimestamp = $true
            timeStamperSubject = $script:TimestampSubject
            timeStamperThumbprint = $script:TimestampThumbprint
        }
    }
    $fixtureObject.files[$setupPath] = [ordered]@{
        status = 'Valid'
        subject = $script:Subject
        thumbprint = $script:SignerThumbprint
        hasTimestamp = $true
        timeStamperSubject = $script:TimestampSubject
        timeStamperThumbprint = $script:TimestampThumbprint
    }
    $fixturePath = Join-Path $CaseDir 'fixture.json'
    Write-Utf8NoBom $fixturePath (($fixtureObject | ConvertTo-Json -Depth 12) + "`n")
    return [pscustomobject]@{
        root = $CaseDir
        dist = $dist
        payload = $payload
        fixture = $fixturePath
        setupPath = $setupPath
        setupName = $setupName
        zipPath = $zipPath
        zipName = $zipName
        manifestPath = $manifestPath
        manifestName = $manifestName
        sumsPath = $sumsPath
        preSignSha = $preSignSha
        preSignSize = $preSignSize
        signedSetupSha = $signedSha
        signedSetupSize = $signedSize
        zipSha = $zipSha
        zipSize = if ($null -ne $zipItem) { [int64]$zipItem.Length } else { 0 }
        payloadData = $payloadData
    }
}

# 调用 signing-gate.ps1 对合成目录执行封存/正式校验；仅允许临时夹具路径。
function Invoke-SigningGate([object]$Case, [switch]$Seal, [switch]$VerifyOnly, [string]$FixturePath = '') {
    if ($Seal -and $VerifyOnly) { throw 'Seal 与 VerifyOnly 不能同时使用' }
    $fixture = if ($FixturePath -ne '') { $FixturePath } else { $Case.fixture }
    $gateArgs = @(
        '-ArtifactsDir', $Case.dist,
        '-PayloadDir', $Case.payload,
        '-ExpectedSubject', $script:Subject,
        '-ExpectedThumbprint', $script:SignerThumbprint,
        '-TestSignatureFixturePath', $fixture
    )
    if ($Seal) { $gateArgs += '-SealAfterExternalSigning' }
    return Invoke-PwshScript -ScriptPath (Join-Path $PSScriptRoot 'signing-gate.ps1') -Arguments $gateArgs -TimeoutMs 60000
}

# 记录单项测试结果，失败时保留实际输出摘要便于定位。
function Add-TestResult([string]$Name, [bool]$Pass, [string]$Detail) {
    $record = [ordered]@{ name = $Name; pass = $Pass; detail = $Detail }
    $script:Results.Add($record)
    $tag = if ($Pass) { 'PASS' } else { 'FAIL' }
    Write-Host "[$tag] $Name - $Detail"
}

# 读取清单/校验和字节快照，用于验证失败封存不会改动任何文件。
function Get-ReleaseBytesSnapshot([object]$Case) {
    return [pscustomobject]@{
        manifest = [System.IO.File]::ReadAllBytes($Case.manifestPath)
        sums = [System.IO.File]::ReadAllBytes($Case.sumsPath)
    }
}

# 比较两个字节快照是否完全一致（用十六进制字符串避免数组引用比较歧义）。
function Test-SnapshotEqual([object]$Before, [object]$After) {
    $b1 = [Convert]::ToBase64String($Before.manifest) -eq [Convert]::ToBase64String($After.manifest)
    $b2 = [Convert]::ToBase64String($Before.sums) -eq [Convert]::ToBase64String($After.sums)
    return $b1 -and $b2
}

# 修改夹具中的某个临时文件签名记录；仅用于正反模拟。
function Edit-Fixture([object]$Case, [string]$FilePath, [scriptblock]$Mutator) {
    $fixture = Get-Content -LiteralPath $Case.fixture -Raw -Encoding UTF8 | ConvertFrom-Json -AsHashtable
    if (-not $fixture['files'].ContainsKey($FilePath)) { throw "夹具缺少文件记录：$FilePath" }
    & $Mutator $fixture['files'][$FilePath]
    Write-Utf8NoBom $Case.fixture (($fixture | ConvertTo-Json -Depth 12) + "`n")
}

# 安全读取对象可选字段，避免测试读取未封存清单时触发严格模式属性异常。
function Get-TestProp([object]$Object, [string]$Name, [object]$Default = $null) {
    if ($null -eq $Object) { return $Default }
    $prop = $Object.PSObject.Properties[$Name]
    if ($null -eq $prop -or $null -eq $prop.Value) { return $Default }
    return $prop.Value
}

# 验证封存后的清单/校验和与摘要、签名者、时间戳和端口字段满足 P24x2 既有接口期望。
function Test-SealedManifestFields([object]$Case) {
    $manifest = Get-Content -LiteralPath $Case.manifestPath -Raw -Encoding UTF8 | ConvertFrom-Json
    $sumLines = Get-Content -LiteralPath $Case.sumsPath -Encoding UTF8 | Where-Object { $_.Trim() -ne '' }
    $issues = [System.Collections.Generic.List[string]]::new()
    if (([string]$manifest.artifacts.setup.sha256) -ne $Case.signedSetupSha) { $issues.Add('setup sha 未更新') }
    if ([int64]$manifest.artifacts.setup.size -ne $Case.signedSetupSize) { $issues.Add('setup size 未更新') }
    if ([string]$manifest.artifacts.setup.authenticodeStatus -ne 'Valid') { $issues.Add('artifacts.setup.authenticodeStatus 不是 Valid') }
    if ([string]$manifest.artifacts.portableZip.sha256 -ne $Case.zipSha) { $issues.Add('zip sha 变化') }
    if ([int64]$manifest.artifacts.portableZip.size -ne $Case.zipSize) { $issues.Add('zip size 变化') }
    if ((Get-TestProp $manifest.signing 'performed' $false) -ne $true) { $issues.Add('signing.performed 不是 true') }
    if ((Get-TestProp $manifest.signing 'verified' $false) -ne $true) { $issues.Add('signing.verified 不是 true') }
    if ([string](Get-TestProp $manifest.signing 'verifiedBy' '') -ne 'packaging/windows/signing-gate.ps1') { $issues.Add('verifiedBy 不符') }
    if ([string](Get-TestProp $manifest.signing 'setupAuthenticodeStatus' '') -ne 'Valid') { $issues.Add('signing.setupAuthenticodeStatus 不是 Valid') }
    if ([string](Get-TestProp $manifest.signing 'signerSubject' '') -ne $script:Subject) { $issues.Add('signerSubject 不符') }
    if (([string](Get-TestProp $manifest.signing 'signerThumbprint' '')).ToUpperInvariant() -ne $script:SignerThumbprint) { $issues.Add('signerThumbprint 不符') }
    if ((Get-TestProp $manifest.signing 'timestampPresent' $false) -ne $true) { $issues.Add('timestampPresent 不是 true') }
    if ([string](Get-TestProp $manifest.signing 'timestampSubject' '') -ne $script:TimestampSubject) { $issues.Add('timestampSubject 不符') }
    if (([string](Get-TestProp $manifest.signing 'timestampThumbprint' '')).ToUpperInvariant() -ne $script:TimestampThumbprint) { $issues.Add('timestampThumbprint 不符') }
    if ((Get-TestProp $manifest.signing 'testFixture' $false) -ne $true) { $issues.Add('隔离夹具标记 testFixture 缺失') }
    foreach ($binary in @($manifest.binaries)) {
        if ([string]$binary.authenticodeStatus -ne 'Valid') { $issues.Add("载荷 $($binary.name) authStatus 不是 Valid") }
    }
    if ($sumLines.Count -ne 2) { $issues.Add('SHA256SUMS 不是两行') }
    else {
        $map = @{}
        foreach ($line in $sumLines) {
            if ($line -notmatch '^([0-9a-f]{64})  (.+)$') { $issues.Add("SHA256SUMS 格式非法：$line"); continue }
            $map[$Matches[2]] = $Matches[1]
        }
        if ((-not $map.ContainsKey($Case.setupName)) -or ($map[$Case.setupName] -ne $Case.signedSetupSha)) { $issues.Add('SHA256SUMS setup 未更新') }
        if ((-not $map.ContainsKey($Case.zipName)) -or ($map[$Case.zipName] -ne $Case.zipSha)) { $issues.Add('SHA256SUMS zip 未更新') }
    }
    if ($issues.Count -gt 0) { return [pscustomobject]@{ ok = $false; detail = ($issues -join '；') } }
    return [pscustomobject]@{ ok = $true; detail = '清单/SHA256SUMS/签名元数据与摘要一致' }
}

# 重写合成便携 ZIP 并同步清单/校验和中的 ZIP 摘要，用于构造“ZIP 自洽但条目/载荷与清单不符”负测。
function Update-SyntheticZip([object]$Case, [System.Collections.IDictionary]$ReplacementEntries, [switch]$UpdateManifestZipOnly) {
    $zipPath = $Case.zipPath
    Remove-Item -LiteralPath $zipPath -Force
    New-SyntheticZip $zipPath $ReplacementEntries
    $zipItem = Get-Item -LiteralPath $zipPath
    $zipSha = (Get-FileHash -LiteralPath $zipPath -Algorithm SHA256).Hash.ToLowerInvariant()
    $manifest = Get-Content -LiteralPath $Case.manifestPath -Raw -Encoding UTF8 | ConvertFrom-Json
    $manifest.artifacts.portableZip.size = [int64]$zipItem.Length
    $manifest.artifacts.portableZip.sha256 = $zipSha
    Write-Utf8NoBom $Case.manifestPath (($manifest | ConvertTo-Json -Depth 16) + "`n")
    $sums = Get-Content -LiteralPath $Case.sumsPath -Encoding UTF8 | Where-Object { $_.Trim() -ne '' }
    $lines = [System.Collections.Generic.List[string]]::new()
    foreach ($line in $sums) {
        if ($line -match '^[0-9a-f]{64}  (.+)$' -and $Matches[1] -eq $Case.zipName) { $lines.Add("$zipSha  $($Case.zipName)") }
        else { $lines.Add($line) }
    }
    Write-Utf8NoBom $Case.sumsPath (($lines -join "`n") + "`n")
    return [pscustomobject]@{ zipSha = $zipSha; zipSize = [int64]$zipItem.Length }
}

try {
    $script:TempRoot = Join-Path ([System.IO.Path]::GetTempPath()) ('runba-p24w3-sign-tests-' + [Guid]::NewGuid().ToString('N').Substring(0, 8))
    if ($script:TempRoot -match '\\target\\soak(\\|$)') { throw '禁止访问 target/soak' }
    New-Item -ItemType Directory -Path $script:TempRoot | Out-Null

    # 正向 1：package 后 setup 外部签名、未运行 refresh 的签名前哈希状态；封存 -> 正式校验 -> 幂等再封存。
    try {
        $case1 = New-SyntheticRelease (Join-Path $script:TempRoot 'positive-direct')
        $manifestPre = Get-Content -LiteralPath $case1.manifestPath -Raw -Encoding UTF8 | ConvertFrom-Json
        $preCondition = ([string]$manifestPre.artifacts.setup.sha256 -eq $case1.preSignSha) -and ($case1.preSignSha -ne $case1.signedSetupSha)
        $seal1 = Invoke-SigningGate $case1 -Seal
        $fields1 = Test-SealedManifestFields $case1
        $sealedBytes = Get-ReleaseBytesSnapshot $case1
        $verify1 = Invoke-SigningGate $case1 -VerifyOnly
        $afterVerifyBytes = Get-ReleaseBytesSnapshot $case1
        $verifyUnchanged = Test-SnapshotEqual $sealedBytes $afterVerifyBytes
        $reseal1 = Invoke-SigningGate $case1 -Seal
        $afterResealBytes = Get-ReleaseBytesSnapshot $case1
        $resealUnchanged = Test-SnapshotEqual $sealedBytes $afterResealBytes
        $ok = $preCondition -and ($seal1.exitCode -eq 0) -and $fields1.ok -and ($verify1.exitCode -eq 0) -and $verifyUnchanged -and ($reseal1.exitCode -eq 0) -and $resealUnchanged
        $detail = if ($ok) { '预签名状态封存 exit=0；正式校验 exit=0；幂等再封存 exit=0 且字节不变' } else { "pre=$preCondition seal=$($seal1.exitCode) fields=$($fields1.detail) verify=$($verify1.exitCode) verifySame=$verifyUnchanged reseal=$($reseal1.exitCode) resealSame=$resealUnchanged out=$($seal1.stdout.Trim()) $($seal1.stderr.Trim())" }
        Add-TestResult 'positive_direct_preseal_seal_verify_idempotent' $ok $detail
    }
    catch {
        Add-TestResult 'positive_direct_preseal_seal_verify_idempotent' $false ("异常：$($_.Exception.Message)")
    }

    # 正向 2：联动 P24x2 windows-refresh-hashes.ps1（只读调用其最新接口，只写临时合成目录）刷新 setup 哈希后再封存。
    try {
        $case2 = New-SyntheticRelease (Join-Path $script:TempRoot 'positive-p24x2-refresh')
        $refreshScript = Join-Path (Split-Path -Parent $PSScriptRoot) 'release\windows-refresh-hashes.ps1'
        if (-not (Test-Path -LiteralPath $refreshScript -PathType Leaf)) { throw "P24x2 接口脚本不存在：$refreshScript" }
        $refresh = Invoke-PwshScript -ScriptPath $refreshScript -Arguments @('-ArtifactsDir', $case2.dist, '-Version', '0.1.0', '-Arch', 'x64') -TimeoutMs 60000
        $manifestAfterRefresh = Get-Content -LiteralPath $case2.manifestPath -Raw -Encoding UTF8 | ConvertFrom-Json
        $refreshStateOk = ($refresh.exitCode -eq 0) -and ([string]$manifestAfterRefresh.artifacts.setup.sha256 -eq $case2.signedSetupSha) -and ($manifestAfterRefresh.signing.performed -eq $false)
        $seal2 = Invoke-SigningGate $case2 -Seal
        $fields2 = Test-SealedManifestFields $case2
        $verify2 = Invoke-SigningGate $case2 -VerifyOnly
        $ok = $refreshStateOk -and ($seal2.exitCode -eq 0) -and $fields2.ok -and ($verify2.exitCode -eq 0)
        $detail = if ($ok) { 'P24x2 refresh exit=0 后封存 exit=0，正式校验 exit=0' } else { "refreshExit=$($refresh.exitCode) refreshState=$refreshStateOk seal=$($seal2.exitCode) fields=$($fields2.detail) verify=$($verify2.exitCode) out=$($seal2.stdout.Trim()) $($seal2.stderr.Trim()) refreshErr=$($refresh.stderr.Trim())" }
        Add-TestResult 'positive_p24x2_refresh_then_seal' $ok $detail
    }
    catch {
        Add-TestResult 'positive_p24x2_refresh_then_seal' $false ("异常：$($_.Exception.Message)")
    }

    # 正向 3：P26gh3 正式仅安装版（无 portableZip）刷新/封存/校验，并拒绝残留便携 ZIP。
    try {
        $caseF = New-SyntheticRelease (Join-Path $script:TempRoot 'positive-formal-installer-only') -InstallerOnly
        $refreshScript = Join-Path (Split-Path -Parent $PSScriptRoot) 'release\windows-refresh-hashes.ps1'
        $refreshF = Invoke-PwshScript -ScriptPath $refreshScript -Arguments @('-ArtifactsDir', $caseF.dist, '-Version', '0.1.0', '-Arch', 'x64') -TimeoutMs 60000
        $manifestF = Get-Content -LiteralPath $caseF.manifestPath -Raw -Encoding UTF8 | ConvertFrom-Json
        $noPortableProp = ($null -eq $manifestF.artifacts.PSObject.Properties['portableZip'])
        $sumLinesF = @(Get-Content -LiteralPath $caseF.sumsPath -Encoding UTF8 | Where-Object { $_.Trim() -ne '' })
        $refreshOkF = ($refreshF.exitCode -eq 0) -and ([string]$manifestF.artifacts.setup.sha256 -eq $caseF.signedSetupSha) -and $noPortableProp -and ($sumLinesF.Count -eq 1)
        $sealF = Invoke-SigningGate $caseF -Seal
        $verifyF = Invoke-SigningGate $caseF -VerifyOnly
        $manifestSealedF = Get-Content -LiteralPath $caseF.manifestPath -Raw -Encoding UTF8 | ConvertFrom-Json
        $sumLinesSealedF = @(Get-Content -LiteralPath $caseF.sumsPath -Encoding UTF8 | Where-Object { $_.Trim() -ne '' })
        $sealOkF = ([string]$manifestSealedF.signing.verifiedBy -eq 'packaging/windows/signing-gate.ps1') -and
            ($manifestSealedF.signing.performed -eq $true) -and
            ($null -eq $manifestSealedF.artifacts.PSObject.Properties['portableZip']) -and
            ($sumLinesSealedF.Count -eq 1)
        $staleZip = Join-Path $caseF.dist $caseF.zipName
        [System.IO.File]::WriteAllBytes($staleZip, [byte[]]@(1, 2, 3))
        $staleVerify = Invoke-SigningGate $caseF -VerifyOnly
        $staleRejected = ($staleVerify.exitCode -ne 0) -and (($staleVerify.stdout + "`n" + $staleVerify.stderr) -match '仍包含便携 ZIP|不得包含便携 ZIP')
        Remove-Item -LiteralPath $staleZip -Force
        $okF = $refreshOkF -and ($sealF.exitCode -eq 0) -and $sealOkF -and ($verifyF.exitCode -eq 0) -and $staleRejected
        $detailF = if ($okF) { '正式仅安装版 refresh/seal/verify 通过且拒绝残留便携 ZIP（单行 SHA256SUMS）' } else { "refresh=$($refreshF.exitCode) refreshOk=$refreshOkF seal=$($sealF.exitCode) sealOk=$sealOkF verify=$($verifyF.exitCode) staleRejected=$staleRejected out=$($sealF.stdout.Trim()) $($sealF.stderr.Trim())" }
        Add-TestResult 'positive_formal_installer_only_refresh_seal_verify' $okF $detailF
    }
    catch {
        Add-TestResult 'positive_formal_installer_only_refresh_seal_verify' $false ("异常：$($_.Exception.Message)")
    }

    # 负向矩阵：每个用例单独合成并只变异一个条件；失败封存后清单与 SHA256SUMS 必须逐字节不变。
    $negativeCases = @(
        [ordered]@{ name = 'negative_payload_unsigned'; expect = '签名状态不是 Valid'; mutate = { param($c) Edit-Fixture $c (Join-Path $c.payload 'runba-script-worker.exe') { param($r) $r['status'] = 'NotSigned' } } },
        [ordered]@{ name = 'negative_setup_unsigned'; expect = '安装包 setup 签名状态不是 Valid'; mutate = { param($c) Edit-Fixture $c $c.setupPath { param($r) $r['status'] = 'NotSigned' } } },
        [ordered]@{ name = 'negative_signer_subject_mismatch'; expect = '签名者主题不匹配'; mutate = { param($c) Edit-Fixture $c $c.setupPath { param($r) $r['subject'] = 'CN=Wrong Signer' } } },
        [ordered]@{ name = 'negative_signer_thumbprint_mismatch'; expect = '签名者指纹不匹配'; mutate = { param($c) Edit-Fixture $c (Join-Path $c.payload 'runba.exe') { param($r) $r['thumbprint'] = $script:WrongThumbprint } } },
        [ordered]@{ name = 'negative_timestamp_missing'; expect = '缺少可信时间戳'; mutate = { param($c) Edit-Fixture $c $c.setupPath { param($r) $r['hasTimestamp'] = $false; $r['timeStamperSubject'] = ''; $r['timeStamperThumbprint'] = '' } } },
        [ordered]@{ name = 'negative_timestamp_thumbprint_invalid'; expect = '时间戳证书指纹非法'; mutate = { param($c) Edit-Fixture $c $c.setupPath { param($r) $r['timeStamperThumbprint'] = 'ZZ' } } },
        [ordered]@{ name = 'negative_payload_hash_mismatch_manifest'; expect = '载荷目录 runba.exe 哈希与清单不一致'; mutate = { param($c) [System.IO.File]::WriteAllBytes((Join-Path $c.payload 'runba.exe'), [System.Text.Encoding]::UTF8.GetBytes('TAMPERED-PAYLOAD')) } },
        [ordered]@{ name = 'negative_zip_file_hash_mismatch'; expect = '便携 ZIP 哈希与清单不一致'; mutate = { param($c) [System.IO.File]::AppendAllText($c.zipPath, 'TAMPER') } },
        [ordered]@{ name = 'negative_manifest_sums_setup_mismatch'; expect = 'setup 哈希既非一致签名前哈希'; mutate = {
                param($c)
                $manifest = Get-Content -LiteralPath $c.manifestPath -Raw -Encoding UTF8 | ConvertFrom-Json
                $manifest.artifacts.setup.sha256 = ('f' * 64)
                Write-Utf8NoBom $c.manifestPath (($manifest | ConvertTo-Json -Depth 16) + "`n")
            } }
    )
    foreach ($nc in $negativeCases) {
        try {
            $case = New-SyntheticRelease (Join-Path $script:TempRoot $nc.name)
            & $nc.mutate $case
            $before = Get-ReleaseBytesSnapshot $case
            $result = Invoke-SigningGate $case -Seal
            $after = Get-ReleaseBytesSnapshot $case
            $unchanged = Test-SnapshotEqual $before $after
            $combined = ($result.stdout + "`n" + $result.stderr)
            $matched = ($combined -match [regex]::Escape($nc.expect))
            $ok = ($result.exitCode -ne 0) -and $unchanged -and $matched
            $detail = if ($ok) { "exit=$($result.exitCode)，拒绝原因匹配 [$($nc.expect)]，清单/校验和未改动" } else { "exit=$($result.exitCode) unchanged=$unchanged expectMatched=$matched out=$($combined.Trim())" }
            Add-TestResult $nc.name $ok $detail
        }
        catch {
            Add-TestResult $nc.name $false ("异常：$($_.Exception.Message)")
        }
    }

    # 负向：ZIP 文件与清单摘要自洽，但 ZIP 内 exe 内容与清单/载荷不符 -> 拒绝。
    try {
        $case = New-SyntheticRelease (Join-Path $script:TempRoot 'negative_zip_entry_mismatch')
        $tamperedRunba = [System.Text.Encoding]::UTF8.GetBytes('TAMPERED-ZIP-RUNBA')
        $readmeBytes = [System.Text.Encoding]::UTF8.GetBytes("Runba synthetic README for signing gate tests`n")
        $emptyBytes = [byte[]]@()
        $innerLines = [System.Collections.Generic.List[string]]::new()
        $innerLines.Add("$(Get-BytesSha256 $tamperedRunba)  runba.exe")
        $innerLines.Add("$(Get-BytesSha256 $case.payloadData['runba-script-worker.exe'])  runba-script-worker.exe")
        $innerLines.Add("$(Get-BytesSha256 $case.payloadData['runba-plugin-host.exe'])  runba-plugin-host.exe")
        $innerLines.Add("$(Get-BytesSha256 $emptyBytes)  Runba.portable")
        $innerLines.Add("$(Get-BytesSha256 $readmeBytes)  README.txt")
        $entries = [ordered]@{
            'runba.exe' = $tamperedRunba
            'runba-script-worker.exe' = $case.payloadData['runba-script-worker.exe']
            'runba-plugin-host.exe' = $case.payloadData['runba-plugin-host.exe']
            'Runba.portable' = $emptyBytes
            'README.txt' = $readmeBytes
            'SHA256SUMS.txt' = [System.Text.Encoding]::UTF8.GetBytes(($innerLines -join "`n") + "`n")
        }
        Update-SyntheticZip $case $entries | Out-Null
        $before = Get-ReleaseBytesSnapshot $case
        $result = Invoke-SigningGate $case -Seal
        $after = Get-ReleaseBytesSnapshot $case
        $combined = ($result.stdout + "`n" + $result.stderr)
        $ok = ($result.exitCode -ne 0) -and (Test-SnapshotEqual $before $after) -and ($combined -match '便携 ZIP 内 runba\.exe 哈希与清单不一致')
        $detail = if ($ok) { "exit=$($result.exitCode)，拒绝 ZIP 内载荷与清单不一致，清单/校验和未改动" } else { "exit=$($result.exitCode) unchanged=$(Test-SnapshotEqual $before $after) out=$($combined.Trim())" }
        Add-TestResult 'negative_zip_entry_mismatch_manifest' $ok $detail
    }
    catch {
        Add-TestResult 'negative_zip_entry_mismatch_manifest' $false ("异常：$($_.Exception.Message)")
    }

    # 负向：ZIP 缺少固定条目（更新清单/校验和 ZIP 摘要使其自洽，仍必须拒绝）。
    try {
        $case = New-SyntheticRelease (Join-Path $script:TempRoot 'negative_zip_missing_entry')
        $emptyBytes = [byte[]]@()
        $innerLines = [System.Collections.Generic.List[string]]::new()
        $innerLines.Add("$(Get-BytesSha256 $case.payloadData['runba.exe'])  runba.exe")
        $innerLines.Add("$(Get-BytesSha256 $case.payloadData['runba-script-worker.exe'])  runba-script-worker.exe")
        $innerLines.Add("$(Get-BytesSha256 $case.payloadData['runba-plugin-host.exe'])  runba-plugin-host.exe")
        $innerLines.Add("$(Get-BytesSha256 $emptyBytes)  IncludeMissingReadmeLineForInnerCheck  ")
        $innerBad = [System.Collections.Generic.List[string]]::new()
        $innerBad.Add("$(Get-BytesSha256 $case.payloadData['runba.exe'])  runba.exe")
        $innerBad.Add("$(Get-BytesSha256 $case.payloadData['runba-script-worker.exe'])  runba-script-worker.exe")
        $innerBad.Add("$(Get-BytesSha256 $case.payloadData['runba-plugin-host.exe'])  runba-plugin-host.exe")
        $innerBad.Add("$(Get-BytesSha256 $emptyBytes)  Runba.portable")
        $innerBad.Add("$(Get-BytesSha256 ([System.Text.Encoding]::UTF8.GetBytes('x')))  README.txt")
        $entries = [ordered]@{
            'runba.exe' = $case.payloadData['runba.exe']
            'runba-script-worker.exe' = $case.payloadData['runba-script-worker.exe']
            'runba-plugin-host.exe' = $case.payloadData['runba-plugin-host.exe']
            'Runba.portable' = $emptyBytes
            'SHA256SUMS.txt' = [System.Text.Encoding]::UTF8.GetBytes(($innerBad -join "`n") + "`n")
        }
        Update-SyntheticZip $case $entries | Out-Null
        $before = Get-ReleaseBytesSnapshot $case
        $result = Invoke-SigningGate $case -Seal
        $after = Get-ReleaseBytesSnapshot $case
        $combined = ($result.stdout + "`n" + $result.stderr)
        $ok = ($result.exitCode -ne 0) -and (Test-SnapshotEqual $before $after) -and ($combined -match '便携 ZIP')
        $detail = if ($ok) { "exit=$($result.exitCode)，拒绝缺少固定条目的便携 ZIP，清单/校验和未改动" } else { "exit=$($result.exitCode) unchanged=$(Test-SnapshotEqual $before $after) out=$($combined.Trim())" }
        Add-TestResult 'negative_zip_missing_entry' $ok $detail
    }
    catch {
        Add-TestResult 'negative_zip_missing_entry' $false ("异常：$($_.Exception.Message)")
    }

    # 负向：已封存后篡改 setup 文件，正式校验必须失败且不改动清单/校验和。
    try {
        $case = New-SyntheticRelease (Join-Path $script:TempRoot 'negative_sealed_tamper')
        $seal = Invoke-SigningGate $case -Seal
        if ($seal.exitCode -ne 0) { throw "准备封存失败：$($seal.stdout.Trim()) $($seal.stderr.Trim())" }
        [System.IO.File]::AppendAllText($case.setupPath, 'TAMPER-AFTER-SEAL')
        $before = Get-ReleaseBytesSnapshot $case
        $verify = Invoke-SigningGate $case -VerifyOnly
        $after = Get-ReleaseBytesSnapshot $case
        $combined = ($verify.stdout + "`n" + $verify.stderr)
        $ok = ($verify.exitCode -ne 0) -and (Test-SnapshotEqual $before $after) -and ($combined -match '已封存清单 setup 哈希与当前安装包不一致')
        $detail = if ($ok) { "exit=$($verify.exitCode)，拒绝封存后被替换的 setup，清单/校验和未改动" } else { "exit=$($verify.exitCode) unchanged=$(Test-SnapshotEqual $before $after) out=$($combined.Trim())" }
        Add-TestResult 'negative_sealed_setup_tampered' $ok $detail
    }
    catch {
        Add-TestResult 'negative_sealed_setup_tampered' $false ("异常：$($_.Exception.Message)")
    }

    # 负向：测试夹具路径指向系统临时目录之外时必须拒绝，防止测试钩子接触真实产物。
    try {
        $case = New-SyntheticRelease (Join-Path $script:TempRoot 'negative_fixture_outside_temp')
        $outsideFixture = (Resolve-Path -LiteralPath (Join-Path $PSScriptRoot 'signing-gate.ps1')).Path
        $before = Get-ReleaseBytesSnapshot $case
        $result = Invoke-SigningGate $case -Seal -FixturePath $outsideFixture
        $after = Get-ReleaseBytesSnapshot $case
        $combined = ($result.stdout + "`n" + $result.stderr)
        $ok = ($result.exitCode -ne 0) -and (Test-SnapshotEqual $before $after) -and ($combined -match '必须位于独立系统临时目录内')
        $detail = if ($ok) { "exit=$($result.exitCode)，拒绝临时目录外夹具，清单/校验和未改动" } else { "exit=$($result.exitCode) unchanged=$(Test-SnapshotEqual $before $after) out=$($combined.Trim())" }
        Add-TestResult 'negative_fixture_outside_temp_rejected' $ok $detail
    }
    catch {
        Add-TestResult 'negative_fixture_outside_temp_rejected' $false ("异常：$($_.Exception.Message)")
    }

    $failed = @($script:Results | Where-Object { -not $_.pass })
    Write-Host ("[signing-gate-tests] total={0} passed={1} failed={2} verdict={3}" -f $script:Results.Count, ($script:Results.Count - $failed.Count), $failed.Count, $(if ($failed.Count -eq 0) { 'pass' } else { 'fail' }))
    if ($failed.Count -eq 0) { exit 0 }
    exit 1
}
finally {
    if ($script:TempRoot -and (Test-Path -LiteralPath $script:TempRoot)) {
        if ($KeepTemp) {
            Write-Host "[signing-gate-tests] 保留临时目录：$($script:TempRoot)"
        }
        else {
            Remove-Item -LiteralPath $script:TempRoot -Recurse -Force -ErrorAction SilentlyContinue
        }
    }
}
