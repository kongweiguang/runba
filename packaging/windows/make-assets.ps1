# @author kongweiguang
# 生成 Runba Windows 打包静态图形资源：2x2 启动网格图标与 Inno 安装向导图。
# 仅使用本机 System.Drawing 离线绘制，不联网、不读取用户素材；输出限定 packaging/windows。
Add-Type -AssemblyName System.Drawing
$outDir = $PSScriptRoot
if (-not $outDir) { $outDir = 'C:\kong\personal-projects\runba\code\runba\packaging\windows' }

# 生成圆角矩形路径，供图标与向导图复用同一几何语言；调用方负责释放返回的 GraphicsPath。
function New-RoundedPath([float]$x, [float]$y, [float]$w, [float]$h, [float]$r) {
    $p = [System.Drawing.Drawing2D.GraphicsPath]::new()
    $d = $r * 2
    $p.AddArc($x, $y, $d, $d, 180, 90)
    $p.AddArc($x + $w - $d, $y, $d, $d, 270, 90)
    $p.AddArc($x + $w - $d, $y + $h - $d, $d, $d, 0, 90)
    $p.AddArc($x, $y + $h - $d, $d, $d, 90, 90)
    $p.CloseFigure()
    return $p
}

# 绘制 2x2 启动网格标记：蓝/白/白/橙对应主页/搜索/插件与暖橙命中色；保持小尺寸可辨识。
function Draw-Mark([System.Drawing.Graphics]$g, [float]$x, [float]$y, [float]$size) {
    $gap = $size * 0.10
    $cell = ($size - $gap) / 2.0
    $r = [Math]::Max(1.5, $cell * 0.24)
    $colors = @(
        [System.Drawing.Color]::FromArgb(255, 82, 109, 255),
        [System.Drawing.Color]::FromArgb(255, 250, 250, 251),
        [System.Drawing.Color]::FromArgb(255, 250, 250, 251),
        [System.Drawing.Color]::FromArgb(255, 245, 158, 66)
    )
    for ($i = 0; $i -lt 4; $i++) {
        $cx = $x + ($i % 2) * ($cell + $gap)
        $cy = $y + [Math]::Floor($i / 2) * ($cell + $gap)
        $path = New-RoundedPath $cx $cy $cell $cell $r
        $brush = [System.Drawing.SolidBrush]::new($colors[$i])
        $g.FillPath($brush, $path)
        $brush.Dispose()
        $path.Dispose()
    }
}

# 在透明画布上按给定边长绘制石墨底图标位图，供 ICO 多尺寸编码使用；调用方负责释放位图。
function New-IconBitmap([int]$size) {
    $bmp = [System.Drawing.Bitmap]::new($size, $size, [System.Drawing.Imaging.PixelFormat]::Format32bppArgb)
    $g = [System.Drawing.Graphics]::FromImage($bmp)
    $g.SmoothingMode = [System.Drawing.Drawing2D.SmoothingMode]::AntiAlias
    $g.Clear([System.Drawing.Color]::Transparent)
    $bgPath = New-RoundedPath 0 0 ($size - 0.01) ($size - 0.01) ($size * 0.22)
    $bg = [System.Drawing.Drawing2D.LinearGradientBrush]::new(
        [System.Drawing.RectangleF]::new(0, 0, $size, $size),
        [System.Drawing.Color]::FromArgb(255, 31, 33, 39),
        [System.Drawing.Color]::FromArgb(255, 21, 22, 26), 90.0)
    $g.FillPath($bg, $bgPath)
    $bg.Dispose()
    $bgPath.Dispose()
    $pad = $size * 0.20
    Draw-Mark $g $pad $pad ($size - $pad * 2)
    $g.Dispose()
    return $bmp
}

$sizes = @(16, 24, 32, 48, 64, 128, 256)
$entries = @()
foreach ($s in $sizes) {
    $bmp = New-IconBitmap $s
    $ms = [System.IO.MemoryStream]::new()
    $bmp.Save($ms, [System.Drawing.Imaging.ImageFormat]::Png)
    $entries += [pscustomobject]@{ Size = $s; Bytes = $ms.ToArray() }
    $ms.Dispose(); $bmp.Dispose()
}
$icoPath = Join-Path $outDir 'runba.ico'
$fs = [System.IO.File]::Create($icoPath)
$bw = [System.IO.BinaryWriter]::new($fs)
$bw.Write([uint16]0); $bw.Write([uint16]1); $bw.Write([uint16]$entries.Count)
$offset = 6 + 16 * $entries.Count
foreach ($e in $entries) {
    $dim = if ($e.Size -ge 256) { 0 } else { $e.Size }
    $bw.Write([byte]$dim); $bw.Write([byte]$dim); $bw.Write([byte]0); $bw.Write([byte]0)
    $bw.Write([uint16]1); $bw.Write([uint16]32)
    $bw.Write([uint32]$e.Bytes.Length); $bw.Write([uint32]$offset)
    $offset += $e.Bytes.Length
}
foreach ($e in $entries) { $bw.Write($e.Bytes) }
$bw.Dispose(); $fs.Dispose()

# 大向导图 164x314：深色石墨底 + 顶部网格标志 + 细暖橙线，延续产品深色主题。
$large = [System.Drawing.Bitmap]::new(164, 314, [System.Drawing.Imaging.PixelFormat]::Format24bppRgb)
$g = [System.Drawing.Graphics]::FromImage($large)
$g.SmoothingMode = [System.Drawing.Drawing2D.SmoothingMode]::AntiAlias
$g.TextRenderingHint = [System.Drawing.Text.TextRenderingHint]::AntiAliasGridFit
$rect = [System.Drawing.Rectangle]::new(0, 0, 164, 314)
$grad = [System.Drawing.Drawing2D.LinearGradientBrush]::new($rect,
    [System.Drawing.Color]::FromArgb(255, 27, 28, 32),
    [System.Drawing.Color]::FromArgb(255, 17, 18, 22), 90.0)
$g.FillRectangle($grad, $rect)
$grad.Dispose()
$glow = [System.Drawing.SolidBrush]::new([System.Drawing.Color]::FromArgb(255, 32, 36, 48))
$g.FillEllipse($glow, -42, 8, 190, 190); $glow.Dispose()
Draw-Mark $g 48 88 68
$titleFont = [System.Drawing.Font]::new('Segoe UI', 20, [System.Drawing.FontStyle]::Bold, [System.Drawing.GraphicsUnit]::Pixel)
$subFont = [System.Drawing.Font]::new('Segoe UI', 9, [System.Drawing.FontStyle]::Regular, [System.Drawing.GraphicsUnit]::Pixel)
$cnFont = [System.Drawing.Font]::new('Microsoft YaHei UI', 11, [System.Drawing.FontStyle]::Regular, [System.Drawing.GraphicsUnit]::Pixel)
$white = [System.Drawing.SolidBrush]::new([System.Drawing.Color]::FromArgb(255, 250, 250, 251))
$muted = [System.Drawing.SolidBrush]::new([System.Drawing.Color]::FromArgb(255, 166, 172, 188))
$accent = [System.Drawing.SolidBrush]::new([System.Drawing.Color]::FromArgb(255, 245, 158, 66))
$sf = [System.Drawing.StringFormat]::new()
$sf.Alignment = [System.Drawing.StringAlignment]::Center
$g.DrawString('RUNBA', $titleFont, $white, [System.Drawing.RectangleF]::new(0, 178, 164, 30), $sf)
$accentPen = [System.Drawing.Pen]::new([System.Drawing.Color]::FromArgb(255, 82, 109, 255), 2)
$g.DrawLine($accentPen, 58, 214, 106, 214)
$accentPen.Dispose()
$g.DrawString('启动 · 搜索 · 插件', $cnFont, $muted, [System.Drawing.RectangleF]::new(0, 228, 164, 22), $sf)
$g.DrawString('LAUNCHER FOR WINDOWS', $subFont, $muted, [System.Drawing.RectangleF]::new(0, 252, 164, 18), $sf)
$white.Dispose(); $muted.Dispose(); $accent.Dispose(); $titleFont.Dispose(); $subFont.Dispose(); $cnFont.Dispose(); $sf.Dispose()
$g.Dispose()
$large.Save((Join-Path $outDir 'wizard-large.bmp'), [System.Drawing.Imaging.ImageFormat]::Bmp)
$large.Dispose()

# 小向导图 55x55：深色底保留高对比网格标记，缩放后仍清晰。
$small = [System.Drawing.Bitmap]::new(55, 55, [System.Drawing.Imaging.PixelFormat]::Format24bppRgb)
$g = [System.Drawing.Graphics]::FromImage($small)
$g.SmoothingMode = [System.Drawing.Drawing2D.SmoothingMode]::AntiAlias
$g.Clear([System.Drawing.Color]::FromArgb(255, 27, 28, 32))
Draw-Mark $g 10 10 35
$g.Dispose()
$small.Save((Join-Path $outDir 'wizard-small.bmp'), [System.Drawing.Imaging.ImageFormat]::Bmp)
$small.Dispose()
Get-ChildItem $icoPath, (Join-Path $outDir 'wizard-large.bmp'), (Join-Path $outDir 'wizard-small.bmp') | Select-Object Name,Length
