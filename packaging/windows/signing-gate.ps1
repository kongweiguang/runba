# @author kongweiguang
# Runba Windows 正式签名门禁（只读公开 Authenticode 信息；不调用签名工具、不接触私钥或证书存储）。
#
# 正式发行顺序（P26gh3：正式包仅安装版 setup.exe + 清单 + SHA256SUMS，不再生成便携 ZIP）：
#   1) 三件 exe 先由受控执行器签名（Valid + 可信时间戳 + 指定签名者）；
#   2) package.ps1 -ReleaseMode formal-release 用已签三件只生成安装包 setup.exe、清单与 SHA256SUMS（setup 此时未签）；
#   3) setup.exe 再由受控执行器签名（不修改三件载荷）；
#   4) 运行本脚本 -SealAfterExternalSigning：验证 setup 与三件载荷均已签有效、签名者与时间戳一致，
#      并核对载荷目录与清单摘要一致后，才把签名后 setup 哈希与验证元数据封存到清单和 SHA256SUMS。
#      默认正式校验（不带 -SealAfterExternalSigning）只接受已封存且一致的状态。
# - 为兼容本地测试/preview 与既有隔离夹具，清单保留 portableZip 时仍按旧规则校验便携 ZIP；
#   正式清单不含 portableZip 时按仅安装版校验并拒绝目录中残留便携 ZIP。
# - P24x2 windows-refresh-hashes.ps1 可先把 setup 哈希刷新为签名后值再交给本门禁；本脚本同时支持
#   “未刷新（清单与 SHA256SUMS 仍一致记录签名前 setup 哈希）”与“已刷新到签名后哈希且尚未封存”两种
#   合法过渡状态，二者都必须满足签名/时间戳/载荷/清单一致性，避免封存哈希循环依赖。
# - -TestSignatureFixturePath 仅用于隔离临时目录模拟正反测试，拒绝非 TEMP 产物/载荷/夹具；
#   模拟不会接触真实密钥或证书，也不是正式签名证据。
# - -AllowUnsignedLocalTest 仅核对本地未签名构建如实标记，不要求也不接受伪造签名。

[CmdletBinding()]
param(
    [string]$ArtifactsDir = '',
    [switch]$AllowUnsignedLocalTest,
    [switch]$SealAfterExternalSigning,
    [string]$PayloadDir = '',
    [string]$ExpectedSubject = '',
    [string]$ExpectedThumbprint = '',
    [string]$TestSignatureFixturePath = ''
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'

$script:FixtureMap = $null
$script:FixtureActive = $false

# 去除路径末尾分隔符（盘符根除外），统一路径前缀比较与临时目录隔离判断。
function Get-CleanFullPath([string]$Path) {
    $full = [System.IO.Path]::GetFullPath($Path)
    while (($full.Length -gt 3) -and ($full.EndsWith('\') -or $full.EndsWith('/'))) {
        $full = $full.Substring(0, $full.Length - 1)
    }
    return $full
}

# 判断 Child 是否严格位于 Parent 之下（大小写不敏感），用于测试夹具与临时目录隔离校验。
function Test-PathUnder([string]$Child, [string]$Parent) {
    $c = Get-CleanFullPath $Child
    $p = Get-CleanFullPath $Parent
    if ($c.Equals($p, [System.StringComparison]::OrdinalIgnoreCase)) { return $false }
    if ($p.EndsWith('\')) { return $c.StartsWith($p, [System.StringComparison]::OrdinalIgnoreCase) }
    return $c.StartsWith($p + '\', [System.StringComparison]::OrdinalIgnoreCase)
}

# 计算小写 SHA-256，与清单、SHA256SUMS 和 windows-evidence 的统一格式保持一致。
function Get-Sha256Hex([string]$Path) {
    return (Get-FileHash -LiteralPath $Path -Algorithm SHA256).Hash.ToLowerInvariant()
}

# 规范化证书指纹：去除分隔符并转大写，避免复制粘贴格式差异造成误判。
function Get-NormalizedThumbprint([string]$Thumbprint) {
    if ($null -eq $Thumbprint) { return '' }
    return ($Thumbprint -replace '[^0-9A-Fa-f]', '').ToUpperInvariant()
}

# 校验证书指纹格式；与 P24x2 windows-sign/windows-evidence 使用一致的 40–64 位偶数十六进制口径。
function Test-ThumbprintFormat([string]$Thumbprint) {
    $normalized = Get-NormalizedThumbprint $Thumbprint
    return ($normalized -match '^[0-9A-F]{40,64}$') -and (($normalized.Length % 2) -eq 0)
}

# 安全设置 PSCustomObject 字段：字段不存在时通过 Add-Member 创建，避免严格模式下封存新元数据抛错。
function Set-ObjectProp([object]$Object, [string]$Name, [object]$Value) {
    $prop = $Object.PSObject.Properties[$Name]
    if ($null -ne $prop) {
        $prop.Value = $Value
    }
    else {
        $Object | Add-Member -NotePropertyName $Name -NotePropertyValue $Value -Force
    }
}

# 安全读取 PSCustomObject 的可选字段（缺失或 null 返回默认值），兼容不同阶段的清单格式而不触发严格模式异常。
function Get-ObjectProp([object]$Object, [string]$Name, [object]$Default = $null) {
    if ($null -eq $Object) { return $Default }
    $prop = $Object.PSObject.Properties[$Name]
    if ($null -eq $prop -or $null -eq $prop.Value) { return $Default }
    return $prop.Value
}

# 获取普通非重解析点文件；拒绝目录、符号链接/目录联接和缺失文件，避免签名/哈希验证被重定向。
function Get-RegularFileItem([string]$Path, [string]$Label) {
    $item = Get-Item -LiteralPath $Path -Force -ErrorAction SilentlyContinue
    if ($null -eq $item) { throw "$Label 不存在：$Path" }
    if ($item.PSIsContainer) { throw "$Label 不是文件：$Path" }
    if (($item.Attributes -band [IO.FileAttributes]::ReparsePoint) -ne 0) {
        throw "$Label 不能是符号链接或重解析点：$Path"
    }
    return $item
}

# 校验目录路径存在且（启用测试夹具时）位于隔离 TEMP 内，防止模拟流程接触真实产物目录。
function Assert-IsolatedTempPath([string]$Path, [string]$Label) {
    $tempRoot = Get-CleanFullPath ([System.IO.Path]::GetTempPath())
    $full = Get-CleanFullPath $Path
    if ($full -match '\\target\\soak(\\|$)') { throw "禁止访问 target/soak：$Label" }
    if (-not (Test-PathUnder $full $tempRoot)) {
        throw "$Label 必须位于独立系统临时目录内才能使用测试签名夹具：$full"
    }
}

# 解析产物路径并核对固定文件命名；要求 manifest 命名符合 Runba-<version>-windows-<arch>-manifest.json。
function Resolve-GatePaths {
    $repo = (Resolve-Path -LiteralPath (Join-Path $PSScriptRoot '..\..')).Path
    $artifacts = if ($ArtifactsDir -ne '') { Get-CleanFullPath $ArtifactsDir } else { Get-CleanFullPath (Join-Path $repo 'dist\windows-x64') }
    if (-not (Test-Path -LiteralPath $artifacts -PathType Container)) {
        throw "产物目录不存在：$artifacts"
    }
    $manifests = @(Get-ChildItem -LiteralPath $artifacts -Filter 'Runba-*-windows-*-manifest.json' -File)
    if ($manifests.Count -ne 1) {
        throw "产物目录应恰有一个 Runba-*-windows-*-manifest.json，实际 $($manifests.Count) 个"
    }
    $manifestItem = Get-RegularFileItem $manifests[0].FullName 'Windows 清单'
    $manifestPath = $manifestItem.FullName
    $manifest = Get-Content -LiteralPath $manifestPath -Raw -Encoding UTF8 | ConvertFrom-Json
    if ([string]$manifest.product -ne 'Runba') { throw '清单 product 必须为 Runba' }
    $version = [string]$manifest.version
    $arch = [string]$manifest.arch
    if ([string]::IsNullOrWhiteSpace($version) -or ($version -notmatch '^[0-9]+\.[0-9]+\.[0-9]+$')) { throw '清单 version 非法' }
    if ($arch -notmatch '^(x64|arm64)$') { throw '清单 arch 非法' }
    $expectedSetupName = "Runba-$version-windows-$arch-setup.exe"
    $expectedZipName = "Runba-$version-windows-$arch-portable.zip"
    $expectedManifestName = "Runba-$version-windows-$arch-manifest.json"
    if ([System.IO.Path]::GetFileName($manifestPath) -cne $expectedManifestName) {
        throw "清单文件名不符：期望 $expectedManifestName，实际 $(Split-Path -Leaf $manifestPath)"
    }
    if ([string]$manifest.artifacts.setup.name -cne $expectedSetupName) {
        throw "清单 setup 文件名不符：期望 $expectedSetupName，实际 $($manifest.artifacts.setup.name)"
    }
    $hasPortable = ($null -ne $manifest.artifacts) -and ($null -ne $manifest.artifacts.PSObject.Properties['portableZip'])
    $setupPath = Join-Path $artifacts $expectedSetupName
    $sumsPath = Join-Path $artifacts 'SHA256SUMS.txt'
    $zipPath = ''
    $zipName = ''
    if ($hasPortable) {
        if ([string]$manifest.artifacts.portableZip.name -cne $expectedZipName) {
            throw "清单 portableZip 文件名不符：期望 $expectedZipName，实际 $($manifest.artifacts.portableZip.name)"
        }
        $zipPath = Join-Path $artifacts $expectedZipName
        $zipName = $expectedZipName
        Get-RegularFileItem $zipPath 'Windows 便携 ZIP' | Out-Null
    }
    elseif (Test-Path -LiteralPath (Join-Path $artifacts $expectedZipName)) {
        throw "清单为正式安装版（无 portableZip），但产物目录仍包含便携 ZIP：$expectedZipName"
    }
    Get-RegularFileItem $setupPath 'Windows 安装包' | Out-Null
    Get-RegularFileItem $sumsPath 'SHA256SUMS.txt' | Out-Null
    return [pscustomobject]@{
        artifacts = $artifacts
        manifestPath = $manifestPath
        manifestName = $expectedManifestName
        manifest = $manifest
        version = $version
        arch = $arch
        setupPath = $setupPath
        setupName = $expectedSetupName
        zipPath = $zipPath
        zipName = $zipName
        hasPortable = $hasPortable
        sumsPath = $sumsPath
    }
}

# 解析 SHA256SUMS.txt 为大小写敏感的文件名映射；拒绝重复条目、路径字符、摘要格式错误。
function Read-SumsMap([string]$Path) {
    $map = @{}
    foreach ($line in Get-Content -LiteralPath $Path -Encoding UTF8) {
        $trim = $line.Trim()
        if ($trim -eq '') { continue }
        if ($trim -notmatch '^([0-9a-fA-F]{64})  ([^\s/\\:]+)$') {
            throw "SHA256SUMS 格式非法：$trim"
        }
        $name = $Matches[2]
        if ($name.Contains('..') -or $name -eq '.') { throw "SHA256SUMS 条目名非法：$name" }
        if ($map.ContainsKey($name)) { throw "SHA256SUMS 重复条目：$name" }
        $map[$name] = $Matches[1].ToLowerInvariant()
    }
    if ($map.Count -eq 0) { throw 'SHA256SUMS 为空' }
    return $map
}

# 原子写入 UTF-8 无 BOM 文本；先写同目录临时文件再替换，避免封存清单/校验和时留下半写内容。
function Write-AtomicUtf8([string]$Path, [string]$Text) {
    $temp = Join-Path (Split-Path -Parent $Path) ('.' + [System.IO.Path]::GetFileName($Path) + '.tmp-' + [Guid]::NewGuid().ToString('N').Substring(0, 8))
    try {
        [System.IO.File]::WriteAllText($temp, $Text, [System.Text.UTF8Encoding]::new($false))
        [System.IO.File]::Move($temp, $Path, $true)
    }
    finally {
        if (Test-Path -LiteralPath $temp -PathType Leaf) {
            Remove-Item -LiteralPath $temp -Force -ErrorAction SilentlyContinue
        }
    }
}

# 原子写回字节备份，用于封存失败时恢复原始清单/校验和，确保失败不改变现有文件。
function Restore-AtomicBytes([string]$Path, [byte[]]$Bytes) {
    $temp = Join-Path (Split-Path -Parent $Path) ('.' + [System.IO.Path]::GetFileName($Path) + '.restore-' + [Guid]::NewGuid().ToString('N').Substring(0, 8))
    try {
        [System.IO.File]::WriteAllBytes($temp, $Bytes)
        [System.IO.File]::Move($temp, $Path, $true)
    }
    finally {
        if (Test-Path -LiteralPath $temp -PathType Leaf) {
            Remove-Item -LiteralPath $temp -Force -ErrorAction SilentlyContinue
        }
    }
}

# 载入并校验隔离测试签名夹具；只允许产物/载荷/夹具都位于系统临时目录，防止测试钩子影响真实产物。
function Initialize-TestSignatureFixture([string]$FixturePath, [string]$Artifacts, [string]$Payloads) {
    if ([string]::IsNullOrWhiteSpace($FixturePath)) { return }
    $fixtureFull = Get-CleanFullPath $FixturePath
    Assert-IsolatedTempPath $fixtureFull '测试签名夹具'
    Assert-IsolatedTempPath $Artifacts '测试产物目录'
    if (-not [string]::IsNullOrWhiteSpace($Payloads)) {
        Assert-IsolatedTempPath $Payloads '测试载荷目录'
    }
    $fixtureItem = Get-RegularFileItem $fixtureFull '测试签名夹具'
    if ($fixtureItem.Length -le 0 -or $fixtureItem.Length -gt 2MB) { throw '测试签名夹具大小非法' }
    $fixture = Get-Content -LiteralPath $fixtureFull -Raw -Encoding UTF8 | ConvertFrom-Json
    if ($null -eq $fixture.files) { throw '测试签名夹具缺少 files 对象' }
    $map = [System.Collections.Generic.Dictionary[string, object]]::new([System.StringComparer]::OrdinalIgnoreCase)
    foreach ($property in $fixture.files.PSObject.Properties) {
        $key = Get-CleanFullPath ([string]$property.Name).ToLowerInvariant()
        $record = $property.Value
        $map[$key] = [pscustomobject]@{
            status = [string](Get-ObjectProp $record 'status' 'NotSigned')
            statusMessage = [string](Get-ObjectProp $record 'statusMessage' 'test fixture')
            subject = [string](Get-ObjectProp $record 'subject' '')
            thumbprint = Get-NormalizedThumbprint ([string](Get-ObjectProp $record 'thumbprint' ''))
            hasTimestamp = [bool](Get-ObjectProp $record 'hasTimestamp' $false)
            timeStamperSubject = [string](Get-ObjectProp $record 'timeStamperSubject' '')
            timeStamperThumbprint = Get-NormalizedThumbprint ([string](Get-ObjectProp $record 'timeStamperThumbprint' ''))
        }
    }
    $script:FixtureMap = $map
    $script:FixtureActive = $true
    Write-Host "[signing-gate][TEST-FIXTURE] 使用隔离临时签名夹具模拟正反测试（不是正式签名证据）：$fixtureFull"
}

# 读取文件的公开 Authenticode 状态/签名者/时间戳信息；测试夹具模式只查隔离临时目录的模拟记录。
function Get-SignatureInfo([string]$Path) {
    if ($script:FixtureActive) {
        $key = Get-CleanFullPath $Path
        if ($script:FixtureMap.ContainsKey($key)) {
            return $script:FixtureMap[$key]
        }
        return [pscustomobject]@{
            status = 'NotSigned'
            statusMessage = 'test fixture: no signature record'
            subject = ''
            thumbprint = ''
            hasTimestamp = $false
            timeStamperSubject = ''
            timeStamperThumbprint = ''
        }
    }
    $signature = Get-AuthenticodeSignature -LiteralPath $Path
    $subject = ''
    $thumbprint = ''
    if ($null -ne $signature.SignerCertificate) {
        $subject = [string]$signature.SignerCertificate.Subject
        $thumbprint = Get-NormalizedThumbprint ([string]$signature.SignerCertificate.Thumbprint)
    }
    $timeStamperSubject = ''
    $timeStamperThumbprint = ''
    $hasTimestamp = $false
    try {
        if ($null -ne $signature.TimeStamperCertificate) {
            $hasTimestamp = $true
            $timeStamperSubject = [string]$signature.TimeStamperCertificate.Subject
            $timeStamperThumbprint = Get-NormalizedThumbprint ([string]$signature.TimeStamperCertificate.Thumbprint)
        }
    }
    catch {
        $hasTimestamp = $false
    }
    return [pscustomobject]@{
        status = [string]$signature.Status
        statusMessage = [string]$signature.StatusMessage
        subject = $subject
        thumbprint = $thumbprint
        hasTimestamp = $hasTimestamp
        timeStamperSubject = $timeStamperSubject
        timeStamperThumbprint = $timeStamperThumbprint
    }
}

# 校验单个签名记录：状态 Valid、签名者主题/指纹精确匹配、带有效时间戳主题/指纹；失败只记录原因。
function Add-SignatureIssues([object]$Signature, [string]$Label, [string]$ExpectedSubject, [string]$ExpectedThumb, [object]$Issues) {
    if ($Signature.status -ne 'Valid') {
        $Issues.Add("$Label 签名状态不是 Valid：$($Signature.status) $($Signature.statusMessage)")
    }
    if ($Signature.subject -ne $ExpectedSubject) {
        $Issues.Add("$Label 签名者主题不匹配：期望 [$ExpectedSubject]，实际 [$($Signature.subject)]")
    }
    if ((Get-NormalizedThumbprint $Signature.thumbprint) -ne $ExpectedThumb) {
        $Issues.Add("$Label 签名者指纹不匹配：期望 $ExpectedThumb，实际 $($Signature.thumbprint)")
    }
    if (-not $Signature.hasTimestamp) {
        $Issues.Add("$Label 缺少可信时间戳")
    }
    if ([string]::IsNullOrWhiteSpace($Signature.timeStamperSubject)) {
        $Issues.Add("$Label 时间戳证书缺少主题")
    }
    if (-not (Test-ThumbprintFormat $Signature.timeStamperThumbprint)) {
        $Issues.Add("$Label 时间戳证书指纹非法或缺失：$($Signature.timeStamperThumbprint)")
    }
}

# 读取便携 ZIP 的真实条目内容并计算流式 SHA-256：校验安全条目名、空 Runba.portable、内部 SHA256SUMS。
function Get-PortableZipState([string]$ZipPath) {
    Add-Type -AssemblyName System.IO.Compression -ErrorAction Stop
    $stream = [System.IO.File]::Open($ZipPath, [System.IO.FileMode]::Open, [System.IO.FileAccess]::Read, [System.IO.FileShare]::Read)
    try {
        $archive = [System.IO.Compression.ZipArchive]::new($stream, [System.IO.Compression.ZipArchiveMode]::Read, $false)
        try {
            $map = [System.Collections.Generic.Dictionary[string, object]]::new([System.StringComparer]::Ordinal)
            $seenFold = [System.Collections.Generic.HashSet[string]]::new([System.StringComparer]::OrdinalIgnoreCase)
            $innerSums = $null
            foreach ($entry in $archive.Entries) {
                $name = $entry.FullName
                if ([string]::IsNullOrWhiteSpace($name) -or $name.Contains('/') -or $name.Contains('\') -or
                    $name.Contains(':') -or $name.Contains('..') -or $name -notmatch '^[A-Za-z0-9._-]+$') {
                    throw "便携 ZIP 条目名非法：$name"
                }
                if (-not $seenFold.Add($name)) { throw "便携 ZIP 条目重复（不区分大小写）：$name" }
                if ($name.ToLowerInvariant().EndsWith('.runba') -or $name.ToLowerInvariant() -like 'plugin*') {
                    throw "便携 ZIP 不应包含插件载荷：$name"
                }
                $sha = [System.Security.Cryptography.SHA256]::Create()
                $total = [int64]0
                $memory = $null
                $hashBytes = $null
                if ($name -eq 'SHA256SUMS.txt') { $memory = [System.IO.MemoryStream]::new() }
                $entryStream = $entry.Open()
                try {
                    $buffer = [byte[]]::new(81920)
                    while (($read = $entryStream.Read($buffer, 0, $buffer.Length)) -gt 0) {
                        $sha.TransformBlock($buffer, 0, $read, $null, 0) | Out-Null
                        $total += $read
                        if ($null -ne $memory) { $memory.Write($buffer, 0, $read) }
                    }
                    $sha.TransformFinalBlock([byte[]]::new(0), 0, 0) | Out-Null
                    $hashBytes = $sha.Hash
                }
                finally {
                    $entryStream.Dispose()
                    $sha.Dispose()
                }
                $hashHex = ([BitConverter]::ToString($hashBytes) -replace '-', '').ToLowerInvariant()
                $map[$name] = [pscustomobject]@{ length = $total; sha256 = $hashHex }
                if ($null -ne $memory) {
                    $innerSums = [System.Text.Encoding]::UTF8.GetString($memory.ToArray())
                    $memory.Dispose()
                }
            }
            if ($null -eq $innerSums) { throw '便携 ZIP 缺少 SHA256SUMS.txt' }
            $innerMap = @{}
            foreach ($line in ($innerSums -split "`r?`n")) {
                $trim = $line.Trim()
                if ($trim -eq '') { continue }
                if ($trim -notmatch '^([0-9a-fA-F]{64})  ([A-Za-z0-9._-]+)$') {
                    throw "便携 ZIP 内部 SHA256SUMS 格式非法：$trim"
                }
                $n = $Matches[2]
                if ($innerMap.ContainsKey($n)) { throw "便携 ZIP 内部 SHA256SUMS 重复条目：$n" }
                $innerMap[$n] = $Matches[1].ToLowerInvariant()
            }
            $expectedInnerNames = @('runba.exe', 'runba-script-worker.exe', 'runba-plugin-host.exe', 'Runba.portable', 'README.txt')
            if ($innerMap.Count -ne $expectedInnerNames.Count) {
                throw "便携 ZIP 内部 SHA256SUMS 条目数不符：期望 $($expectedInnerNames.Count)，实际 $($innerMap.Count)"
            }
            foreach ($innerName in $expectedInnerNames) {
                if (-not $innerMap.ContainsKey($innerName)) { throw "便携 ZIP 内部 SHA256SUMS 缺少 $innerName" }
                if (-not $map.ContainsKey($innerName)) { throw "便携 ZIP 缺少条目 $innerName" }
                if ($innerMap[$innerName] -ne $map[$innerName].sha256) {
                    throw "便携 ZIP 内部 SHA256SUMS 与条目内容不符：$innerName"
                }
            }
            return [pscustomobject]@{ entries = $map }
        }
        finally {
            $archive.Dispose()
        }
    }
    finally {
        $stream.Dispose()
    }
}

# 校验已签产物状态并返回问题清单：
# - 三件载荷先签且与清单/载荷目录/ZIP 内哈希一致；setup 后签并带有效签名与时间戳；
# - 未封存时只允许两种合法过渡：清单与 SHA256SUMS 同步记录签名前 setup 哈希，或 P24x2 refresh 后同步记录签名后哈希；
# - 已封存时 setup 哈希/SHA256SUMS/签名元数据必须与当前文件完全一致。
function Test-SignedState([object]$Paths, [string]$Subject, [string]$Thumbprint, [string]$PayloadDirectory, [bool]$RequireSealed, [bool]$AllowSealTransition) {
    $issues = [System.Collections.Generic.List[string]]::new()
    $records = [ordered]@{}
    $manifest = $Paths.manifest
    $hasPortable = [bool]$Paths.hasPortable
    $expectedNames = @('runba.exe', 'runba-script-worker.exe', 'runba-plugin-host.exe')
    $expectedEntries = @('runba.exe', 'runba-script-worker.exe', 'runba-plugin-host.exe', 'Runba.portable', 'README.txt', 'SHA256SUMS.txt')
    if ([string]::IsNullOrWhiteSpace($Subject)) { $issues.Add('ExpectedSubject 不能为空') }
    $expectedThumb = Get-NormalizedThumbprint $Thumbprint
    if (-not (Test-ThumbprintFormat $expectedThumb)) { $issues.Add('ExpectedThumbprint 必须是 40–64 位偶数十六进制证书指纹') }
    if ([string]::IsNullOrWhiteSpace($PayloadDirectory)) { $issues.Add('缺少 -PayloadDir') }
    $payloadFull = if ([string]::IsNullOrWhiteSpace($PayloadDirectory)) { '' } else { Get-CleanFullPath $PayloadDirectory }
    if (($payloadFull -ne '') -and (-not (Test-Path -LiteralPath $payloadFull -PathType Container))) {
        $issues.Add("载荷目录不存在：$payloadFull")
    }

    # 清单 binaries 必须恰好为固定三件，且打包时已记录三件载荷签名有效（先签三件再打包）。
    $manifestBinaries = @($manifest.binaries)
    if ($manifestBinaries.Count -ne 3) {
        $issues.Add("清单 binaries 必须恰好三件，实际 $($manifestBinaries.Count) 件")
    }
    $binaryByName = @{}
    foreach ($binary in $manifestBinaries) {
        $name = [string]$binary.name
        if ($expectedNames -notcontains $name) { $issues.Add("清单 binaries 含未知文件：$name"); continue }
        if ($binaryByName.ContainsKey($name)) { $issues.Add("清单 binaries 重复文件：$name"); continue }
        if ([string]$binary.sha256 -notmatch '^[0-9a-fA-F]{64}$') { $issues.Add("清单载荷 $name 摘要格式非法") }
        if ([int64]$binary.size -le 0) { $issues.Add("清单载荷 $name 大小非法") }
        if ([string]$binary.authenticodeStatus -ne 'Valid') {
            $issues.Add("清单载荷 $name 未在打包时记录为 Valid；三件载荷必须先签再打包")
        }
        $binaryByName[$name] = $binary
    }
    foreach ($name in $expectedNames) {
        if (-not $binaryByName.ContainsKey($name)) { $issues.Add("清单缺少载荷 $name") }
    }

    # 校验载荷目录：文件哈希/大小匹配清单，签名有效、时间戳完整、签名者匹配期望。
    $payloadStates = @{}
    if (($payloadFull -ne '') -and (Test-Path -LiteralPath $payloadFull -PathType Container)) {
        foreach ($name in $expectedNames) {
            $payloadPath = Join-Path $payloadFull $name
            try {
                $payloadItem = Get-RegularFileItem $payloadPath "载荷 $name"
                $payloadSha = Get-Sha256Hex $payloadPath
                $payloadStates[$name] = [pscustomobject]@{ path = $payloadPath; size = [int64]$payloadItem.Length; sha256 = $payloadSha }
                if ($binaryByName.ContainsKey($name)) {
                    if ($payloadSha -ne ([string]$binaryByName[$name].sha256).ToLowerInvariant()) {
                        $issues.Add("载荷目录 $name 哈希与清单不一致")
                    }
                    if ([int64]$payloadItem.Length -ne [int64]$binaryByName[$name].size) {
                        $issues.Add("载荷目录 $name 大小与清单不一致")
                    }
                }
                $sig = Get-SignatureInfo $payloadPath
                $records[$name] = $sig
                Add-SignatureIssues $sig "载荷 $name" $Subject $expectedThumb $issues
            }
            catch {
                $issues.Add("载荷 $name 校验失败：$($_.Exception.Message)")
            }
        }
    }

    # 校验便携 ZIP 文件哈希、条目集合、空 Runba.portable、内部校验和以及条目内容与清单/ZIP/载荷一致；
    # 正式安装版清单不含 portableZip 时跳过本段，由 Resolve-GatePaths 拒绝目录残留便携 ZIP。
    $zipState = $null
    $zipItem = $null
    if ($hasPortable) {
    try {
        $zipItem = Get-RegularFileItem $Paths.zipPath 'Windows 便携 ZIP'
        $zipSha = Get-Sha256Hex $Paths.zipPath
        $zipSize = [int64]$zipItem.Length
        if ([string]$manifest.artifacts.portableZip.sha256 -ne $zipSha) { $issues.Add('便携 ZIP 哈希与清单不一致') }
        if ([int64]$manifest.artifacts.portableZip.size -ne $zipSize) { $issues.Add('便携 ZIP 大小与清单不一致') }
        $manifestEntries = @($manifest.artifacts.portableZip.entries)
        $manifestSet = [System.Collections.Generic.HashSet[string]]::new([System.StringComparer]::Ordinal)
        foreach ($e in $manifestEntries) { [void]$manifestSet.Add([string]$e) }
        if ($manifestEntries.Count -ne $expectedEntries.Count -or $manifestSet.Count -ne $expectedEntries.Count) {
            $issues.Add('清单便携包条目数或集合与固定六条目不一致')
        }
        foreach ($e in $expectedEntries) {
            if (-not $manifestSet.Contains($e)) { $issues.Add("清单便携包条目缺少 $e") }
        }
        $zipState = Get-PortableZipState $Paths.zipPath
        if ($zipState.entries.Count -ne $expectedEntries.Count) {
            $issues.Add("便携 ZIP 条目数不符：期望 $($expectedEntries.Count)，实际 $($zipState.entries.Count)")
        }
        foreach ($e in $expectedEntries) {
            if (-not $zipState.entries.ContainsKey($e)) { $issues.Add("便携 ZIP 缺少条目 $e") }
        }
        foreach ($name in $zipState.entries.Keys) {
            if ($expectedEntries -notcontains $name) { $issues.Add("便携 ZIP 含未允许条目：$name") }
        }
        if ($zipState.entries.ContainsKey('Runba.portable')) {
            if ($zipState.entries['Runba.portable'].length -ne 0) { $issues.Add('便携 ZIP 的 Runba.portable 必须为 0 字节') }
        }
        if ($zipState.entries.ContainsKey('Runba.cmd')) { $issues.Add('便携 ZIP 不得包含 Runba.cmd') }
        foreach ($name in $expectedNames) {
            if (-not $zipState.entries.ContainsKey($name)) { continue }
            $entry = $zipState.entries[$name]
            if ($binaryByName.ContainsKey($name)) {
                if ($entry.sha256 -ne ([string]$binaryByName[$name].sha256).ToLowerInvariant()) {
                    $issues.Add("便携 ZIP 内 $name 哈希与清单不一致")
                }
                if ($entry.length -ne [int64]$binaryByName[$name].size) {
                    $issues.Add("便携 ZIP 内 $name 大小与清单不一致")
                }
            }
            if ($payloadStates.ContainsKey($name) -and ($entry.sha256 -ne $payloadStates[$name].sha256)) {
                $issues.Add("便携 ZIP 内 $name 哈希与载荷目录不一致")
            }
        }
    }
    catch {
        $issues.Add("便携 ZIP 校验失败：$($_.Exception.Message)")
    }
    }

    # 校验 SHA256SUMS：本地测试清单列出 setup 与便携 ZIP 两项；正式安装版只列出 setup 一项。
    $sumMap = @{}
    try { $sumMap = Read-SumsMap $Paths.sumsPath }
    catch { $issues.Add($_.Exception.Message) }
    if ($sumMap.Count -gt 0) {
        if ($hasPortable) {
            if (($sumMap.Count -ne 2) -or (-not $sumMap.ContainsKey($Paths.setupName)) -or (-not $sumMap.ContainsKey($Paths.zipName))) {
                $issues.Add('SHA256SUMS.txt 必须恰好列出 setup 与 portable zip 两项')
            }
            if ($sumMap.ContainsKey($Paths.zipName) -and (Test-Path -LiteralPath $Paths.zipPath -PathType Leaf)) {
                if ($sumMap[$Paths.zipName] -ne (Get-Sha256Hex $Paths.zipPath)) {
                    $issues.Add('SHA256SUMS 与当前便携 ZIP 哈希不一致')
                }
            }
        }
        else {
            if (($sumMap.Count -ne 1) -or (-not $sumMap.ContainsKey($Paths.setupName))) {
                $issues.Add('正式安装版 SHA256SUMS.txt 必须恰好列出 setup 一项（不含便携 ZIP）')
            }
        }
    }

    # 校验 setup 签名与哈希状态；已封存要求严格匹配，未封存只允许待封存过渡并由 Seal 流程写回。
    $setupSig = $null
    $setupSha = ''
    $setupSize = [int64]0
    try {
        $setupItem = Get-RegularFileItem $Paths.setupPath 'Windows 安装包'
        $setupSha = Get-Sha256Hex $Paths.setupPath
        $setupSize = [int64]$setupItem.Length
        $setupSig = Get-SignatureInfo $Paths.setupPath
        $records['setup'] = $setupSig
        Add-SignatureIssues $setupSig '安装包 setup' $Subject $expectedThumb $issues
    }
    catch {
        $issues.Add("安装包 setup 校验失败：$($_.Exception.Message)")
    }
    $performed = ((Get-ObjectProp $manifest.signing 'performed' $false) -eq $true)
    $verified = ((Get-ObjectProp $manifest.signing 'verified' $false) -eq $true)
    if ($performed -ne $verified) { $issues.Add('清单 signing.performed 与 verified 不一致') }
    $sealedState = $performed -and $verified
    $manifestSetupSha = [string]$manifest.artifacts.setup.sha256
    $sumsSetupSha = if ($sumMap.ContainsKey($Paths.setupName)) { [string]$sumMap[$Paths.setupName] } else { '' }

    if ($sealedState) {
        if ($manifest.artifacts.setup.authenticodeStatus -ne 'Valid') { $issues.Add('已封存清单 artifacts.setup.authenticodeStatus 应为 Valid') }
        if ([string]$manifest.signing.setupAuthenticodeStatus -ne 'Valid') { $issues.Add('已封存清单 signing.setupAuthenticodeStatus 应为 Valid') }
        if ($manifestSetupSha -ne $setupSha) { $issues.Add('已封存清单 setup 哈希与当前安装包不一致') }
        if ($sumsSetupSha -ne $setupSha) { $issues.Add('已封存 SHA256SUMS 的 setup 哈希与当前安装包不一致') }
        if ([int64]$manifest.artifacts.setup.size -ne $setupSize) { $issues.Add('已封存清单 setup 大小与当前安装包不一致') }
        if ([string](Get-ObjectProp $manifest.signing 'verifiedBy' '') -ne 'packaging/windows/signing-gate.ps1') { $issues.Add('已封存清单 signing.verifiedBy 不符') }
        if ($null -ne $setupSig) {
            if ([string](Get-ObjectProp $manifest.signing 'signerSubject' '') -ne $setupSig.subject) { $issues.Add('已封存清单 signerSubject 与实际签名不一致') }
            if ((Get-NormalizedThumbprint ([string](Get-ObjectProp $manifest.signing 'signerThumbprint' ''))) -ne $setupSig.thumbprint) { $issues.Add('已封存清单 signerThumbprint 与实际签名不一致') }
            if ((Get-ObjectProp $manifest.signing 'timestampPresent' $false) -ne $true) { $issues.Add('已封存清单 timestampPresent 应为 true') }
            if ([string](Get-ObjectProp $manifest.signing 'timestampSubject' '') -ne $setupSig.timeStamperSubject) { $issues.Add('已封存清单 timestampSubject 与实际时间戳不一致') }
            if ((Get-NormalizedThumbprint ([string](Get-ObjectProp $manifest.signing 'timestampThumbprint' ''))) -ne $setupSig.timeStamperThumbprint) { $issues.Add('已封存清单 timestampThumbprint 与实际时间戳不一致') }
        }
        foreach ($binary in $manifestBinaries) {
            if ([string]$binary.authenticodeStatus -ne 'Valid') { $issues.Add("已封存清单载荷 $($binary.name) authenticodeStatus 应为 Valid") }
        }
        if ($RequireSealed) {
            # 正式校验要求已封存，继续校验其他一致性即可。
        }
    }
    else {
        if ($manifest.artifacts.setup.authenticodeStatus -ne 'NotSigned') { $issues.Add('未封存清单 artifacts.setup.authenticodeStatus 应为 NotSigned') }
        if ([string]$manifest.signing.setupAuthenticodeStatus -ne 'NotSigned') { $issues.Add('未封存清单 signing.setupAuthenticodeStatus 应为 NotSigned') }
        if (([string](Get-ObjectProp $manifest.signing 'verifiedBy' '') -eq 'packaging/windows/signing-gate.ps1') -or
            ([string](Get-ObjectProp $manifest.signing 'verifiedAtUtc' '') -ne '')) {
            $issues.Add('未封存清单不应包含封存时间/验证者')
        }
        if ($RequireSealed) {
            $issues.Add('清单尚未封存签名后哈希；正式校验前必须先以 -SealAfterExternalSigning 封存')
        }
        elseif ($AllowSealTransition) {
            $currentMatch = ($manifestSetupSha -eq $setupSha) -and ($sumsSetupSha -eq $setupSha)
            $preSignConsistent = ($manifestSetupSha -eq $sumsSetupSha) -and ($manifestSetupSha -match '^[0-9a-fA-F]{64}$') -and ($manifestSetupSha -ne $setupSha)
            if (-not ($currentMatch -or $preSignConsistent)) {
                $issues.Add('清单与 SHA256SUMS 的 setup 哈希既非一致签名前哈希，也非同步刷新后的当前签名哈希，拒绝封存')
            }
            if ($currentMatch -and ([int64]$manifest.artifacts.setup.size -ne $setupSize)) {
                $issues.Add('清单 setup 大小未与已刷新签名后安装包一致，拒绝封存')
            }
        }
    }

    return [pscustomobject]@{
        ok = ($issues.Count -eq 0)
        issues = @($issues)
        records = $records
        setupSha256 = $setupSha
        setupSize = $setupSize
        zipSha256 = if ($hasPortable -and (Test-Path -LiteralPath $Paths.zipPath -PathType Leaf)) { Get-Sha256Hex $Paths.zipPath } else { '' }
        zipSize = if ($hasPortable -and (Test-Path -LiteralPath $Paths.zipPath -PathType Leaf)) { [int64](Get-RegularFileItem $Paths.zipPath 'Windows 便携 ZIP').Length } else { 0 }
        sealedState = $sealedState
    }
}

# 将验证通过的签名后 setup 哈希与公开验证元数据事务式写回清单与 SHA256SUMS；失败恢复原字节。
function Seal-VerifiedArtifacts([object]$Paths, [object]$Verification) {
    if (-not $Verification.ok) { throw '签名状态验证未通过，拒绝封存' }
    $hasPortable = [bool]$Paths.hasPortable
    if ($Verification.sealedState) {
        if ($hasPortable) {
            Write-Host '[signing-gate] 清单已封存且当前签名/哈希/ZIP/载荷全部一致，幂等通过'
        }
        else {
            Write-Host '[signing-gate] 正式安装版清单已封存且当前签名/哈希/载荷全部一致，幂等通过'
        }
        return
    }
    $manifest = $Paths.manifest
    $setupSig = $Verification.records['setup']
    $now = [DateTimeOffset]::UtcNow.ToString('yyyy-MM-ddTHH:mm:ss.fffZ')
    Set-ObjectProp $manifest.artifacts.setup 'size' ([int64]$Verification.setupSize)
    Set-ObjectProp $manifest.artifacts.setup 'sha256' $Verification.setupSha256
    Set-ObjectProp $manifest.artifacts.setup 'authenticodeStatus' 'Valid'
    if ($hasPortable) {
        Set-ObjectProp $manifest.artifacts.portableZip 'size' ([int64]$Verification.zipSize)
        Set-ObjectProp $manifest.artifacts.portableZip 'sha256' $Verification.zipSha256
    }
    Set-ObjectProp $manifest.signing 'performed' $true
    Set-ObjectProp $manifest.signing 'verified' $true
    Set-ObjectProp $manifest.signing 'verifiedBy' 'packaging/windows/signing-gate.ps1'
    Set-ObjectProp $manifest.signing 'verifiedAtUtc' $now
    Set-ObjectProp $manifest.signing 'setupAuthenticodeStatus' 'Valid'
    Set-ObjectProp $manifest.signing 'signerSubject' $setupSig.subject
    Set-ObjectProp $manifest.signing 'signerThumbprint' $setupSig.thumbprint
    Set-ObjectProp $manifest.signing 'timestampPresent' $true
    Set-ObjectProp $manifest.signing 'timestampSubject' $setupSig.timeStamperSubject
    Set-ObjectProp $manifest.signing 'timestampThumbprint' $setupSig.timeStamperThumbprint
    $sealNote = if ($hasPortable) {
        '外部代码签名已由独立签名门禁验证（setup 后签、三件载荷先签；全部 Valid、含时间戳、签名者主题/指纹匹配，ZIP/载荷/清单一致）；本脚本不执行签名，也不接触私钥或证书存储。'
    } else {
        '外部代码签名已由独立签名门禁验证（正式仅安装版：setup 后签、三件载荷先签；全部 Valid、含时间戳、签名者主题/指纹匹配，载荷/清单一致）；本脚本不执行签名，也不接触私钥或证书存储。'
    }
    Set-ObjectProp $manifest.signing 'note' $sealNote
    foreach ($binary in @($manifest.binaries)) {
        Set-ObjectProp $binary 'authenticodeStatus' 'Valid'
    }
    foreach ($item in @($manifest.inputSignatureStatus)) {
        Set-ObjectProp $item 'authenticodeStatus' 'Valid'
    }
    if ($script:FixtureActive) {
        Set-ObjectProp $manifest.signing 'testFixture' $true
    }
    $manifestJson = ($manifest | ConvertTo-Json -Depth 16) + "`n"
    $sumsText = if ($hasPortable) {
        "$($Verification.setupSha256)  $($Paths.setupName)`n$($Verification.zipSha256)  $($Paths.zipName)`n"
    } else {
        "$($Verification.setupSha256)  $($Paths.setupName)`n"
    }
    $manifestBackup = [System.IO.File]::ReadAllBytes($Paths.manifestPath)
    $sumsBackup = [System.IO.File]::ReadAllBytes($Paths.sumsPath)
    try {
        Write-AtomicUtf8 -Path $Paths.manifestPath -Text $manifestJson
        Write-AtomicUtf8 -Path $Paths.sumsPath -Text $sumsText
        $readback = Get-Content -LiteralPath $Paths.manifestPath -Raw -Encoding UTF8 | ConvertFrom-Json
        $readbackSums = Read-SumsMap $Paths.sumsPath
        $readbackOk = ([string]$readback.artifacts.setup.sha256 -eq $Verification.setupSha256) -and
            ([string]$readback.signing.verifiedBy -eq 'packaging/windows/signing-gate.ps1') -and
            ($readback.signing.performed -eq $true) -and
            ($readbackSums[$Paths.setupName] -eq $Verification.setupSha256)
        if ($hasPortable) {
            $readbackOk = $readbackOk -and ($readbackSums[$Paths.zipName] -eq $Verification.zipSha256)
        }
        if (-not $readbackOk) {
            throw '封存后回读清单/SHA256SUMS 不一致'
        }
    }
    catch {
        try { Restore-AtomicBytes $Paths.manifestPath $manifestBackup } catch { }
        try { Restore-AtomicBytes $Paths.sumsPath $sumsBackup } catch { }
        throw
    }
    if ($hasPortable) {
        Write-Host "[signing-gate] 已封存签名后 setup 哈希与验证元数据：setup=$($Verification.setupSha256) zip=$($Verification.zipSha256)"
    }
    else {
        Write-Host "[signing-gate] 已封存签名后 setup 哈希与验证元数据（正式仅安装版）：setup=$($Verification.setupSha256)"
    }
}

# 本地未签名模式：核对清单/校验和/安装包三处都如实标记未签名且哈希一致，不要求也不接受伪造签名。
function Test-UnsignedLocal([object]$Paths) {
    $setupSha = Get-Sha256Hex $Paths.setupPath
    $sumMap = Read-SumsMap $Paths.sumsPath
    $setupSig = Get-SignatureInfo $Paths.setupPath
    $manifest = $Paths.manifest
    $issues = [System.Collections.Generic.List[string]]::new()
    if ($setupSig.status -ne 'NotSigned') { $issues.Add("安装包 Authenticode 状态不是 NotSigned：$($setupSig.status)") }
    if ($manifest.signing.performed -ne $false) { $issues.Add('清单 signing.performed 应为 false') }
    if ((Get-ObjectProp $manifest.signing 'verified' $false) -ne $false) { $issues.Add('清单 signing.verified 应为 false') }
    if ([string]$manifest.signing.setupAuthenticodeStatus -ne 'NotSigned') { $issues.Add('清单 signing.setupAuthenticodeStatus 应为 NotSigned') }
    if (-not ([string]$manifest.signing.note -match '不执行|不得称为已签名|unsigned')) { $issues.Add('清单缺少未签名说明') }
    if ($manifest.artifacts.setup.sha256 -ne $setupSha) { $issues.Add('清单 setup 哈希与文件不一致') }
    if ($manifest.artifacts.setup.authenticodeStatus -ne 'NotSigned') { $issues.Add('清单 artifacts.setup.authenticodeStatus 应为 NotSigned') }
    if ((-not $sumMap.ContainsKey($Paths.setupName)) -or ($sumMap[$Paths.setupName] -ne $setupSha)) { $issues.Add('SHA256SUMS 的 setup 哈希不一致') }
    if ($issues.Count -ne 0) {
        foreach ($issue in $issues) { Write-Host "[signing-gate][FAIL] $issue" }
        return $false
    }
    Write-Host "[signing-gate] 本地未签名状态真实：setup NotSigned，manifest signing.performed=false，sha256=$setupSha"
    return $true
}

try {
    $paths = Resolve-GatePaths
    if ($AllowUnsignedLocalTest -and $SealAfterExternalSigning) {
        throw '-AllowUnsignedLocalTest 与 -SealAfterExternalSigning 不能同时使用'
    }
    if (($TestSignatureFixturePath -ne '') -and $AllowUnsignedLocalTest) {
        throw '-TestSignatureFixturePath 不能与 -AllowUnsignedLocalTest 同时使用'
    }
    Initialize-TestSignatureFixture $TestSignatureFixturePath $paths.artifacts $PayloadDir
    if ($AllowUnsignedLocalTest) {
        if (Test-UnsignedLocal $paths) { exit 0 }
        exit 1
    }
    if (($ExpectedSubject -eq '') -or ($ExpectedThumbprint -eq '') -or ($PayloadDir -eq '')) {
        Write-Host '[signing-gate][FAIL] 正式签名门禁未配置匹配的载荷目录/签名者主题/指纹；未签名构建不可发布。' -ForegroundColor Red
        Write-Host '本地未签名验证请显式使用 -AllowUnsignedLocalTest；正式签名由发布负责人在独立授权环境完成后运行本门禁。'
        exit 2
    }
    if ($SealAfterExternalSigning) {
        $verification = Test-SignedState -Paths $paths -Subject $ExpectedSubject -Thumbprint $ExpectedThumbprint -PayloadDirectory $PayloadDir -RequireSealed:$false -AllowSealTransition:$true
        if (-not $verification.ok) {
            foreach ($issue in $verification.issues) { Write-Host "[signing-gate][FAIL] $issue" }
            exit 1
        }
        Seal-VerifiedArtifacts -Paths $paths -Verification $verification
        exit 0
    }
    $verification = Test-SignedState -Paths $paths -Subject $ExpectedSubject -Thumbprint $ExpectedThumbprint -PayloadDirectory $PayloadDir -RequireSealed:$true -AllowSealTransition:$false
    if (-not $verification.ok) {
        foreach ($issue in $verification.issues) { Write-Host "[signing-gate][FAIL] $issue" }
        exit 1
    }
    $scopeText = if ([bool]$paths.hasPortable) { 'ZIP/载荷/清单一致' } else { '载荷/清单一致（正式仅安装版，无便携 ZIP）' }
    Write-Host "[signing-gate] 正式签名校验通过：setup 与三件载荷均 Valid、带时间戳且签名者匹配；$scopeText，清单已封存"
    exit 0
}
catch {
    Write-Host "[signing-gate][FAIL] $($_.Exception.Message)" -ForegroundColor Red
    exit 1
}
