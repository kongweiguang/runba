# @author kongweiguang
# P09 隔离验证脚本：主控把新 crate 接入 workspace 之前，在临时目录组装只含本 crate 与
# 其本地依赖（contracts/domain/application/platform）的独立工作区并运行测试、clippy 与
# 真实私有桌面窗口验收。不修改主仓 Cargo.toml / Cargo.lock / 其他模块，也不联网。
param(
    [ValidateSet('test', 'clippy', 'acceptance', 'all')]
    [string]$Mode = 'all',
    [string]$ReportPath = '',
    [string]$ScreenshotsDir = ''
)
$ErrorActionPreference = 'Stop'

$crateDir = Split-Path -Parent $PSScriptRoot
$repoRoot = Split-Path -Parent (Split-Path -Parent $crateDir)
if ($ReportPath -eq '') { $ReportPath = Join-Path $repoRoot 'target\p09-acceptance.json' }

$ws = Join-Path $env:TEMP 'runba-p09-isolated\ws'
if (Test-Path $ws) { Remove-Item $ws -Recurse -Force }
New-Item -ItemType Directory -Force -Path (Join-Path $ws 'crates') | Out-Null
foreach ($name in 'contracts', 'domain', 'application', 'platform', 'launcher-view') {
    Copy-Item (Join-Path $repoRoot "crates\$name") (Join-Path $ws "crates\$name") -Recurse
}

# 独立工作区清单：沿用主仓已锁定的同一批依赖版本、edition 与 Rust 1.100.0。
$workspaceToml = @'
[workspace]
members = ["crates/contracts", "crates/domain", "crates/application", "crates/platform", "crates/launcher-view"]
resolver = "3"

[workspace.package]
edition = "2024"
rust-version = "1.100.0"

[workspace.dependencies]
anyhow = "1"
base64 = "0.22"
ed25519-dalek = "=3.0.0"
futures = "0.3"
gpui-kit = { version = "=0.13.0", default-features = false, features = ["gpui-fast"] }
log = "0.4"
minisign-verify = "=0.3.0"
regex = "1"
runba-application = { path = "crates/application" }
runba-domain = { path = "crates/domain" }
runba-platform = { path = "crates/platform" }
serde = { version = "1", features = ["derive"] }
serde_json = "1"
sha2 = "=0.11.3"
tokio = { version = "1", features = ["rt", "rt-multi-thread", "sync", "time"] }
url = "2"
windows-sys = "0.61"

[profile.dev]
incremental = false
'@
[IO.File]::WriteAllText((Join-Path $ws 'Cargo.toml'), $workspaceToml, [Text.UTF8Encoding]::new($false))
Copy-Item (Join-Path $repoRoot 'Cargo.lock') (Join-Path $ws 'Cargo.lock') -Force
$toolchainToml = @'
[toolchain]
channel = "1.100.0"
components = ["rustfmt", "clippy"]
profile = "minimal"
'@
[IO.File]::WriteAllText((Join-Path $ws 'rust-toolchain.toml'), $toolchainToml, [Text.UTF8Encoding]::new($false))

$env:CARGO_TARGET_DIR = Join-Path $repoRoot 'target'
Push-Location $ws
try {
    function Invoke-Cargo([string[]]$CargoArgs) {
        Write-Host "`n> cargo $($CargoArgs -join ' ')"
        & cargo @CargoArgs
        if ($LASTEXITCODE -ne 0) { throw "cargo 失败（退出码 $LASTEXITCODE）：$($CargoArgs -join ' ')" }
    }

    if ($Mode -in 'clippy', 'all') {
        Invoke-Cargo @('clippy', '--offline', '-p', 'runba-launcher-view', '--all-targets', '--', '-D', 'warnings')
    }
    if ($Mode -in 'test', 'all') {
        Invoke-Cargo @('test', '--offline', '-p', 'runba-launcher-view')
    }
    if ($Mode -in 'acceptance', 'all') {
        $acceptanceArgs = @('run', '--offline', '-p', 'runba-launcher-view', '--example', 'p09_acceptance', '--', '--report', $ReportPath)
        if ($ScreenshotsDir -ne '') {
            $acceptanceArgs += @('--screenshots', $ScreenshotsDir)
        }
        Invoke-Cargo $acceptanceArgs
        Write-Host "验收报告：$ReportPath"
    }
} finally {
    Pop-Location
}
