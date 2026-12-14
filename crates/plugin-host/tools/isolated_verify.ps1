# @author kongweiguang
# P14 宿主安装桥隔离验证脚本：主控尚未把 crates/plugin-host 接入根清单时，在系统临时
# 目录组装只含本 crate 与本地依赖的独立工作区，复制根锁后仅更新临时锁文件；所有
# check/clippy/test/bin 验证都带 --locked，不修改主仓 Cargo.toml/Cargo.lock 或其他模块。
param(
    [ValidateSet('check', 'clippy', 'test', 'bin', 'all')]
    [string]$Mode = 'all'
)
$ErrorActionPreference = 'Stop'

# 从 crates/plugin-host/tools 向上四层定位 code/runba；路径固定回退便于脚本在外部调用。
$repoRoot = Split-Path -Parent (Split-Path -Parent (Split-Path -Parent (Split-Path -Parent $PSScriptRoot)))
if (-not (Test-Path (Join-Path $repoRoot 'Cargo.toml'))) {
    $repoRoot = 'C:\kong\personal-projects\runba\code\runba'
}
if (-not (Test-Path (Join-Path $repoRoot 'Cargo.toml'))) {
    throw "找不到主仓 Cargo.toml：$repoRoot"
}

$ws = Join-Path $env:TEMP 'runba-p14h-isolated\ws'
if (Test-Path $ws) { Remove-Item $ws -Recurse -Force }
New-Item -ItemType Directory -Force -Path (Join-Path $ws 'crates') | Out-Null
$crates = @(
    'contracts',
    'market-signature',
    'domain',
    'application',
    'infrastructure',
    'plugin-manager',
    'script-runtime',
    'nsh-runtime',
    'plugin-host'
)
foreach ($name in $crates) {
    Copy-Item (Join-Path $repoRoot "crates\$name") (Join-Path $ws "crates\$name") -Recurse
}

# 复制根工作区依赖与 profile，只替换 members 列表，避免手工维护两份依赖版本。
$manifest = Get-Content -Raw (Join-Path $repoRoot 'Cargo.toml')
$membersText = @'
members = [
    "crates/contracts",
    "crates/market-signature",
    "crates/domain",
    "crates/application",
    "crates/infrastructure",
    "crates/plugin-manager",
    "crates/script-runtime",
    "crates/nsh-runtime",
    "crates/plugin-host",
]
'@
$membersText = $membersText -replace "`r`n", "`n"
$manifest = [regex]::Replace($manifest, '(?ms)^members\s*=\s*\[.*?\]', $membersText.TrimEnd())
[IO.File]::WriteAllText((Join-Path $ws 'Cargo.toml'), $manifest, [Text.UTF8Encoding]::new($false))
Copy-Item (Join-Path $repoRoot 'Cargo.lock') (Join-Path $ws 'Cargo.lock') -Force
if (Test-Path (Join-Path $repoRoot 'rust-toolchain.toml')) {
    Copy-Item (Join-Path $repoRoot 'rust-toolchain.toml') (Join-Path $ws 'rust-toolchain.toml') -Force
}

if (-not $env:CARGO_TARGET_DIR) {
    $env:CARGO_TARGET_DIR = Join-Path $repoRoot 'target'
}
Push-Location $ws
try {
    # 执行 cargo 命令并在非零退出时立即失败，避免后续 --locked 复用坏状态。
    function Invoke-Cargo([string[]]$CargoArgs) {
        Write-Host "`n> cargo $($CargoArgs -join ' ')"
        & cargo @CargoArgs
        if ($LASTEXITCODE -ne 0) {
            throw "cargo 失败（退出码 $LASTEXITCODE）：$($CargoArgs -join ' ')"
        }
    }

    # 首次只在临时工作区补全锁文件中的本 crate 条目；不改主仓锁。
    Invoke-Cargo @('check', '--offline', '-p', 'runba-plugin-host', '--all-targets')

    if ($Mode -in 'check', 'all') {
        Invoke-Cargo @('check', '--offline', '--locked', '-p', 'runba-plugin-host', '--all-targets')
    }
    if ($Mode -in 'clippy', 'all') {
        Invoke-Cargo @('clippy', '--offline', '--locked', '-p', 'runba-plugin-host', '--all-targets', '--', '-D', 'warnings')
    }
    if ($Mode -in 'test', 'all') {
        # 真实脚本健康检查需要同包分发的 runba-script-worker sidecar；先构建该工作进程。
        if (-not (Test-Path (Join-Path $env:CARGO_TARGET_DIR 'debug/runba-script-worker.exe')) -and
            -not (Test-Path (Join-Path $env:CARGO_TARGET_DIR 'debug/runba-script-worker'))) {
            Invoke-Cargo @('build', '--offline', '--locked', '-p', 'runba-script-runtime', '--bin', 'runba-script-worker')
        }
        Invoke-Cargo @('test', '--offline', '--locked', '-p', 'runba-plugin-host', '--', '--nocapture')
    }
    if ($Mode -in 'bin', 'all') {
        Invoke-Cargo @('build', '--offline', '--locked', '-p', 'runba-plugin-host', '--bin', 'runba-plugin-host')
        Write-Host "宿主桥二进制：$(Join-Path $env:CARGO_TARGET_DIR 'debug/runba-plugin-host.exe')"
    }
    Write-Host "P14h 隔离验证完成：$Mode（临时工作区 $ws）"
} finally {
    Pop-Location
}
