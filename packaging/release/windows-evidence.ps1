# @author kongweiguang
# Runba Windows 正式产物独立 Authenticode 证据生成（只读验证，不签名、不接触私钥）。
#
# 为什么需要独立证据：
# - signing-gate.ps1 封存后的 manifest 布尔字段不能单独作为可信证明；该脚本重新对 setup
#   与三件载荷调用 Get-AuthenticodeSignature，核对 Valid、可信时间戳、签名者主题/指纹、
#   文件哈希、SHA256SUMS 与便携 ZIP（空 Runba.portable、无 Runba.cmd、无插件载荷），
#   把实际观测值写成供 release-check.mjs 与发布审计复核的结构化证据。
# - 脚本只读产物并写 EvidencePath，不修改清单/包、不访问证书存储私钥，不执行发布。

[CmdletBinding()]
param(
    [Parameter(Mandatory = $true)][string]$ArtifactsDir,
    [Parameter(Mandatory = $true)][string]$PayloadDir,
    [Parameter(Mandatory = $true)][string]$ExpectedSubject,
    [Parameter(Mandatory = $true)][string]$ExpectedThumbprint,
    [Parameter(Mandatory = $true)][string]$Version,
    [Parameter(Mandatory = $true)][ValidateSet('x64', 'arm64')][string]$Arch,
    [Parameter(Mandatory = $true)][string]$EvidencePath
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
Add-Type -AssemblyName System.IO.Compression -ErrorAction Stop

# 输出验证阶段日志，不打印绝对用户路径或凭据。
function Write-EvidenceLog([string]$Message) {
    Write-Host "[windows-evidence] $Message"
}

# 计算小写 SHA-256，与清单、校验和及 release-check 保持同一格式。
function Get-Sha256Hex([string]$Path) {
    return (Get-FileHash -LiteralPath $Path -Algorithm SHA256).Hash.ToLowerInvariant()
}

# 规范化证书记录指纹为大写十六进制，避免分隔符差异导致误判。
function Get-NormalizedThumbprint([string]$Thumbprint) {
    if ($null -eq $Thumbprint) { return '' }
    return ($Thumbprint -replace '[^0-9A-Fa-f]', '').ToUpperInvariant()
}

# 解析标准 SHA256SUMS.txt 为文件名到哈希表；拒绝任何格式异常或路径穿越。
function Read-SumsMap([string]$Path) {
    $map = @{}
    foreach ($line in Get-Content -LiteralPath $Path -Encoding UTF8) {
        $trim = $line.Trim()
        if ($trim -eq '') { continue }
        if ($trim -notmatch '^([0-9a-fA-F]{64})  ([^\s/\\:]+)$') {
            throw "SHA256SUMS 格式非法：$trim"
        }
        $name = $Matches[2]
        if ($map.ContainsKey($name)) { throw "SHA256SUMS 重复条目：$name" }
        $map[$name] = $Matches[1].ToLowerInvariant()
    }
    if ($map.Count -eq 0) { throw 'SHA256SUMS 为空' }
    return $map
}

# 读取单个文件的公开 Authenticode 信息；验证失败立即抛错，确保证据只记录真实 Valid 结果。
function Get-VerifiedSignature([string]$Path, [string]$Label, [string]$Thumbprint) {
    if (-not (Test-Path -LiteralPath $Path -PathType Leaf)) { throw "缺少文件：$Label ($(Split-Path -Leaf $Path))" }
    $signature = Get-AuthenticodeSignature -LiteralPath $Path
    if ($signature.Status.ToString() -ne 'Valid') {
        throw "$Label 签名状态不是 Valid：$($signature.Status) $($signature.StatusMessage)"
    }
    if ($null -eq $signature.SignerCertificate) { throw "$Label 缺少签名者证书" }
    $subject = [string]$signature.SignerCertificate.Subject
    $thumb = Get-NormalizedThumbprint ([string]$signature.SignerCertificate.Thumbprint)
    if ($subject -ne $ExpectedSubject) { throw "$Label 签名者主题不匹配：$subject" }
    if ($thumb -ne $Thumbprint) { throw "$Label 签名者指纹不匹配：$thumb" }
    if ($null -eq $signature.TimeStamperCertificate) { throw "$Label 缺少可信时间戳" }
    $tsSubject = [string]$signature.TimeStamperCertificate.Subject
    $tsThumb = Get-NormalizedThumbprint ([string]$signature.TimeStamperCertificate.Thumbprint)
    if ([string]::IsNullOrWhiteSpace($tsSubject) -or [string]::IsNullOrWhiteSpace($tsThumb)) {
        throw "$Label 时间戳证书信息不完整"
    }
    return [ordered]@{
        status = 'Valid'
        signerSubject = $subject
        signerThumbprint = $thumb
        timestampPresent = $true
        timestampSubject = $tsSubject
        timestampThumbprint = $tsThumb
    }
}

# 解析并核对便携 ZIP：固定 6 条目、Runba.portable 为空、无 Runba.cmd、无插件载荷。
function Get-PortableZipEvidence([string]$ZipPath, [string[]]$ExpectedEntries) {
    $stream = [System.IO.File]::Open($ZipPath, [System.IO.FileMode]::Open, [System.IO.FileAccess]::Read, [System.IO.FileShare]::Read)
    try {
        $archive = [System.IO.Compression.ZipArchive]::new($stream, [System.IO.Compression.ZipArchiveMode]::Read, $false)
        try {
            $names = [System.Collections.Generic.List[string]]::new()
            $portableLength = -1
            foreach ($entry in $archive.Entries) {
                $name = $entry.FullName
                if ([string]::IsNullOrWhiteSpace($name) -or $name.Contains('/') -or $name.Contains('\') -or
                    $name.Contains(':') -or $name.Contains('..') -or $name -notmatch '^[A-Za-z0-9._-]+$') {
                    throw "便携 ZIP 条目名非法：$name"
                }
                if ($name.ToLowerInvariant().EndsWith('.runba') -or $name.ToLowerInvariant() -like 'plugin*') {
                    throw "便携 ZIP 不应包含插件载荷：$name"
                }
                $names.Add($name)
                if ($name -eq 'Runba.portable') { $portableLength = [int64]$entry.Length }
            }
            $expectedSorted = @($ExpectedEntries | Sort-Object)
            $actualSorted = @($names | Sort-Object)
            if ($expectedSorted.Count -ne $actualSorted.Count) {
                throw "便携 ZIP 条目数量不符：期望 $($expectedSorted.Count)，实际 $($actualSorted.Count)"
            }
            for ($i = 0; $i -lt $expectedSorted.Count; $i++) {
                if ($expectedSorted[$i] -cne $actualSorted[$i]) {
                    throw "便携 ZIP 条目集合不符：期望 $($expectedSorted -join ', ')，实际 $($actualSorted -join ', ')"
                }
            }
            if ($portableLength -ne 0) { throw '便携 ZIP 中 Runba.portable 必须存在且为 0 字节' }
            if ($names -contains 'Runba.cmd') { throw '便携 ZIP 不得再包含 Runba.cmd' }
            return [ordered]@{
                entries = @($actualSorted)
                portableMarkerEmpty = $true
                runbaCmdAbsent = $true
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

try {
    $thumb = Get-NormalizedThumbprint $ExpectedThumbprint
    if ($thumb -notmatch '^[0-9A-F]{40,64}$' -or ($thumb.Length % 2 -ne 0)) {
        throw 'ExpectedThumbprint 必须是 40–64 位十六进制证书指纹'
    }
    if ([string]::IsNullOrWhiteSpace($ExpectedSubject)) { throw 'ExpectedSubject 不能为空' }
    $artifacts = [System.IO.Path]::GetFullPath($ArtifactsDir)
    $payloads = [System.IO.Path]::GetFullPath($PayloadDir)
    if ($artifacts -match '\\target\\soak(\\|$)' -or $payloads -match '\\target\\soak(\\|$)') {
        throw '禁止访问 target/soak'
    }
    if (-not (Test-Path -LiteralPath $artifacts -PathType Container)) { throw "产物目录不存在：$artifacts" }
    if (-not (Test-Path -LiteralPath $payloads -PathType Container)) { throw "载荷目录不存在：$payloads" }

    $setupName = "Runba-$Version-windows-$Arch-setup.exe"
    $zipName = "Runba-$Version-windows-$Arch-portable.zip"
    $manifestName = "Runba-$Version-windows-$Arch-manifest.json"
    $setupPath = Join-Path $artifacts $setupName
    $zipPath = Join-Path $artifacts $zipName
    $manifestPath = Join-Path $artifacts $manifestName
    $sumsPath = Join-Path $artifacts 'SHA256SUMS.txt'
    $manifest = Get-Content -LiteralPath $manifestPath -Raw -Encoding UTF8 | ConvertFrom-Json
    if ([string]$manifest.product -ne 'Runba' -or [string]$manifest.version -ne $Version -or [string]$manifest.arch -ne $Arch) {
        throw 'Windows 清单 product/version/arch 与证据参数不一致'
    }
    if ($manifest.signing.performed -ne $true -or $manifest.signing.verified -ne $true -or
        [string]$manifest.signing.verifiedBy -ne 'packaging/windows/signing-gate.ps1' -or
        $manifest.signing.timestampPresent -ne $true) {
        throw 'Windows 清单尚未由 signing-gate 完成正式签名封存'
    }
    $testFixtureProp = $manifest.signing.PSObject.Properties['testFixture']
    if (($null -ne $testFixtureProp) -and ($testFixtureProp.Value -eq $true)) {
        throw 'Windows 正式模式拒绝签名测试夹具封存的清单'
    }

    $setupSha = Get-Sha256Hex $setupPath
    $zipSha = Get-Sha256Hex $zipPath
    $manifestSha = Get-Sha256Hex $manifestPath
    $sums = Read-SumsMap $sumsPath
    if ($sums.Count -ne 2 -or -not $sums.ContainsKey($setupName) -or -not $sums.ContainsKey($zipName)) {
        throw 'SHA256SUMS.txt 必须恰好列出 setup 与 portable zip'
    }
    if ($sums[$setupName] -ne $setupSha -or $sums[$zipName] -ne $zipSha) {
        throw 'SHA256SUMS.txt 与当前签名后安装包/便携包摘要不一致'
    }
    if ([string]$manifest.artifacts.setup.name -ne $setupName -or [string]$manifest.artifacts.setup.sha256 -ne $setupSha -or
        [int64]$manifest.artifacts.setup.size -ne (Get-Item -LiteralPath $setupPath).Length -or
        [string]$manifest.artifacts.setup.authenticodeStatus -ne 'Valid') {
        throw '清单 setup 名称/大小/摘要/签名状态与当前文件不一致'
    }
    if ([string]$manifest.artifacts.portableZip.name -ne $zipName -or [string]$manifest.artifacts.portableZip.sha256 -ne $zipSha -or
        [int64]$manifest.artifacts.portableZip.size -ne (Get-Item -LiteralPath $zipPath).Length) {
        throw '清单 portableZip 名称/大小/摘要与当前文件不一致'
    }

    $setupSignature = Get-VerifiedSignature $setupPath 'setup' $thumb
    if ([string]$manifest.signing.signerSubject -ne $setupSignature.signerSubject -or
        (Get-NormalizedThumbprint ([string]$manifest.signing.signerThumbprint)) -ne $setupSignature.signerThumbprint -or
        [string]$manifest.signing.setupAuthenticodeStatus -ne 'Valid') {
        throw '清单 signing 字段与 setup 实际签名信息不一致'
    }

    $binaryNames = @('runba.exe', 'runba-script-worker.exe', 'runba-plugin-host.exe')
    $manifestBinaries = @($manifest.binaries)
    if ($manifestBinaries.Count -ne 3) { throw '清单 binaries 必须恰好三件' }
    $binaryEvidence = @()
    foreach ($name in $binaryNames) {
        $payloadPath = Join-Path $payloads $name
        $binarySha = Get-Sha256Hex $payloadPath
        $manifestBinary = $manifestBinaries | Where-Object { [string]$_.name -eq $name } | Select-Object -First 1
        if ($null -eq $manifestBinary) { throw "清单缺少载荷 $name" }
        if ([string]$manifestBinary.sha256 -ne $binarySha -or [string]$manifestBinary.authenticodeStatus -ne 'Valid') {
            throw "清单载荷 $name 摘要或签名状态不一致"
        }
        $signature = Get-VerifiedSignature $payloadPath $name $thumb
        $binaryEvidence += [ordered]@{
            name = $name
            size = [int64](Get-Item -LiteralPath $payloadPath).Length
            sha256 = $binarySha
            status = $signature.status
            signerSubject = $signature.signerSubject
            signerThumbprint = $signature.signerThumbprint
            timestampPresent = $signature.timestampPresent
            timestampSubject = $signature.timestampSubject
            timestampThumbprint = $signature.timestampThumbprint
        }
    }

    $expectedZipEntries = @('runba.exe', 'runba-script-worker.exe', 'runba-plugin-host.exe', 'Runba.portable', 'README.txt', 'SHA256SUMS.txt')
    $zipEvidence = Get-PortableZipEvidence $zipPath $expectedZipEntries
    $manifestEntries = @($manifest.artifacts.portableZip.entries)
    $manifestSet = [System.Collections.Generic.HashSet[string]]::new([System.StringComparer]::Ordinal)
    foreach ($entryName in $manifestEntries) { [void]$manifestSet.Add([string]$entryName) }
    if ($manifestEntries.Count -ne $expectedZipEntries.Count -or $manifestSet.Count -ne $expectedZipEntries.Count) {
        throw '清单便携包条目数或集合与 ZIP 不一致'
    }
    foreach ($zipEntry in $zipEvidence.entries) {
        if (-not $manifestSet.Contains([string]$zipEntry)) {
            throw "清单便携包条目缺少 ZIP 条目：$zipEntry"
        }
    }

    $evidence = [ordered]@{
        schemaVersion = 1
        tool = 'packaging/release/windows-evidence.ps1'
        version = $Version
        arch = $Arch
        generatedAtUtc = [DateTimeOffset]::UtcNow.ToString('yyyy-MM-ddTHH:mm:ss.fffZ')
        manifest = [ordered]@{ name = $manifestName; sha256 = $manifestSha }
        setup = [ordered]@{
            name = $setupName
            size = [int64](Get-Item -LiteralPath $setupPath).Length
            sha256 = $setupSha
            status = $setupSignature.status
            signerSubject = $setupSignature.signerSubject
            signerThumbprint = $setupSignature.signerThumbprint
            timestampPresent = $setupSignature.timestampPresent
            timestampSubject = $setupSignature.timestampSubject
            timestampThumbprint = $setupSignature.timestampThumbprint
        }
        binaries = $binaryEvidence
        portableZip = [ordered]@{
            name = $zipName
            size = [int64](Get-Item -LiteralPath $zipPath).Length
            sha256 = $zipSha
            entries = @($zipEvidence.entries)
            portableMarkerEmpty = $zipEvidence.portableMarkerEmpty
            runbaCmdAbsent = $zipEvidence.runbaCmdAbsent
        }
    }
    $evidenceFull = [System.IO.Path]::GetFullPath($EvidencePath)
    if ($evidenceFull -match '\\target\\soak(\\|$)') { throw '证据输出不得位于 target/soak' }
    $parent = Split-Path -Parent $evidenceFull
    if ($parent -and -not (Test-Path -LiteralPath $parent -PathType Container)) {
        New-Item -ItemType Directory -Path $parent -Force | Out-Null
    }
    $temp = "$evidenceFull.tmp-$([Guid]::NewGuid().ToString('N').Substring(0, 8))"
    try {
        [System.IO.File]::WriteAllText($temp, (($evidence | ConvertTo-Json -Depth 12) + "`n"), [System.Text.UTF8Encoding]::new($false))
        [System.IO.File]::Move($temp, $evidenceFull, $true)
    }
    finally {
        if (Test-Path -LiteralPath $temp -PathType Leaf) { Remove-Item -LiteralPath $temp -Force -ErrorAction SilentlyContinue }
    }
    Write-EvidenceLog "通过：setup 与三件载荷 Authenticode Valid/时间戳/签名者匹配；manifestSha256=$manifestSha"
    Write-EvidenceLog "证据已写出：$(Split-Path -Leaf $evidenceFull)"
    exit 0
}
catch {
    Write-Host "[windows-evidence][FAIL] $($_.Exception.Message)" -ForegroundColor Red
    exit 1
}
