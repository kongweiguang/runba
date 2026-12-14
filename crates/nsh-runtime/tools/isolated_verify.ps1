# @author kongweiguang
# P13 隔离验证脚本：主控尚未把新 crate 接入根清单时，在临时目录组装只含本 crate
# 及其本地依赖的独立工作区并运行自身测试。复制根锁文件到临时工作区后仅更新临时锁，
# 不修改主仓 Cargo.toml / Cargo.lock / 其他模块，也不联网。
param(
    [ValidateSet('check', 'test', 'clippy', 'all')]
    [string]$Mode = 'all',
    [string]$ReportPath = ''
)
$ErrorActionPreference = 'Stop'

$repoRoot = Split-Path -Parent (Split-Path -Parent (Split-Path -Parent (Split-Path -Parent $PSScriptRoot)))
# PSScriptRoot 为 crates/nsh-runtime/tools；向上四层为 code/runba。
if (-not (Test-Path (Join-Path $repoRoot 'Cargo.toml'))) {
    $repoRoot = 'C:\kong\personal-projects\runba\code\runba'
}
if ($ReportPath -eq '') { $ReportPath = Join-Path $repoRoot 'target\p13-acceptance.json' }

$ws = Join-Path $env:TEMP 'runba-p13-isolated\ws'
if (Test-Path $ws) { Remove-Item $ws -Recurse -Force }
New-Item -ItemType Directory -Force -Path (Join-Path $ws 'crates') | Out-Null
foreach ($name in 'contracts', 'domain', 'application', 'infrastructure', 'market-signature', 'plugin-manager', 'nsh-runtime') {
    Copy-Item (Join-Path $repoRoot "crates\$name") (Join-Path $ws "crates\$name") -Recurse
}

$workspaceToml = @'
[workspace]
members = [
    "crates/contracts",
    "crates/market-signature",
    "crates/domain",
    "crates/application",
    "crates/infrastructure",
    "crates/plugin-manager",
    "crates/nsh-runtime",
]
resolver = "3"

[workspace.package]
edition = "2024"
rust-version = "1.100.0"

[workspace.dependencies]
base64 = "0.22"
ed25519-dalek = "=3.0.0"
futures = "0.3"
minisign-verify = "=0.3.0"
regex = "1"
rusqlite = { version = "0.38", features = ["bundled", "backup"] }
runba-application = { path = "crates/application" }
runba-domain = { path = "crates/domain" }
serde = { version = "1", features = ["derive"] }
serde_json = "1"
sha2 = "=0.11.3"
tokio = { version = "1", features = ["rt", "rt-multi-thread", "sync", "time"] }
url = "2"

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

    # 首次离线解析只写临时工作区锁文件；之后所有验证都带 --locked。
    Invoke-Cargo @('check', '--offline', '-p', 'runba-nsh-runtime', '--all-targets')
    if ($Mode -in 'check', 'all') {
        Invoke-Cargo @('check', '--offline', '--locked', '-p', 'runba-nsh-runtime', '--all-targets')
    }
    if ($Mode -in 'clippy', 'all') {
        Invoke-Cargo @('clippy', '--offline', '--locked', '-p', 'runba-nsh-runtime', '--all-targets', '--', '-D', 'warnings')
    }
    if ($Mode -in 'test', 'all') {
        $env:RUNBA_P13_REPORT = $ReportPath
        Invoke-Cargo @('test', '--offline', '--locked', '-p', 'runba-nsh-runtime', '--', '--nocapture')
        Write-Host "验收报告：$ReportPath"
    }
} finally {
    Pop-Location
}
