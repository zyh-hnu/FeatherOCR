<#
.SYNOPSIS
    生成 OCR 模型测试用的合成文字图片夹具（含标准答案）。
.DESCRIPTION
    使用系统字体（微软雅黑 / 等线 / Consolas）渲染若干行文字，输出 PNG 和同名 .txt 标准答案（每行一条）。
    夹具为纯合成文字，无隐私，提交入库：crates/engine/tests/fixtures/
.EXAMPLE
    powershell -File tools/gen-fixtures.ps1
#>
[CmdletBinding()]
param(
    [string]$OutDir = ''
)

$ErrorActionPreference = 'Stop'
if (-not $OutDir) { $OutDir = Join-Path (Split-Path -Parent $PSScriptRoot) 'crates\engine\tests\fixtures' }
Add-Type -AssemblyName System.Drawing
New-Item -ItemType Directory -Force -Path $OutDir | Out-Null

function New-Fixture {
    param(
        [string]$Name,
        [int]$Width, [int]$Height,
        [System.Drawing.Color]$Bg, [System.Drawing.Color]$Fg,
        [string]$FontName, [float]$FontSize,
        [string[]]$Lines,          # 每个元素一行
        [float]$LineGap = 10,
        [float]$Margin = 24
    )
    $bmp = New-Object System.Drawing.Bitmap $Width, $Height
    $g = [System.Drawing.Graphics]::FromImage($bmp)
    $g.Clear($Bg)
    $g.TextRenderingHint = [System.Drawing.Text.TextRenderingHint]::AntiAliasGridFit
    $g.PixelOffsetMode = [System.Drawing.Drawing2D.PixelOffsetMode]::HighQuality
    $font = New-Object System.Drawing.Font($FontName, $FontSize, [System.Drawing.FontStyle]::Regular, [System.Drawing.GraphicsUnit]::Pixel)
    $brush = New-Object System.Drawing.SolidBrush($Fg)
    $y = $Margin
    foreach ($line in $Lines) {
        $g.DrawString($line, $font, $brush, $Margin, $y)
        $y += $FontSize + $LineGap
    }
    $g.Dispose()
    $png = Join-Path $OutDir "$Name.png"
    $bmp.Save($png, [System.Drawing.Imaging.ImageFormat]::Png)
    $bmp.Dispose()
    $font.Dispose(); $brush.Dispose()
    [IO.File]::WriteAllLines((Join-Path $OutDir "$Name.txt"), $Lines, (New-Object Text.UTF8Encoding $false))
    Write-Host "[ok ] $Name.png  ${Width}x${Height}  $($Lines.Count) 行"
}

$white = [System.Drawing.Color]::White
$black = [System.Drawing.Color]::FromArgb(32, 32, 32)
$dark  = [System.Drawing.Color]::FromArgb(30, 30, 34)
$light = [System.Drawing.Color]::FromArgb(230, 230, 230)

# 1. 单行中文大字（最简单）
New-Fixture 'zh_single_28' 560 80 $white $black 'Microsoft YaHei UI' 28 @('截图取字工具 FeatherOCR')
# 2. 多行中英混排，正常字号
New-Fixture 'mixed_lines_16' 760 220 $white $black 'Microsoft YaHei UI' 16 @(
    '订单号：20261201-0042',
    '金额：￥1,280.50（含税）',
    '收货人：张三  电话：138-0000-0000',
    'The quick brown fox jumps over the lazy dog.',
    '地址：北京市海淀区中关村大街 27 号院 3 号楼 5 层'
)
# 3. 小字 12px（截图里最常见的字号）
New-Fixture 'small_12' 620 120 $white $black 'Microsoft YaHei UI' 12 @(
    '统一社会信用代码：91110108MA01ABCD2X',
    '文件大小 2.4 MB  修改日期 2026/11/30 16:15'
)
# 4. 深色背景浅色字
New-Fixture 'dark_bg_15' 520 110 $dark $light 'Microsoft YaHei UI' 15 @(
    '深色模式下的文字识别测试',
    'cargo build --release  Finished in 3.42s'
)
# 5. 英文等宽字体（代码）
New-Fixture 'code_consolas_14' 640 130 $white $black 'Consolas' 14 @(
    'fn main() { println!("hello, 世界"); }',
    'let x: Vec<u32> = (0..10).collect();',
    'if a > b { swap(a, b); }'
)
# 6. 标点与符号密集
New-Fixture 'punct_18' 700 70 $white $black 'Microsoft YaHei UI' 18 @(
    '【重点】"引号"、<标签>、&符号; 分号? 问号! 感叹——省略号……（括号）'
)
# 7. 空白图（应无结果）
New-Fixture 'blank' 300 120 $white $white 'Microsoft YaHei UI' 16 @()

Write-Host "完成：$OutDir"
