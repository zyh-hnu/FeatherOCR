<#
.SYNOPSIS
    外部计时冷启动：从进程创建到托盘就绪。
.DESCRIPTION
    app 内部自报“托盘就绪”耗时，但那不含进程创建与动态库加载。
    本脚本从外部掐表：Start-Process 时刻 → stderr 出现“托盘就绪”日志行的时刻，
    重复 N 次取最小/中位/最大。轮询间隔 10ms，测量含轮询粒度误差。
    前提：cargo build --release -p featherocr-app 已构建。
.EXAMPLE
    powershell -File tools/measure-startup.ps1 -Runs 5
#>
[CmdletBinding()]
param(
    [int]$Runs = 5
)
$ErrorActionPreference = 'Stop'
$exe = Join-Path $PSScriptRoot '..\target\release\featherocr-app.exe' | Resolve-Path
if (-not (Test-Path $exe)) { throw "找不到 $exe，先 cargo build --release -p featherocr-app" }

$external = New-Object System.Collections.Generic.List[double]
$selfReported = New-Object System.Collections.Generic.List[double]

for ($i = 1; $i -le $Runs; $i++) {
    $log = Join-Path $env:TEMP "featherocr-startup-$i.log"
    Remove-Item $log -ErrorAction SilentlyContinue
    $sw = [System.Diagnostics.Stopwatch]::StartNew()
    $p = Start-Process -FilePath $exe -RedirectStandardError $log -PassThru
    $line = $null
    $deadline = [DateTime]::Now.AddSeconds(15)
    while ([DateTime]::Now -lt $deadline) {
        if (-not $p.HasExited -and (Test-Path $log)) {
            $line = Select-String -Path $log -Pattern '托盘就绪' -ErrorAction SilentlyContinue |
                Select-Object -First 1
            if ($line) { break }
        }
        Start-Sleep -Milliseconds 10
    }
    $sw.Stop()
    if ($p.HasExited) {
        $errLog = if (Test-Path $log) { Get-Content $log -Raw } else { '(无输出)' }
        throw "第 $i 次运行进程提前退出（可能已有 FeatherOCR 实例？）：$errLog"
    }
    Stop-Process -Id $p.Id -Force
    Wait-Process -Id $p.Id -ErrorAction SilentlyContinue
    if (-not $line) { throw "第 $i 次运行 15 秒内未等到托盘就绪日志" }

    $ms = $sw.Elapsed.TotalMilliseconds
    $external.Add($ms)
    if ($line.Line -match '([\d.]+)\s*ms') { $selfReported.Add([double]$Matches[1]) }
    Write-Host ("run {0}: 外部 {1,7:F1} ms   自报 {2,7:F1} ms" -f $i, $ms, [double]$Matches[1])
}

function Stats($list) {
    $sorted = $list | Sort-Object
    $n = $sorted.Count
    $median = if ($n % 2 -eq 1) { $sorted[[int](($n - 1) / 2)] } else { ($sorted[$n / 2 - 1] + $sorted[$n / 2]) / 2 }
    [PSCustomObject]@{ min = ($sorted[0]); median = $median; max = $sorted[$n - 1] }
}
$ext = Stats $external
$own = Stats $selfReported
Write-Host ""
Write-Host ("外部计时（{0} 次）：最小 {1:F0} ms · 中位 {2:F0} ms · 最大 {3:F0} ms" -f $Runs, $ext.min, $ext.median, $ext.max)
Write-Host ("内部自报（{0} 次）：最小 {1:F0} ms · 中位 {2:F0} ms · 最大 {3:F0} ms" -f $Runs, $own.min, $own.median, $own.max)
Write-Host "外部 - 内部 ≈ 进程创建 + 动态库加载 + 轮询粒度（10ms）"
