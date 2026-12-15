# @author kongweiguang
# Runba P25a Windows .runba 打开方式静态与隔离负测。
# 只读取 packaging/windows/runba.iss 与 files/README.txt，并在临时目录编译检查脚本语法；
# 不安装到系统、不写注册表、不启动桌面/安装包、不触碰 dist 或 target/soak。

[CmdletBinding()]
param()

#requires -Version 7.0
Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'

$script:Results = [System.Collections.Generic.List[object]]::new()

# 记录单项静态/负测结果并打印，失败保留具体原因。
function Add-Check([string]$Name, [bool]$Pass, [string]$Detail) {
    $script:Results.Add([ordered]@{ name = $Name; pass = $Pass; detail = $Detail })
    $tag = if ($Pass) { 'PASS' } else { 'FAIL' }
    Write-Host "[$tag] $Name - $Detail"
}

# 校验 runba.iss 与 README 的 .runba 打开方式注册契约；返回错误列表，供实际文件与负向变异共用。
function Test-AssociationContract([string]$IssContent, [string]$ReadmeContent) {
    $errors = [System.Collections.Generic.List[string]]::new()
    $entries = @()
    # 解析函数使用当前 $IssPath；负测时临时写入内容前先由调用方切换变量，不在此修改真实文件。
    $lines = $IssContent -split "`r?`n"
    $inRegistry = $false
    $parsed = [System.Collections.Generic.List[object]]::new()
    $idx = 0
    foreach ($line in $lines) {
        $trim = $line.Trim()
        if ($trim -match '^\[(.+)\]$') { $inRegistry = ($Matches[1] -eq 'Registry'); $idx++; continue }
        if (-not $inRegistry) { $idx++; continue }
        $idx++
        if ($trim -eq '' -or $trim.StartsWith(';')) { continue }
        $root = if ($line -match 'Root:\s*([^;]+);') { $Matches[1].Trim() } else { '' }
        $subkey = if ($line -match 'Subkey:\s*"([^"]*)"') { $Matches[1] } else { '' }
        $valueType = if ($line -match 'ValueType:\s*([A-Za-z]+)') { $Matches[1] } else { '' }
        $valueName = if ($line -match 'ValueName:\s*"((?:[^"]|"")*)"') { $Matches[1].Replace('""', '"') } else { $null }
        $valueData = if ($line -match 'ValueData:\s*"((?:[^"]|"")*)"') { $Matches[1].Replace('""', '"') } else { $null }
        $flags = if ($line -match 'Flags:\s*([^;]+);?') { $Matches[1].Trim() } else { '' }
        $check = if ($line -match 'Check:\s*([^;]+);?') { $Matches[1].Trim() } else { '' }
        $parsed.Add([pscustomobject]@{
            order = $idx; raw = $line; root = $root; subkey = $subkey; valueType = $valueType
            valueName = $valueName; valueData = $valueData; flags = $flags; check = $check
        })
    }
    $entries = @($parsed)

    # 所有注册表条目都必须仅真实模式执行，保证便携与测试模式完全不触碰注册表。
    foreach ($entry in $entries) {
        if ($entry.check -ne 'IsRealMode') { $errors.Add("注册表条目缺少 Check: IsRealMode：$($entry.subkey)") }
        if ($entry.root -ne 'HKCU') { $errors.Add("文件关联只允许 HKCU，实际 $($entry.root)：$($entry.subkey)") }
        if ($entry.raw -match 'UserChoice') { $errors.Add("禁止写入或清理 UserChoice：$($entry.raw)") }
        $flagList = @($entry.flags -split '\s+' | Where-Object { $_ -ne '' })
        if ($flagList -contains 'uninsclearonly') { $errors.Add("禁止使用 uninsclearonly：$($entry.raw)") }
    }
    if ($IssContent -match '(?m)^ChangesAssociations\s*=\s*yes\s*$') {
        $errors.Add('ChangesAssociations 不得为 yes（测试模式或真实模式都不应触发全系统关联广播）')
    }
    if ($IssContent -notmatch '(?m)^ChangesAssociations\s*=\s*no\s*$') { $errors.Add('缺少 ChangesAssociations=no') }

    # .runba 只能登记 OpenWithProgids；禁止写 .runba 默认值、shell 命令或其它默认处理。
    $dotRunbaEntries = @($entries | Where-Object { $_.subkey -eq 'Software\Classes\.runba' })
    foreach ($e in $dotRunbaEntries) {
        if ($e.valueType -ne '' -or $e.valueName -ne $null) {
            $errors.Add('禁止给 .runba 根键写默认值/值项（会覆盖默认打开方式）')
        }
        if ($e.flags -notmatch 'uninsdeletekeyifempty') { $errors.Add('.runba 键只能使用 uninsdeletekeyifempty 清理') }
        if ($e.flags -match '\buninsdeletekey\b') { $errors.Add('禁止对 .runba 使用 uninsdeletekey（会删除其他程序或用户选择）') }
    }
    $openWithEntries = @($entries | Where-Object { $_.subkey -eq 'Software\Classes\.runba\OpenWithProgids' })
    $progValue = @($openWithEntries | Where-Object { $_.valueName -eq 'Runba.runba' })
    if ($progValue.Count -ne 1) {
        $errors.Add('缺少 .runba\OpenWithProgids 的 Runba.runba 值')
    }
    else {
        if ($progValue[0].flags -notmatch 'uninsdeletevalue') { $errors.Add('OpenWithProgids 的 Runba.runba 必须 uninsdeletevalue') }
        if ($progValue[0].valueData -ne '') { $errors.Add('OpenWithProgids 的 Runba.runba 值数据应为空（仅登记 ProgID）') }
    }
    $openWithKey = @($openWithEntries | Where-Object { $_.valueType -eq '' -and $_.flags -match 'uninsdeletekeyifempty' })
    if ($openWithKey.Count -ne 1) { $errors.Add('缺少 OpenWithProgids 的 uninsdeletekeyifempty 清理条目') }
    $dotRunbaKey = @($dotRunbaEntries | Where-Object { $_.valueType -eq '' -and $_.flags -match 'uninsdeletekeyifempty' })
    if ($dotRunbaKey.Count -ne 1) { $errors.Add('缺少 .runba 的 uninsdeletekeyifempty 清理条目') }
    if (($progValue.Count -eq 1) -and ($openWithKey.Count -eq 1) -and ($dotRunbaKey.Count -eq 1)) {
        if (-not (($dotRunbaKey[0].order -lt $openWithKey[0].order) -and ($openWithKey[0].order -lt $progValue[0].order))) {
            $errors.Add('.runba 键/OpenWithProgids 键/值安装条目顺序必须由外到内（Inno 卸载逆序后先删值再逐层删空键）')
        }
    }

    # 自建 ProgID：默认值/图标/打开命令均带 uninsdeletekey，命令严格为 "<app>\runba.exe" "%1"。
    $progIdDefault = @($entries | Where-Object { $_.subkey -eq 'Software\Classes\Runba.runba' -and $_.valueName -eq '' })
    if ($progIdDefault.Count -ne 1 -or $progIdDefault[0].flags -notmatch 'uninsdeletekey') { $errors.Add('Runba.runba ProgID 默认值或 uninsdeletekey 缺失') }
    $progIdIcon = @($entries | Where-Object { $_.subkey -eq 'Software\Classes\Runba.runba\DefaultIcon' -and $_.valueName -eq '' })
    if ($progIdIcon.Count -ne 1 -or $progIdIcon[0].valueData -ne '{app}\Runba.ico') { $errors.Add('Runba.runba DefaultIcon 未指向 {app}\\Runba.ico') }
    $expectedCommand = '"{app}\runba.exe" "%1"'
    $progCommand = @($entries | Where-Object { $_.subkey -eq 'Software\Classes\Runba.runba\shell\open\command' -and $_.valueName -eq '' })
    if ($progCommand.Count -ne 1) { $errors.Add('缺少 Runba.runba shell open command') }
    else {
        if ($progCommand[0].valueData -ne $expectedCommand) { $errors.Add("Runba.runba 打开命令不符：实测 [$($progCommand[0].valueData)]") }
        if ($progCommand[0].flags -notmatch 'uninsdeletekey') { $errors.Add('Runba.runba 打开命令缺少 uninsdeletekey') }
        if ($progCommand[0].valueData -match '%\*|%L|%V|%U|%D|cmd(\.exe)?\b|powershell') { $errors.Add('Runba.runba 打开命令含不允许的占位符或 Shell') }
    }

    # Applications\Runba.exe 打开方式入口：只登记自身 SupportedTypes .runba，清理删除自身键。
    $appFriendly = @($entries | Where-Object { $_.subkey -eq 'Software\Classes\Applications\Runba.exe' -and $_.valueName -eq 'FriendlyAppName' })
    if ($appFriendly.Count -ne 1 -or $appFriendly[0].valueData -ne 'Runba' -or $appFriendly[0].flags -notmatch 'uninsdeletekey') {
        $errors.Add('Applications\\Runba.exe FriendlyAppName 或 uninsdeletekey 缺失')
    }
    $appSupported = @($entries | Where-Object { $_.subkey -eq 'Software\Classes\Applications\Runba.exe\SupportedTypes' -and $_.valueName -eq '.runba' })
    if ($appSupported.Count -ne 1 -or $appSupported[0].flags -notmatch 'uninsdeletevalue') {
        $errors.Add('Applications\\Runba.exe SupportedTypes .runba 缺失或缺少 uninsdeletevalue')
    }
    $appCommand = @($entries | Where-Object { $_.subkey -eq 'Software\Classes\Applications\Runba.exe\shell\open\command' -and $_.valueName -eq '' })
    if ($appCommand.Count -ne 1 -or $appCommand[0].valueData -ne $expectedCommand) {
        $errors.Add('Applications\\Runba.exe 打开命令缺失或不是 "<app>\\runba.exe" "%1"')
    }

    # Capabilities 与 RegisteredApplications：只删本程序值/键，不删除共享键或其他程序值。
    $capName = @($entries | Where-Object { $_.subkey -eq 'Software\Runba\Capabilities' -and $_.valueName -eq 'ApplicationName' })
    if ($capName.Count -ne 1 -or $capName[0].flags -notmatch 'uninsdeletekey') { $errors.Add('Capabilities ApplicationName 或 uninsdeletekey 缺失') }
    $capAssoc = @($entries | Where-Object { $_.subkey -eq 'Software\Runba\Capabilities\FileAssociations' -and $_.valueName -eq '.runba' })
    if ($capAssoc.Count -ne 1 -or $capAssoc[0].valueData -ne 'Runba.runba') { $errors.Add('Capabilities FileAssociations .runba 未指向 Runba.runba') }
    $registered = @($entries | Where-Object { $_.subkey -eq 'Software\RegisteredApplications' -and $_.valueName -eq 'Runba' })
    if ($registered.Count -ne 1 -or $registered[0].valueData -ne 'Software\Runba\Capabilities' -or $registered[0].flags -notmatch 'uninsdeletevalue') {
        $errors.Add('RegisteredApplications Runba 值缺失或清理标志不符')
    }

    # README 必须如实说明打开方式、不覆盖选择、卸载只清自身与便携/测试不写注册表。
    if ($ReadmeContent -notmatch '\.runba') { $errors.Add('README 未说明 .runba 文件打开方式') }
    if ($ReadmeContent -notmatch '不覆盖' -or $ReadmeContent -notmatch 'does not override') { $errors.Add('README 缺少不覆盖用户选择说明') }
    if ($ReadmeContent -notmatch '卸载仅删除 Runba 自己' -or $ReadmeContent -notmatch 'removes only Runba') { $errors.Add('README 缺少卸载只清本程序说明') }
    if ($ReadmeContent -notmatch '便携版与测试模式不写注册表' -or $ReadmeContent -notmatch 'portable build and test mode do not write the registry') {
        $errors.Add('README 缺少便携与测试模式不写注册表说明')
    }
    if ($ReadmeContent -match '也不修改系统环境变量或文件关联' -or $ReadmeContent -match 'or file associations') {
        $errors.Add('README 仍含“不修改文件关联”旧错误声明')
    }
    return @($errors)
}

try {
    $root = (Resolve-Path -LiteralPath (Join-Path $PSScriptRoot '..\..')).Path
    $IssPath = Join-Path $PSScriptRoot 'runba.iss'
    $readmePath = Join-Path $PSScriptRoot 'files\README.txt'
    $issText = [System.IO.File]::ReadAllText($IssPath, [System.Text.Encoding]::UTF8)
    $readmeText = [System.IO.File]::ReadAllText($readmePath, [System.Text.Encoding]::UTF8)

    $actualErrors = @(Test-AssociationContract $issText $readmeText)
    Add-Check 'windows_association_contract_static' ($actualErrors.Count -eq 0) $(if ($actualErrors.Count -eq 0) { 'runba.iss 注册表与 README 契约全部通过' } else { $actualErrors -join '；' })

    # 负向变异：仅修改内存字符串，不写任何注册表或真实文件；每个变异都必须在静态校验中被拒绝。
    $negative = @(
        @{ name = 'negative_missing_test_mode_guard'; target = 'iss'; mutate = { param($s) $s -replace 'Check: IsRealMode', '' } },
        @{ name = 'negative_userchoice_written'; target = 'iss'; mutate = { param($s) $s.Replace('Root: HKCU; Subkey: "Software\Classes\Runba.runba";', "Root: HKCU; Subkey: `"Software\Microsoft\Windows\CurrentVersion\Explorer\FileExts\.runba\UserChoice`"; ValueType: string; ValueName: `"ProgId`"; ValueData: `"Runba.runba`"; Flags: uninsdeletevalue; Check: IsRealMode`nRoot: HKCU; Subkey: `"Software\Classes\Runba.runba`";") } },
        @{ name = 'negative_open_command_wildcard'; target = 'iss'; mutate = { param($s) $s.Replace('"%1"', '"%*"') } },
        @{ name = 'negative_dotrunba_delete_key'; target = 'iss'; mutate = { param($s) $s.Replace('Subkey: "Software\Classes\.runba"; Flags: uninsdeletekeyifempty', 'Subkey: "Software\Classes\.runba"; Flags: uninsdeletekey') } },
        @{ name = 'negative_cleanup_order'; target = 'iss'; mutate = { param($s) $s.Replace("Root: HKCU; Subkey: `"Software\Classes\.runba`"; Flags: uninsdeletekeyifempty; Check: IsRealMode`nRoot: HKCU; Subkey: `"Software\Classes\.runba\OpenWithProgids`"; Flags: uninsdeletekeyifempty; Check: IsRealMode", "Root: HKCU; Subkey: `"Software\Classes\.runba\OpenWithProgids`"; Flags: uninsdeletekeyifempty; Check: IsRealMode`nRoot: HKCU; Subkey: `"Software\Classes\.runba`"; Flags: uninsdeletekeyifempty; Check: IsRealMode") } },
        @{ name = 'negative_default_extension_value'; target = 'iss'; mutate = { param($s) $s.Replace('Root: HKCU; Subkey: "Software\Classes\.runba\OpenWithProgids";', "Root: HKCU; Subkey: `"Software\Classes\.runba`"; ValueType: string; ValueName: `"`"; ValueData: `"Runba.runba`"; Flags: uninsdeletevalue; Check: IsRealMode`nRoot: HKCU; Subkey: `"Software\Classes\.runba\OpenWithProgids`";") } },
        @{ name = 'negative_changes_associations_yes'; target = 'iss'; mutate = { param($s) $s.Replace('ChangesAssociations=no', 'ChangesAssociations=yes') } },
        @{ name = 'negative_missing_application_command'; target = 'iss'; mutate = { param($s) $s -replace '(?m)^Root: HKCU; Subkey: "Software\\Classes\\Applications\\Runba\.exe\\shell\\open\\command".*\r?\n', '' } },
        @{ name = 'negative_readme_false_claim'; target = 'readme'; mutate = { param($s) $s.Replace('do not change system environment variables.', 'do not change system environment variables or file associations.') } }
    )
    foreach ($case in $negative) {
        if ($case.target -eq 'readme') {
            $mutated = & $case.mutate $readmeText
            $errors = @(Test-AssociationContract $issText $mutated)
        }
        else {
            $mutated = & $case.mutate $issText
            $errors = @(Test-AssociationContract $mutated $readmeText)
        }
        Add-Check $case.name ($errors.Count -gt 0) $(if ($errors.Count -gt 0) { "已拒绝：$($errors[0])" } else { '变异未被静态校验拒绝' })
    }

    # 编译检查：若本机有 ISCC，仅编译到系统临时目录核对 runba.iss 语法，不安装、不改注册表，结束后删除。
    $iscc = $null
    $candidates = @()
    if ($env:ISCC -and $env:ISCC.Trim() -ne '') { $candidates += $env:ISCC.Trim() }
    if ($env:LOCALAPPDATA) { $candidates += (Join-Path $env:LOCALAPPDATA 'Programs\Inno Setup 6\ISCC.exe') }
    foreach ($c in $candidates) { if (Test-Path -LiteralPath $c -PathType Leaf) { $iscc = $c; break } }
    if ($null -ne $iscc) {
        $tempOut = Join-Path ([System.IO.Path]::GetTempPath()) ('runba-p25a-iss-' + [Guid]::NewGuid().ToString('N').Substring(0, 8))
        try {
            New-Item -ItemType Directory -Path $tempOut | Out-Null
            $psi = [System.Diagnostics.ProcessStartInfo]::new()
            $psi.FileName = $iscc
            $psi.UseShellExecute = $false
            $psi.CreateNoWindow = $true
            $psi.RedirectStandardOutput = $true
            $psi.RedirectStandardError = $true
            foreach ($a in @('/Q', '/DVersion=1.0.0', '/DVersionNumeric=1.0.0.0', '/DArch=x64', "/DSourceDir=$(Join-Path $root 'target\release')", "/DOutputDir=$tempOut", '/DOutputBaseFilename=association-probe', $IssPath)) {
                $psi.ArgumentList.Add($a)
            }
            $p = [System.Diagnostics.Process]::Start($psi)
            $out = $p.StandardOutput.ReadToEndAsync()
            $err = $p.StandardError.ReadToEndAsync()
            if (-not $p.WaitForExit(180000)) { try { $p.Kill($true) } catch { } }
            $p.WaitForExit()
            $ok = ($p.ExitCode -eq 0) -and (Test-Path -LiteralPath (Join-Path $tempOut 'association-probe.exe') -PathType Leaf)
            $detail = if ($ok) { 'ISCC 临时编译成功（未安装）' } else { "ISCC 编译失败 exit=$($p.ExitCode) $($out.GetAwaiter().GetResult().Trim()) $($err.GetAwaiter().GetResult().Trim())" }
            $p.Dispose()
            Add-Check 'windows_iss_compile_static' $ok $detail
        }
        finally {
            if (Test-Path -LiteralPath $tempOut) { Remove-Item -LiteralPath $tempOut -Recurse -Force -ErrorAction SilentlyContinue }
        }
    }
    else {
        Add-Check 'windows_iss_compile_static' $true '未找到 ISCC，跳过临时编译检查（仅静态检查）'
    }

    $failed = @($script:Results | Where-Object { -not $_.pass })
    Write-Host ("[file-association-windows] total={0} passed={1} failed={2} verdict={3}" -f $script:Results.Count, ($script:Results.Count - $failed.Count), $failed.Count, $(if ($failed.Count -eq 0) { 'pass' } else { 'fail' }))
    if ($failed.Count -eq 0) { exit 0 }
    exit 1
}
finally {
    # 无全局资源或系统修改需要清理；临时编译目录已在上方 finally 清理。
}
