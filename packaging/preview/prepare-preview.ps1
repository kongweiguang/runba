# @author kongweiguang
<#
Runba 本机离线试用目录构建/更新入口（Windows x64）。
只读 dist/windows-x64 与 dist/developer 的现有产物和校验和，验证通过后把便携包与
离线测试市场解开到独立试用目录（默认 dist/preview），生成双击入口与清单。
更新时只替换清单内的受管载荷，保留 workspace 与用户额外文件；任何校验、路径越界、
重解析点或未知文件冲突都会在修改前失败，不覆盖已有用户配置和文件，不联网、不编译。
#>

[CmdletBinding()]
param(
    [string]$OutDir = '',
    [string]$WindowsDistDir = '',
    [string]$DeveloperDistDir = '',
    [string]$TestKeyFingerprints = ''
)

Set-StrictMode -Version 3.0
$ErrorActionPreference = 'Stop'

try { [Console]::OutputEncoding = New-Object System.Text.UTF8Encoding($false) } catch { }
Add-Type -AssemblyName System.IO.Compression -ErrorAction Stop
Add-Type -AssemblyName System.IO.Compression.FileSystem -ErrorAction Stop

$script:RepoRoot = [System.IO.Path]::GetFullPath((Join-Path $PSScriptRoot '..\..'))
$script:PreviewProfile = 'runba-preview'
$script:Utf8NoBom = New-Object System.Text.UTF8Encoding($false)
$script:RootManagedFiles = @('Runba-Preview.cmd', 'Runba-Preview.ps1', 'README.md')
$script:PortableExpectedEntries = @(
    'runba.exe',
    'runba-script-worker.exe',
    'runba-plugin-host.exe',
    'Runba.portable',
    'README.txt',
    'SHA256SUMS.txt'
)
$script:PortableInnerSumsNames = @(
    'runba.exe',
    'runba-script-worker.exe',
    'runba-plugin-host.exe',
    'Runba.portable',
    'README.txt'
)

# 输出阶段信息，便于主控与本机复核看到当前验证/更新阶段。
function Write-Step([string]$Message) {
    Write-Host "[preview] $Message"
}

# 计算文件 SHA-256 小写十六进制，与两份 SHA256SUMS 及清单口径保持一致。
function Get-Sha256Hex([string]$Path) {
    return (Get-FileHash -LiteralPath $Path -Algorithm SHA256).Hash.ToLowerInvariant()
}

# 对内存字节计算 SHA-256 小写十六进制，用于核对公开测试公钥指纹。
function Get-BytesSha256Hex([byte[]]$Bytes) {
    $sha = [System.Security.Cryptography.SHA256]::Create()
    try {
        return ([BitConverter]::ToString($sha.ComputeHash($Bytes)) -replace '-', '').ToLowerInvariant()
    } finally {
        $sha.Dispose()
    }
}

# 去除路径末尾分隔符（盘符根除外），统一目录重叠和包含判断。
function Get-CleanFullPath([string]$Path) {
    $full = [System.IO.Path]::GetFullPath($Path)
    while (($full.Length -gt 3) -and ($full.EndsWith('\') -or $full.EndsWith('/'))) {
        $full = $full.Substring(0, $full.Length - 1)
    }
    return $full
}

# 判断路径 A 是否等于或位于路径 B 之下（Windows 大小写不敏感）。
function Test-PathUnder([string]$Child, [string]$Parent) {
    $c = Get-CleanFullPath $Child
    $p = Get-CleanFullPath $Parent
    if ($c.Equals($p, [System.StringComparison]::OrdinalIgnoreCase)) { return $true }
    if ($p.EndsWith('\')) { return $c.StartsWith($p, [System.StringComparison]::OrdinalIgnoreCase) }
    return $c.StartsWith($p + '\', [System.StringComparison]::OrdinalIgnoreCase)
}

# 拒绝符号链接、Windows 目录联接等重解析点，避免解包或更新路径被重定向到目录外。
function Assert-NoReparse([string]$Path, [string]$Label) {
    $item = Get-Item -LiteralPath $Path -Force -ErrorAction SilentlyContinue
    if ($null -eq $item) { return }
    if (($item.Attributes -band [System.IO.FileAttributes]::ReparsePoint) -ne 0) {
        throw "$Label 不能是符号链接或重解析点：$Path"
    }
}

# 校验相对路径只含普通路径段，拒绝父目录、盘符、反斜杠、流名和 Windows 保留设备名。
function Assert-SafeRelativePath([string]$RelativePath, [string]$Label = '相对路径') {
    if ([string]::IsNullOrWhiteSpace($RelativePath)) { throw "${Label} 不能为空" }
    if ($RelativePath.Length -gt 512) { throw "${Label} 过长：$RelativePath" }
    if ($RelativePath.StartsWith('/') -or $RelativePath.StartsWith('\') -or $RelativePath.Contains('\')) {
        throw "${Label} 含不允许的根或反斜杠：$RelativePath"
    }
    if ($RelativePath -match '[\x00-\x1f<>:"|?*]') {
        throw "${Label} 含非法字符：$RelativePath"
    }
    foreach ($segment in $RelativePath.Split('/')) {
        if ($segment -eq '' -or $segment -eq '.' -or $segment -eq '..') {
            throw "${Label} 含空段或越界段：$RelativePath"
        }
        if ($segment.EndsWith('.') -or $segment.EndsWith(' ')) {
            throw "${Label} 的路径段不能以点或空格结尾：$RelativePath"
        }
        if ($segment -match '^(?i)(con|prn|aux|nul|com[1-9]|lpt[1-9])(\..*)?$') {
            throw "${Label} 使用 Windows 保留设备名：$RelativePath"
        }
    }
    return $RelativePath
}

# 校验单层文件名（SHA256SUMS 行与源产物名）不允许路径分隔或越界。
function Assert-SafeSingleFileName([string]$Name, [string]$Label) {
    Assert-SafeRelativePath $Name $Label | Out-Null
    if ($Name.Contains('/')) { throw "${Label} 不能包含路径分隔符：$Name" }
    return $Name
}

# 把已验证的相对路径解析到指定根目录下并复核包含关系，防止任何路径越界写入。
function Resolve-SafePathUnderRoot([string]$Root, [string]$RelativePath, [string]$Label) {
    Assert-SafeRelativePath $RelativePath $Label | Out-Null
    $rootFull = Get-CleanFullPath $Root
    $candidate = [System.IO.Path]::GetFullPath((Join-Path $rootFull ($RelativePath -replace '/', '\')))
    if (-not (Test-PathUnder $candidate $rootFull) -or $candidate.Equals($rootFull, [System.StringComparison]::OrdinalIgnoreCase)) {
        throw "${Label} 越出目标根目录：$RelativePath"
    }
    return $candidate
}

# 解析 JSON 文本并返回对象；解析失败直接抛错，由调用方保留上一版目录。
function Read-JsonFile([string]$Path, [string]$Label) {
    Assert-NoReparse $Path $Label
    if (-not (Test-Path -LiteralPath $Path -PathType Leaf)) { throw "缺少${Label}：$Path" }
    try {
        return ([System.IO.File]::ReadAllText($Path, [System.Text.Encoding]::UTF8) | ConvertFrom-Json)
    } catch {
        throw "${Label} 不是合法 JSON（$Path）：$($_.Exception.Message)"
    }
}

# 按 UTF-8 无 BOM 写文本并确保以换行结尾，生成清单可稳定复现。
function Write-Utf8NoBom([string]$Path, [string]$Text) {
    [System.IO.File]::WriteAllText($Path, $Text, $script:Utf8NoBom)
}

# 解析并校验 `<sha256>  <file>` 校验和文件：拒绝空文件、重复项、越界名和摘要不符。
function Get-ChecksumEntries([string]$SumsPath, [string]$Label, [string]$Root) {
    Assert-NoReparse $SumsPath $Label
    if (-not (Test-Path -LiteralPath $SumsPath -PathType Leaf)) { throw "缺少${Label}：$SumsPath" }
    $entries = @()
    $seen = @{}
    foreach ($rawLine in [System.IO.File]::ReadAllLines($SumsPath, [System.Text.Encoding]::UTF8)) {
        $line = $rawLine.TrimEnd("`r")
        if ($line.Trim() -eq '') { continue }
        if ($line -notmatch '^([0-9a-fA-F]{64})  (.+)$') {
            throw "${Label} 行格式非法：$line"
        }
        $expected = $Matches[1].ToLowerInvariant()
        $name = Assert-SafeSingleFileName $Matches[2] "${Label} 文件名"
        $key = $name.ToLowerInvariant()
        if ($seen.ContainsKey($key)) { throw "${Label} 包含重复文件项：$name" }
        $seen[$key] = $true
        $full = Join-Path $Root $name
        Assert-NoReparse $full "${Label} 文件 $name"
        if (-not (Test-Path -LiteralPath $full -PathType Leaf)) { throw "${Label} 指向缺失文件：$name" }
        $item = Get-Item -LiteralPath $full -Force
        $actual = Get-Sha256Hex $full
        if ($actual -ne $expected) { throw "${Label} SHA-256 不匹配：$name（期望 $expected，实际 $actual）" }
        $entries += [pscustomobject]@{ Name = $name; Path = $full; Size = [int64]$item.Length; Sha256 = $actual }
    }
    if ($entries.Count -eq 0) { throw "${Label} 为空：$SumsPath" }
    return $entries
}

# 读取 PE 头校验架构，确保试用载荷是当前 Windows x64 发布三件而不是错架构文件。
function Get-PeMachineHex([string]$Path) {
    $stream = [System.IO.File]::Open($Path, [System.IO.FileMode]::Open, [System.IO.FileAccess]::Read, [System.IO.FileShare]::Read)
    try {
        if ($stream.Length -lt 0x100) { throw "PE 文件过小：$Path" }
        $reader = [System.IO.BinaryReader]::new($stream)
        if ($reader.ReadUInt16() -ne 0x5A4D) { throw "缺少 MZ 头：$Path" }
        $stream.Position = 0x3C
        $peOffset = $reader.ReadInt32()
        if ($peOffset -lt 0x40 -or ($peOffset + 24) -gt $stream.Length) { throw "PE 头偏移非法：$Path" }
        $stream.Position = $peOffset
        if ($reader.ReadUInt32() -ne 0x00004550) { throw "缺少 PE 签名：$Path" }
        $machine = $reader.ReadUInt16()
        return ("0x{0:X4}" -f $machine)
    } finally {
        $stream.Dispose()
    }
}

# 在目标目录链上逐级创建目录，同时拒绝已存在的重解析点或普通文件占位，
# 并记录本次新建目录，供更新失败时按相反顺序清理空目录。
function Ensure-SafeParentDirectories([string]$Root, [string]$RelativePath, [System.Collections.Generic.List[string]]$CreatedDirs) {
    $segments = $RelativePath.Split('/')
    $current = Get-CleanFullPath $Root
    for ($i = 0; $i -lt ($segments.Count - 1); $i++) {
        $next = Join-Path $current $segments[$i]
        $item = Get-Item -LiteralPath $next -Force -ErrorAction SilentlyContinue
        if ($null -eq $item) {
            [void](New-Item -ItemType Directory -Path $next -ErrorAction Stop)
            $CreatedDirs.Add($next)
            $item = Get-Item -LiteralPath $next -Force
        }
        if (($item.Attributes -band [System.IO.FileAttributes]::ReparsePoint) -ne 0) {
            throw "受管路径父目录不能是重解析点：$next"
        }
        if (-not $item.PSIsContainer) {
            throw "受管路径父级被普通文件占用：$next"
        }
        $current = $next
    }
}

# 严格校验 ZIP 条目名并逐个安全解包，不调用 ExtractToDirectory：
# 拒绝绝对路径、反斜杠、父目录、目录条目、重复条目和越界映射，所有写入都落在目标根内。
function Expand-ValidatedZip([string]$ZipPath, [string]$Destination, [string]$Label, [scriptblock]$MapEntry, [int64]$MaxTotalBytes = 536870912) {
    Assert-NoReparse $ZipPath "${Label} ZIP"
    if (-not (Test-Path -LiteralPath $ZipPath -PathType Leaf)) { throw "缺少${Label} ZIP：$ZipPath" }
    $destRoot = Get-CleanFullPath $Destination
    $records = @()
    $seen = @{}
    $total = [int64]0
    $stream = [System.IO.File]::Open($ZipPath, [System.IO.FileMode]::Open, [System.IO.FileAccess]::Read, [System.IO.FileShare]::Read)
    try {
        $archive = [System.IO.Compression.ZipArchive]::new($stream, [System.IO.Compression.ZipArchiveMode]::Read, $false)
        try {
            $zipEntries = @($archive.Entries)
            if ($zipEntries.Count -eq 0) { throw "${Label} ZIP 为空" }
            foreach ($entry in $zipEntries) {
                $name = [string]$entry.FullName
                if ($name.EndsWith('/') -or $name.EndsWith('\')) { throw "${Label} ZIP 不允许目录条目：$name" }
                Assert-SafeRelativePath $name "${Label} ZIP 条目" | Out-Null
                $key = $name.ToLowerInvariant()
                if ($seen.ContainsKey($key)) { throw "${Label} ZIP 含重复条目：$name" }
                $seen[$key] = $true
                $relative = [string](& $MapEntry $name)
                Assert-SafeRelativePath $relative "${Label} 映射路径" | Out-Null
                $target = Resolve-SafePathUnderRoot $destRoot $relative "${Label} 目标路径"
                Ensure-SafeParentDirectories $destRoot $relative ([System.Collections.Generic.List[string]]::new())
                if ([int64]$entry.Length -lt 0) { throw "${Label} ZIP 条目长度非法：$name" }
                $total += [int64]$entry.Length
                if ($total -gt $MaxTotalBytes) { throw "${Label} ZIP 解压总大小超过上限：$name" }
                $inStream = $entry.Open()
                try {
                    $outStream = [System.IO.File]::Open($target, [System.IO.FileMode]::CreateNew, [System.IO.FileAccess]::Write, [System.IO.FileShare]::None)
                    try { $inStream.CopyTo($outStream) } finally { $outStream.Dispose() }
                } finally {
                    $inStream.Dispose()
                }
                $item = Get-Item -LiteralPath $target -Force
                if ([int64]$item.Length -ne [int64]$entry.Length) {
                    throw "${Label} ZIP 条目解包大小不符：$relative"
                }
                $records += [pscustomobject]@{
                    Path = $relative
                    FullPath = $target
                    Size = [int64]$item.Length
                    Sha256 = Get-Sha256Hex $target
                }
            }
        } finally {
            $archive.Dispose()
        }
    } finally {
        $stream.Dispose()
    }
    return $records
}

# 校验公开测试公钥格式、key id 与公开测试指纹清单，确保测试快照不含生产/正式公钥；
# 指纹取自 packaging/test-key-fingerprints.txt，仍无法由此推导任何私钥。
function Test-PublicKeyIsKnownTestKey([string]$PublicKeyPath, [string]$ExpectedKeyIdHex, [string]$FingerprintFile) {
    Assert-NoReparse $PublicKeyPath '测试市场公钥'
    $lines = @([System.IO.File]::ReadAllLines($PublicKeyPath, [System.Text.Encoding]::UTF8) | Where-Object { $_.Trim() -ne '' })
    if ($lines.Count -ne 2) { throw 'public-key.txt 必须是两行测试公钥格式' }
    if (-not $lines[0].StartsWith('untrusted comment: ')) { throw 'public-key.txt 缺少 untrusted comment 行' }
    try {
        $blob = [Convert]::FromBase64String($lines[1].Trim())
    } catch {
        throw 'public-key.txt 的公钥内容不是合法 Base64'
    }
    if ($blob.Length -ne 42 -or $blob[0] -ne 0x45 -or $blob[1] -ne 0x64) {
        throw 'public-key.txt 不是 Ed25519 Minisign 公钥格式'
    }
    $idBytes = New-Object byte[] 8
    [Array]::Copy($blob, 2, $idBytes, 0, 8)
    [Array]::Reverse($idBytes)
    $keyIdHex = ([BitConverter]::ToString($idBytes) -replace '-', '').ToUpperInvariant()
    if ($keyIdHex -ne $ExpectedKeyIdHex.ToUpperInvariant()) {
        throw "测试公钥 key id 与测试市场清单不一致：$keyIdHex / $ExpectedKeyIdHex"
    }
    $pubBytes = New-Object byte[] 32
    [Array]::Copy($blob, 10, $pubBytes, 0, 32)
    $fingerprint = Get-BytesSha256Hex $pubBytes
    Assert-NoReparse $FingerprintFile '公开测试密钥指纹清单'
    if (-not (Test-Path -LiteralPath $FingerprintFile -PathType Leaf)) { throw "缺少公开测试密钥指纹清单：$FingerprintFile" }
    $known = @([System.IO.File]::ReadAllLines($FingerprintFile, [System.Text.Encoding]::UTF8) |
        ForEach-Object { $_.Trim().ToLowerInvariant() } |
        Where-Object { $_ -ne '' -and -not $_.StartsWith('#') })
    if ($known -notcontains $fingerprint) {
        throw "公钥指纹不在公开测试密钥清单中，拒绝把它当作测试密钥：$fingerprint"
    }
    return [pscustomobject]@{ KeyIdHex = $keyIdHex; FingerprintSha256 = $fingerprint }
}

# 扫描生成目录，拒绝私钥文件扩展名与私钥 PEM 标记；只扫描文本/元数据文件以免误读二进制。
function Assert-NoPrivateKeyMaterial([string]$Root, [string]$Label) {
    $badExtensions = @('.pem', '.key', '.p12', '.pfx', '.seed', '.secret')
    $textExtensions = @('.json', '.txt', '.md', '.minisig', '.cmd', '.ps1', '.mjs', '.js', '.toml')
    foreach ($file in @(Get-ChildItem -LiteralPath $Root -Recurse -File -Force)) {
        $ext = $file.Extension.ToLowerInvariant()
        if ($badExtensions -contains $ext) { throw "${Label} 含疑似密钥文件：$($file.FullName)" }
        if (($file.Attributes -band [System.IO.FileAttributes]::ReparsePoint) -ne 0) {
            throw "${Label} 含重解析点：$($file.FullName)"
        }
        if (($textExtensions -contains $ext) -and ($file.Length -le 2097152)) {
            $text = [System.IO.File]::ReadAllText($file.FullName, [System.Text.Encoding]::UTF8)
            if ($text -match '-----BEGIN [A-Z0-9 ]*PRIVATE KEY-----') {
                throw "${Label} 的 $($file.FullName) 含私钥材料标记"
            }
        }
    }
}

# 读取并校验 preview-manifest.json 的通用结构：只允许根入口/说明或 app/、market/ 受管路径，
# 绝不接受 workspace/ 或任意其他路径，防止旧清单诱导更新删除用户文件。
function Read-PreviewManifestFile([string]$Path) {
    $manifest = Read-JsonFile $Path 'preview-manifest.json'
    try {
        $schema = [int]$manifest.schemaVersion
        $kind = [string]$manifest.kind
        $files = @($manifest.files)
    } catch {
        throw "preview-manifest.json 缺少必要字段：$($_.Exception.Message)"
    }
    if ($schema -ne 1 -or $kind -ne 'runba-preview') {
        throw 'preview-manifest.json 不是受支持的 Runba 试用清单'
    }
    if ($files.Count -eq 0) { throw 'preview-manifest.json 缺少 files 列表' }
    $seen = @{}
    foreach ($entry in $files) {
        $rel = [string]$entry.path
        Assert-SafeRelativePath $rel '清单受管路径' | Out-Null
        if ($rel -eq 'preview-manifest.json') { throw '清单不能把自身列为受管文件' }
        $allowed = ($script:RootManagedFiles -contains $rel) -or $rel.StartsWith('app/') -or $rel.StartsWith('market/')
        if (-not $allowed) { throw "清单包含越界或不允许的受管路径：$rel" }
        $key = $rel.ToLowerInvariant()
        if ($seen.ContainsKey($key)) { throw "清单包含重复受管路径：$rel" }
        $seen[$key] = $true
        $hash = [string]$entry.sha256
        if ($hash -notmatch '^[0-9a-fA-F]{64}$') { throw "清单文件摘要非法：$rel" }
        if ([int64]$entry.size -lt 0) { throw "清单文件大小非法：$rel" }
    }
    return $manifest
}

# 事务式发布或更新试用目录：先验证冲突与重解析点，再把旧受管文件移入备份、
# 复制变更载荷、写入临时文件后改名，最后替换清单；任意失败按相反顺序回滚，
# workspace 与不在新旧清单内的用户文件始终不触碰。
function Publish-PreviewDirectory([string]$StagingDir, [string]$StagingManifest, [string]$OutDir, [string]$TempRoot) {
    $outFull = Get-CleanFullPath $OutDir
    $manifestPath = Join-Path $outFull 'preview-manifest.json'
    $newManifest = Read-PreviewManifestFile $StagingManifest
    $oldEntries = @{}
    $newEntries = @{}
    $hadOldManifest = $false
    $outExists = Test-Path -LiteralPath $outFull
    if ($outExists) {
        $outItem = Get-Item -LiteralPath $outFull -Force
        if (($outItem.Attributes -band [System.IO.FileAttributes]::ReparsePoint) -ne 0) {
            throw "输出目录不能是符号链接或重解析点：$outFull"
        }
        if (-not $outItem.PSIsContainer) { throw "输出路径不是目录：$outFull" }
        $manifestItem = Get-Item -LiteralPath $manifestPath -Force -ErrorAction SilentlyContinue
        if ($null -ne $manifestItem) {
            if (($manifestItem.Attributes -band [System.IO.FileAttributes]::ReparsePoint) -ne 0 -or $manifestItem.PSIsContainer) {
                throw "已有 preview-manifest.json 不是普通文件：$manifestPath"
            }
            $oldManifest = Read-PreviewManifestFile $manifestPath
            $hadOldManifest = $true
            foreach ($entry in @($oldManifest.files)) {
                $oldEntries[([string]$entry.path).ToLowerInvariant()] = $entry
            }
        } else {
            $existing = @(Get-ChildItem -LiteralPath $outFull -Force)
            if ($existing.Count -gt 0) {
                throw "输出目录已有内容但没有 preview-manifest.json，拒绝覆盖已有用户文件：$outFull"
            }
        }
    }
    foreach ($entry in @($newManifest.files)) {
        $newEntries[([string]$entry.path).ToLowerInvariant()] = $entry
    }
    $planCopy = [System.Collections.Generic.List[object]]::new()
    $planRemove = [System.Collections.Generic.List[object]]::new()
    foreach ($key in @($newEntries.Keys | Sort-Object)) {
        $entry = $newEntries[$key]
        $rel = [string]$entry.path
        $target = Resolve-SafePathUnderRoot $outFull $rel '受管文件目标'
        $segments = $rel.Split('/')
        $current = $outFull
        for ($i = 0; $i -lt ($segments.Count - 1); $i++) {
            $current = Join-Path $current $segments[$i]
            $item = Get-Item -LiteralPath $current -Force -ErrorAction SilentlyContinue
            if ($null -eq $item) { break }
            if (($item.Attributes -band [System.IO.FileAttributes]::ReparsePoint) -ne 0) {
                throw "受管路径父目录不能是重解析点：$current"
            }
            if (-not $item.PSIsContainer) { throw "受管路径父级被普通文件占用：$current" }
        }
        $targetItem = Get-Item -LiteralPath $target -Force -ErrorAction SilentlyContinue
        if ($null -ne $targetItem) {
            if (($targetItem.Attributes -band [System.IO.FileAttributes]::ReparsePoint) -ne 0) {
                throw "受管文件不能是重解析点：$rel"
            }
            if ($targetItem.PSIsContainer) {
                throw "受管路径上存在目录，拒绝覆盖：$rel"
            }
            if (-not $oldEntries.ContainsKey($key)) {
                throw "受管路径上存在不属于旧清单的已有文件，拒绝覆盖：$rel"
            }
            $same = ([int64]$targetItem.Length -eq [int64]$entry.size) -and ((Get-Sha256Hex $target) -eq ([string]$entry.sha256).ToLowerInvariant())
            if (-not $same) {
                $planCopy.Add([pscustomobject]@{ Path = $rel; Target = $target; Entry = $entry })
            }
        } else {
            $planCopy.Add([pscustomobject]@{ Path = $rel; Target = $target; Entry = $entry })
        }
    }
    foreach ($key in @($oldEntries.Keys | Sort-Object)) {
        if ($newEntries.ContainsKey($key)) { continue }
        $rel = [string]$oldEntries[$key].path
        $target = Resolve-SafePathUnderRoot $outFull $rel '旧受管文件目标'
        $targetItem = Get-Item -LiteralPath $target -Force -ErrorAction SilentlyContinue
        if ($null -eq $targetItem) { continue }
        if (($targetItem.Attributes -band [System.IO.FileAttributes]::ReparsePoint) -ne 0) {
            throw "旧受管文件不能是重解析点：$rel"
        }
        if ($targetItem.PSIsContainer) { throw "旧受管路径上是目录，拒绝变更：$rel" }
        $planRemove.Add([pscustomobject]@{ Path = $rel; Target = $target })
    }
    $newManifestText = [System.IO.File]::ReadAllText($StagingManifest, [System.Text.Encoding]::UTF8)
    if ($hadOldManifest -and $planCopy.Count -eq 0 -and $planRemove.Count -eq 0) {
        $existingText = [System.IO.File]::ReadAllText($manifestPath, [System.Text.Encoding]::UTF8)
        if ($existingText -ceq $newManifestText) {
            return [pscustomobject]@{ Updated = $false; Copied = 0; Removed = 0; OutDir = $outFull }
        }
    }
    $backupRoot = Join-Path $TempRoot ('backup-' + [Guid]::NewGuid().ToString('N'))
    [void](New-Item -ItemType Directory -Path $backupRoot -Force)
    $oldManifestBackup = Join-Path $backupRoot 'preview-manifest.json.old'
    if ($hadOldManifest) { [System.IO.File]::Copy($manifestPath, $oldManifestBackup, $false) }
    $createdOutDir = $false
    if (-not $outExists) {
        [void](New-Item -ItemType Directory -Path $outFull -Force)
        $createdOutDir = $true
    }
    $moved = [System.Collections.Generic.List[object]]::new()
    $createdFiles = [System.Collections.Generic.List[object]]::new()
    $createdDirs = [System.Collections.Generic.List[string]]::new()
    $tempFiles = [System.Collections.Generic.List[string]]::new()
    $committed = $false
    $rollbackOk = $false
    try {
        $moveCandidates = [System.Collections.Generic.List[object]]::new()
        foreach ($p in $planCopy) {
            if ([System.IO.File]::Exists($p.Target)) {
                $moveCandidates.Add([pscustomobject]@{ Path = $p.Path; Target = $p.Target })
            }
        }
        foreach ($p in $planRemove) {
            if ([System.IO.File]::Exists($p.Target)) {
                $moveCandidates.Add([pscustomobject]@{ Path = $p.Path; Target = $p.Target })
            }
        }
        foreach ($candidate in @($moveCandidates | Sort-Object Path)) {
            $backupPath = Resolve-SafePathUnderRoot $backupRoot $candidate.Path '备份目标'
            Ensure-SafeParentDirectories $backupRoot $candidate.Path ([System.Collections.Generic.List[string]]::new())
            [System.IO.File]::Move($candidate.Target, $backupPath)
            $moved.Add([pscustomobject]@{ Path = $candidate.Path; Target = $candidate.Target; Backup = $backupPath })
        }
        foreach ($p in @($planCopy | Sort-Object Path)) {
            Ensure-SafeParentDirectories $outFull $p.Path $createdDirs
            $source = Resolve-SafePathUnderRoot $StagingDir $p.Path '暂存源文件'
            $tmpTarget = Join-Path (Split-Path -Parent $p.Target) ('.runba-preview-tmp-' + [Guid]::NewGuid().ToString('N'))
            $tempFiles.Add($tmpTarget)
            [System.IO.File]::Copy($source, $tmpTarget, $false)
            if ((Get-Sha256Hex $tmpTarget) -ne ([string]$p.Entry.sha256).ToLowerInvariant()) {
                throw "复制到临时文件后校验和不符：$($p.Path)"
            }
            [System.IO.File]::Move($tmpTarget, $p.Target)
            $createdFiles.Add([pscustomobject]@{ Path = $p.Path; Target = $p.Target })
        }
        $tmpManifest = Join-Path $outFull ('.preview-manifest-' + [Guid]::NewGuid().ToString('N') + '.tmp')
        $tempFiles.Add($tmpManifest)
        [System.IO.File]::Copy($StagingManifest, $tmpManifest, $false)
        if ([System.IO.File]::Exists($manifestPath)) {
            [System.IO.File]::Delete($manifestPath)
        }
        [System.IO.File]::Move($tmpManifest, $manifestPath)
        $committed = $true
    } catch {
        $failureMessage = $_.Exception.Message
        $rollbackErrors = [System.Collections.Generic.List[string]]::new()
        foreach ($tmp in $tempFiles) {
            try {
                if ([System.IO.File]::Exists($tmp)) { [System.IO.File]::Delete($tmp) }
            } catch { $rollbackErrors.Add("清理临时文件失败：$tmp") }
        }
        for ($i = $createdFiles.Count - 1; $i -ge 0; $i--) {
            $item = $createdFiles[$i]
            try {
                if ([System.IO.File]::Exists($item.Target)) { [System.IO.File]::Delete($item.Target) }
            } catch { $rollbackErrors.Add("移除新文件失败：$($item.Path)") }
        }
        for ($i = $moved.Count - 1; $i -ge 0; $i--) {
            $item = $moved[$i]
            try {
                $parent = Split-Path -Parent $item.Target
                if (-not (Test-Path -LiteralPath $parent -PathType Container)) {
                    [void](New-Item -ItemType Directory -Path $parent -Force)
                }
                if ([System.IO.File]::Exists($item.Target)) { [System.IO.File]::Delete($item.Target) }
                [System.IO.File]::Move($item.Backup, $item.Target)
            } catch { $rollbackErrors.Add("恢复旧文件失败：$($item.Path)") }
        }
        try {
            if ($hadOldManifest) {
                [System.IO.File]::Copy($oldManifestBackup, $manifestPath, $true)
            } elseif ([System.IO.File]::Exists($manifestPath)) {
                [System.IO.File]::Delete($manifestPath)
            }
        } catch { $rollbackErrors.Add('恢复旧清单失败') }
        for ($i = $createdDirs.Count - 1; $i -ge 0; $i--) {
            try {
                if ([System.IO.Directory]::Exists($createdDirs[$i])) {
                    [System.IO.Directory]::Delete($createdDirs[$i], $false)
                }
            } catch { }
        }
        if ($createdOutDir) {
            try {
                if ([System.IO.Directory]::Exists($outFull)) {
                    $left = @(Get-ChildItem -LiteralPath $outFull -Force)
                    if ($left.Count -eq 0) { [System.IO.Directory]::Delete($outFull, $false) }
                }
            } catch { }
        }
        if ($rollbackErrors.Count -eq 0) {
            $rollbackOk = $true
            throw "更新独立试用目录失败，已回滚，未覆盖已有配置与文件：$failureMessage。请先退出 Runba-Preview.cmd 启动的试用实例后重试"
        }
        throw "更新独立试用目录失败且回滚不完整（$($rollbackErrors -join '；')）：$failureMessage；原文件备份保留在 $backupRoot"
    } finally {
        if (($committed -or $rollbackOk) -and (Test-Path -LiteralPath $backupRoot)) {
            Remove-Item -LiteralPath $backupRoot -Recurse -Force -ErrorAction SilentlyContinue
        }
    }
    return [pscustomobject]@{
        Updated = $true
        Copied = $planCopy.Count
        Removed = $planRemove.Count
        OutDir = $outFull
    }
}

# 主流程：解析路径与输入目录边界，验证两份 SHA256SUMS/清单/测试市场安全边界，
# 在临时目录解包并生成受管清单，最后事务式发布到输出目录。
function Invoke-PreparePreview([string]$OutDir, [string]$WindowsDistDir, [string]$DeveloperDistDir, [string]$TestKeyFingerprints) {
    $outPath = if ($OutDir -eq '') { Join-Path $script:RepoRoot 'dist\preview' } else { $OutDir }
    $winPath = if ($WindowsDistDir -eq '') { Join-Path $script:RepoRoot 'dist\windows-x64' } else { $WindowsDistDir }
    $devPath = if ($DeveloperDistDir -eq '') { Join-Path $script:RepoRoot 'dist\developer' } else { $DeveloperDistDir }
    $fpPath = if ($TestKeyFingerprints -eq '') { Join-Path $script:RepoRoot 'packaging\test-key-fingerprints.txt' } else { $TestKeyFingerprints }
    $outFull = Get-CleanFullPath $outPath
    $winFull = Get-CleanFullPath $winPath
    $devFull = Get-CleanFullPath $devPath
    if ($outFull.Length -le 3) { throw '输出目录不能是驱动器根目录' }
    if (-not (Test-Path -LiteralPath $winFull -PathType Container)) { throw "Windows 发行目录不存在：$winFull" }
    if (-not (Test-Path -LiteralPath $devFull -PathType Container)) { throw "开发者产物目录不存在：$devFull" }
    if (Test-PathUnder $winFull $outFull) { throw "输出目录不能包含 Windows 发行输入：$outFull" }
    if (Test-PathUnder $outFull $winFull) { throw "输出目录不能位于 Windows 发行输入内：$outFull" }
    if (Test-PathUnder $devFull $outFull) { throw "输出目录不能包含开发者产物输入：$outFull" }
    if (Test-PathUnder $outFull $devFull) { throw "输出目录不能位于开发者产物输入内：$outFull" }
    if (Test-PathUnder $outFull $PSScriptRoot) { throw "输出目录不能覆盖 preview 打包模板：$outFull" }
    if (Test-PathUnder $script:RepoRoot $outFull) { throw "输出目录不能包含整个仓库：$outFull" }

    Write-Step "校验 Windows x64 发行校验和：$winFull"
    $winSumsPath = Join-Path $winFull 'SHA256SUMS.txt'
    $winSums = @(Get-ChecksumEntries $winSumsPath 'Windows SHA256SUMS.txt' $winFull)
    $winSumsMap = @{}
    foreach ($entry in $winSums) { $winSumsMap[$entry.Name.ToLowerInvariant()] = $entry }
    $winManifests = @(Get-ChildItem -LiteralPath $winFull -File -Filter '*-manifest.json' -ErrorAction SilentlyContinue)
    if ($winManifests.Count -ne 1) { throw "Windows 发行目录应恰有一个 *-manifest.json：$winFull" }
    $winManifestPath = $winManifests[0].FullName
    $winManifest = Read-JsonFile $winManifestPath 'Windows 发行清单'
    if ([string]$winManifest.product -ne 'Runba' -or [string]$winManifest.arch -ne 'x64') {
        throw 'Windows 发行清单不是 Runba x64 产物'
    }
    $version = [string]$winManifest.version
    if ($version -notmatch '^\d+\.\d+\.\d+$') { throw "Windows 发行清单版本非法：$version" }
    $portableName = Assert-SafeSingleFileName ([string]$winManifest.artifacts.portableZip.name) '便携 ZIP 文件名'
    if (-not $winSumsMap.ContainsKey($portableName.ToLowerInvariant())) {
        throw "SHA256SUMS.txt 未列入便携 ZIP：$portableName"
    }
    $portablePath = Join-Path $winFull $portableName
    Assert-NoReparse $portablePath '便携 ZIP'
    if (-not (Test-Path -LiteralPath $portablePath -PathType Leaf)) { throw "缺少便携 ZIP：$portablePath" }
    $portableItem = Get-Item -LiteralPath $portablePath -Force
    $portableSha = Get-Sha256Hex $portablePath
    if ($portableSha -ne ([string]$winManifest.artifacts.portableZip.sha256).ToLowerInvariant()) {
        throw '便携 ZIP SHA-256 与 Windows 发行清单不一致'
    }
    if ($portableSha -ne $winSumsMap[$portableName.ToLowerInvariant()].Sha256) {
        throw '便携 ZIP SHA-256 与 SHA256SUMS.txt 不一致'
    }
    if ([int64]$portableItem.Length -ne [int64]$winManifest.artifacts.portableZip.size) {
        throw '便携 ZIP 大小与 Windows 发行清单不一致'
    }
    $manifestEntries = @($winManifest.artifacts.portableZip.entries | ForEach-Object { [string]$_ } | Sort-Object)
    $expectedPortableSorted = @($script:PortableExpectedEntries | Sort-Object)
    if (($manifestEntries -join "`n") -ne ($expectedPortableSorted -join "`n")) {
        throw '便携 ZIP 条目清单与固定白名单不一致'
    }

    Write-Step "校验开发者产物校验和：$devFull"
    $devSumsPath = Join-Path $devFull 'SHA256SUMS'
    $devSums = @(Get-ChecksumEntries $devSumsPath '开发者 SHA256SUMS' $devFull)
    $devSumsMap = @{}
    foreach ($entry in $devSums) { $devSumsMap[$entry.Name.ToLowerInvariant()] = $entry }
    $devManifestPath = Join-Path $devFull 'MANIFEST.json'
    if (-not $devSumsMap.ContainsKey('manifest.json')) { throw '开发者 SHA256SUMS 未列入 MANIFEST.json' }
    $devManifest = Read-JsonFile $devManifestPath '开发者 MANIFEST.json'
    $verificationPath = Join-Path $devFull 'verification.json'
    if (-not $devSumsMap.ContainsKey('verification.json')) { throw '开发者 SHA256SUMS 未列入 verification.json' }
    $verification = Read-JsonFile $verificationPath '开发者 verification.json'
    if ([bool]$verification.market.testOnly -ne $true -or [bool]$verification.market.official -ne $false) {
        throw '开发者验证报告未标记为仅测试、非正式市场'
    }
    if ([bool]$verification.market.signatureVerified -ne $true -or [bool]$verification.market.globalSignatureVerified -ne $true) {
        throw '开发者验证报告未记录测试市场签名验证通过'
    }
    if ([bool]$devManifest.offlineTestMarket.testOnly -ne $true -or [bool]$devManifest.offlineTestMarket.official -ne $false) {
        throw '开发者清单未标记测试市场为仅测试、非正式'
    }
    $expectedKeyId = ([string]$devManifest.offlineTestMarket.keyIdHex).ToUpperInvariant()
    if ($expectedKeyId -ne ([string]$verification.market.keyIdHex).ToUpperInvariant()) {
        throw '开发者清单与验证报告的测试密钥标识不一致'
    }
    $marketName = Assert-SafeSingleFileName ([string]$devManifest.offlineTestMarket.archive.file) '测试市场 ZIP 文件名'
    if (-not $devSumsMap.ContainsKey($marketName.ToLowerInvariant())) {
        throw "开发者 SHA256SUMS 未列入测试市场 ZIP：$marketName"
    }
    $marketZipPath = Join-Path $devFull $marketName
    Assert-NoReparse $marketZipPath '测试市场 ZIP'
    if (-not (Test-Path -LiteralPath $marketZipPath -PathType Leaf)) { throw "缺少测试市场 ZIP：$marketZipPath" }
    $marketZipItem = Get-Item -LiteralPath $marketZipPath -Force
    $marketZipSha = Get-Sha256Hex $marketZipPath
    if ($marketZipSha -ne ([string]$devManifest.offlineTestMarket.archive.sha256).ToLowerInvariant()) {
        throw '测试市场 ZIP SHA-256 与开发者清单不一致'
    }
    if ($marketZipSha -ne $devSumsMap[$marketName.ToLowerInvariant()].Sha256) {
        throw '测试市场 ZIP SHA-256 与开发者 SHA256SUMS 不一致'
    }
    if ([int64]$marketZipItem.Length -ne [int64]$devManifest.offlineTestMarket.archive.size) {
        throw '测试市场 ZIP 大小与开发者清单不一致'
    }
    if ([string]$verification.market.archive.file -ne $marketName -or
        ([string]$verification.market.archive.sha256).ToLowerInvariant() -ne $marketZipSha -or
        [int64]$verification.market.archive.size -ne [int64]$marketZipItem.Length) {
        throw '验证报告中的测试市场归档信息与当前产物不一致'
    }

    $stagingRoot = Join-Path ([System.IO.Path]::GetTempPath()) ('runba-preview-build-' + [Guid]::NewGuid().ToString('N'))
    $appStage = Join-Path $stagingRoot 'app'
    $marketStage = Join-Path $stagingRoot 'market'
    [void](New-Item -ItemType Directory -Path $appStage -Force)
    [void](New-Item -ItemType Directory -Path $marketStage -Force)
    try {
        Write-Step "解包便携 ZIP 并校验内部校验和：$portableName"
        $portableRecords = @(Expand-ValidatedZip $portablePath $appStage '便携 ZIP' { param($name) return $name })
        $portableNames = @($portableRecords | ForEach-Object { $_.Path } | Sort-Object)
        if (($portableNames -join "`n") -ne ($expectedPortableSorted -join "`n")) {
            throw '便携 ZIP 实际条目与白名单不一致'
        }
        $innerSumsPath = Join-Path $appStage 'SHA256SUMS.txt'
        $innerSums = @(Get-ChecksumEntries $innerSumsPath '便携包内部 SHA256SUMS.txt' $appStage)
        $innerNames = @($innerSums | ForEach-Object { $_.Name } | Sort-Object)
        $expectedInnerSorted = @($script:PortableInnerSumsNames | Sort-Object)
        if (($innerNames -join "`n") -ne ($expectedInnerSorted -join "`n")) {
            throw '便携包内部 SHA256SUMS.txt 条目与预期不一致'
        }
        $innerMap = @{}
        foreach ($entry in $innerSums) { $innerMap[$entry.Name.ToLowerInvariant()] = $entry }
        $markerItem = Get-Item -LiteralPath (Join-Path $appStage 'Runba.portable') -Force
        if ($markerItem.PSIsContainer -or [int64]$markerItem.Length -ne 0) {
            throw '便携包 Runba.portable 必须是无内容的普通空文件'
        }
        foreach ($binary in @($winManifest.binaries)) {
            $name = [string]$binary.name
            if (-not $innerMap.ContainsKey($name.ToLowerInvariant())) { throw "便携包内部校验和缺少二进制：$name" }
            if ([string]$innerMap[$name.ToLowerInvariant()].Sha256 -ne ([string]$binary.sha256).ToLowerInvariant()) {
                throw "便携包二进制摘要与发行清单不一致：$name"
            }
            if ([int64]$innerMap[$name.ToLowerInvariant()].Size -ne [int64]$binary.size) {
                throw "便携包二进制大小与发行清单不一致：$name"
            }
            $binaryPath = Join-Path $appStage $name
            if ((Get-PeMachineHex $binaryPath) -ne '0x8664') { throw "便携包二进制不是 Windows x64：$name" }
        }

        Write-Step "解包离线测试市场并核对清单摘要：$marketName"
        $marketRootName = ([string]$devManifest.offlineTestMarket.rootDirectory).TrimEnd('/')
        Assert-SafeRelativePath $marketRootName '测试市场根目录名' | Out-Null
        $rootPrefix = $marketRootName + '/'
        $marketRecords = @(Expand-ValidatedZip $marketZipPath $marketStage '测试市场 ZIP' {
            param($name)
            if (-not $name.StartsWith($rootPrefix, [System.StringComparison]::Ordinal)) {
                throw "测试市场 ZIP 条目不在根目录 $marketRootName 下：$name"
            }
            return $name.Substring($rootPrefix.Length)
        })
        $expectedMarket = @{}
        foreach ($content in @($devManifest.offlineTestMarket.contents)) {
            $contentPath = [string]$content.path
            if (-not $contentPath.StartsWith($rootPrefix, [System.StringComparison]::Ordinal)) {
                throw "开发者清单测试市场路径不在根目录下：$contentPath"
            }
            $rel = $contentPath.Substring($rootPrefix.Length)
            Assert-SafeRelativePath $rel '测试市场清单路径' | Out-Null
            if ($expectedMarket.ContainsKey($rel.ToLowerInvariant())) { throw "开发者清单测试市场路径重复：$rel" }
            $expectedMarket[$rel.ToLowerInvariant()] = $content
        }
        if ($marketRecords.Count -ne $expectedMarket.Count) {
            throw "测试市场 ZIP 条目数与开发者清单不一致：$($marketRecords.Count) / $($expectedMarket.Count)"
        }
        foreach ($record in $marketRecords) {
            $key = $record.Path.ToLowerInvariant()
            if (-not $expectedMarket.ContainsKey($key)) { throw "测试市场 ZIP 含开发者清单未列条目：$($record.Path)" }
            $content = $expectedMarket[$key]
            if ([int64]$content.size -ne $record.Size -or ([string]$content.sha256).ToLowerInvariant() -ne $record.Sha256) {
                throw "测试市场文件摘要与开发者清单不一致：$($record.Path)"
            }
        }
        $marketInfoPath = Join-Path $marketStage 'test-market.json'
        $marketInfo = Read-JsonFile $marketInfoPath '测试市场 test-market.json'
        if ([bool]$marketInfo.testOnly -ne $true -or [bool]$marketInfo.official -ne $false) {
            throw 'test-market.json 不是仅测试、非正式市场快照'
        }
        if (([string]$marketInfo.keyIdHex).ToUpperInvariant() -ne $expectedKeyId) {
            throw 'test-market.json 的密钥标识与开发者清单不一致'
        }
        $catalogPath = Join-Path $marketStage 'catalog.json'
        $signaturePath = Join-Path $marketStage 'catalog.json.minisig'
        $publicKeyPath = Join-Path $marketStage 'public-key.txt'
        $catalogSha = Get-Sha256Hex $catalogPath
        $signatureSha = Get-Sha256Hex $signaturePath
        if ($catalogSha -ne ([string]$verification.market.catalogSha256).ToLowerInvariant() -or
            ([string]$marketInfo.catalogSha256).ToLowerInvariant() -ne $catalogSha) {
            throw '测试市场 catalog.json 摘要与验证报告或 test-market.json 不一致'
        }
        if ($signatureSha -ne ([string]$verification.market.signatureSha256).ToLowerInvariant() -or
            ([string]$marketInfo.signatureSha256).ToLowerInvariant() -ne $signatureSha) {
            throw '测试市场 catalog.json.minisig 摘要与验证报告或 test-market.json 不一致'
        }
        $keyInfo = Test-PublicKeyIsKnownTestKey $publicKeyPath $expectedKeyId $fpPath
        $marketArtifacts = @($marketInfo.artifacts)
        if ($marketArtifacts.Count -ne 6) { throw "测试市场应包含六款插件，实际 $($marketArtifacts.Count)" }
        foreach ($artifact in $marketArtifacts) {
            $rel = Assert-SafeRelativePath ([string]$artifact.artifact) '测试市场插件包路径'
            if (-not $rel.StartsWith('artifacts/')) { throw "测试市场插件包必须位于 artifacts/：$rel" }
            $artifactPath = Resolve-SafePathUnderRoot $marketStage $rel '测试市场插件包'
            if (-not (Test-Path -LiteralPath $artifactPath -PathType Leaf)) { throw "缺少测试市场插件包：$rel" }
            $item = Get-Item -LiteralPath $artifactPath -Force
            if ([int64]$item.Length -ne [int64]$artifact.size -or (Get-Sha256Hex $artifactPath) -ne ([string]$artifact.sha256).ToLowerInvariant()) {
                throw "测试市场插件包摘要不符：$rel"
            }
        }

        Write-Step '组装试用目录与受管清单'
        foreach ($rootFile in $script:RootManagedFiles) {
            $source = Join-Path $PSScriptRoot $rootFile
            Assert-NoReparse $source "模板文件 $rootFile"
            if (-not (Test-Path -LiteralPath $source -PathType Leaf)) { throw "缺少 preview 模板文件：$source" }
            [System.IO.File]::Copy($source, (Join-Path $stagingRoot $rootFile), $false)
        }
        $stagedRootFiles = @(Get-ChildItem -LiteralPath $stagingRoot -File -Force | ForEach-Object { $_.Name } | Sort-Object)
        $expectedRootSorted = @($script:RootManagedFiles | Sort-Object)
        if (($stagedRootFiles -join "`n") -ne ($expectedRootSorted -join "`n")) {
            throw '暂存根目录出现未预期的额外文件'
        }
        $stagedAppFiles = @(Get-ChildItem -LiteralPath $appStage -Recurse -File -Force | ForEach-Object { $_.FullName.Substring($appStage.Length + 1).Replace('\', '/') } | Sort-Object)
        if (($stagedAppFiles -join "`n") -ne ($expectedPortableSorted -join "`n")) {
            throw '程序目录出现未预期文件或预装包'
        }
        $stagedMarketFiles = @(Get-ChildItem -LiteralPath $marketStage -Recurse -File -Force | ForEach-Object { 'market/' + $_.FullName.Substring($marketStage.Length + 1).Replace('\', '/') } | Sort-Object)
        if ($stagedMarketFiles.Count -ne $expectedMarket.Count) { throw '测试市场目录文件数与清单不一致' }
        $managedFiles = [System.Collections.Generic.List[object]]::new()
        $allFiles = @(Get-ChildItem -LiteralPath $stagingRoot -Recurse -File -Force | Sort-Object FullName)
        $rows = @()
        foreach ($file in $allFiles) {
            if (($file.Attributes -band [System.IO.FileAttributes]::ReparsePoint) -ne 0) {
                throw "暂存目录含重解析点：$($file.FullName)"
            }
            $rel = $file.FullName.Substring($stagingRoot.Length + 1).Replace('\', '/')
            Assert-SafeRelativePath $rel '受管文件路径' | Out-Null
            $rows += [pscustomobject]@{ Path = $rel; Size = [int64]$file.Length; Sha256 = Get-Sha256Hex $file.FullName }
        }
        foreach ($row in @($rows | Sort-Object Path)) {
            $managedFiles.Add([ordered]@{ path = $row.Path; size = $row.Size; sha256 = $row.Sha256 })
        }
        $manifestObject = [ordered]@{
            schemaVersion = 1
            kind = 'runba-preview'
            product = 'Runba'
            version = $version
            platform = 'windows-x64'
            profile = $script:PreviewProfile
            isolatedRootRelative = 'workspace'
            testMarketRelative = 'market'
            testOnly = $true
            official = $false
            formalTrust = $false
            testKeyIdHex = $keyInfo.KeyIdHex
            testKeyFingerprintSha256 = $keyInfo.FingerprintSha256
            entry = 'Runba-Preview.cmd'
            files = $managedFiles.ToArray()
            sourceArtifacts = [ordered]@{
                windowsPortableZip = [ordered]@{ name = $portableName; size = [int64]$portableItem.Length; sha256 = $portableSha }
                windowsManifest = [ordered]@{ name = $winManifestPath.Substring($winFull.Length + 1); sha256 = Get-Sha256Hex $winManifestPath }
                windowsSums = [ordered]@{ name = 'SHA256SUMS.txt'; sha256 = Get-Sha256Hex $winSumsPath }
                offlineTestMarketZip = [ordered]@{ name = $marketName; size = [int64]$marketZipItem.Length; sha256 = $marketZipSha }
                developerManifest = [ordered]@{ name = 'MANIFEST.json'; sha256 = Get-Sha256Hex $devManifestPath }
                developerVerification = [ordered]@{ name = 'verification.json'; sha256 = Get-Sha256Hex $verificationPath }
                developerSums = [ordered]@{ name = 'SHA256SUMS'; sha256 = Get-Sha256Hex $devSumsPath }
            }
        }
        $stagingManifest = Join-Path $stagingRoot 'preview-manifest.json'
        $manifestText = ($manifestObject | ConvertTo-Json -Depth 12) + [Environment]::NewLine
        Write-Utf8NoBom $stagingManifest $manifestText
        Assert-NoPrivateKeyMaterial $stagingRoot '生成的试用目录'
        $publish = Publish-PreviewDirectory $stagingRoot $stagingManifest $outFull $stagingRoot
        $finalManifestPath = Join-Path $outFull 'preview-manifest.json'
        $finalManifest = Read-PreviewManifestFile $finalManifestPath
        $managedCount = @($finalManifest.files).Count
        Write-Step "已完成：$outFull"
        Write-Step "Runba $version；受管文件 $managedCount 个；profile=$($script:PreviewProfile)；测试密钥 $($keyInfo.KeyIdHex)；更新=$($publish.Updated)；复制=$($publish.Copied)；清理旧受管文件=$($publish.Removed)"
    } finally {
        if (Test-Path -LiteralPath $stagingRoot) {
            Remove-Item -LiteralPath $stagingRoot -Recurse -Force -ErrorAction SilentlyContinue
        }
    }
}

try {
    Invoke-PreparePreview $OutDir $WindowsDistDir $DeveloperDistDir $TestKeyFingerprints
} catch {
    [Console]::Error.WriteLine("[preview] 失败：$($_.Exception.Message)")
    exit 1
}
