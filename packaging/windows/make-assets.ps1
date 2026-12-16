# @author kongweiguang
# 生成 Runba Windows 打包静态图形资源：新品牌图标（深石墨圆角底 + 几何箭头胶囊）、
# 七帧 ICO 与 Inno 安装向导图。仅使用本机 System.Drawing 离线绘制，不联网、不读取
# 用户素材；输出限定 packaging/windows。矢量几何与 packaging/linux/runba.svg 一致。
Add-Type -AssemblyName System.Drawing
$outDir = $PSScriptRoot
if (-not $outDir) { $outDir = 'C:\kong\personal-projects\runba\code\runba\packaging\windows' }

# 生成圆角矩形路径，供图标底色、内描边与胶囊复用同一几何语言；调用方负责释放返回的 GraphicsPath。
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

# 按 SVG 端点参数把椭圆弧采样成折线点，避免手写近似坐标偏离主矢量源。
function Get-SvgArcPoints([double]$x1, [double]$y1, [double]$rx, [double]$ry,
    [double]$rotation, [bool]$largeArc, [bool]$sweep, [double]$x2, [double]$y2) {
    $phi = $rotation * [Math]::PI / 180.0
    $cosPhi = [Math]::Cos($phi)
    $sinPhi = [Math]::Sin($phi)
    $dx = ($x1 - $x2) / 2.0
    $dy = ($y1 - $y2) / 2.0
    $x1p = $cosPhi * $dx + $sinPhi * $dy
    $y1p = -$sinPhi * $dx + $cosPhi * $dy
    $rx = [Math]::Abs($rx)
    $ry = [Math]::Abs($ry)
    $lambda = ($x1p * $x1p) / ($rx * $rx) + ($y1p * $y1p) / ($ry * $ry)
    if ($lambda -gt 1.0) {
        $factor = [Math]::Sqrt($lambda)
        $rx *= $factor
        $ry *= $factor
    }
    $num = $rx * $rx * $ry * $ry - $rx * $rx * $y1p * $y1p - $ry * $ry * $x1p * $x1p
    $den = $rx * $rx * $y1p * $y1p + $ry * $ry * $x1p * $x1p
    $coef = 0.0
    if ($den -gt 0.0) {
        $sign = if ($largeArc -ne $sweep) { 1.0 } else { -1.0 }
        $coef = $sign * [Math]::Sqrt([Math]::Max(0.0, $num / $den))
    }
    $cxp = $coef * ($rx * $y1p / $ry)
    $cyp = $coef * (-$ry * $x1p / $rx)
    $cx = $cosPhi * $cxp - $sinPhi * $cyp + ($x1 + $x2) / 2.0
    $cy = $sinPhi * $cxp + $cosPhi * $cyp + ($y1 + $y2) / 2.0
    $ux = ($x1p - $cxp) / $rx
    $uy = ($y1p - $cyp) / $ry
    $vx = (-$x1p - $cxp) / $rx
    $vy = (-$y1p - $cyp) / $ry
    $theta1 = [Math]::Atan2($uy, $ux)
    $dTheta = [Math]::Atan2($ux * $vy - $uy * $vx, $ux * $vx + $uy * $vy)
    if (-not $sweep -and $dTheta -gt 0.0) { $dTheta -= 2.0 * [Math]::PI }
    if ($sweep -and $dTheta -lt 0.0) { $dTheta += 2.0 * [Math]::PI }
    $points = [System.Collections.Generic.List[System.Drawing.PointF]]::new()
    $steps = 28
    for ($i = 1; $i -le $steps; $i++) {
        $t = $theta1 + $dTheta * $i / $steps
        $px = $cx + $rx * [Math]::Cos($t) * $cosPhi - $ry * [Math]::Sin($t) * $sinPhi
        $py = $cy + $rx * [Math]::Cos($t) * $sinPhi + $ry * [Math]::Sin($t) * $cosPhi
        $points.Add([System.Drawing.PointF]::new([float]$px, [float]$py))
    }
    return $points
}

# 在 (x,y) 处以 size 为边长绘制新品牌白色标记：左侧 45° 圆端箭头与右侧水平胶囊
# 按 1024 坐标系等比缩放，两块由负空间分离，不复用旧 2x2 网格或星芒造型。
function Draw-RunbaMark([System.Drawing.Graphics]$g, [float]$x, [float]$y, [float]$size) {
    $s = $size / 1024.0
    $points = [System.Collections.Generic.List[System.Drawing.PointF]]::new()
    $points.Add([System.Drawing.PointF]::new([float]($x + 326.86 * $s), [float]($y + 210.45 * $s)))
    $points.Add([System.Drawing.PointF]::new([float]($x + 506.25 * $s), [float]($y + 389.84 * $s)))
    foreach ($p in (Get-SvgArcPoints 506.25 389.84 121.33 121.33 0 $false $false 506.25 634.16)) {
        $points.Add([System.Drawing.PointF]::new([float]($x + $p.X * $s), [float]($y + $p.Y * $s)))
    }
    $points.Add([System.Drawing.PointF]::new([float]($x + 326.86 * $s), [float]($y + 813.55 * $s)))
    foreach ($p in (Get-SvgArcPoints 326.86 813.55 91.85 91.85 0 $true $true 196.97 683.66)) {
        $points.Add([System.Drawing.PointF]::new([float]($x + $p.X * $s), [float]($y + $p.Y * $s)))
    }
    $points.Add([System.Drawing.PointF]::new([float]($x + 326.36 * $s), [float]($y + 554.27 * $s)))
    foreach ($p in (Get-SvgArcPoints 326.36 554.27 59.10 59.10 0 $false $false 326.36 469.73)) {
        $points.Add([System.Drawing.PointF]::new([float]($x + $p.X * $s), [float]($y + $p.Y * $s)))
    }
    $points.Add([System.Drawing.PointF]::new([float]($x + 196.97 * $s), [float]($y + 340.34 * $s)))
    foreach ($p in (Get-SvgArcPoints 196.97 340.34 91.85 91.85 0 $true $true 326.86 210.45)) {
        $points.Add([System.Drawing.PointF]::new([float]($x + $p.X * $s), [float]($y + $p.Y * $s)))
    }
    $arrow = [System.Drawing.Drawing2D.GraphicsPath]::new()
    $arrow.AddLines($points.ToArray())
    $arrow.CloseFigure()
    $capsule = New-RoundedPath ($x + 430.69 * $s) ($y + 420.15 * $s) (423.31 * $s) (183.70 * $s) (91.85 * $s)
    $gradRect = [System.Drawing.RectangleF]::new($x, $y, $size, $size)
    $markBrush = [System.Drawing.Drawing2D.LinearGradientBrush]::new(
        $gradRect,
        [System.Drawing.Color]::FromArgb(255, 255, 255, 255),
        [System.Drawing.Color]::FromArgb(255, 220, 224, 230), 45.0)
    $g.FillPath($markBrush, $arrow)
    $g.FillPath($markBrush, $capsule)
    $markBrush.Dispose()
    $arrow.Dispose()
    $capsule.Dispose()
}

# 在透明画布上按给定边长绘制深石墨圆角底图标位图，供 ICO 多尺寸编码使用；调用方负责释放位图。
function New-IconBitmap([int]$size) {
    $bmp = [System.Drawing.Bitmap]::new($size, $size, [System.Drawing.Imaging.PixelFormat]::Format32bppArgb)
    $g = [System.Drawing.Graphics]::FromImage($bmp)
    $g.SmoothingMode = [System.Drawing.Drawing2D.SmoothingMode]::AntiAlias
    $g.PixelOffsetMode = [System.Drawing.Drawing2D.PixelOffsetMode]::HighQuality
    $g.Clear([System.Drawing.Color]::Transparent)
    $bgPath = New-RoundedPath 0 0 ($size - 0.01) ($size - 0.01) ($size * 224.0 / 1024.0)
    $bgRect = [System.Drawing.RectangleF]::new(0, 0, $size, $size)
    $bg = [System.Drawing.Drawing2D.LinearGradientBrush]::new(
        $bgRect,
        [System.Drawing.Color]::FromArgb(255, 0x3C, 0x40, 0x43),
        [System.Drawing.Color]::FromArgb(255, 0x1F, 0x24, 0x27), 90.0)
    $blend = [System.Drawing.Drawing2D.ColorBlend]::new(3)
    $blend.Positions = [single[]]@(0.0, 0.52, 1.0)
    $blend.Colors = [System.Drawing.Color[]]@(
        [System.Drawing.Color]::FromArgb(255, 0x3C, 0x40, 0x43),
        [System.Drawing.Color]::FromArgb(255, 0x2D, 0x30, 0x37),
        [System.Drawing.Color]::FromArgb(255, 0x1F, 0x24, 0x27))
    $bg.InterpolationColors = $blend
    $g.FillPath($bg, $bgPath)
    $bg.Dispose()
    $bgPath.Dispose()

    $inset = $size * 4.0 / 1024.0
    $rimPath = New-RoundedPath $inset $inset ($size - $inset * 2.0) ($size - $inset * 2.0) ($size * 220.0 / 1024.0)
    $rimRect = [System.Drawing.RectangleF]::new(0, 0, $size, $size)
    $rimBrush = [System.Drawing.Drawing2D.LinearGradientBrush]::new(
        $rimRect,
        [System.Drawing.Color]::FromArgb(36, 255, 255, 255),
        [System.Drawing.Color]::FromArgb(8, 255, 255, 255), 90.0)
    $rimPen = [System.Drawing.Pen]::new($rimBrush, [float][Math]::Max(0.8, $size * 8.0 / 1024.0))
    $g.DrawPath($rimPen, $rimPath)
    $rimPen.Dispose()
    $rimBrush.Dispose()
    $rimPath.Dispose()

    Draw-RunbaMark $g 0 0 $size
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

# 大向导图 164x314：深石墨渐变底 + 居中新 Runba 图标 + 品牌名、主张与 Windows 副标题。
$large = [System.Drawing.Bitmap]::new(164, 314, [System.Drawing.Imaging.PixelFormat]::Format24bppRgb)
$g = [System.Drawing.Graphics]::FromImage($large)
$g.SmoothingMode = [System.Drawing.Drawing2D.SmoothingMode]::AntiAlias
$g.TextRenderingHint = [System.Drawing.Text.TextRenderingHint]::AntiAliasGridFit
$rect = [System.Drawing.Rectangle]::new(0, 0, 164, 314)
$grad = [System.Drawing.Drawing2D.LinearGradientBrush]::new($rect,
    [System.Drawing.Color]::FromArgb(255, 36, 39, 43),
    [System.Drawing.Color]::FromArgb(255, 23, 25, 28), 90.0)
$g.FillRectangle($grad, $rect)
$grad.Dispose()
$glow = [System.Drawing.SolidBrush]::new([System.Drawing.Color]::FromArgb(255, 44, 48, 54))
$g.FillEllipse($glow, -26, 18, 216, 216); $glow.Dispose()

# 图标带中性投影与细亮边，保持与主程序图标一致的圆角与高光层次。
$iconSize = 80
$iconX = (164 - $iconSize) / 2.0
$iconY = 64
$shadowBrush = [System.Drawing.SolidBrush]::new([System.Drawing.Color]::FromArgb(110, 0, 0, 0))
$g.FillEllipse($shadowBrush, $iconX + 4, $iconY + $iconSize - 18, $iconSize - 8, 26)
$shadowBrush.Dispose()
$iconPath = New-RoundedPath $iconX $iconY $iconSize $iconSize ($iconSize * 224.0 / 1024.0)
$iconGrad = [System.Drawing.Drawing2D.LinearGradientBrush]::new(
    [System.Drawing.RectangleF]::new($iconX, $iconY, $iconSize, $iconSize),
    [System.Drawing.Color]::FromArgb(255, 0x3C, 0x40, 0x43),
    [System.Drawing.Color]::FromArgb(255, 0x1F, 0x24, 0x27), 90.0)
$g.FillPath($iconGrad, $iconPath)
$iconGrad.Dispose()
$iconPen = [System.Drawing.Pen]::new([System.Drawing.Color]::FromArgb(54, 255, 255, 255), 1.2)
$g.DrawPath($iconPen, $iconPath)
$iconPen.Dispose(); $iconPath.Dispose()
Draw-RunbaMark $g $iconX $iconY $iconSize

$titleFont = [System.Drawing.Font]::new('Segoe UI', 20, [System.Drawing.FontStyle]::Bold, [System.Drawing.GraphicsUnit]::Pixel)
$subFont = [System.Drawing.Font]::new('Segoe UI', 9, [System.Drawing.FontStyle]::Regular, [System.Drawing.GraphicsUnit]::Pixel)
$cnFont = [System.Drawing.Font]::new('Microsoft YaHei UI', 11, [System.Drawing.FontStyle]::Regular, [System.Drawing.GraphicsUnit]::Pixel)
$white = [System.Drawing.SolidBrush]::new([System.Drawing.Color]::FromArgb(255, 246, 247, 249))
$muted = [System.Drawing.SolidBrush]::new([System.Drawing.Color]::FromArgb(255, 166, 172, 184))
$linePen = [System.Drawing.Pen]::new([System.Drawing.Color]::FromArgb(90, 255, 255, 255), 1.5)
$sf = [System.Drawing.StringFormat]::new()
$sf.Alignment = [System.Drawing.StringAlignment]::Center
$g.DrawString('RUNBA', $titleFont, $white, [System.Drawing.RectangleF]::new(0, 170, 164, 30), $sf)
$g.DrawLine($linePen, 66, 207, 98, 207)
$g.DrawString('启动 · 搜索 · 插件', $cnFont, $muted, [System.Drawing.RectangleF]::new(0, 222, 164, 22), $sf)
$g.DrawString('LAUNCHER FOR WINDOWS', $subFont, $muted, [System.Drawing.RectangleF]::new(0, 250, 164, 18), $sf)
$linePen.Dispose(); $white.Dispose(); $muted.Dispose(); $titleFont.Dispose(); $subFont.Dispose(); $cnFont.Dispose(); $sf.Dispose()
$g.Dispose()
$large.Save((Join-Path $outDir 'wizard-large.bmp'), [System.Drawing.Imaging.ImageFormat]::Bmp)
$large.Dispose()

# 小向导图 55x55：深石墨底居中绘制新白色标记，无旧网格按钮，缩放后仍清晰。
$small = [System.Drawing.Bitmap]::new(55, 55, [System.Drawing.Imaging.PixelFormat]::Format24bppRgb)
$g = [System.Drawing.Graphics]::FromImage($small)
$g.SmoothingMode = [System.Drawing.Drawing2D.SmoothingMode]::AntiAlias
$smallRect = [System.Drawing.Rectangle]::new(0, 0, 55, 55)
$smallGrad = [System.Drawing.Drawing2D.LinearGradientBrush]::new($smallRect,
    [System.Drawing.Color]::FromArgb(255, 0x2D, 0x30, 0x37),
    [System.Drawing.Color]::FromArgb(255, 0x1F, 0x24, 0x27), 90.0)
$g.FillRectangle($smallGrad, $smallRect)
$smallGrad.Dispose()
Draw-RunbaMark $g 10 10 35
$g.Dispose()
$small.Save((Join-Path $outDir 'wizard-small.bmp'), [System.Drawing.Imaging.ImageFormat]::Bmp)
$small.Dispose()
Get-ChildItem $icoPath, (Join-Path $outDir 'wizard-large.bmp'), (Join-Path $outDir 'wizard-small.bmp') | Select-Object Name,Length
