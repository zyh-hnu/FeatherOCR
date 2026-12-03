<#
.SYNOPSIS
    真实截图数据集采集：批量抓屏存 PNG + 生成 OCR 草稿标注。
.DESCRIPTION
    对应 docs/testing.md 的真实截图数据集：
      1. 用 featherocr-capture 的 snap 示例抓取指定矩形（物理像素）存 PNG；
      2. 用 featherocr-bench 对每张跑一次 OCR，把识别文本写进 <name>.draft.txt（草稿）；
      3. 人工校对：对照截图把草稿改对、改名成 <name>.txt 即完成标注（.txt 参与评测，
         .draft.txt 不参与）。
    图片保存到 test-data/screenshots/（已 gitignore，不入库）。
    判定阈值等说明见 crates/engine/tests/model_screenshots.rs 顶部注释。
.EXAMPLE
    # 预设矩形（整屏 + 半屏 + 常见截图尺寸），先看一眼屏幕内容再跑更佳
    powershell -File tools/collect-screenshots.ps1 -Presets

    # 指定矩形（x,y,w,h，多组用分号分隔）
    powershell -File tools/collect-screenshots.ps1 -Rects "100,100,600,200;50,600,900,300"
#>
[CmdletBinding()]
param(
    # 矩形列表，分号分隔（-File 模式下数组参数不可靠）："x,y,w,h;x,y,w,h"
    [string]$Rects = '',
    # 预设采集：虚拟桌面 + 主屏整屏/半屏 + 常见尺寸区域
    [switch]$Presets,
    # 输出目录（默认 test-data/screenshots）
    [string]$OutDir = '',
    # 额外写入 <name>.draft.txt（OCR 草稿，人工校对后改名为 .txt）
    [switch]$NoDraft
)
$ErrorActionPreference = 'Stop'
$root = Split-Path -Parent $PSScriptRoot
if (-not $OutDir) { $OutDir = Join-Path $root 'test-data\screenshots' }
Set-Location $root
$env:NO_COLOR = '1'

Write-Host "==> 构建 snap 示例与 bench（release）" -ForegroundColor Cyan
cargo build -p featherocr-capture --release --example snap --quiet
if ($LASTEXITCODE -ne 0) { throw '构建 snap 失败' }
cargo build -p featherocr-bench --release --quiet
if ($LASTEXITCODE -ne 0) { throw '构建 bench 失败' }
$snap = "target\release\examples\snap.exe"
$bench = "target\release\featherocr-bench.exe"
if (-not (Test-Path $snap)) { $snap = "target\release\examples\snap.exe" }

if ($Presets) {
    Write-Host "==> 读取显示器布局" -ForegroundColor Cyan
    $list = & $snap --list
    $list | ForEach-Object { Write-Host "    $_" }
    $vd = $list | Where-Object { $_ -match '^virtual_desktop' }
    $vd -match 'x=(-?\d+) y=(-?\d+) w=(\d+) h=(\d+)' | Out-Null
    $vx = [int]$Matches[1]; $vy = [int]$Matches[2]; $vw = [int]$Matches[3]; $vh = [int]$Matches[4]
    $primary = $list | Where-Object { $_ -match '^monitor .*primary=True' } | Select-Object -First 1
    $primary -match 'x=(-?\d+) y=(-?\d+) w=(\d+) h=(\d+)' | Out-Null
    $px = [int]$Matches[1]; $py = [int]$Matches[2]; $pw = [int]$Matches[3]; $ph = [int]$Matches[4]
    $rectList = @(
        # 整屏（检测/排版压力样本）
        "$px,$py,$pw,$ph",
        "$vx,$vy,$vw,$vh",
        # 半屏（中等密度）
        "$px,$py,$([math]::Floor($pw / 2)),$ph",
        "$px,$([math]::Floor($py + $ph / 2)),$pw,$([math]::Floor($ph / 2))",
        # 常见截图取字尺寸（识别精度主力样本）
        "$px,$py,760,220",
        "$px,$([math]::Floor($py + $ph * 0.3)),620,120",
        "$px,$([math]::Floor($py + $ph * 0.5)),900,300",
        "$px,$([math]::Floor($py + $ph * 0.7)),560,80",
        "$px,$([math]::Floor($py + $ph - 200)),1000,160"
    )
}
if (-not $rectList -or $rectList.Count -eq 0) {
    $rectList = @($Rects.Split(';') | ForEach-Object { $_.Trim() } | Where-Object { $_ })
}
if ($rectList.Count -eq 0) {
    throw '未指定矩形：用 -Rects "x,y,w,h;x,y,w,h" 或 -Presets'
}
New-Item -ItemType Directory -Force -Path $OutDir | Out-Null

$stamp = Get-Date -Format 'yyyyMMdd_HHmmss'
$i = 0
$collected = New-Object System.Collections.Generic.List[string]
foreach ($rect in $rectList) {
    $i++
    $parts = $rect.Split(',')
    if ($parts.Count -ne 4) { Write-Host "跳过非法矩形：$rect" -ForegroundColor Yellow; continue }
    $name = "shot_{0}_{1}x{2}" -f $stamp, $parts[2], $parts[3]
    $png = Join-Path $OutDir "$name.png"
    Write-Host ("==> [{0}/{1}] 抓取 {2} -> {3}" -f $i, $rectList.Count, $rect, $name) -ForegroundColor Cyan
    & $snap ([int]$parts[0]) ([int]$parts[1]) ([int]$parts[2]) ([int]$parts[3]) $png
    if ($LASTEXITCODE -ne 0) { Write-Host "    抓取失败，跳过" -ForegroundColor Yellow; continue }
    $collected.Add($png)
}

if (-not $NoDraft -and $collected.Count -gt 0) {
    Write-Host "==> 生成 OCR 草稿（featherocr-bench 单张跑一遍）" -ForegroundColor Cyan
    foreach ($png in $collected) {
        $tmp = Join-Path $env:TEMP ("featherocr-collect-" + [IO.Path]::GetFileNameWithoutExtension($png) + ".json")
        & $bench --images $png --repeat 1 --json $tmp *> $null
        if ($LASTEXITCODE -eq 0 -and (Test-Path $tmp)) {
            $report = Get-Content $tmp -Raw | ConvertFrom-Json
            if ($report.images.Count -gt 0) {
                $text = $report.images[0].text
                if ($null -ne $text -and $text.Trim() -ne '') {
                    [IO.File]::WriteAllText("$($png.Substring(0, $png.Length - 4)).draft.txt", $text)
                } else {
                    [IO.File]::WriteAllText("$($png.Substring(0, $png.Length - 4)).draft.txt", "# 识别为空")
                }
            }
            Remove-Item $tmp -ErrorAction SilentlyContinue
        } else {
            Write-Host "    草稿失败：$(Split-Path -Leaf $png)（可能缺模型/dll）" -ForegroundColor Yellow
        }
    }
}

Write-Host ""
Write-Host "采集完成：$($collected.Count) 张 -> $OutDir" -ForegroundColor Green
Write-Host "下一步（标注）：打开目录对照截图，把 <name>.draft.txt 校对改对后改名为 <name>.txt；" 
Write-Host "  首行可写 '# cer_max=0.30' 放宽该图阈值（默认 0.20）。"
Write-Host "评测：powershell -File tools/test.ps1（真实截图自动参与），或"
Write-Host "  target\release\featherocr-bench.exe --images test-data\screenshots --repeat 3"
