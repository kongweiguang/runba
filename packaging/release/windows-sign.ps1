# @author kongweiguang
# Runba Windows 受控外部签名交接（仅在受控执行器可用）。
#
# 为什么这样设计：
# - 仓库和 workflow 不引入任何私钥、PFX 或密码；签名证书只能由受控 runner/HSM 预置在
#   Windows 证书存储中，通过公开证书指纹选择，由受控执行器提供的 signtool 兼容工具完成
#   Authenticode + RFC3161 时间戳签名。
# - 脚本要求正式授权环境变量并逐文件复核签名状态、签名者主题/指纹和时间戳；失败立即非零，
#   不会把未签名或签名不完整的文件交给打包/封存步骤。
# - 只修改传入的待签文件，不导入证书、不读取私钥、不接触用户桌面/数据，也不执行发布。

[CmdletBinding()]
param(
    [Parameter(Mandatory = $true)][string[]]$Files,
    [Parameter(Mandatory = $true)][string]$ExpectedSubject,
    [Parameter(Mandatory = $true)][string]$ExpectedThumbprint,
    [Parameter(Mandatory = $true)][string]$TimestampUrl
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'

# 输出阶段日志；只打印文件名和公开签名元数据，不打印凭据或私钥路径。
function Write-SignLog([string]$Message) {
    Write-Host "[windows-sign] $Message"
}

# 去除证书指纹中的分隔符并转大写，与 signing-gate.ps1 的公开指纹口径一致。
function Get-NormalizedThumbprint([string]$Thumbprint) {
    if ($null -eq $Thumbprint) { return '' }
    return ($Thumbprint -replace '[^0-9A-Fa-f]', '').ToUpperInvariant()
}

# 校验受控正式授权与公开配置参数；缺少任一项在接触签名工具前失败关闭。
function Assert-ControlledInputs {
    if ([string]::IsNullOrWhiteSpace($env:RUNBA_FORMAL_RELEASE_AUTHORIZATION)) {
        throw '缺少 RUNBA_FORMAL_RELEASE_AUTHORIZATION；Windows 外部签名交接只在受保护的正式执行器可用'
    }
    if ([string]::IsNullOrWhiteSpace($ExpectedSubject)) { throw 'ExpectedSubject 不能为空' }
    $script:Thumbprint = Get-NormalizedThumbprint $ExpectedThumbprint
    if ($script:Thumbprint -notmatch '^[0-9A-F]{40,64}$' -or ($script:Thumbprint.Length % 2 -ne 0)) {
        throw 'ExpectedThumbprint 必须是 40–64 位十六进制证书指纹'
    }
    $uri = $null
    if (-not [System.Uri]::TryCreate($TimestampUrl, [System.UriKind]::Absolute, [ref]$uri) -or $uri.Scheme -ne 'https') {
        throw 'TimestampUrl 必须是受控执行器显式配置的 HTTPS 时间戳地址'
    }
    if ($Files.Count -eq 0) { throw '至少需要一个待签文件' }
}

# 定位受控执行器提供的 signtool 兼容工具；优先显式环境变量，再查 PATH 与 Windows Kits。
function Resolve-SignTool {
    if (-not [string]::IsNullOrWhiteSpace($env:RUNBA_WINDOWS_SIGN_TOOL)) {
        $explicit = $env:RUNBA_WINDOWS_SIGN_TOOL.Trim()
        if (-not (Test-Path -LiteralPath $explicit -PathType Leaf)) {
            throw "RUNBA_WINDOWS_SIGN_TOOL 指向的文件不存在：$explicit"
        }
        return (Resolve-Path -LiteralPath $explicit).Path
    }
    $command = Get-Command 'signtool.exe' -ErrorAction SilentlyContinue
    if ($null -ne $command) { return $command.Source }
    $roots = @()
    if (${env:ProgramFiles(x86)}) { $roots += (Join-Path ${env:ProgramFiles(x86)} 'Windows Kits\10\bin') }
    if ($env:ProgramFiles) { $roots += (Join-Path $env:ProgramFiles 'Windows Kits\10\bin') }
    foreach ($root in $roots) {
        if ([string]::IsNullOrWhiteSpace($root) -or -not (Test-Path -LiteralPath $root -PathType Container)) { continue }
        $candidate = Get-ChildItem -LiteralPath $root -Recurse -Filter 'signtool.exe' -File -ErrorAction SilentlyContinue |
            Where-Object { $_.FullName -match '\\(x64|arm64|arm64ec)\\[^\\]+$' } |
            Sort-Object FullName -Descending |
            Select-Object -First 1
        if ($null -ne $candidate) { return $candidate.FullName }
    }
    throw '找不到受控执行器的 signtool.exe；请由受控执行器预置 Windows SDK 签名工具或设置 RUNBA_WINDOWS_SIGN_TOOL'
}

# 解析并校验待签文件均为存在的普通非空文件，避免把目录/链接交给签名工具。
function Resolve-InputFiles {
    $resolved = [System.Collections.Generic.List[string]]::new()
    $seen = [System.Collections.Generic.HashSet[string]]::new([System.StringComparer]::OrdinalIgnoreCase)
    foreach ($raw in $Files) {
        if ([string]::IsNullOrWhiteSpace($raw)) { throw '待签文件路径不能为空' }
        $full = [System.IO.Path]::GetFullPath($raw)
        if (-not $seen.Add($full)) { throw "待签文件重复：$full" }
        if ($full -match '\\target\\soak(\\|$)') { throw "禁止签名 target/soak 下文件：$full" }
        $item = Get-Item -LiteralPath $full -Force -ErrorAction SilentlyContinue
        if ($null -eq $item) { throw "待签文件不存在：$full" }
        if (($item.Attributes -band [IO.FileAttributes]::ReparsePoint) -ne 0) { throw "待签文件不能是重解析点/符号链接：$full" }
        if (-not $item.PSIsContainer -and $item.Length -le 0) { throw "待签文件为空：$full" }
        if ($item.PSIsContainer) { throw "待签路径是目录：$full" }
        $resolved.Add($full)
    }
    return @($resolved)
}

# 调用受控签名工具为单个文件签名；证书只通过指纹选择，不传递私钥或密码参数。
function Invoke-SignFile([string]$Tool, [string]$File) {
    $arguments = @(
        'sign', '/fd', 'SHA256', '/sha1', $script:Thumbprint,
        '/tr', $TimestampUrl, '/td', 'SHA256'
    )
    if ($env:RUNBA_WINDOWS_SIGN_MACHINE_STORE -eq '1') { $arguments += '/sm' }
    $arguments += $File
    Write-SignLog "签名 $(Split-Path -Leaf $File)"
    & $Tool @arguments
    if ($LASTEXITCODE -ne 0) {
        throw "签名工具失败（退出码 $LASTEXITCODE）：$(Split-Path -Leaf $File)"
    }
}

# 签名后立即用 Get-AuthenticodeSignature 回读 Valid/主题/指纹/时间戳，任一不满足即失败。
function Assert-SignedFile([string]$File) {
    $signature = Get-AuthenticodeSignature -LiteralPath $File
    if ($signature.Status.ToString() -ne 'Valid') {
        throw "签名回读状态不是 Valid：$(Split-Path -Leaf $File) status=$($signature.Status) $($signature.StatusMessage)"
    }
    if ($null -eq $signature.SignerCertificate) {
        throw "签名缺少证书：$(Split-Path -Leaf $File)"
    }
    $subject = [string]$signature.SignerCertificate.Subject
    $thumbprint = Get-NormalizedThumbprint ([string]$signature.SignerCertificate.Thumbprint)
    if ($subject -ne $ExpectedSubject) {
        throw "签名者主题不匹配：$(Split-Path -Leaf $File) 实际=$subject"
    }
    if ($thumbprint -ne $script:Thumbprint) {
        throw "签名者指纹不匹配：$(Split-Path -Leaf $File) 实际=$thumbprint"
    }
    if ($null -eq $signature.TimeStamperCertificate) {
        throw "签名缺少可信时间戳：$(Split-Path -Leaf $File)"
    }
    $hash = (Get-FileHash -LiteralPath $File -Algorithm SHA256).Hash.ToLowerInvariant()
    Write-SignLog "已签名 $(Split-Path -Leaf $File) status=Valid sha256=$hash thumbprint=$thumbprint"
}

try {
    Assert-ControlledInputs
    $inputs = Resolve-InputFiles
    $tool = Resolve-SignTool
    foreach ($file in $inputs) {
        Invoke-SignFile $tool $file
        Assert-SignedFile $file
    }
    Write-SignLog "完成：$($inputs.Count) 个文件已签名并回读验证"
    exit 0
}
catch {
    Write-Host "[windows-sign][FAIL] $($_.Exception.Message)" -ForegroundColor Red
    exit 1
}
