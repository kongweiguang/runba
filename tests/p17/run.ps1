# @author kongweiguang
# P17e 独立验收复跑脚本：先构建验收工程自身，再在不重编宿主的前提下执行
# 真实 CLI、隔离引擎与签名测试市场链路；所有运行数据都落在系统临时目录。

param(
    [string]$RepoRoot = "",
    [string]$HostBin = "",
    [string]$WorkerBin = "",
    [string]$NshBin = "",
    [string]$Report = "",
    [switch]$KeepTemp,
    [switch]$SkipBuild
)

$ErrorActionPreference = 'Stop'

# 定位主仓根：显式参数优先，其次从脚本位置向上查找含 Cargo.toml 与 SDK CLI 的目录。
function Resolve-RepoRoot([string]$explicit) {
    if ($explicit -ne "") {
        $resolved = (Resolve-Path -LiteralPath $explicit).Path
        if (-not (Test-Path (Join-Path $resolved 'sdk\packages\cli\dist\cli.js'))) {
            throw "指定的主仓缺少已构建 CLI：$resolved"
        }
        return $resolved
    }
    $cursor = $PSScriptRoot
    for ($i = 0; $i -lt 8; $i += 1) {
        if ((Test-Path (Join-Path $cursor 'sdk\packages\cli\dist\cli.js')) -and
            (Test-Path (Join-Path $cursor 'crates\plugin-host\Cargo.toml'))) {
            return (Resolve-Path -LiteralPath $cursor).Path
        }
        $parent = Split-Path -Parent $cursor
        if ($parent -eq $cursor) { break }
        $cursor = $parent
    }
    $fallback = 'C:\kong\personal-projects\runba\code\runba'
    if (Test-Path (Join-Path $fallback 'sdk\packages\cli\dist\cli.js')) {
        return $fallback
    }
    throw '无法定位主仓根：请通过 -RepoRoot 指定含 sdk/packages/cli/dist/cli.js 的目录'
}

# 在给定文件存在性缺失时给出精确的前置构建提示，而不是在验收中偷偷重编宿主。
function Require-File([string]$path, [string]$label) {
    if (-not (Test-Path -LiteralPath $path -PathType Leaf)) {
        throw "缺少$label：$path（本验收禁止重编宿主，请由主控预先准备该构建产物）"
    }
    return (Resolve-Path -LiteralPath $path).Path
}

# 计算宿主/工作进程二进制 SHA-256，供验收前后与构建前对照。
function Get-Sha256([string]$path) {
    return (Get-FileHash -LiteralPath $path -Algorithm SHA256).Hash.ToLowerInvariant()
}

# 定位真实 NSH CLI：参数、环境变量、本机临时目录与 PATH 依次回退。
function Resolve-NshBin([string]$explicit) {
    $candidates = @()
    if ($explicit -ne "") { $candidates += $explicit }
    if ($env:RUNBA_NSH_BIN) { $candidates += $env:RUNBA_NSH_BIN }
    $candidates += (Join-Path $env:TEMP 'nsh-0.9.0\nsh\bin\nsh.exe')
    $candidates += (Join-Path $env:TEMP 'nsh-0.9.0\nsh\bin\nsh')
    $fromPath = Get-Command nsh -ErrorAction SilentlyContinue
    if ($null -ne $fromPath) { $candidates += $fromPath.Source }
    foreach ($candidate in $candidates) {
        if ($candidate -ne "" -and (Test-Path -LiteralPath $candidate -PathType Leaf)) {
            return (Resolve-Path -LiteralPath $candidate).Path
        }
    }
    throw '缺少真实 nsh 0.9.0 CLI：请传 -NshBin 或设置 RUNBA_NSH_BIN'
}

$repo = Resolve-RepoRoot -explicit $RepoRoot
$hostPath = if ($HostBin -ne '') { Require-File $HostBin '真实宿主桥二进制' } else { Require-File (Join-Path $repo 'target\debug\runba-plugin-host.exe') '真实宿主桥二进制' }
$workerPath = if ($WorkerBin -ne '') { Require-File $WorkerBin '真实脚本工作进程' } else { Require-File (Join-Path $repo 'target\debug\runba-script-worker.exe') '真实脚本工作进程' }
$nshPath = Resolve-NshBin -explicit $NshBin
if ($Report -eq '') {
    $Report = Join-Path $env:TEMP 'runba-p17-report.json'
}

$sourceHostHash = Get-Sha256 $hostPath
$sourceWorkerHash = Get-Sha256 $workerPath
Write-Host "P17e 源宿主桥 SHA-256：$sourceHostHash"
Write-Host "P17e 源脚本工作进程 SHA-256：$sourceWorkerHash"

$project = Join-Path $repo 'tests\p17'
$targetDir = if ($env:CARGO_TARGET_DIR) { $env:CARGO_TARGET_DIR } else { Join-Path $repo 'target' }
$binaryName = if ($IsWindows -or $env:OS -eq 'Windows_NT') { 'p17-acceptance.exe' } else { 'p17-acceptance' }
$binaryPath = Join-Path $targetDir "debug\$binaryName"

if (-not $SkipBuild) {
    Push-Location $repo
    try {
        & cargo build --manifest-path (Join-Path $project 'Cargo.toml') --bin p17-acceptance --offline --target-dir $targetDir
        if ($LASTEXITCODE -ne 0) {
            throw "构建 P17 验收工程失败（退出码 $LASTEXITCODE）；未修改主仓清单或锁文件"
        }
    } finally {
        Pop-Location
    }
}

if (-not (Test-Path -LiteralPath $binaryPath -PathType Leaf)) {
    throw "找不到已构建的验收工程：$binaryPath；请先去掉 -SkipBuild 运行"
}

# 固定本次验收实际使用的宿主/工作进程副本，避免并行任务重建 target 影响哈希证据；
# 验收内不再编译宿主或工作进程，运行前后只比较这对固定副本的 SHA-256。
$pinDir = Join-Path $env:TEMP ("runba-p17-pin-" + $PID + "-" + [DateTimeOffset]::UtcNow.ToUnixTimeMilliseconds())
New-Item -ItemType Directory -Force -Path $pinDir | Out-Null
try {
    $pinnedHost = Join-Path $pinDir ([IO.Path]::GetFileName($hostPath))
    $pinnedWorker = Join-Path $pinDir ([IO.Path]::GetFileName($workerPath))
    Copy-Item -LiteralPath $hostPath -Destination $pinnedHost
    Copy-Item -LiteralPath $workerPath -Destination $pinnedWorker
    $hostHashBefore = Get-Sha256 $pinnedHost
    $workerHashBefore = Get-Sha256 $pinnedWorker
    $env:RUNBA_P17_SOURCE_HOST_BIN = $hostPath
    $env:RUNBA_P17_SOURCE_WORKER_BIN = $workerPath
    $env:RUNBA_P17_SOURCE_HOST_SHA256 = $sourceHostHash
    $env:RUNBA_P17_SOURCE_WORKER_SHA256 = $sourceWorkerHash
    Write-Host "P17e 固定宿主桥 SHA-256（运行前）：$hostHashBefore"
    Write-Host "P17e 固定脚本工作进程 SHA-256（运行前）：$workerHashBefore"

    $args = @(
        '--repo', $repo,
        '--host-bin', $pinnedHost,
        '--worker-bin', $pinnedWorker,
        '--nsh-bin', $nshPath,
        '--report', $Report,
        '--expect-host-sha256', $hostHashBefore,
        '--expect-worker-sha256', $workerHashBefore
    )
    if ($KeepTemp) { $args += '--keep' }

    & $binaryPath @args
    $exitCode = $LASTEXITCODE
    Remove-Item Env:RUNBA_P17_SOURCE_HOST_BIN -ErrorAction SilentlyContinue
    Remove-Item Env:RUNBA_P17_SOURCE_WORKER_BIN -ErrorAction SilentlyContinue
    Remove-Item Env:RUNBA_P17_SOURCE_HOST_SHA256 -ErrorAction SilentlyContinue
    Remove-Item Env:RUNBA_P17_SOURCE_WORKER_SHA256 -ErrorAction SilentlyContinue

    $hostHashAfter = Get-Sha256 $pinnedHost
    $workerHashAfter = Get-Sha256 $pinnedWorker
    Write-Host "P17e 固定宿主桥 SHA-256（运行后）：$hostHashAfter"
    Write-Host "P17e 固定脚本工作进程 SHA-256（运行后）：$workerHashAfter"
    Write-Host "P17e 验收报告：$Report"
    if ($hostHashAfter -ne $hostHashBefore -or $workerHashAfter -ne $workerHashBefore) {
        Write-Error '验收前后固定宿主或工作进程哈希不一致'
        exit 1
    }
    if ($KeepTemp) {
        Write-Host "P17e 固定二进制目录：$pinDir"
    } else {
        Remove-Item -LiteralPath $pinDir -Recurse -Force -ErrorAction SilentlyContinue
    }
    exit $exitCode
} finally {
    if (-not $KeepTemp -and (Test-Path -LiteralPath $pinDir)) {
        Remove-Item -LiteralPath $pinDir -Recurse -Force -ErrorAction SilentlyContinue
    }
}
