# @author kongweiguang
# P25winUX 只通过私有桌面消息、目标窗口 PNG 和隔离持久状态验证选中与执行。

# 六包安装完成和缓存损坏重启后都回读全量记录，避免逐包安装时的旧快照掩盖后续替换或降级。
function Assert-SixMarketPlugins {
    param([object]$Registry)
    if ($null -eq $Registry -or @($Registry.plugins.PSObject.Properties).Count -ne 6) { throw '注册表必须恰有六个测试市场插件' }
    foreach ($id in $script:RunbaP25OfficialIds) {
        $record = Get-RegistryPlugin -Registry $Registry -PluginId $id
        $pkg = $script:MarketInfo.packages[$id]
        if ($null -eq $record -or $record.state -cne 'active' -or $record.version -cne $pkg.version -or
            $record.source.kind -cne 'market-test' -or $record.source.official -ne $false -or $record.package_sha256 -ne $pkg.sha256) {
            throw "测试市场 $id 状态、版本、来源或包摘要不符"
        }
    }
}

# 在打开安装器之前检查本机解码能力，避免缺少依赖时跑到六包安装之后才失败。
function Assert-FrameReaderAvailable {
    $result = Invoke-ExternalCapture -FilePath $script:PythonExe -Arguments @('-B', (Join-Path $PSScriptRoot 'check_frame.py'), '--check')
    if ($result.timedOut -or $result.exitCode -ne 0) { throw "截图判读需要 Python OpenCV 和 NumPy：$($result.stderr)" }
    Write-Event -Kind 'frame-reader' -Data @{ versions = ($result.stdout | ConvertFrom-Json) }
}

# 捕获方只写本次截图；wx 按同轮零插件截图推导网格，避免依赖某台机器的坐标或缩放。
function Assert-LauncherFrame {
    param([object]$Frame, [string]$Layout, [string]$Selected, [string]$Reference = '')
    if (-not $Frame.pass) { throw "无法核对 $($Frame.file)：$($Frame.error)" }
    $arguments = @('-B', '-X', 'utf8', (Join-Path $PSScriptRoot 'check_frame.py'), $Frame.path,
        $Frame.clientWidth, $Frame.clientHeight, ([double]$Frame.scale).ToString($script:RunbaP25Invariant), $Layout, $Selected)
    if ($Reference -ne '') { $arguments += $Reference }
    $result = Invoke-ExternalCapture -FilePath $script:PythonExe -Arguments $arguments -TimeoutMs 10000
    if ($result.timedOut -or $result.exitCode -ne 0) { throw "$($Frame.file) 验证失败：$($result.stderr.Trim())" }
    Write-Event -Kind 'launcher-frame' -Data @{ file = $Frame.file; layout = $Layout; observed = ($result.stdout | ConvertFrom-Json) }
}

# 每次尺寸变化后重取 HWND 对应的客户区，避免沿用输入前首页或上一分组的高度。
function Save-LauncherFrame {
    param([string]$Name, [string]$Scenario)
    $window = Get-DesktopWindowByTitle -Desktop $script:Desktop -ProcessId $script:CurrentHost.Pid -Title 'Runba' -TimeoutSeconds 3
    if ($null -eq $window) { throw "截取 $Name 时启动器不可见" }
    return Save-WindowScreenshot -Window $window -Directory $script:ScreenshotsDir -Name $Name -Scenario $Scenario -Manifest $script:Screenshots
}

# 不要求新历史，且在面板稳定后拒绝包含本次模拟输入的记录，避免误把正文持久化视为验收证据。
function Assert-NoInputInHistory {
    param([string]$InputText)
    Start-Sleep -Milliseconds 400
    $state = Read-LauncherState -RepoRoot $script:RepoRoot -IsolatedRoot $script:IsolatedRoot -PythonExe $script:PythonExe
    if ($null -eq $state) { throw '无法读取隔离历史以核对隐私' }
    foreach ($event in @($state.history)) {
        if ((Get-HistoryQueryText -Event $event).Contains($InputText, [System.StringComparison]::Ordinal)) { throw '启动历史包含插件输入正文' }
    }
}

# 只发一次真实 VK_RETURN，执行是否成功由调用方核对当前窗口或隔离插件数据。
function Invoke-LauncherEnter {
    param([object]$Window)
    Send-WindowKey -Window $Window -VirtualKey 0x0D -WaitMs 170
}

# 即时行可能与普通命令打开同一 view；先核对即时行选中，再回车并比较同轮对应面板标题及输入内容。
function Invoke-InstantPanelTrial {
    param([string]$Query, [string]$ExpectedId, [string]$Layout, [string]$Name)
    $window = Set-LauncherQueryText -Text $Query -SettleMs 1200
    $frame = Save-LauncherFrame -Name "$Name.png" -Scenario "plugin-instant-$Layout"
    Assert-LauncherFrame -Frame $frame -Layout $Layout -Selected 'instant'
    Invoke-LauncherEnter -Window $window
    $panel = Wait-PluginPanelWindow -TimeoutSeconds 10
    if ($null -eq $panel) { throw "$ExpectedId 回车后未显示面板" }
    Start-Sleep -Milliseconds 600
    $opened = Save-LauncherFrame -Name "$Name-open.png" -Scenario "plugin-instant-open-$Layout"
    $shortName = if ($ExpectedId -ceq 'plugin:runba.calculator:worksheet') { 'calculator' } elseif ($ExpectedId -ceq 'plugin:runba.code-helper:batch') { 'code-helper' } else { throw "未知即时面板 $ExpectedId" }
    Assert-LauncherFrame -Frame $opened -Layout 'panel' -Selected (Join-Path $script:ScreenshotsDir "06-plugin-$shortName-panel.png")
    Assert-NoInputInHistory -InputText $Query
    [void](Close-PluginPanelAndWait -PanelWindow $panel)
    Clear-LauncherQuery
}

# 两种查询都从实际选中格回车，解码当前面板预览，防止空面板或上一次的内容冒充成功。
function Invoke-QrHandoff {
    param([object]$Window, [string]$Query, [string]$Name, [string]$Scenario)
    Invoke-LauncherEnter -Window $Window
    $panel = Wait-PluginPanelWindow -TimeoutSeconds 10
    if ($null -eq $panel) { throw '回车后未显示二维码面板' }
    Start-Sleep -Milliseconds 600
    $preview = Save-LauncherFrame -Name $Name -Scenario $Scenario
    Assert-LauncherFrame -Frame $preview -Layout 'qr' -Selected $Query
    Assert-NoInputInHistory -InputText $Query
    [void](Close-PluginPanelAndWait -PanelWindow $panel)
    Clear-LauncherQuery
    return $preview
}

# 停用探针后没有直接命中和即时行。核对下组两格及唯一首选，直接回车验证二维码收到本次文本。
function Invoke-MatchedTextPanelTrial {
    param([string]$Query, [string]$Name)
    $window = Set-LauncherQueryText -Text $Query -SettleMs 1200
    $frame = Save-LauncherFrame -Name "$Name-start.png" -Scenario 'disabled-thirdparty-text-matches'
    Assert-LauncherFrame -Frame $frame -Layout 'six-text' -Selected 'action1'
    $preview = Invoke-QrHandoff -Window $window -Query $Query -Name "$Name-open.png" -Scenario 'disabled-thirdparty-qr-text-handoff'
    return @{ grid = $frame.path; preview = $preview.path }
}

# 有名称命中时，零插件下组仍必须恰好一格。只从该格回车打开搜索，首次 Esc 只应清空中心查询。
function Test-ZeroPluginMatch {
    $before = Read-LauncherState -RepoRoot $script:RepoRoot -IsolatedRoot $script:IsolatedRoot -PythonExe $script:PythonExe
    $window = Set-LauncherQueryText -Text 'wx' -SettleMs 650
    Send-WindowKey -Window $window -VirtualKey 0x28 -WaitMs 180
    $frame = Save-LauncherFrame -Name '04a-wx-zero.png' -Scenario 'zero-plugin-only-center-match'
    Assert-LauncherFrame -Frame $frame -Layout 'zero' -Selected 'action1'
    $center = Open-PluginCenterWindow -MatchWindow $window
    $search = Save-WindowScreenshot -Window $center -Directory $script:ScreenshotsDir -Name '04b-wx-center.png' -Scenario 'zero-plugin-center-search' -Manifest $script:Screenshots
    Send-WindowKey -Window $center -VirtualKey 0x1B -WaitMs 300
    $center = Get-DesktopWindowByTitle -Desktop $script:Desktop -ProcessId $script:CurrentHost.Pid -Title 'Runba 插件中心' -TimeoutSeconds 2
    if ($null -eq $center) { throw '插件中心首次 Esc 即关闭，未承接搜索词' }
    [void](Close-AuxiliaryWindowToLauncher -Window $center -ExpectedTitle 'Runba 插件中心')
    Clear-LauncherQuery
    $after = Read-LauncherState -RepoRoot $script:RepoRoot -IsolatedRoot $script:IsolatedRoot -PythonExe $script:PythonExe
    $ephemeral = 'builtin:plugin-center-search'
    if ($null -eq $before -or $null -eq $after -or @($after.history).Count -ne @($before.history).Count -or
        $after.pinnedIds -contains $ephemeral -or $after.recentIds -contains $ephemeral) { throw '插件中心临时动作污染启动器历史或固定项' }
    Add-Check -Name 'zero_plugins_only_center_match' -Status 'pass' -Detail 'query=wx matches=1 enter=center queryPresent=true historyUnchanged=true' -Evidence @{ grid = $frame.path; center = $search.path }
}

# 普通 wx 首选第一项。按同轮零插件截图检查四方向及边界，最后回车验明二维码内容。
function Test-WxGridHandoff {
    $window = Set-LauncherQueryText -Text 'wx' -SettleMs 1200
    $reference = Join-Path $script:ScreenshotsDir '04a-wx-zero.png'
    $keys = @{ down = 0x28; left = 0x25; right = 0x27; up = 0x26 }
    $steps = @('right result2', 'right result2', 'left result1', 'down action1', 'right action2',
        'right action2', 'up result2', 'left result1', 'down action1')
    $frame = Save-LauncherFrame -Name '07-wx-00-start.png' -Scenario 'wx-grid-initial'
    Assert-LauncherFrame -Frame $frame -Layout 'wx' -Selected 'result1' -Reference $reference
    for ($i = 0; $i -lt $steps.Count; $i++) {
        $key, $selected = $steps[$i].Split(' ')
        Send-WindowKey -Window $window -VirtualKey $keys[$key] -WaitMs 160
        $frame = Save-LauncherFrame -Name ('07-wx-{0:D2}-{1}.png' -f ($i + 1), $key) -Scenario "wx-grid-$selected"
        Assert-LauncherFrame -Frame $frame -Layout 'wx' -Selected $selected -Reference $reference
    }
    $preview = Invoke-QrHandoff -Window $window -Query 'wx' -Name '07-wx-qr.png' -Scenario 'wx-qr-text-handoff'
    Add-Check -Name 'wx_grid_navigation_and_qr_text' -Status 'pass' -Detail 'query=wx arrows=down,left,right,up results=2 matches=2 enter=plugin:runba.qrcode:generate decoded=wx' -Evidence @{ steps = $steps; reference = $reference; preview = $preview.path }
}
