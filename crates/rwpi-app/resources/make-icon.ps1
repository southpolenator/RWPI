# Renders the RWPI program icon (rwpi.ico) and a 256 px PNG preview (rwpi.png).
#
# Design: a dark rounded tile (theme BACKGROUND/CHROME) with muted histogram bars
# and a rising accent-blue line chart ending in a bright dot: "performance insights".
# Each size is drawn separately so small sizes get thicker strokes and drop detail.
#
# Usage (Windows PowerShell 5.1 or later):  powershell -File make-icon.ps1

param([string]$MsixAssets)

Add-Type -AssemblyName System.Drawing
$ErrorActionPreference = 'Stop'
$dir = $PSScriptRoot

function New-Color([int]$rgb, [int]$alpha = 255) {
    [System.Drawing.Color]::FromArgb($alpha, ($rgb -shr 16) -band 255, ($rgb -shr 8) -band 255, $rgb -band 255)
}

function New-RoundedRect([float]$x, [float]$y, [float]$w, [float]$h, [float]$r) {
    $p = New-Object System.Drawing.Drawing2D.GraphicsPath
    $d = 2 * $r
    $p.AddArc($x, $y, $d, $d, 180, 90)
    $p.AddArc($x + $w - $d, $y, $d, $d, 270, 90)
    $p.AddArc($x + $w - $d, $y + $h - $d, $d, $d, 0, 90)
    $p.AddArc($x, $y + $h - $d, $d, $d, 90, 90)
    $p.CloseFigure()
    $p
}

# Geometry on a 256 x 256 grid.
$line = @(@(44, 180), @(84, 148), @(116, 164), @(152, 108), @(184, 124), @(214, 70))
$bars = @(@(52, 196), @(92, 168), @(132, 184), @(172, 140)) # x, top; bars end at y 216

function Render-Icon([int]$size) {
    $s = $size / 256.0
    $bmp = New-Object System.Drawing.Bitmap($size, $size, [System.Drawing.Imaging.PixelFormat]::Format32bppArgb)
    $g = [System.Drawing.Graphics]::FromImage($bmp)
    $g.SmoothingMode = [System.Drawing.Drawing2D.SmoothingMode]::AntiAlias
    $g.PixelOffsetMode = [System.Drawing.Drawing2D.PixelOffsetMode]::HighQuality
    $g.Clear([System.Drawing.Color]::Transparent)
    $g.ScaleTransform($s, $s)

    $small = $size -le 24
    $inset = if ($small) { 0 } else { 8 }
    $tile = New-RoundedRect $inset $inset (256 - 2 * $inset) (256 - 2 * $inset) 52
    $grad = New-Object System.Drawing.Drawing2D.LinearGradientBrush(
        (New-Object System.Drawing.PointF(0, 0)), (New-Object System.Drawing.PointF(0, 256)),
        (New-Color 0x2e3050), (New-Color 0x181825))
    $g.FillPath($grad, $tile)
    if (-not $small) {
        $edgeWidth = [Math]::Max(4, 1 / $s)
        $g.DrawPath((New-Object System.Drawing.Pen((New-Color 0x45475a), $edgeWidth)), $tile)
    }

    if ($size -ge 32) {
        $barBrush = New-Object System.Drawing.SolidBrush((New-Color 0x45475a))
        foreach ($b in $bars) {
            $g.FillPath($barBrush, (New-RoundedRect $b[0] $b[1] 24 (216 - $b[1]) 4))
        }
    }

    $pts = [System.Drawing.PointF[]]($line | ForEach-Object { New-Object System.Drawing.PointF($_[0], $_[1]) })

    # Translucent area under the line.
    $area = New-Object System.Drawing.Drawing2D.GraphicsPath
    $area.AddLines($pts)
    $area.AddLine($pts[-1].X, $pts[-1].Y, $pts[-1].X, 216)
    $area.AddLine($pts[-1].X, 216, $pts[0].X, 216)
    $area.CloseFigure()
    $areaBrush = New-Object System.Drawing.Drawing2D.LinearGradientBrush(
        (New-Object System.Drawing.PointF(0, 64)), (New-Object System.Drawing.PointF(0, 216)),
        (New-Color 0x338ced 140), (New-Color 0x338ced 0))
    $g.FillPath($areaBrush, $area)

    # Strokes are at least ~1.8 px wide on screen so the line survives at 16 px.
    $width = [Math]::Max(16, 1.8 / $s)
    $pen = New-Object System.Drawing.Pen((New-Color 0x5aa8ff), $width)
    $pen.LineJoin = [System.Drawing.Drawing2D.LineJoin]::Round
    $pen.StartCap = [System.Drawing.Drawing2D.LineCap]::Round
    $pen.EndCap = [System.Drawing.Drawing2D.LineCap]::Round
    $g.DrawLines($pen, $pts)

    $r = [Math]::Max(18, 2.2 / $s)
    $end = $pts[-1]
    $g.FillEllipse((New-Object System.Drawing.SolidBrush((New-Color 0xcdd6f4))), $end.X - $r, $end.Y - $r, 2 * $r, 2 * $r)

    $g.Dispose()
    $bmp
}

function Get-PngBytes($bmp) {
    $ms = New-Object System.IO.MemoryStream
    $bmp.Save($ms, [System.Drawing.Imaging.ImageFormat]::Png)
    $ms.ToArray()
}

if ($MsixAssets) {
    foreach ($size in 44, 50, 150) {
        $path = Join-Path $MsixAssets "Logo$size.png"
        [System.IO.File]::WriteAllBytes($path, (Get-PngBytes (Render-Icon $size)))
    }
    return
}

# 32-bit BGRA DIB as stored in an ICO: header with doubled height, bottom-up pixel rows,
# then a 1-bit AND mask (all zero; the alpha channel defines transparency).
function Get-DibBytes($bmp) {
    $n = $bmp.Width
    $ms = New-Object System.IO.MemoryStream
    $w = New-Object System.IO.BinaryWriter($ms)
    $w.Write([uint32]40); $w.Write([int32]$n); $w.Write([int32](2 * $n))
    $w.Write([uint16]1); $w.Write([uint16]32); $w.Write([uint32]0)
    $w.Write([uint32]($n * $n * 4)); $w.Write([int32]0); $w.Write([int32]0)
    $w.Write([uint32]0); $w.Write([uint32]0)
    for ($y = $n - 1; $y -ge 0; $y--) {
        for ($x = 0; $x -lt $n; $x++) {
            $c = $bmp.GetPixel($x, $y)
            $w.Write([byte]$c.B); $w.Write([byte]$c.G); $w.Write([byte]$c.R); $w.Write([byte]$c.A)
        }
    }
    $maskStride = [Math]::Ceiling($n / 32) * 4
    $w.Write((New-Object byte[] ($maskStride * $n)))
    $w.Flush()
    $ms.ToArray()
}

# Small sizes as DIBs, which every ICO reader understands; 256 px as PNG to keep the
# file small (the usual layout since Windows Vista).
$sizes = 16, 20, 24, 32, 40, 48, 64, 128, 256
$images = foreach ($size in $sizes) {
    $bmp = Render-Icon $size
    if ($size -ge 256) { , (Get-PngBytes $bmp) } else { , (Get-DibBytes $bmp) }
}

$out = New-Object System.IO.MemoryStream
$w = New-Object System.IO.BinaryWriter($out)
$w.Write([uint16]0); $w.Write([uint16]1); $w.Write([uint16]$sizes.Count)
$offset = 6 + 16 * $sizes.Count
for ($i = 0; $i -lt $sizes.Count; $i++) {
    $dim = if ($sizes[$i] -ge 256) { 0 } else { $sizes[$i] }
    $w.Write([byte]$dim); $w.Write([byte]$dim); $w.Write([byte]0); $w.Write([byte]0)
    $w.Write([uint16]1); $w.Write([uint16]32)
    $w.Write([uint32]$images[$i].Length); $w.Write([uint32]$offset)
    $offset += $images[$i].Length
}
foreach ($img in $images) { $w.Write([byte[]]$img) }
$w.Flush()
[System.IO.File]::WriteAllBytes((Join-Path $dir 'rwpi.ico'), $out.ToArray())
[System.IO.File]::WriteAllBytes((Join-Path $dir 'rwpi.png'), (Get-PngBytes (Render-Icon 256)))
Write-Output "Wrote rwpi.ico ($($sizes -join ', ') px) and rwpi.png"
