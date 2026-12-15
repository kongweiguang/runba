# @author kongweiguang
# Runba Windows 发行打包 v1。
# 契约：只接收已编译的 Release runba.exe / runba-script-worker.exe / runba-plugin-host.exe，
# 校验三件 PE 架构与 runba --version；local-test 生成安装包、便携 ZIP、SHA256SUMS 与清单，
# formal-release 仅生成安装版 setup.exe、SHA256SUMS 与清单（P26gh3 正式发行仅安装版）。
# 不调用 Cargo，不签名，不读写用户系统数据；输出先写入临时目录，成功后整体替换 OutDir。

[CmdletBinding()]
param(
    [Parameter(Mandatory = $true)][string]$BinDir,
    [Parameter(Mandatory = $true)][string]$OutDir,
    [Parameter(Mandatory = $true)][string]$Version,
    [Parameter(Mandatory = $true)][ValidateSet('x64', 'arm64')][string]$Arch,
    [ValidateSet('local-test', 'formal-release')][string]$ReleaseMode = 'local-test',
    [string]$IsccPath = ''
)

$ErrorActionPreference = 'Stop'
Set-StrictMode -Version 3.0

# 写阶段信息到 stdout，构建失败时由外层 catch 统一输出原因与清理状态。
function Write-Step([string]$Message) {
    Write-Host "[package] $Message"
}

# 计算文件小写 SHA-256，清单、校验文件和验证脚本共用同一格式。
function Get-Sha256Hex([string]$Path) {
    return (Get-FileHash -LiteralPath $Path -Algorithm SHA256).Hash.ToLowerInvariant()
}

# 去除路径末尾分隔符（盘符根除外），避免 OutDir/BinDir 重叠判断受尾斜杠影响。
function Get-CleanFullPath([string]$Path) {
    $full = [System.IO.Path]::GetFullPath($Path)
    while (($full.Length -gt 3) -and ($full.EndsWith('\') -or $full.EndsWith('/'))) {
        $full = $full.Substring(0, $full.Length - 1)
    }
    return $full
}

# 判断路径 A 是否等于或位于路径 B 之下（大小写不敏感），用于防止输出目录侵入输入目录。
function Test-PathUnder([string]$Child, [string]$Parent) {
    $c = Get-CleanFullPath $Child
    $p = Get-CleanFullPath $Parent
    if ($c.Equals($p, [System.StringComparison]::OrdinalIgnoreCase)) { return $true }
    if ($p.EndsWith('\')) { return $c.StartsWith($p, [System.StringComparison]::OrdinalIgnoreCase) }
    return $c.StartsWith($p + '\', [System.StringComparison]::OrdinalIgnoreCase)
}

# 读取 PE 头并返回架构与类型；拒绝缺 MZ/PE 签名、32 位或 DLL，防止将错误产物打入安装包。
function Get-PeInfo([string]$Path) {
    $stream = [System.IO.File]::Open($Path, [System.IO.FileMode]::Open, [System.IO.FileAccess]::Read, [System.IO.FileShare]::Read)
    try {
        if ($stream.Length -lt 0x100) { throw "文件过小，不是有效 PE：$Path" }
        $reader = [System.IO.BinaryReader]::new($stream)
        if ($reader.ReadUInt16() -ne 0x5A4D) { throw "缺少 MZ 头：$Path" }
        $stream.Position = 0x3C
        $peOffset = $reader.ReadInt32()
        if (($peOffset -lt 0x40) -or (($peOffset + 24) -gt $stream.Length)) { throw "PE 头偏移非法：$Path" }
        $stream.Position = $peOffset
        if ($reader.ReadUInt32() -ne 0x00004550) { throw "缺少 PE 签名：$Path" }
        $machine = $reader.ReadUInt16()
        $reader.ReadUInt16() | Out-Null
        $reader.ReadUInt32() | Out-Null
        $reader.ReadUInt32() | Out-Null
        $reader.ReadUInt32() | Out-Null
        $reader.ReadUInt16() | Out-Null
        $characteristics = $reader.ReadUInt16()
        $magic = $reader.ReadUInt16()
        if ($magic -ne 0x20B) { throw "不是 PE32+ 64 位可执行文件（magic=0x$($magic.ToString('X4'))）：$Path" }
        return [pscustomobject]@{
            machine = ("0x{0:X4}" -f $machine)
            machineValue = [int]$machine
            isDll = (($characteristics -band 0x2000) -ne 0)
            magic = ("0x{0:X4}" -f $magic)
        }
    }
    finally {
        $stream.Dispose()
    }
}

# 捕获外部进程输出与退出码并设置超时；统一用 ArgumentList 避免含空格或中文的路径被拆参。
function Invoke-CapturedProcess([string]$FilePath, [string[]]$Arguments, [int]$TimeoutMs) {
    $psi = [System.Diagnostics.ProcessStartInfo]::new()
    $psi.FileName = $FilePath
    $psi.UseShellExecute = $false
    $psi.CreateNoWindow = $true
    $psi.RedirectStandardOutput = $true
    $psi.RedirectStandardError = $true
    foreach ($argument in $Arguments) { $psi.ArgumentList.Add($argument) }
    $process = [System.Diagnostics.Process]::Start($psi)
    if ($null -eq $process) { throw "无法启动进程：$FilePath" }
    try {
        $outTask = $process.StandardOutput.ReadToEndAsync()
        $errTask = $process.StandardError.ReadToEndAsync()
        if (-not $process.WaitForExit($TimeoutMs)) {
            try { $process.Kill($true) } catch { }
            throw "进程超时（${TimeoutMs}ms）：$FilePath"
        }
        $process.WaitForExit()
        return [pscustomobject]@{
            exitCode = $process.ExitCode
            stdout = $outTask.GetAwaiter().GetResult()
            stderr = $errTask.GetAwaiter().GetResult()
        }
    }
    finally {
        $process.Dispose()
    }
}

# 定位本机 ISCC：优先显式参数与环境变量，再查 PATH 与常见用户级/系统级安装路径。
function Resolve-Iscc([string]$Explicit) {
    $candidates = [System.Collections.Generic.List[string]]::new()
    if ($Explicit -ne '') { $candidates.Add($Explicit) }
    if ($env:ISCC -and ($env:ISCC.Trim() -ne '')) { $candidates.Add($env:ISCC.Trim()) }
    if ($env:LOCALAPPDATA) {
        $candidates.Add((Join-Path $env:LOCALAPPDATA 'Programs\Inno Setup 6\ISCC.exe'))
    }
    if (${env:ProgramFiles(x86)}) {
        $candidates.Add((Join-Path ${env:ProgramFiles(x86)} 'Inno Setup 6\ISCC.exe'))
    }
    if ($env:ProgramFiles) {
        $candidates.Add((Join-Path $env:ProgramFiles 'Inno Setup 6\ISCC.exe'))
    }
    $command = Get-Command 'ISCC.exe' -ErrorAction SilentlyContinue
    if ($null -ne $command) { $candidates.Add($command.Source) }
    foreach ($candidate in $candidates) {
        if (($candidate -ne '') -and (Test-Path -LiteralPath $candidate -PathType Leaf)) {
            return (Resolve-Path -LiteralPath $candidate).Path
        }
    }
    throw '找不到 Inno Setup 6 编译器 ISCC.exe；请安装 Inno Setup 6 或通过 -IsccPath 指定'
}

# 生成便携 ZIP 条目列表：拒绝大小写绕过、目录分隔符和 ..，所有路径只能为固定根文件名。
function Assert-SafeZipEntryName([string]$Name) {
    if ([string]::IsNullOrWhiteSpace($Name)) { throw 'ZIP 条目名不能为空' }
    if ($Name.StartsWith('/') -or $Name.StartsWith('\') -or $Name.Contains('..') -or
        $Name.Contains('/') -or $Name.Contains('\') -or $Name.Contains(':')) {
        throw "拒绝不安全的 ZIP 条目名：$Name"
    }
    if ($Name -notmatch '^[A-Za-z0-9._-]+$') {
        throw "ZIP 条目名包含未允许字符：$Name"
    }
}

# 用 .NET ZipArchive 写入固定顺序与固定时间戳的便携包；显式条目名保证不含绝对路径或父目录。
function New-PortableZip([string]$ZipPath, [string[]]$EntryNames, [string]$SourceDirectory) {
    Add-Type -AssemblyName System.IO.Compression -ErrorAction Stop
    $entries = @()
    foreach ($name in $EntryNames) {
        Assert-SafeZipEntryName $name
        $source = Join-Path $SourceDirectory $name
        if (-not (Test-Path -LiteralPath $source -PathType Leaf)) {
            throw "便携包缺少文件：$source"
        }
        $entries += [pscustomobject]@{ name = $name; path = $source }
    }
    $stream = [System.IO.File]::Open($ZipPath, [System.IO.FileMode]::CreateNew, [System.IO.FileAccess]::ReadWrite, [System.IO.FileShare]::None)
    try {
        $archive = [System.IO.Compression.ZipArchive]::new($stream, [System.IO.Compression.ZipArchiveMode]::Create, $false)
        try {
            foreach ($entry in $entries) {
                $zipEntry = $archive.CreateEntry($entry.name, [System.IO.Compression.CompressionLevel]::Optimal)
                $zipEntry.LastWriteTime = [DateTimeOffset]::new(2026, 12, 15, 0, 0, 0, [TimeSpan]::Zero)
                $output = $zipEntry.Open()
                $input = [System.IO.File]::Open($entry.path, [System.IO.FileMode]::Open, [System.IO.FileAccess]::Read, [System.IO.FileShare]::Read)
                try {
                    $input.CopyTo($output)
                }
                finally {
                    $input.Dispose()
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

# 重新打开生成后的 ZIP 检查中央目录条目仅包含预期文件名，防止构建过程意外带入额外路径。
function Test-PortableZipEntries([string]$ZipPath, [string[]]$ExpectedNames) {
    Add-Type -AssemblyName System.IO.Compression -ErrorAction Stop
    $stream = [System.IO.File]::Open($ZipPath, [System.IO.FileMode]::Open, [System.IO.FileAccess]::Read, [System.IO.FileShare]::Read)
    try {
        $archive = [System.IO.Compression.ZipArchive]::new($stream, [System.IO.Compression.ZipArchiveMode]::Read, $false)
        try {
            $actual = @()
            foreach ($entry in $archive.Entries) {
                Assert-SafeZipEntryName $entry.FullName
                $actual += $entry.FullName
            }
            $expectedSorted = @($ExpectedNames | Sort-Object)
            $actualSorted = @($actual | Sort-Object)
            if ($expectedSorted.Count -ne $actualSorted.Count) {
                throw "ZIP 条目数不符：期望 $($expectedSorted.Count)，实际 $($actualSorted.Count)"
            }
            for ($i = 0; $i -lt $expectedSorted.Count; $i++) {
                if ($expectedSorted[$i] -cne $actualSorted[$i]) {
                    throw "ZIP 条目列表不符：期望 $($expectedSorted -join ', ')，实际 $($actualSorted -join ', ')"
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

$stageDir = $null
$tempNew = $null
$tempOld = $null
try {
    if ([string]::IsNullOrWhiteSpace($BinDir) -or (-not [System.IO.Path]::IsPathRooted($BinDir))) {
        throw '参数 -BinDir 必须是绝对路径'
    }
    if ([string]::IsNullOrWhiteSpace($OutDir) -or (-not [System.IO.Path]::IsPathRooted($OutDir))) {
        throw '参数 -OutDir 必须是绝对路径'
    }
    if ($Version -notmatch '^(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)(?:-[0-9A-Za-z]+(?:[.-][0-9A-Za-z]+)*)?$') {
        throw "参数 -Version 必须是合法 SemVer（当前：$Version）"
    }
    $numericParts = @((($Version -split '-', 2)[0]).Split('.'))
    foreach ($part in $numericParts) {
        $value = 0
        if (-not [int]::TryParse($part, [ref]$value) -or ($value -lt 0) -or ($value -gt 65535)) {
            throw "参数 -Version 的数字段必须在 0..65535：$Version"
        }
    }
    $versionNumeric = (($numericParts + @('0'))[0..3]) -join '.'

    $binFull = Get-CleanFullPath $BinDir
    $outFull = Get-CleanFullPath $OutDir
    if (-not (Test-Path -LiteralPath $binFull -PathType Container)) {
        throw "找不到 -BinDir 目录：$binFull"
    }
    if ((Get-CleanFullPath $binFull).Length -le 3) {
        throw '-BinDir 不能是驱动器根目录'
    }
    if ($outFull.Length -le 3) {
        throw '-OutDir 不能是驱动器根目录'
    }
    if (($binFull -match '\\target\\debug(\\|$)') -or ($outFull -match '\\target\\debug(\\|$)')) {
        throw '只接受 Release 产物；拒绝 target/debug 路径'
    }
    if (($binFull -match '\\target\\soak(\\|$)') -or ($outFull -match '\\target\\soak(\\|$)')) {
        throw '禁止读写 target/soak 目录'
    }
    if ((Test-PathUnder $outFull $binFull) -or (Test-PathUnder $binFull $outFull)) {
        throw '参数 -OutDir 与 -BinDir 不得相同、互为父子目录'
    }
    if (Test-Path -LiteralPath $outFull -PathType Leaf) {
        throw "-OutDir 被普通文件占用：$outFull"
    }

    $expectedMachine = if ($Arch -eq 'x64') { 0x8664 } else { 0xAA64 }
    $payloadNames = @('runba.exe', 'runba-script-worker.exe', 'runba-plugin-host.exe')
    $payloads = @()
    foreach ($name in $payloadNames) {
        $source = Join-Path $binFull $name
        if (-not (Test-Path -LiteralPath $source -PathType Leaf)) {
            throw "缺少 Release 可执行文件：$source"
        }
        $item = Get-Item -LiteralPath $source
        if ($item.Length -le 0) { throw "输入可执行文件为空：$source" }
        $pe = Get-PeInfo $source
        if ($pe.isDll) { throw "输入必须是可执行文件而不是 DLL：$source" }
        if ($pe.machineValue -ne $expectedMachine) {
            $expectedText = if ($Arch -eq 'x64') { '0x8664' } else { '0xAA64' }
            throw "输入文件架构与 -Arch $Arch 不符：$name 实际 $($pe.machine)，期望 $expectedText"
        }
        $payloads += [pscustomobject]@{
            name = $name
            path = $source
            size = [int64]$item.Length
            sha256 = Get-Sha256Hex $source
            peMachine = $pe.machine
        }
    }

    $hostArch = ''
    switch ([System.Runtime.InteropServices.RuntimeInformation]::OSArchitecture.ToString()) {
        'X64' { $hostArch = 'x64' }
        'Arm64' { $hostArch = 'arm64' }
        default { $hostArch = '' }
    }
    $binaryVersionVerified = $false
    $reportedBinaryVersion = $null
    if ($hostArch -eq $Arch) {
        $versionResult = Invoke-CapturedProcess -FilePath (Join-Path $binFull 'runba.exe') -Arguments @('--version') -TimeoutMs 15000
        if ($versionResult.exitCode -ne 0) {
            throw "runba.exe --version 失败（退出码 $($versionResult.exitCode)）：$($versionResult.stderr.Trim())"
        }
        $versionLine = (($versionResult.stdout -split "`r?`n") | Where-Object { $_.Trim() -ne '' } | Select-Object -First 1)
        if ($null -eq $versionLine -or $versionLine.Trim() -notmatch '^runba\s+(\S+)$') {
            throw "无法识别 runba.exe --version 输出：$($versionResult.stdout.Trim())"
        }
        $reportedBinaryVersion = $Matches[1]
        if ($reportedBinaryVersion -ne $Version) {
            throw "runba.exe 版本（$reportedBinaryVersion）与 -Version（$Version）不一致；请传入匹配的 Release 产物"
        }
        $binaryVersionVerified = $true
    }
    else {
        Write-Step "当前主机架构为 $hostArch，跳过跨架构 runba.exe 执行；仍校验三件 PE 架构"
    }

    $iscc = Resolve-Iscc $IsccPath
    Write-Step "ISCC: $iscc"
    $stageDir = Join-Path ([System.IO.Path]::GetTempPath()) ("runba-p24w-package-" + [Guid]::NewGuid().ToString('N').Substring(0, 12))
    if ($stageDir -match '\\target\\soak(\\|$)') { throw '临时目录不得位于 target/soak' }
    New-Item -ItemType Directory -Path $stageDir | Out-Null
    $installerOnly = ($ReleaseMode -eq 'formal-release')
    if (-not $installerOnly) {
        $portableDir = Join-Path $stageDir 'portable'
        New-Item -ItemType Directory -Path $portableDir | Out-Null

        foreach ($payload in $payloads) {
            Copy-Item -LiteralPath $payload.path -Destination (Join-Path $portableDir $payload.name) -Force
        }
        $filesDir = Join-Path $PSScriptRoot 'files'
        # 便携模式只由 exe 同级空普通文件 Runba.portable 触发；不再生成 Runba.cmd 或覆盖环境变量。
        $portableMarker = Join-Path $portableDir 'Runba.portable'
        [System.IO.File]::WriteAllBytes($portableMarker, [byte[]]@())
        if ((Get-Item -LiteralPath $portableMarker).Length -ne 0) { throw 'Runba.portable 必须为 0 字节空文件' }
        Copy-Item -LiteralPath (Join-Path $filesDir 'README.txt') -Destination (Join-Path $portableDir 'README.txt') -Force

        $portableEntryNames = @('runba.exe', 'runba-script-worker.exe', 'runba-plugin-host.exe', 'Runba.portable', 'README.txt')
        $innerSumLines = [System.Collections.Generic.List[string]]::new()
        foreach ($name in $portableEntryNames) {
            $path = Join-Path $portableDir $name
            $innerSumLines.Add("$(Get-Sha256Hex $path)  $name")
        }
        $innerSumsPath = Join-Path $portableDir 'SHA256SUMS.txt'
        [System.IO.File]::WriteAllText($innerSumsPath, (($innerSumLines -join "`n") + "`n"), [System.Text.UTF8Encoding]::new($false))
        $portableEntryNames += 'SHA256SUMS.txt'

        $zipName = "Runba-$Version-windows-$Arch-portable.zip"
        $zipPath = Join-Path $stageDir $zipName
        Write-Step "生成便携 ZIP：$zipName"
        New-PortableZip -ZipPath $zipPath -EntryNames $portableEntryNames -SourceDirectory $portableDir
        Test-PortableZipEntries -ZipPath $zipPath -ExpectedNames $portableEntryNames
    }

    $setupBaseName = "Runba-$Version-windows-$Arch-setup"
    $issPath = Join-Path $PSScriptRoot 'runba.iss'
    if (-not (Test-Path -LiteralPath $issPath -PathType Leaf)) { throw "缺少 Inno Setup 脚本：$issPath" }
    Write-Step "生成安装包：$setupBaseName.exe"
    $isccArgs = @(
        '/Q',
        "/DVersion=$Version",
        "/DVersionNumeric=$versionNumeric",
        "/DArch=$Arch",
        "/DSourceDir=$binFull",
        "/DOutputDir=$stageDir",
        "/DOutputBaseFilename=$setupBaseName",
        $issPath
    )
    $compile = Invoke-CapturedProcess -FilePath $iscc -Arguments $isccArgs -TimeoutMs 900000
    if ($compile.exitCode -ne 0) {
        throw "Inno Setup 编译失败（退出码 $($compile.exitCode)）：$($compile.stdout.Trim()) $($compile.stderr.Trim())"
    }
    $setupPath = Join-Path $stageDir "$setupBaseName.exe"
    if (-not (Test-Path -LiteralPath $setupPath -PathType Leaf)) {
        throw "Inno Setup 未产出预期文件：$setupPath"
    }

    $signatureStates = @()
    foreach ($payload in $payloads) {
        $sig = Get-AuthenticodeSignature -LiteralPath $payload.path
        $signatureStates += [pscustomobject]@{
            name = $payload.name
            authenticodeStatus = $sig.Status.ToString()
        }
    }
    $setupSignature = Get-AuthenticodeSignature -LiteralPath $setupPath
    $setupSignatureStatus = $setupSignature.Status.ToString()
    $setupSha = Get-Sha256Hex $setupPath
    $zipSha = if ($installerOnly) { '' } else { Get-Sha256Hex $zipPath }

    $artifacts = [ordered]@{
        setup = [ordered]@{
            name = "$setupBaseName.exe"
            size = [int64](Get-Item -LiteralPath $setupPath).Length
            sha256 = $setupSha
            authenticodeStatus = $setupSignatureStatus
        }
    }
    if (-not $installerOnly) {
        $artifacts['portableZip'] = [ordered]@{
            name = $zipName
            size = [int64](Get-Item -LiteralPath $zipPath).Length
            sha256 = $zipSha
            entries = $portableEntryNames
        }
    }
    $manifestName = "Runba-$Version-windows-$Arch-manifest.json"
    $manifest = [ordered]@{
        schemaVersion = 1
        product = 'Runba'
        version = $Version
        arch = $Arch
        generatedAtUtc = [DateTimeOffset]::UtcNow.ToString('yyyy-MM-ddTHH:mm:ss.fffZ')
        generator = 'packaging/windows/package.ps1'
        installerTool = 'Inno Setup 6'
        binaryVersionVerified = $binaryVersionVerified
        reportedBinaryVersion = $reportedBinaryVersion
        binaries = @($payloads | ForEach-Object {
            $payloadName = $_.name
            $signatureState = $signatureStates | Where-Object { $_.name -eq $payloadName } | Select-Object -First 1
            [ordered]@{
                name = $_.name
                size = $_.size
                sha256 = $_.sha256
                peMachine = $_.peMachine
                authenticodeStatus = $signatureState.authenticodeStatus
            }
        })
        inputSignatureStatus = $signatureStates
        artifacts = $artifacts
        signing = [ordered]@{
            performed = $false
            verified = $false
            formalGate = 'packaging/windows/signing-gate.ps1'
            setupAuthenticodeStatus = $setupSignatureStatus
            note = 'package.ps1 不执行代码签名；正式签名由独立门禁 packaging/windows/signing-gate.ps1 验证，未签名构建不得称为已签名发行版。'
        }
        checksums = [ordered]@{
            file = 'SHA256SUMS.txt'
            algorithm = 'SHA-256'
        }
    }
    $manifestPath = Join-Path $stageDir $manifestName
    $manifestJson = ($manifest | ConvertTo-Json -Depth 12) + "`n"
    [System.IO.File]::WriteAllText($manifestPath, $manifestJson, [System.Text.UTF8Encoding]::new($false))

    $sumsName = 'SHA256SUMS.txt'
    $sumsPath = Join-Path $stageDir $sumsName
    $sumsText = if ($installerOnly) {
        "$setupSha  $setupBaseName.exe`n"
    } else {
        "$setupSha  $setupBaseName.exe`n$zipSha  $zipName`n"
    }
    [System.IO.File]::WriteAllText($sumsPath, $sumsText, [System.Text.UTF8Encoding]::new($false))

    $outputNames = if ($installerOnly) {
        @("$setupBaseName.exe", $manifestName, $sumsName)
    } else {
        @("$setupBaseName.exe", $zipName, $manifestName, $sumsName)
    }
    $parent = Split-Path -Parent $outFull
    if ($parent -and (-not (Test-Path -LiteralPath $parent -PathType Container))) {
        New-Item -ItemType Directory -Path $parent -Force | Out-Null
    }
    $tempNew = "$outFull.new-$([Guid]::NewGuid().ToString('N').Substring(0, 8))"
    $tempOld = "$outFull.old-$([Guid]::NewGuid().ToString('N').Substring(0, 8))"
    New-Item -ItemType Directory -Path $tempNew | Out-Null
    foreach ($name in $outputNames) {
        Copy-Item -LiteralPath (Join-Path $stageDir $name) -Destination (Join-Path $tempNew $name) -Force
    }
    try {
        if (Test-Path -LiteralPath $outFull) {
            Move-Item -LiteralPath $outFull -Destination $tempOld
        }
        Move-Item -LiteralPath $tempNew -Destination $outFull
        $tempNew = $null
        if (Test-Path -LiteralPath $tempOld) {
            Remove-Item -LiteralPath $tempOld -Recurse -Force
            $tempOld = $null
        }
    }
    catch {
        if (($null -ne $tempNew) -and (Test-Path -LiteralPath $tempNew)) {
            Remove-Item -LiteralPath $tempNew -Recurse -Force -ErrorAction SilentlyContinue
        }
        if ((-not (Test-Path -LiteralPath $outFull)) -and ($null -ne $tempOld) -and (Test-Path -LiteralPath $tempOld)) {
            Move-Item -LiteralPath $tempOld -Destination $outFull
            $tempOld = $null
        }
        throw
    }

    Write-Step "完成：$outFull"
    Write-Host "setup:   $setupBaseName.exe  sha256=$setupSha"
    if (-not $installerOnly) {
        Write-Host "portable: $zipName  sha256=$zipSha"
    }
    Write-Host "manifest: $manifestName"
    Write-Host "checksums: $sumsName"
    Write-Host "signing: 未执行签名（setup Authenticode=$setupSignatureStatus）"
    exit 0
}
catch {
    Write-Error ("打包失败：$($_.Exception.Message)") -ErrorAction Continue
    exit 1
}
finally {
    if (($null -ne $stageDir) -and (Test-Path -LiteralPath $stageDir)) {
        Remove-Item -LiteralPath $stageDir -Recurse -Force -ErrorAction SilentlyContinue
    }
    if (($null -ne $tempNew) -and (Test-Path -LiteralPath $tempNew)) {
        Remove-Item -LiteralPath $tempNew -Recurse -Force -ErrorAction SilentlyContinue
    }
    if (($null -ne $tempOld) -and (Test-Path -LiteralPath $tempOld)) {
        # 只有在成功替换后才会走到这里清理旧目录；失败回滚分支会先移回 OutDir。
        if (Test-Path -LiteralPath $outFull) {
            Remove-Item -LiteralPath $tempOld -Recurse -Force -ErrorAction SilentlyContinue
        }
    }
}
