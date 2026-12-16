#requires -Version 7.0
# @author kongweiguang
# 不启动进程窗口、不访问 dist；此入口仅对验收脚本和合成数据做离线检查。
param([string]$PythonExe = 'python')
Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
. (Join-Path $PSScriptRoot 'lib\common.ps1')
. (Join-Path $PSScriptRoot 'lib\launcher-ux.ps1')

# 负例必须实际抛错，避免把未执行检查的空操作误认作通过。
function Assert-OfflineReject {
    param([scriptblock]$Action, [string]$Label)
    $rejected = $false
    try { & $Action } catch { $rejected = $true }
    if (-not $rejected) { throw "$Label 未被拒绝" }
}

$files = @('run.ps1', 'selftest.ps1', 'test-static.ps1', 'lib\common.ps1', 'lib\native.ps1', 'lib\launcher-ux.ps1')
foreach ($file in $files) {
    $tokens = $null; $errors = $null
    [void][System.Management.Automation.Language.Parser]::ParseFile((Join-Path $PSScriptRoot $file), [ref]$tokens, [ref]$errors)
    if ($errors.Count -ne 0) { throw "$file 解析失败：$($errors -join ', ')" }
}
Write-Host "PASS powershell_parse files=$($files.Count)"

# 版本从目录读取并允许后续版本；最低序号、最低版本和原始 ID 不可放松。
$plugins = @($script:RunbaP25OfficialIds | ForEach-Object { [pscustomobject]@{ id = $_; versions = @([pscustomobject]@{ version = '1.0.1' }) } })
$catalog = [pscustomobject]@{ schemaVersion = 1; sequence = 2; plugins = $plugins }
Assert-TestMarketRelease $catalog
$plugins[0].versions[0].version = '1.0.2'
Assert-TestMarketRelease $catalog
$catalog.sequence = 1
Assert-OfflineReject { Assert-TestMarketRelease $catalog } '旧序号'
$catalog.sequence = 2
$plugins[0].versions[0].version = '1.0.0'
Assert-OfflineReject { Assert-TestMarketRelease $catalog } '旧版本'
$plugins[0].versions[0].version = '1.0.1'
$oldId = $plugins[1].id
$plugins[1].id = $plugins[0].id
Assert-OfflineReject { Assert-TestMarketRelease $catalog } '重复 ID'
$plugins[1].id = $oldId
Write-Host 'PASS market_catalog dynamic=1.0.2 reject=old-sequence,old-version,duplicate-id'

# 完整回读必须同时校验六包的来源、实际版本和 SHA；任一项变化都拒绝。
$registryItems = [ordered]@{}
$script:MarketInfo = @{ packages = @{} }
foreach ($id in $script:RunbaP25OfficialIds) {
    $script:MarketInfo.packages[$id] = @{ version = '1.0.1'; sha256 = 'abc' }
    $registryItems[$id] = [pscustomobject]@{ version = '1.0.1'; state = 'active'; source = [pscustomobject]@{ kind = 'market-test'; official = $false }; package_sha256 = 'abc' }
}
$registry = [pscustomobject]@{ plugins = [pscustomobject]$registryItems }
Assert-SixMarketPlugins $registry
$registryItems[$script:RunbaP25OfficialIds[0]].version = '1.0.0'
Assert-OfflineReject { Assert-SixMarketPlugins $registry } '注册表旧版本'
Write-Host 'PASS market_installed reject=version-mismatch'

# 用中文状态模拟真实 CLI，验证重定向管道完整解码；不依赖桌面或既有宿主。
$unicodeCommand = @'
[Console]::OutputEncoding = [System.Text.UTF8Encoding]::new($false)
[Console]::Out.Write('{"lastFocusRestore":{"reason":"启动成功后交由目标应用保持焦点"}}')
'@
$encodedCommand = [Convert]::ToBase64String([Text.Encoding]::Unicode.GetBytes($unicodeCommand))
$unicodeResult = Invoke-ExternalCapture -FilePath 'pwsh' -Arguments @('-NoProfile', '-EncodedCommand', $encodedCommand)
if ($unicodeResult.timedOut -or $unicodeResult.exitCode -ne 0 -or
    ($unicodeResult.stdout | ConvertFrom-Json).lastFocusRestore.reason -cne '启动成功后交由目标应用保持焦点') {
    throw 'UTF-8 管道状态读取失败'
}
Write-Host 'PASS status_capture utf8-json'

# 用内存替身检查隐私：既不能要求必须有历史，也不能把记录了正文的历史判为通过。
$script:RepoRoot = ''; $script:IsolatedRoot = ''; $script:PythonExe = $PythonExe
$script:FakeHistory = [pscustomobject]@{ history = @([pscustomobject]@{ id = 'plugin:test'; query = $null }) }
# 离线检查用内存状态和无等待替换，避免读取任何实际用户数据。
function Read-LauncherState { param($RepoRoot, $IsolatedRoot, $PythonExe) return $script:FakeHistory }
# 无窗口的隐私断言不需要等待异步持久化。
function Start-Sleep { param($Milliseconds) }
Assert-NoInputInHistory -InputText 'SGVsbG8='
$script:FakeHistory.history[0].query = 'SGVsbG8='
Assert-OfflineReject { Assert-NoInputInHistory -InputText 'SGVsbG8=' } '历史含输入正文'
Write-Host 'PASS privacy no-history-required leak=rejected'

foreach ($variant in @('v1', 'v2', 'v3-bad')) {
    $manifest = Get-Content -LiteralPath (Join-Path $PSScriptRoot "fixtures\thirdparty\$variant\plugin.json") -Raw -Encoding UTF8 | ConvertFrom-Json
    if ($manifest.commands[0].mode -cne 'action') { throw "$variant 不是显式 action" }
}
Write-Host 'PASS thirdparty action-only=3'

& $PythonExe -B (Join-Path $PSScriptRoot 'test_frame.py')
if ($LASTEXITCODE -ne 0) { throw "截图判定器离线测试失败：$LASTEXITCODE" }
Write-Host 'PASS frame_checker'
