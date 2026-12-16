#requires -Version 7.0
# @author kongweiguang
<#
P25e 验收工具自测与静态检查。
不运行任何 Release/旧成品、不安装/卸载、不触碰真实桌面、剪贴板、注册表或生产数据；
仅在 target/p25 临时目录与私有桌面内验证脚本语法、辅助函数、安全解包、测试市场布局、
SQLite 状态读取，以及私有桌面窗口消息点击、截图与原生文件对话框填写能力。
#>

param(
    [string]$RepoRoot = '',
    [string]$Report = '',
    [switch]$KeepTemp,
    [switch]$SyntheticChild,
    [string]$ClickMarker = '',
    [string]$DialogMarker = ''
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'

if ($SyntheticChild) {
    # 子进程在私有桌面显示自测窗口；只写两个调用方指定的 marker 文件，不访问注册表等系统状态。
    Add-Type -AssemblyName System.Windows.Forms
    Add-Type -AssemblyName System.Drawing
    Add-Type @"
using System; using System.Runtime.InteropServices;
public class P25SelfDpi {
  [DllImport("user32.dll")] public static extern bool SetProcessDpiAwarenessContext(IntPtr value);
  [DllImport("user32.dll")] public static extern uint GetDpiForSystem();
}
"@
    [void][P25SelfDpi]::SetProcessDpiAwarenessContext([IntPtr]-4)
    $selfScale = [double][P25SelfDpi]::GetDpiForSystem() / 96.0
    if ($selfScale -le 0.0) { $selfScale = 1.0 }
    $px = { param([double]$v) [int][Math]::Round($v * $selfScale) }
    $form = [System.Windows.Forms.Form]::new()
    $form.Text = '选择 .runba 插件包'
    $form.AutoScaleMode = [System.Windows.Forms.AutoScaleMode]::None
    $form.ClientSize = [System.Drawing.Size]::new((& $px 520), (& $px 300))
    $form.StartPosition = [System.Windows.Forms.FormStartPosition]::Manual
    $form.Location = [System.Drawing.Point]::new((& $px 40), (& $px 40))
    $form.BackColor = [System.Drawing.Color]::FromArgb(27, 42, 65)
    $label = [System.Windows.Forms.Label]::new()
    $label.Text = 'P25 自测窗口 · 私有桌面'
    $label.ForeColor = [System.Drawing.Color]::White
    $label.Location = [System.Drawing.Point]::new((& $px 28), (& $px 28))
    $label.AutoSize = $true
    $textBox = [System.Windows.Forms.TextBox]::new()
    $textBox.Name = 'FilePath'
    $textBox.Location = [System.Drawing.Point]::new((& $px 28), (& $px 78))
    $textBox.Size = [System.Drawing.Size]::new((& $px 440), (& $px 28))
    $clickButton = [System.Windows.Forms.Button]::new()
    $clickButton.Text = '点我'
    $clickButton.Location = [System.Drawing.Point]::new((& $px 28), (& $px 140))
    $clickButton.Size = [System.Drawing.Size]::new((& $px 120), (& $px 34))
    $clickButton.Add_Click({
        try { [System.IO.File]::WriteAllText($ClickMarker, 'clicked') } catch { }
    })
    $dialogButton = [System.Windows.Forms.Button]::new()
    $dialogButton.Text = '打开'
    $dialogButton.Location = [System.Drawing.Point]::new((& $px 170), (& $px 140))
    $dialogButton.Size = [System.Drawing.Size]::new((& $px 120), (& $px 34))
    $dialogButton.Add_Click({
        try { [System.IO.File]::WriteAllText($DialogMarker, $textBox.Text) } catch { }
        $form.Close()
    })
    $form.Add_MouseClick({
        param($sender, $eventArgs)
        try { [System.IO.File]::WriteAllText($ClickMarker, "clicked:$($eventArgs.X),$($eventArgs.Y)") } catch { }
    })
    $form.Controls.AddRange(@($label, $textBox, $clickButton, $dialogButton))
    $timer = [System.Windows.Forms.Timer]::new()
    $timer.Interval = 25000
    $timer.Add_Tick({ $timer.Stop(); $form.Close() })
    $timer.Start()
    [System.Windows.Forms.Application]::Run($form)
    exit 0
}

. (Join-Path $PSScriptRoot 'lib\native.ps1')
. (Join-Path $PSScriptRoot 'lib\common.ps1')

$script:SelfChecks = [System.Collections.Generic.List[object]]::new()

# 定位主仓根目录：从脚本向上查找 Cargo.toml 与桌面 crate，供读取开发的测试市场/权限目录。
function Resolve-SelfRepoRoot {
    param([string]$Explicit)
    if ($Explicit -ne '') { return (Resolve-Path -LiteralPath $Explicit).Path }
    $cursor = $PSScriptRoot
    for ($i = 0; $i -lt 8; $i++) {
        if ((Test-Path -LiteralPath (Join-Path $cursor 'Cargo.toml')) -and (Test-Path -LiteralPath (Join-Path $cursor 'crates\desktop\Cargo.toml'))) {
            return (Resolve-Path -LiteralPath $cursor).Path
        }
        $parent = Split-Path -Parent $cursor
        if ($parent -eq $cursor) { break }
        $cursor = $parent
    }
    throw '无法定位主仓根目录：请通过 -RepoRoot 指定'
}

# 自测检查记录：只写自测清单，不影响正式验收报告状态。
function Add-SelfCheck {
    param([string]$Name, [bool]$Pass, [string]$Detail)
    $entry = [ordered]@{ name = $Name; pass = $Pass; detail = $Detail }
    $script:SelfChecks.Add($entry)
    Write-Host ("P25e-selftest [{0}] {1}：{2}" -f $(if ($Pass) { 'PASS' } else { 'FAIL' }), $Name, $Detail)
}

# 生成包含指定条目的测试 ZIP；只用于验证安全解包正反样本。
function New-SelfTestZip {
    param([string]$Path, [hashtable]$Files)
    $archive = [System.IO.Compression.ZipFile]::Open($Path, [System.IO.Compression.ZipArchiveMode]::Create)
    try {
        foreach ($name in $Files.Keys) {
            $entry = $archive.CreateEntry($name)
            $stream = $entry.Open()
            try {
                if ($Files[$name] -is [byte[]]) {
                    $bytes = [byte[]]$Files[$name]
                } else {
                    $bytes = [System.Text.Encoding]::UTF8.GetBytes([string]$Files[$name])
                }
                if ($null -ne $bytes -and $bytes.Length -gt 0) { $stream.Write($bytes, 0, $bytes.Length) }
            } finally { $stream.Dispose() }
        }
    } finally { $archive.Dispose() }
}

# 生成最小 PE64 文件头样本；只用于静态架构校验自测，不执行该文件。
function New-SelfTestPe64Bytes {
    $bytes = [byte[]]::new(0x80)
    $bytes[0] = 0x4D
    $bytes[1] = 0x5A
    [BitConverter]::GetBytes([int]0x40).CopyTo($bytes, 0x3C)
    $bytes[0x40] = 0x50
    $bytes[0x41] = 0x45
    $bytes[0x42] = 0x00
    $bytes[0x43] = 0x00
    [BitConverter]::GetBytes([uint16]0x8664).CopyTo($bytes, 0x44)
    return ,$bytes
}

$exitCode = 1
$runDir = $null
$desktop = $null
$hostProc = $null
$startedUtc = Get-UtcNowText
try {
    Initialize-RunbaNative
    $repo = Resolve-SelfRepoRoot -Explicit $RepoRoot
    $runId = 'selftest-' + [DateTime]::UtcNow.ToString('yyyyMMddHHmmss', $script:RunbaP25Invariant) + '-pid' + $PID
    $runDir = Join-Path $repo "target\p25\$runId"
    New-Item -ItemType Directory -Force -Path $runDir | Out-Null
    $reportPath = if ($Report -ne '') { [System.IO.Path]::GetFullPath($Report) } else { Join-Path $repo 'target\p25\selftest-report.json' }
    $desktopBefore = [RunbaP25.Native]::GetCurrentDesktopName()
    Write-Host "P25e 自测目录：$runDir"

    # 1. 静态语法检查：run.ps1、lib、自测脚本均可被 PowerShell 7 解析。
    $parseTargets = @(
        (Join-Path $PSScriptRoot 'run.ps1'),
        (Join-Path $PSScriptRoot 'selftest.ps1'),
        (Join-Path $PSScriptRoot 'lib\common.ps1'),
        (Join-Path $PSScriptRoot 'lib\launcher-ux.ps1'),
        (Join-Path $PSScriptRoot 'lib\native.ps1')
    )
    $parseErrors = @()
    foreach ($file in $parseTargets) {
        $tokens = $null
        $errors = $null
        [void][System.Management.Automation.Language.Parser]::ParseFile($file, [ref]$tokens, [ref]$errors)
        foreach ($err in @($errors)) { $parseErrors += "$([System.IO.Path]::GetFileName($file)):$($err.Extent.StartLineNumber) $($err.Message)" }
    }
    Add-SelfCheck -Name 'powershell_syntax_parse' -Pass ($parseErrors.Count -eq 0) -Detail $(if ($parseErrors.Count -eq 0) { "files=$($parseTargets.Count) errors=0" } else { $parseErrors -join '; ' })
    $runText = [System.IO.File]::ReadAllText((Join-Path $PSScriptRoot 'run.ps1'), [System.Text.Encoding]::UTF8)
    $inlineIfAllowed = ($runText -notmatch '-Status\s*\(if')
    Add-SelfCheck -Name 'static_script_expression_check' -Pass $inlineIfAllowed -Detail "run.ps1NoInvalidInlineIf=$inlineIfAllowed"

    # 6b. 参数绑定保护：脚本作用域同名变量初始化不得覆盖 param 传入值。
    $paramNames = @('RepoRoot', 'ArtifactsDir', 'InstallDir', 'PortableZip', 'TestMarketZip', 'Report', 'EvidenceDir', 'ArtifactsMode', 'RendererMode', 'PythonExe', 'Shortcut', 'StatusTimeoutSeconds', 'KeepTemp', 'AllowScreenshotGap', 'SkipHostUninstall')
    $beforeFirstFunction = ($runText -split '(?m)^\s*function\s+', 2)[0]
    $clobbered = @()
    foreach ($pname in $paramNames) {
        $pattern = '(?m)^\s*\$script:' + [regex]::Escape($pname) + '\s*=\s*([^\r\n]+)$'
        foreach ($match in [regex]::Matches($beforeFirstFunction, $pattern)) {
            $rhs = $match.Groups[1].Value.Trim()
            $samePlain = '$' + $pname
            $sameScoped = '$script:' + $pname
            if ($rhs -ne $samePlain -and $rhs -ne $sameScoped) { $clobbered += $pname }
        }
    }
    $paramSafe = ($clobbered.Count -eq 0)
    Add-SelfCheck -Name 'parameter_binding_not_clobbered' -Pass $paramSafe -Detail "clobberedParams=$($clobbered -join ',')"

    # 2. 受保护路径拒绝：系统目录与生产数据目录不得作为输入。
    $blockedOk = $false
    try {
        [void](Assert-IsolatedInputPath -Path $env:SystemRoot -Label '自测系统目录' -RepoRoot $repo)
    } catch { $blockedOk = $true }
    $allowedOk = $false
    try {
        $allowed = Assert-IsolatedInputPath -Path $runDir -Label '自测临时目录' -RepoRoot $repo
        $allowedOk = ($allowed -eq (Resolve-Path -LiteralPath $runDir).Path)
    } catch { $allowedOk = $false }
    Add-SelfCheck -Name 'protected_input_paths_rejected' -Pass ($blockedOk -and $allowedOk) -Detail "systemRootRejected=$blockedOk tempDirAccepted=$allowedOk"

    # 3. 安全解包：拒绝 ../ 穿越与反斜杠，正常 ZIP 可解包且哈希一致。
    $badZip = Join-Path $runDir 'bad-path.zip'
    New-SelfTestZip -Path $badZip -Files @{ '../escape.txt' = 'escape' }
    $badRejected = $false
    $badDetail = ''
    try {
        [void](Expand-ZipSafe -ZipPath $badZip -Destination (Join-Path $runDir 'bad-out'))
    } catch {
        $badRejected = $true
        $badDetail = $_.Exception.Message
    }
    $backslashZip = Join-Path $runDir 'bad-backslash.zip'
    New-SelfTestZip -Path $backslashZip -Files @{ 'dir\file.txt' = 'x' }
    $backslashRejected = $false
    try { [void](Expand-ZipSafe -ZipPath $backslashZip -Destination (Join-Path $runDir 'bad-backslash-out')) } catch { $backslashRejected = $true }
    $goodZip = Join-Path $runDir 'good.zip'
    New-SelfTestZip -Path $goodZip -Files @{ 'a/b.txt' = 'hello-p25' }
    $goodOut = Join-Path $runDir 'good-out'
    [void](Expand-ZipSafe -ZipPath $goodZip -Destination $goodOut)
    $goodHashOk = (Test-Path -LiteralPath (Join-Path $goodOut 'a\b.txt') -PathType Leaf) -and ((Get-Sha256Hex (Join-Path $goodOut 'a\b.txt')) -eq (Get-BytesSha256Hex ([System.Text.Encoding]::UTF8.GetBytes('hello-p25'))))
    Add-SelfCheck -Name 'safe_zip_extraction' -Pass ($badRejected -and $backslashRejected -and $goodHashOk) -Detail "traversalRejected=$badRejected backslashRejected=$backslashRejected goodExtractedHash=$goodHashOk badDetail=$badDetail"

    # 4. 测试市场真实 ZIP 布局校验（只读取 dist/developer，不运行成品）。
    $marketZip = Join-Path $repo 'dist\developer\runba-offline-test-market-0.1.0.zip'
    $marketOk = $false
    $marketDetail = ''
    if (Test-Path -LiteralPath $marketZip -PathType Leaf) {
        $market = Expand-And-ValidateTestMarketZip -ZipPath $marketZip -ExtractDir (Join-Path $runDir 'market')
        $marketOk = ($market.packages.Count -eq 6) -and ($market.sequence -ge $script:RunbaP25MinimumMarketSequence) -and ($market.keyIdHex -eq 'D5BE4E41EF38FB79')
        $marketDetail = "sequence=$($market.sequence) keyId=$($market.keyIdHex) packages=$($market.packages.Count) catalogSha256=$($market.catalogSha256) digest=$($market.digest)"
    } else {
        $marketDetail = "未找到 dist/developer 测试市场 ZIP：$marketZip"
    }
    Add-SelfCheck -Name 'test_market_snapshot_layout' -Pass $marketOk -Detail $marketDetail

    # 5. 第三方夹具包结构：v1/v2/v3-bad 均可打包为白名单 ZIP 且清单版本正确。
    $fixtureOk = $true
    $fixtureDetails = @()
    foreach ($variant in @(@{ name = 'v1'; version = '1.0.0' }, @{ name = 'v2'; version = '2.0.0' }, @{ name = 'v3-bad'; version = '3.0.0' })) {
        try {
            $pkg = Build-ThirdPartyPackage -FixturesRoot (Join-Path $PSScriptRoot 'fixtures\thirdparty') -Variant $variant.name -DestinationDir (Join-Path $runDir 'packages') -FileName "$($variant.name).runba"
            $entries = @(Get-ZipEntryList -ZipPath $pkg.path | ForEach-Object { $_.name } | Sort-Object)
            if (($entries -join ',') -ne 'dist/main.js,plugin.json,README.md') { throw "条目不符：$($entries -join ',')" }
            $inspectDir = Join-Path $runDir "inspect-$($variant.name)"
            [void](Expand-ZipSafe -ZipPath $pkg.path -Destination $inspectDir)
            $manifest = Read-JsonRetry (Join-Path $inspectDir 'plugin.json')
            if ([string]$manifest.version -ne $variant.version -or [string]$manifest.id -ne 'dev.runba.p25.thirdparty') { throw "清单版本/ID 不符：$($manifest.id)@$($manifest.version)" }
            $fixtureDetails += "$($variant.name)=ok($($pkg.sha256.Substring(0,12)))"
        } catch {
            $fixtureOk = $false
            $fixtureDetails += "$($variant.name)=ERR:$($_.Exception.Message)"
        }
    }
    Add-SelfCheck -Name 'thirdparty_fixture_packages' -Pass $fixtureOk -Detail ($fixtureDetails -join '; ')

    # 5b. 便携 ZIP 静态校验：使用最小 PE64 头样本，不依赖或运行旧 Release。
    $peBytes = New-SelfTestPe64Bytes
    $peHash = Get-BytesSha256Hex $peBytes
    $portableSha = (@("runba.exe", "runba-script-worker.exe", "runba-plugin-host.exe") | ForEach-Object { "$peHash  $_" }) -join "`n"
    $portableZip = Join-Path $runDir 'portable-selftest.zip'
    New-SelfTestZip -Path $portableZip -Files @{
        'runba.exe' = $peBytes
        'runba-script-worker.exe' = $peBytes
        'runba-plugin-host.exe' = $peBytes
        'Runba.portable' = [byte[]]@()
        'README.txt' = 'selftest'
        'SHA256SUMS.txt' = $portableSha
    }
    $portableOk = $false
    $portableDetail = ''
    try {
        $pInfo = Expand-And-ValidatePortableZip -ZipPath $portableZip -ExtractDir (Join-Path $runDir 'portable-out')
        $portableOk = (@($pInfo.binaries).Count -eq 3) -and ($pInfo.markerLength -eq 0)
        $portableDetail = "entries=$($pInfo.entries.Count) binaries=$(@($pInfo.binaries).Count)"
    } catch {
        $portableDetail = "ERR:$($_.Exception.Message)"
    }
    $badPortable = Join-Path $runDir 'portable-bad-marker.zip'
    New-SelfTestZip -Path $badPortable -Files @{
        'runba.exe' = $peBytes
        'runba-script-worker.exe' = $peBytes
        'runba-plugin-host.exe' = $peBytes
        'Runba.portable' = 'not-empty'
        'README.txt' = 'selftest'
        'SHA256SUMS.txt' = $portableSha
    }
    $badMarkerRejected = $false
    try { [void](Expand-And-ValidatePortableZip -ZipPath $badPortable -ExtractDir (Join-Path $runDir 'portable-bad-out')) } catch { $badMarkerRejected = $true }
    Add-SelfCheck -Name 'portable_zip_layout_validation' -Pass ($portableOk -and $badMarkerRejected) -Detail "$portableDetail badMarkerRejected=$badMarkerRejected"

    # 5c. 授权摘要计算：runtime 权限必须显式 runtime_granted，禁用后有效权限清空。
    $authRuntimeBases = @('clipboard.read', 'clipboard.watch', 'files.open', 'files.save')
    $authRecord = [pscustomobject]@{
        state = 'active'
        manifest = [pscustomobject]@{ permissions = @('clipboard.read', 'clipboard.watch', 'clipboard.write') }
        authorization = [pscustomobject]@{
            install_approved = @('clipboard.read', 'clipboard.watch', 'clipboard.write')
            runtime_granted = @('clipboard.watch')
            revoked = @()
            epoch = 3
        }
    }
    $authSummary = Get-AuthorizationSummary -Record $authRecord -RuntimeBases $authRuntimeBases
    $activeAuthOk = (($authSummary.effectiveGranted -join ',') -eq 'clipboard.watch,clipboard.write')
    $authRecord.state = 'disabled'
    $disabledAuth = Get-AuthorizationSummary -Record $authRecord -RuntimeBases $authRuntimeBases
    $disabledAuthOk = (@($disabledAuth.effectiveGranted).Count -eq 0)
    $authDetail = "activeEffective=$($authSummary.effectiveGranted -join '+'); disabledEffective=$($disabledAuth.effectiveGranted -join '+')"
    Add-SelfCheck -Name 'authorization_summary_runtime_and_disabled' -Pass ($activeAuthOk -and $disabledAuthOk) -Detail $authDetail

    # 5d. 快捷方式夹具：校验 LinkInfo Unicode 目标与参数串数据与 P07 解析器约定一致。
    $lnkDir = Join-Path $runDir 'lnk-check'
    $lnkTarget = Join-Path $env:SystemRoot 'System32\cmd.exe'
    $lnkArgs = '/c echo P25-LNK'
    $lnkFile = [RunbaP25.Native]::WriteLnk($lnkDir, '计算器验收应用', $lnkTarget, $lnkArgs)
    $lnkB = [System.IO.File]::ReadAllBytes($lnkFile)
    $lnkOk = $false
    $lnkDetail = ''
    try {
        $hdrSize = [BitConverter]::ToUInt32($lnkB, 0)
        $lnkFlags = [BitConverter]::ToUInt32($lnkB, 20)
        $infoStart = 0x4C
        $infoSize = [BitConverter]::ToUInt32($lnkB, $infoStart)
        $infoHdr = [BitConverter]::ToUInt32($lnkB, $infoStart + 4)
        $infoFlags = [BitConverter]::ToUInt32($lnkB, $infoStart + 8)
        $uBase = [BitConverter]::ToUInt32($lnkB, $infoStart + 28)
        $uSuffix = [BitConverter]::ToUInt32($lnkB, $infoStart + 32)
        $targetRaw = [System.Text.Encoding]::Unicode.GetString($lnkB, $infoStart + [int]$uBase, [int]($uSuffix - $uBase))
        $decodedTarget = $targetRaw.TrimEnd([char]0)
        $strStart = $infoStart + [int]$infoSize
        $argCount = [BitConverter]::ToUInt16($lnkB, $strStart)
        $decodedArgs = [System.Text.Encoding]::Unicode.GetString($lnkB, $strStart + 2, [int]$argCount * 2)
        $lnkOk = ($hdrSize -eq 0x4C) -and ($lnkFlags -eq 0xA2) -and ($infoHdr -eq 0x24) -and ($infoFlags -eq 1) -and ($uBase -eq 0x24) -and ($decodedTarget -eq $lnkTarget) -and ($decodedArgs -eq $lnkArgs)
        $lnkDetail = "targetMatch=$($decodedTarget -eq $lnkTarget) argsMatch=$($decodedArgs -eq $lnkArgs) infoSize=$infoSize"
    } catch {
        $lnkDetail = "ERR:$($_.Exception.Message)"
    }
    Add-SelfCheck -Name 'shortcut_fixture_layout' -Pass $lnkOk -Detail $lnkDetail

    # 6. SQLite 只读状态读取：构造隔离库并读取 launcher.state.v1。
    $stateIsolated = Join-Path $runDir 'state-test'
    $stateData = Join-Path $stateIsolated 'runba-test\data'
    New-Item -ItemType Directory -Force -Path $stateData | Out-Null
    $stateDb = Join-Path $stateData 'runba.sqlite3'
    $stateJson = '{"version":1,"aliases":{},"pinnedIds":["app:selftest"],"recentIds":["app:selftest"],"history":[{"id":"app:selftest","query":"test"}]}'
    $pyCode = @'
import json, sqlite3, sys
db, value = sys.argv[1], sys.argv[2]
conn = sqlite3.connect(db)
conn.execute("CREATE TABLE settings (namespace TEXT NOT NULL, key TEXT NOT NULL, value_json TEXT NOT NULL, updated_at_ms INTEGER NOT NULL, PRIMARY KEY (namespace, key))")
conn.execute("INSERT INTO settings(namespace,key,value_json,updated_at_ms) VALUES (?,?,?,?)", ("app", "launcher.state.v1", value, 1))
conn.commit(); conn.close()
'@
    $pyArgs = @('-c', $pyCode, $stateDb, $stateJson)
    $pyRes = Invoke-ExternalCapture -FilePath (Get-Command python -ErrorAction Stop).Source -Arguments $pyArgs -TimeoutMs 15000
    $state = if ($pyRes.exitCode -eq 0) { Read-LauncherState -RepoRoot $repo -IsolatedRoot $stateIsolated -PythonExe ((Get-Command python -ErrorAction Stop).Source) } else { $null }
    $stateReadOk = ($pyRes.exitCode -eq 0) -and ($null -ne $state) -and (@($state.pinnedIds) -contains 'app:selftest') -and (@($state.history).Count -eq 1)
    Add-SelfCheck -Name 'sqlite_state_reader' -Pass $stateReadOk -Detail "pythonExit=$($pyRes.exitCode) pinned=$(if ($null -ne $state) { @($state.pinnedIds) -join ',' } else { 'null' }) historyCount=$(if ($null -ne $state) { @($state.history).Count } else { 0 })"
    $historyNoQuery = [pscustomobject]@{ id = 'plugin:runba.calculator:worksheet' }
    $historyWithQuery = [pscustomobject]@{ id = 'plugin:runba.calculator:worksheet'; query = '0.1 + 0.2' }
    $historyQuerySafe = ((Get-HistoryQueryText -Event $historyNoQuery) -eq '') -and
        ((Get-HistoryQueryText -Event $historyWithQuery) -eq '0.1 + 0.2') -and
        ((Get-HistoryQueryText -Event $null) -eq '')
    Add-SelfCheck -Name 'history_query_missing_field_strict_safe' -Pass $historyQuerySafe -Detail "missingFieldReturnsEmpty=$((Get-HistoryQueryText -Event $historyNoQuery) -eq '') queryRead=$((Get-HistoryQueryText -Event $historyWithQuery)) nullSafe=$((Get-HistoryQueryText -Event $null) -eq '')"

    # 7. 私有桌面合成窗口：验证 Job、窗口枚举、消息点击、PrintWindow 截图与原生对话框填写。
    $desktopName = 'RunbaP25SelfTest-' + $PID + '-' + [Guid]::NewGuid().ToString('N').Substring(0, 8)
    $desktop = [RunbaP25.Native]::CreatePrivateDesktop($desktopName)
    $clickMarker = Join-Path $runDir 'click-marker.txt'
    $dialogMarker = Join-Path $runDir 'dialog-marker.txt'
    $childStdout = Join-Path $runDir 'child.stdout.log'
    $childStderr = Join-Path $runDir 'child.stderr.log'
    $pwshExe = (Get-Process -Id $PID).Path
    $childArgs = @('-NoProfile', '-File', (Join-Path $PSScriptRoot 'selftest.ps1'), '-SyntheticChild', '-ClickMarker', $clickMarker, '-DialogMarker', $dialogMarker)
    $hostProc = [RunbaP25.Native]::LaunchOnDesktop($desktopName, $pwshExe, [string[]]$childArgs, $PSScriptRoot, $childStdout, $childStderr)
    $window = $null
    $deadline = (Get-MonotonicSeconds) + 15
    while ((Get-MonotonicSeconds) -lt $deadline) {
        $windows = @($desktop.GetWindows([uint32]$hostProc.HostPid, $true))
        foreach ($candidate in $windows) {
            if ($candidate.Title -eq '选择 .runba 插件包' -and $candidate.ClientWidth -gt 100) { $window = $candidate; break }
        }
        if ($null -ne $window) { break }
        Start-Sleep -Milliseconds 150
    }
    $windowOk = ($null -ne $window) -and ($window.ClientWidth -ge 500) -and ($window.ClientHeight -ge 250)
    Add-SelfCheck -Name 'private_desktop_window_enumeration' -Pass $windowOk -Detail $(if ($null -ne $window) { "pid=$($window.Pid) title=$($window.Title) class=$($window.ClassName) client=$($window.ClientWidth)x$($window.ClientHeight) scale=$($window.Scale) currentDesktop=$([RunbaP25.Native]::GetCurrentDesktopName())" } else { "未找到合成窗口；当前桌面=$([RunbaP25.Native]::GetCurrentDesktopName())" })

    if ($windowOk) {
        $shotManifest = [System.Collections.Generic.List[object]]::new()
        $shot = Save-WindowScreenshot -Window $window -Directory (Join-Path $runDir 'screenshots') -Name 'synthetic-window.png' -Scenario 'selftest-synthetic-window' -Manifest $shotManifest
        Add-SelfCheck -Name 'private_desktop_window_capture' -Pass ([bool]$shot.pass) -Detail "pass=$($shot.pass) sha256=$($shot.sha256) size=$($shot.width)x$($shot.height) unique=$($shot.uniqueColors) content=$($shot.contentRatio) method=$($shot.method) error=$($shot.error)"

        # 点击自测窗口空白区域（逻辑坐标 350,220），marker 记录抬起时的客户区物理坐标，
        # 用于验证按下/抬起 lParam 一致（GPUI 用抬起坐标判定点击命中）。
        $expectedClick = "clicked:$([int][Math]::Round(350.0 * $window.Scale)),$([int][Math]::Round(220.0 * $window.Scale))"
        Invoke-WindowClick -Window $window -LogicalX 350.0 -LogicalY 220.0
        $clicked = Wait-Until -Condition {
            (Test-Path -LiteralPath $clickMarker -PathType Leaf) -and ([System.IO.File]::ReadAllText($clickMarker, [System.Text.Encoding]::UTF8) -eq $expectedClick)
        } -TimeoutSeconds 5 -Label '合成窗口点击'
        $clickedText = if (Test-Path -LiteralPath $clickMarker -PathType Leaf) { [System.IO.File]::ReadAllText($clickMarker, [System.Text.Encoding]::UTF8) } else { '' }
        Add-SelfCheck -Name 'window_message_mouse_click' -Pass $clicked -Detail "markerExists=$clicked marker=$clickedText expected=$expectedClick path=$clickMarker"

        # 原生对话框填写：向标题含“选择”的合成窗口文本框写路径并点击“打开”按钮。
        $chosenPath = Join-Path $runDir 'chosen-thirdparty.runba'
        $detail = ''
        $submitted = $false
        $submitDeadline = (Get-MonotonicSeconds) + 5
        while ((Get-MonotonicSeconds) -lt $submitDeadline) {
            $detail = ''
            $submitted = [RunbaP25.Native]::TrySubmitFileDialog($desktop, [uint32]$hostProc.HostPid, $chosenPath, [ref]$detail)
            if ($submitted) { break }
            Start-Sleep -Milliseconds 150
        }
        $dialogOk = Wait-Until -Condition {
            (Test-Path -LiteralPath $dialogMarker -PathType Leaf) -and ([System.IO.File]::ReadAllText($dialogMarker, [System.Text.Encoding]::UTF8) -eq $chosenPath)
        } -TimeoutSeconds 5 -Label '合成对话框提交'
        Add-SelfCheck -Name 'native_file_dialog_fill_and_submit' -Pass ($submitted -and $dialogOk) -Detail "submitted=$submitted dialogMarkerMatches=$dialogOk detail=$detail"
    } else {
        Add-SelfCheck -Name 'private_desktop_window_capture' -Pass $false -Detail '窗口未创建，无法测试截图'
        Add-SelfCheck -Name 'window_message_mouse_click' -Pass $false -Detail '窗口未创建，无法测试点击'
        Add-SelfCheck -Name 'native_file_dialog_fill_and_submit' -Pass $false -Detail '窗口未创建，无法测试对话框'
    }

    # 收尾并核对 Job 无残留、桌面未切换。
    if ($null -ne $hostProc) {
        $exit = $hostProc.WaitForExit(8000)
        if (-not $exit.Exited) { [void]$hostProc.TerminateJob(); [void]$hostProc.WaitForExit(4000) }
        $jobPids = @()
        try { $jobPids = @($hostProc.QueryJobPids() | ForEach-Object { [uint32]$_ }) } catch { }
        $close = $hostProc.CloseResources()
        $jobOk = ($jobPids.Count -eq 0) -and $close.AllClosed
        Add-SelfCheck -Name 'job_and_handle_cleanup' -Pass $jobOk -Detail "childExited=$($exit.Exited) jobPids=$($jobPids -join ',') handlesClosed=$($close.AllClosed)"
        $hostProc = $null
    }
    $desktopClosed = $desktop.Close()
    $desktop = $null
    $desktopAfter = [RunbaP25.Native]::GetCurrentDesktopName()
    $desktopOk = $desktopClosed -and ($desktopAfter -eq $desktopBefore)
    Add-SelfCheck -Name 'private_desktop_closed_current_desktop_unchanged' -Pass $desktopOk -Detail "closed=$desktopClosed before=$desktopBefore after=$desktopAfter"

    $failed = @($script:SelfChecks | Where-Object { $_.pass -ne $true })
    $exitCode = if ($failed.Count -eq 0) { 0 } else { 1 }
    $reportObject = [ordered]@{
        schemaVersion = 1
        kind = 'runba-windows-p25e-selftest'
        task = 'P25e'
        pass = ($failed.Count -eq 0)
        startedUtc = $startedUtc
        finishedUtc = Get-UtcNowText
        repoRoot = $repo
        runDir = $runDir
        privateDesktop = $desktopName
        checks = @($script:SelfChecks)
        failed = @($failed | ForEach-Object { $_.name })
    }
    Write-JsonFile -Path $reportPath -Value $reportObject
    Write-Host "P25e 自测报告：$reportPath"
} catch {
    Add-SelfCheck -Name 'selftest_aborted' -Pass $false -Detail "$($_.Exception.Message)；$($_.ScriptStackTrace)"
    $failed = @($script:SelfChecks | Where-Object { $_.pass -ne $true })
    $exitCode = 1
} finally {
    if ($null -ne $hostProc) {
        try { if ($hostProc.HostAlive()) { [void]$hostProc.TerminateJob(); [void]$hostProc.WaitForExit(3000) } } catch { }
        try { [void]$hostProc.CloseResources() } catch { }
    }
    if ($null -ne $desktop) { try { [void]$desktop.Close() } catch { } }
    if ($runDir -and -not $KeepTemp -and (Test-Path -LiteralPath $runDir)) {
        [void](Remove-DirectoryStrict -Path $runDir)
    }
}
exit $exitCode
