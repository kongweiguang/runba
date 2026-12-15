# @author kongweiguang
<#
Runba 本机离线试用启动入口（Windows x64）。
只读本目录 app/ 与 market/，固定以 Test 环境启动独立 profile：
  --isolated-root <本目录>\workspace --profile runba-preview --test-market <本目录>\market
不读取正式用户目录或正式市场环境变量，不改注册表、不联网、不要求提权。
启动前按 preview-manifest.json 核对随附程序与测试市场摘要，损坏时失败关闭，
不回落正式数据或正式市场。
#>

[CmdletBinding()]
param(
    [Parameter(Position = 0)][string]$Command = 'start',
    [switch]$Hidden,
    [Parameter(ValueFromRemainingArguments = $true)][string[]]$ExtraArguments
)

try { [Console]::OutputEncoding = New-Object System.Text.UTF8Encoding($false) } catch { }
Set-StrictMode -Version 3.0
$ErrorActionPreference = 'Stop'

$PreviewProfile = 'runba-preview'
$PreviewShortcut = 'Ctrl+Alt+Shift+F10'

# 统一记录退出码并结束脚本，避免调用方把错误当作成功；隐藏测试入口同样走此路径。
function Exit-Preview([int]$Code) {
    exit $Code
}

# 检查路径本身存在时不是符号链接或 Windows 重解析点，防止随附文件通过联接逃出试用目录。
function Assert-PreviewNoReparse([string]$Path, [string]$Label) {
    $item = Get-Item -LiteralPath $Path -Force -ErrorAction SilentlyContinue
    if ($null -eq $item) { return }
    if (($item.Attributes -band [System.IO.FileAttributes]::ReparsePoint) -ne 0) {
        throw "$Label 不能是符号链接或重解析点：$Path"
    }
}

# 校验清单中的相对路径只包含普通目录段，拒绝盘符、父目录和 Windows 非法文件名。
function Assert-PreviewRelativePath([string]$RelativePath) {
    if ([string]::IsNullOrWhiteSpace($RelativePath)) { throw '清单包含空路径' }
    if ($RelativePath.StartsWith('/') -or $RelativePath.StartsWith('\') -or $RelativePath.Contains('\')) {
        throw "清单路径包含不允许的分隔符：$RelativePath"
    }
    if ($RelativePath -match '[\x00-\x1f<>:"|?*]') {
        throw "清单路径包含非法字符：$RelativePath"
    }
    $segments = $RelativePath.Split('/')
    foreach ($segment in $segments) {
        if ($segment -eq '' -or $segment -eq '.' -or $segment -eq '..') {
            throw "清单路径包含越界或空目录段：$RelativePath"
        }
        if ($segment.EndsWith('.') -or $segment.EndsWith(' ')) {
            throw "清单路径目录段不能以点或空格结尾：$RelativePath"
        }
        if ($segment -match '^(?i)(con|prn|aux|nul|com[1-9]|lpt[1-9])(\..*)?$') {
            throw "清单路径使用了 Windows 保留名：$RelativePath"
        }
    }
}

# 把清单相对路径解析为试用目录内的绝对路径，并复核仍位于根目录之下，防止路径越界。
function Resolve-PreviewPathUnderRoot([string]$Root, [string]$RelativePath) {
    Assert-PreviewRelativePath $RelativePath
    $candidate = [System.IO.Path]::GetFullPath((Join-Path $Root ($RelativePath -replace '/', '\')))
    $rootFull = [System.IO.Path]::GetFullPath($Root).TrimEnd('\')
    $rootPrefix = $rootFull + '\'
    if (-not $candidate.StartsWith($rootPrefix, [System.StringComparison]::OrdinalIgnoreCase)) {
        throw "路径越出试用目录：$RelativePath"
    }
    return $candidate
}

# 递归拒绝目录树中任意已有的符号链接/重解析点，避免隔离根或缓存被重定向到目录外。
function Assert-PreviewTreeNoReparse([string]$Root, [string]$Label) {
    $meta = Get-Item -LiteralPath $Root -Force -ErrorAction SilentlyContinue
    if ($null -eq $meta) { return }
    if (($meta.Attributes -band [System.IO.FileAttributes]::ReparsePoint) -ne 0) {
        throw "$Label 不能是符号链接或重解析点：$Root"
    }
    if (-not $meta.PSIsContainer) { return }
    $stack = [System.Collections.Generic.Stack[string]]::new()
    $stack.Push($Root)
    while ($stack.Count -gt 0) {
        $dir = $stack.Pop()
        foreach ($entry in @(Get-ChildItem -LiteralPath $dir -Force -ErrorAction Stop)) {
            if (($entry.Attributes -band [System.IO.FileAttributes]::ReparsePoint) -ne 0) {
                throw "$Label 中存在符号链接或重解析点：$($entry.FullName)"
            }
            if ($entry.PSIsContainer) { $stack.Push($entry.FullName) }
        }
    }
}

# 在启动前按清单校验 app/ 与 market/ 载荷：文件缺失、被替换或哈希不符时拒绝启动，
# 防止损坏输入或半更新状态进入宿主；入口脚本和说明文件不参与启动校验。
function Test-PreviewPayload([string]$Root, [string]$ManifestPath) {
    Assert-PreviewNoReparse $Root '试用目录'
    Assert-PreviewNoReparse $ManifestPath '试用清单'
    if (-not (Test-Path -LiteralPath $ManifestPath -PathType Leaf)) {
        throw "缺少 preview-manifest.json：$ManifestPath；请重新运行 prepare-preview.ps1 或重新解压完整试用目录"
    }
    $manifest = [System.IO.File]::ReadAllText($ManifestPath, [System.Text.Encoding]::UTF8) | ConvertFrom-Json
    if ([int]$manifest.schemaVersion -ne 1 -or [string]$manifest.kind -ne 'runba-preview') {
        throw 'preview-manifest.json 不是有效的 Runba 试用清单'
    }
    if ([bool]$manifest.testOnly -ne $true -or [bool]$manifest.official -ne $false) {
        throw 'preview-manifest.json 未标记为仅测试、非正式市场；拒绝启动'
    }
    if ([string]$manifest.profile -ne $PreviewProfile) {
        throw "preview-manifest.json 的 profile 与入口不一致：$($manifest.profile)"
    }
    $files = @($manifest.files)
    if ($files.Count -eq 0) { throw 'preview-manifest.json 缺少受管文件列表' }
    $required = @(
        'app/runba.exe',
        'app/runba-script-worker.exe',
        'app/runba-plugin-host.exe',
        'app/Runba.portable',
        'app/SHA256SUMS.txt',
        'market/catalog.json',
        'market/catalog.json.minisig',
        'market/public-key.txt',
        'market/test-market.json'
    )
    $rootManaged = @('Runba-Preview.cmd', 'Runba-Preview.ps1', 'README.md')
    $seen = @{}
    foreach ($entry in $files) {
        $rel = [string]$entry.path
        if ([string]::IsNullOrWhiteSpace($rel)) { throw 'preview-manifest.json 包含空文件路径' }
        # 只用规范小写 app/ 与 market/ 前缀判定载荷，拒绝 APP/、MARKET/ 等大小写变体，
        # 避免“必需项按小写匹配、实际校验按大小写敏感过滤跳过”的绕过路径。
        $isRoot = $rootManaged -ccontains $rel
        $isPayload = $rel.StartsWith('app/', [System.StringComparison]::Ordinal) -or $rel.StartsWith('market/', [System.StringComparison]::Ordinal)
        if (-not ($isRoot -or $isPayload)) {
            throw "preview-manifest.json 受管路径不是规范小写 app/、market/ 或入口文件：$rel"
        }
        $key = $rel.ToLowerInvariant()
        if ($seen.ContainsKey($key)) { throw "preview-manifest.json 包含重复路径：$rel" }
        $seen[$key] = $entry
    }
    foreach ($req in $required) {
        if (-not $seen.ContainsKey($req.ToLowerInvariant())) {
            throw "preview-manifest.json 缺少必需载荷：$req"
        }
    }
    $verifiedKeys = @{}
    $payloadCount = 0
    foreach ($entry in $files) {
        $rel = [string]$entry.path
        if (-not ($rel.StartsWith('app/', [System.StringComparison]::Ordinal) -or $rel.StartsWith('market/', [System.StringComparison]::Ordinal))) { continue }
        $payloadCount++
        $full = Resolve-PreviewPathUnderRoot $Root $rel
        $parent = Split-Path -Parent $full
        if (-not (Test-Path -LiteralPath $parent -PathType Container)) {
            throw "缺少载荷目录：$parent；请重新解压完整试用目录"
        }
        Assert-PreviewNoReparse $full "载荷文件 $rel"
        if (-not (Test-Path -LiteralPath $full -PathType Leaf)) {
            throw "缺少载荷文件：$rel；请重新运行 prepare-preview.ps1 或重新解压完整试用目录"
        }
        $item = Get-Item -LiteralPath $full -Force
        if ([int64]$item.Length -ne [int64]$entry.size) {
            throw "载荷文件大小不符：$rel（期望 $($entry.size)，实际 $($item.Length)）"
        }
        $hash = (Get-FileHash -LiteralPath $full -Algorithm SHA256).Hash.ToLowerInvariant()
        $expected = ([string]$entry.sha256).ToLowerInvariant()
        if ($hash -ne $expected) {
            throw "载荷文件校验和不符：$rel（期望 $expected，实际 $hash）"
        }
        $verifiedKeys[$rel.ToLowerInvariant()] = $true
    }
    if ($payloadCount -eq 0) { throw 'preview-manifest.json 缺少活动载荷' }
    foreach ($req in $required) {
        if (-not $verifiedKeys.ContainsKey($req.ToLowerInvariant())) {
            throw "preview-manifest.json 必需载荷未完成实际大小与 SHA-256 校验：$req"
        }
    }
    $appDir = Join-Path $Root 'app'
    $marketDir = Join-Path $Root 'market'
    Assert-PreviewTreeNoReparse $appDir '程序目录'
    Assert-PreviewTreeNoReparse $marketDir '测试市场目录'
    $marker = Join-Path $appDir 'Runba.portable'
    $markerItem = Get-Item -LiteralPath $marker -Force
    if ($markerItem.PSIsContainer -or [int64]$markerItem.Length -ne 0) {
        throw "app/Runba.portable 必须是无内容的普通空文件：$marker"
    }
    $marketInfo = [System.IO.File]::ReadAllText((Join-Path $marketDir 'test-market.json'), [System.Text.Encoding]::UTF8) | ConvertFrom-Json
    if ([bool]$marketInfo.testOnly -ne $true -or [bool]$marketInfo.official -ne $false) {
        throw 'market/test-market.json 不是仅测试、非正式快照，拒绝启动'
    }
    if ([string]$marketInfo.keyIdHex -ne [string]$manifest.testKeyIdHex) {
        throw '测试市场密钥标识与清单不一致，拒绝启动'
    }
    if ([string]$marketInfo.keyIdHex -ne 'D5BE4E41EF38FB79') {
        throw "拒绝非公开测试密钥标识：$($marketInfo.keyIdHex)"
    }
    return $manifest
}

# 确认工作区路径位于试用目录下且既是真实目录也没有重解析点；首次启动允许尚不存在，
# 由宿主自行创建，入口不在启动前写入任何用户数据。
function Resolve-PreviewWorkspace([string]$Root) {
    $workspace = [System.IO.Path]::GetFullPath((Join-Path $Root 'workspace'))
    $rootFull = [System.IO.Path]::GetFullPath($Root).TrimEnd('\')
    if (-not $workspace.StartsWith($rootFull + '\', [System.StringComparison]::OrdinalIgnoreCase)) {
        throw "试用数据目录越出试用根：$workspace"
    }
    Assert-PreviewNoReparse $workspace '试用数据目录'
    if (Test-Path -LiteralPath $workspace) {
        if (-not (Test-Path -LiteralPath $workspace -PathType Container)) {
            throw "试用数据路径不是目录：$workspace"
        }
        Assert-PreviewTreeNoReparse $workspace '试用数据目录'
    }
    return $workspace
}

try {
    if ($null -ne $ExtraArguments -and $ExtraArguments.Count -gt 0) {
        $extra = ($ExtraArguments -join ' ')
        if ($extra -eq '--hidden') {
            $Hidden = $true
        } else {
            throw "不支持的参数：$extra；仅支持 start（默认）、status、quit 与 --hidden"
        }
    }
    $action = $Command.ToLowerInvariant()
    if ($action -eq '--hidden') {
        $Hidden = $true
        $action = 'start'
    }
    if ($action -notin @('start', 'status', 'quit')) {
        throw "不支持的子命令：$Command；仅支持 start（默认）、status、quit 与 --hidden"
    }
    $root = [System.IO.Path]::GetFullPath($PSScriptRoot).TrimEnd('\')
    if ($root.Length -le 2) { throw '试用入口不能位于驱动器根目录' }
    $runbaExe = Join-Path $root 'app\runba.exe'
    Assert-PreviewNoReparse $runbaExe 'runba.exe'
    if (-not (Test-Path -LiteralPath $runbaExe -PathType Leaf)) {
        throw "缺少 app/runba.exe：$runbaExe；请重新运行 prepare-preview.ps1 或重新解压完整试用目录"
    }
    if ($action -eq 'status') {
        & $runbaExe status --profile $PreviewProfile
        Exit-Preview $LASTEXITCODE
    }
    if ($action -eq 'quit') {
        & $runbaExe quit --profile $PreviewProfile
        Exit-Preview $LASTEXITCODE
    }
    $manifestPath = Join-Path $root 'preview-manifest.json'
    $manifest = Test-PreviewPayload $root $manifestPath
    $workspace = Resolve-PreviewWorkspace $root
    $market = Join-Path $root 'market'
    Assert-PreviewNoReparse $market '测试市场目录'
    if (-not (Test-Path -LiteralPath $market -PathType Container)) {
        throw "缺少测试市场目录：$market"
    }
    Write-Host 'Runba 本机离线试用（Test 隔离模式，非正式发行/非正式市场）'
    Write-Host "试用目录：$root"
    Write-Host "隔离数据：$workspace（仅 Test 环境，不写正式用户目录；首次启动扫描本机应用）"
    Write-Host "测试市场：$market（公开测试密钥 $($manifest.testKeyIdHex)，不预装插件，不联网）"
    Write-Host '本机应用发现与用户主动启动已为试用显式开启；真实剪贴板/文件对话框/正式市场仍按 Test 限制拒绝。'
    $startArguments = @(
        'start',
        '--profile', $PreviewProfile,
        '--shortcut', $PreviewShortcut,
        '--isolated-root', $workspace,
        '--test-market', $market,
        '--include-system-apps'
    )
    if ($Hidden) { $startArguments += '--hidden' }
    & $runbaExe @startArguments
    Exit-Preview $LASTEXITCODE
} catch {
    [Console]::Error.WriteLine("Runba 本机试用入口失败：$($_.Exception.Message)")
    Exit-Preview 1
}
