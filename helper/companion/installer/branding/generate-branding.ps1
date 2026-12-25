#requires -Version 5.1

<#
.SYNOPSIS
    Draws the pictures of the installer again: sidebar-*.png and header-*.png.

.DESCRIPTION
    Only needed after changing the icon or the design. The pictures are in Git, and
    build-installer.ps1 uses them as they are.

    Uses the program's own icon, the colors of src/static/creatorcrate.css, and the Segoe UI fonts
    of Windows. Nothing is downloaded. The same computer always draws the same files.

.PARAMETER OutputDirectory
    Where the pictures go. The default is the folder of this script.
#>
[CmdletBinding()]
param([string]$OutputDirectory = $PSScriptRoot)

$ErrorActionPreference = 'Stop'
Set-StrictMode -Version Latest
Add-Type -AssemblyName System.Drawing

# The size in pixels of both picture areas for each scale of Windows, from "WizardImageFile" and
# "WizardSmallImageFile" in the help of Inno Setup 6.7. They follow the font, so 200 isn't
# exactly twice as large as 100.
$sizes = @(
    @{ Scale = 100; Width = 202; Height = 386; Header = 58 }
    @{ Scale = 125; Width = 269; Height = 515; Header = 77 }
    @{ Scale = 150; Width = 336; Height = 643; Header = 97 }
    @{ Scale = 175; Width = 403; Height = 772; Header = 116 }
    @{ Scale = 200; Width = 430; Height = 824; Header = 124 }
    @{ Scale = 225; Width = 498; Height = 953; Header = 143 }
    @{ Scale = 250; Width = 534; Height = 1022; Header = 159 }
)

$background = [Drawing.ColorTranslator]::FromHtml('#0d0f13')
$surface = [Drawing.ColorTranslator]::FromHtml('#171b22')
$card = [Drawing.ColorTranslator]::FromHtml('#1d222b')
$border = [Drawing.ColorTranslator]::FromHtml('#3a4353')
$accent = [Drawing.ColorTranslator]::FromHtml('#22d3ee')
$text = [Drawing.ColorTranslator]::FromHtml('#e8ecf1')

function New-Picture {
    param([int]$Width, [int]$Height, [scriptblock]$Draw, [string]$Path)

    $bitmap = New-Object Drawing.Bitmap $Width, $Height, ([Drawing.Imaging.PixelFormat]::Format32bppArgb)
    $graphics = [Drawing.Graphics]::FromImage($bitmap)
    try {
        $graphics.SmoothingMode = 'AntiAlias'
        $graphics.InterpolationMode = 'HighQualityBicubic'
        $graphics.PixelOffsetMode = 'HighQuality'
        $graphics.TextRenderingHint = 'AntiAlias'
        & $Draw $graphics
        $bitmap.Save($Path, [Drawing.Imaging.ImageFormat]::Png)
    }
    finally {
        $graphics.Dispose()
        $bitmap.Dispose()
    }
}

# A light that has faded away completely at its edge.
function Add-Glow {
    param($Graphics, [single]$X, [single]$Y, [single]$RadiusX, [single]$RadiusY, [Drawing.Color]$Color, [int]$Alpha)

    $path = New-Object Drawing.Drawing2D.GraphicsPath
    $path.AddEllipse($X - $RadiusX, $Y - $RadiusY, 2 * $RadiusX, 2 * $RadiusY)
    $brush = New-Object Drawing.Drawing2D.PathGradientBrush $path
    $brush.CenterColor = [Drawing.Color]::FromArgb($Alpha, $Color)
    $brush.SurroundColors = @([Drawing.Color]::FromArgb(0, $Color))
    $brush.SetSigmaBellShape(1)
    $Graphics.FillPath($brush, $path)
    $brush.Dispose()
    $path.Dispose()
}

function Add-CenteredText {
    param($Graphics, [string]$Text, [string]$Font, [single]$Size, [Drawing.Color]$Color, [single]$X, [single]$Y)

    $typeface = New-Object Drawing.Font $Font, $Size, ([Drawing.FontStyle]::Regular), ([Drawing.GraphicsUnit]::Pixel)
    if ($typeface.Name -ne $Font) { throw "The font '$Font' is not installed." }
    $format = New-Object Drawing.StringFormat ([Drawing.StringFormat]::GenericTypographic)
    $format.Alignment = 'Center'
    $brush = New-Object Drawing.SolidBrush $Color
    $Graphics.DrawString($Text, $typeface, $brush, $X, $Y, $format)
    $brush.Dispose()
    $format.Dispose()
    $typeface.Dispose()
}

function Add-Icon {
    param($Graphics, [single]$X, [single]$Y, [single]$Size)

    # Drawing more pixels than the icon has would blur it.
    if ($Size -gt $icon.Width) { throw "The icon is too small for $Size pixels." }
    $Graphics.DrawImage($icon, $X, $Y, $Size, $Size)
}

$icon = [Drawing.Image]::FromFile((Join-Path $PSScriptRoot '..\..\src-tauri\icons\icon.png'))
try {
    foreach ($size in $sizes) {
        # The page beside "Setup finished". Its edges have the plain background color, which also
        # is WizardImageBackColor, so nothing shows where the picture ends at even larger scales.
        New-Picture $size.Width $size.Height -Path (Join-Path $OutputDirectory "sidebar-$($size.Scale).png") -Draw {
            param($graphics)
            $unit = $size.Width / 202
            $middle = $size.Width / 2
            $graphics.Clear($background)
            Add-Glow $graphics $middle (150 * $unit) $middle (150 * $unit) $card 255
            Add-Glow $graphics $middle (140 * $unit) (82 * $unit) (82 * $unit) $accent 56
            Add-Icon $graphics ($middle - 46 * $unit) (94 * $unit) (92 * $unit)
            Add-CenteredText $graphics 'CreatorCrate' 'Segoe UI Semibold' (25 * $unit) $text $middle (204 * $unit)
            Add-CenteredText $graphics 'Companion' 'Segoe UI' (17 * $unit) $accent $middle (235 * $unit)

            # A line that fades out to both sides.
            $line = New-Object Drawing.RectangleF ($middle - 44 * $unit), (274 * $unit), (88 * $unit), ([Math]::Max(1, 1.5 * $unit))
            $clear = [Drawing.Color]::FromArgb(0, $accent)
            $brush = New-Object Drawing.Drawing2D.LinearGradientBrush $line, $clear, $clear, 0
            $blend = New-Object Drawing.Drawing2D.ColorBlend 3
            $blend.Colors = @($clear, $accent, $clear)
            $blend.Positions = @(0, 0.5, 1)
            $brush.InterpolationColors = $blend
            $brush.WrapMode = 'TileFlipXY'
            $graphics.FillRectangle($brush, $line)
            $brush.Dispose()
        }

        # The corner of the other pages. Transparent around the tile, because the page behind it is
        # light when Windows uses a contrast theme.
        New-Picture $size.Header $size.Header -Path (Join-Path $OutputDirectory "header-$($size.Scale).png") -Draw {
            param($graphics)
            $unit = $size.Header / 58
            $stroke = [Math]::Max(1, [Math]::Round($unit))
            $near = 3 * $unit + $stroke / 2
            $far = $size.Header - $near
            $corner = 18 * $unit
            $tile = New-Object Drawing.Drawing2D.GraphicsPath
            $tile.AddArc($near, $near, $corner, $corner, 180, 90)
            $tile.AddArc($far - $corner, $near, $corner, $corner, 270, 90)
            $tile.AddArc($far - $corner, $far - $corner, $corner, $corner, 0, 90)
            $tile.AddArc($near, $far - $corner, $corner, $corner, 90, 90)
            $tile.CloseFigure()
            $fill = New-Object Drawing.Drawing2D.LinearGradientBrush (New-Object Drawing.PointF 0, 0),
                (New-Object Drawing.PointF 0, $size.Header), $card, $surface
            $pen = New-Object Drawing.Pen $border, $stroke
            $graphics.FillPath($fill, $tile)
            $graphics.DrawPath($pen, $tile)
            Add-Icon $graphics (9 * $unit) (9 * $unit) (40 * $unit)
            $pen.Dispose()
            $fill.Dispose()
            $tile.Dispose()
        }
    }
}
finally {
    $icon.Dispose()
}
