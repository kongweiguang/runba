# @author kongweiguang
# Runba Windows 签名后哈希刷新（只重算公开哈希，不签名、不接触私钥）。
#
# 为什么需要这一步：
# - P24w2 signing-gate.ps1 的正式验证模式要求清单与 SHA256SUMS 已对应当前签名后安装包，
#   验证通过后才由 -SealAfterExternalSigning 写入签名元数据；安装器在 package.ps1 之后
#   才被外部签名，因此必须先把签名后 setup 的大小/SHA-256 重算写回清单与 SHA256SUMS，
#   再交给 signing-gate 校验封存。脚本不改变 setup/zip/exe 字节，不读取证书或私钥。
# - P26gh3 正式发行仅安装版：正式清单不含 portableZip 时只刷新 setup 与单行 SHA256SUMS，
#   并拒绝目录中残留的便携 ZIP；本地测试清单仍保留 setup+便携 ZIP 双项刷新。

[CmdletBinding()]
param(
    [Parameter(Mandatory = $true)][string]$ArtifactsDir,
    [Parameter(Mandatory = $true)][string]$Version,
    [Parameter(Mandatory = $true)][ValidateSet('x64', 'arm64')][string]$Arch
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'

# 计算小写 SHA-256，与打包清单和 signing-gate 的哈希格式一致。
function Get-Sha256Hex([string]$Path) {
    return (Get-FileHash -LiteralPath $Path -Algorithm SHA256).Hash.ToLowerInvariant()
}

# 原子写入 UTF-8 文本，避免刷新清单/校验文件时中断留下半写内容。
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

try {
    $artifacts = [System.IO.Path]::GetFullPath($ArtifactsDir)
    if ($artifacts -match '\\target\\soak(\\|$)') { throw '禁止访问 target/soak' }
    if (-not (Test-Path -LiteralPath $artifacts -PathType Container)) { throw "产物目录不存在：$artifacts" }
    $setupName = "Runba-$Version-windows-$Arch-setup.exe"
    $zipName = "Runba-$Version-windows-$Arch-portable.zip"
    $manifestName = "Runba-$Version-windows-$Arch-manifest.json"
    $setupPath = Join-Path $artifacts $setupName
    $zipPath = Join-Path $artifacts $zipName
    $manifestPath = Join-Path $artifacts $manifestName
    $sumsPath = Join-Path $artifacts 'SHA256SUMS.txt'
    foreach ($path in @($setupPath, $manifestPath, $sumsPath)) {
        $item = Get-Item -LiteralPath $path -Force -ErrorAction SilentlyContinue
        if ($null -eq $item -or $item.PSIsContainer -or (($item.Attributes -band [IO.FileAttributes]::ReparsePoint) -ne 0)) {
            throw "缺少普通非重解析点文件：$(Split-Path -Leaf $path)"
        }
    }
    $setupSha = Get-Sha256Hex $setupPath
    $manifest = Get-Content -LiteralPath $manifestPath -Raw -Encoding UTF8 | ConvertFrom-Json
    if ([string]$manifest.product -ne 'Runba' -or [string]$manifest.version -ne $Version -or [string]$manifest.arch -ne $Arch) {
        throw 'Windows 清单 product/version/arch 不一致'
    }
    $portableProp = if ($null -ne $manifest.artifacts) { $manifest.artifacts.PSObject.Properties['portableZip'] } else { $null }
    $hasPortable = ($null -ne $portableProp)
    $zipSha = ''
    if ($hasPortable) {
        $zipItem = Get-Item -LiteralPath $zipPath -Force -ErrorAction SilentlyContinue
        if ($null -eq $zipItem -or $zipItem.PSIsContainer -or (($zipItem.Attributes -band [IO.FileAttributes]::ReparsePoint) -ne 0)) {
            throw "缺少普通非重解析点文件：$zipName"
        }
        $zipSha = Get-Sha256Hex $zipPath
        if ([string]$manifest.artifacts.portableZip.name -ne $zipName -or [string]$manifest.artifacts.portableZip.sha256 -ne $zipSha) {
            throw '便携包文件名或哈希与清单不一致，拒绝刷新'
        }
    }
    else {
        if (Test-Path -LiteralPath $zipPath) {
            throw '正式安装版清单不含 portableZip，但产物目录仍存在便携 ZIP，拒绝刷新'
        }
    }
    $manifest.artifacts.setup.size = [int64](Get-Item -LiteralPath $setupPath).Length
    $manifest.artifacts.setup.sha256 = $setupSha
    $manifestJson = ($manifest | ConvertTo-Json -Depth 16) + "`n"
    Write-AtomicUtf8 -Path $manifestPath -Text $manifestJson
    $sumsText = if ($hasPortable) {
        "$setupSha  $setupName`n$zipSha  $zipName`n"
    } else {
        "$setupSha  $setupName`n"
    }
    Write-AtomicUtf8 -Path $sumsPath -Text $sumsText
    if ($hasPortable) {
        Write-Host "[windows-refresh] 已重算签名后 setup 哈希并写回清单与 SHA256SUMS：sha256=$setupSha zip=$zipSha"
    }
    else {
        Write-Host "[windows-refresh] 已重算签名后 setup 哈希并写回正式安装版清单与 SHA256SUMS：sha256=$setupSha（仅安装版）"
    }
    exit 0
}
catch {
    Write-Host "[windows-refresh][FAIL] $($_.Exception.Message)" -ForegroundColor Red
    exit 1
}
