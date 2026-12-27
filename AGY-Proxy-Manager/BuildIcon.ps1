# Rebuild the multi-resolution Windows icon with Windows PowerShell (STA).
$ErrorActionPreference = 'Stop'
Add-Type -AssemblyName PresentationCore, WindowsBase

function Render-Icon([int]$size) {
    $small = $size -le 24
    $visual = [Windows.Media.DrawingVisual]::new()
    $ctx = $visual.RenderOpen()
    $scale = $size / 64.0
    $ctx.PushTransform([Windows.Media.ScaleTransform]::new($scale, $scale))
    $tile = [Windows.Media.LinearGradientBrush]::new([Windows.Media.Color]'#00A79A', [Windows.Media.Color]'#093063', 62.0)
    $tile.GradientStops.Add([Windows.Media.GradientStop]::new([Windows.Media.Color]'#006D78', 0.50))
    $inset = if ($small) { 0 } else { 1 }
    $radius = if ($small) { 14 } else { 16 }
    $ctx.DrawRoundedRectangle($tile, $null, [Windows.Rect]::new($inset, $inset, 64-2*$inset, 64-2*$inset), $radius, $radius)

    # At tray scale the arrow shaft occupies two full pixels at 100% and the counter is wider.
    if ($small) {
        $arch = 'M 5,52 L 23,15 Q 26,9 31,9 Q 36,9 39,15 L 44,25 L 32,25 L 31,22 L 17,52 Z'
        $arrow = 'M 29,36 L 44,36 L 44,28 L 60,40 L 44,52 L 44,44 L 25,44 Z'
    } else {
        $arch = 'M 7,50 L 24.4,14.8 C 27.1,9.2 34.9,9.2 37.6,14.8 L 43.2,26 L 32.6,26 L 31,22.5 L 17.6,50.6 Q 17,52 15.4,52 L 8.3,52 Q 6,52 7,50 Z'
        $arrow = 'M 29.5,36 L 44,36 L 44,30.3 Q 44,28.5 45.5,29.7 L 58,39 Q 59.3,40 58,41 L 45.5,50.4 Q 44,51.6 44,49.7 L 44,44 L 25.7,44 Z'
    }
    $ctx.DrawGeometry([Windows.Media.Brushes]::White, $null, [Windows.Media.Geometry]::Parse($arch))
    $mint = [Windows.Media.LinearGradientBrush]::new([Windows.Media.Color]'#51E8D1', [Windows.Media.Color]'#BDFFCF', 0.0)
    $ctx.DrawGeometry($mint, $null, [Windows.Media.Geometry]::Parse($arrow))
    $ctx.Pop()
    $ctx.Close()

    $bitmap = [Windows.Media.Imaging.RenderTargetBitmap]::new($size, $size, 96, 96, [Windows.Media.PixelFormats]::Pbgra32)
    $bitmap.Render($visual)
    # Older System.Drawing decoders assume a bottom-up DIB for non-256px entries.
    if ($size -lt 256) {
        $stride = 4 * $size
        $maskStride = 4 * [int][Math]::Ceiling($size / 32.0)
        $pixels = [byte[]]::new($stride * $size)
        $bgra = [Windows.Media.Imaging.FormatConvertedBitmap]::new($bitmap, [Windows.Media.PixelFormats]::Bgra32, $null, 0)
        $bgra.CopyPixels($pixels, $stride, 0)
        $dib = [IO.MemoryStream]::new()
        $out = [IO.BinaryWriter]::new($dib)
        try {
            foreach ($field in @(40, $size, (2 * $size), 0x200001, 0, $pixels.Length, 0, 0, 0, 0)) { $out.Write([int]$field) }
            $mask = [byte[]]::new($maskStride * $size)
            for ($row = 0; $row -lt $size; $row++) {
                $start = ($size - 1 - $row) * $stride
                $out.Write($pixels, $start, $stride)
                for ($x = 0; $x -lt $size; $x++) {
                    if ($pixels[$start + 4*$x + 3] -eq 0) {
                        $index = $row * $maskStride + ($x -shr 3)
                        $mask[$index] = $mask[$index] -bor (128 -shr ($x % 8))
                    }
                }
            }
            $out.Write($mask)
            return ,$dib.ToArray()
        }
        finally { $out.Dispose() }
    }
    $encoder = [Windows.Media.Imaging.PngBitmapEncoder]::new()
    $encoder.Frames.Add([Windows.Media.Imaging.BitmapFrame]::Create($bitmap))
    $stream = [IO.MemoryStream]::new()
    try { $encoder.Save($stream); return ,$stream.ToArray() }
    finally { $stream.Dispose() }
}

$sizes = 16,20,24,32,40,48,64,96,128,256
$images = foreach ($size in $sizes) { Render-Icon $size }
$writer = [IO.BinaryWriter]::new([IO.File]::Create((Join-Path $PSScriptRoot 'src\AgyProxy.ico')))
try {
    $writer.Write([uint16]0)
    $writer.Write([uint16]1)
    $writer.Write([uint16]$sizes.Length)
    $offset = 6 + 16 * $sizes.Length
    for ($i = 0; $i -lt $sizes.Length; $i++) {
        $dimension = [byte]($sizes[$i] % 256)
        $writer.Write($dimension)
        $writer.Write($dimension)
        $writer.Write([uint16]0)
        $writer.Write([uint16]1)
        $writer.Write([uint16]32)
        $writer.Write([uint32]$images[$i].Length)
        $writer.Write([uint32]$offset)
        $offset += $images[$i].Length
    }
    foreach ($image in $images) { $writer.Write([byte[]]$image) }
}
finally { $writer.Dispose() }
[IO.File]::WriteAllBytes((Join-Path $PSScriptRoot 'AgyProxy.png'), $images[-1])
