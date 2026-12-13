<#
.SYNOPSIS
    外部计时冷启动：从进程创建到托盘就绪。
.DESCRIPTION
    app 内部自报“托盘就绪”耗时，但那不含进程创建与动态库加载。
    本脚本从外部掐表：Start-Process 时刻 → 日志文件（%APPDATA%\FeatherOCR\logs\featherocr.log）
    新增内容中出现“托盘就绪”行的时刻，重复 N 次取最小/中位/最大。轮询间隔 10ms，测量含轮询粒度误差。
    （release 构建是 Windows 子系统，stderr 没有日志，所以读日志文件而不是重定向 stderr。）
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
$logFile = Join-Path $env:APPDATA 'FeatherOCR\logs\featherocr.log'

# 读取日志文件 offset 之后新增的文本（共享读，app 正在写也不冲突）
function Read-LogFrom([string]$path, [long]$offset) {
    if (-not (Test-Path $path)) { return '' }
    $fs = [System.IO.File]::Open($path, 'Open', 'Read', 'ReadWrite')
    try {
        if ($fs.Length -lt $offset) { $offset = 0 }
        [void]$fs.Seek($offset, 'Begin')
        $sr = New-Object System.IO.StreamReader($fs, [System.Text.Encoding]::UTF8)
        return $sr.ReadToEnd()
    } finally { $fs.Dispose() }
}

$external = New-Object System.Collections.Generic.List[double]
$selfReported = New-Object System.Collections.Generic.List[double]

for ($i = 1; $i -le $Runs; $i++) {
    # 单实例：先确保没有残留实例
    Get-Process featherocr-app -ErrorAction SilentlyContinue | Stop-Process -Force
    Start-Sleep -Milliseconds 300
    $offset = if (Test-Path $logFile) { (Get-Item $logFile).Length } else { 0 }
    $sw = [System.Diagnostics.Stopwatch]::StartNew()
    $p = Start-Process -FilePath $exe -PassThru
    $line = $null
    $deadline = [DateTime]::Now.AddSeconds(15)
    while ([DateTime]::Now -lt $deadline) {
        if ($p.HasExited) { break }
        $m = [regex]::Match((Read-LogFrom $logFile $offset), '托盘就绪[^\r\n]*?([\d.]+)\s*ms')
        if ($m.Success) { $line = $m; break }
        Start-Sleep -Milliseconds 10
    }
    $sw.Stop()
    if ($p.HasExited -and -not $line) {
        throw "第 $i 次运行进程提前退出（可能已有 FeatherOCR 实例？）"
    }
    Stop-Process -Id $p.Id -Force -ErrorAction SilentlyContinue
    Wait-Process -Id $p.Id -ErrorAction SilentlyContinue
    # 预热子进程可能还在：一并清掉，避免影响下一轮
    Get-Process featherocr-app -ErrorAction SilentlyContinue | Stop-Process -Force
    if (-not $line) { throw "第 $i 次运行 15 秒内未等到托盘就绪日志" }

    $ms = $sw.Elapsed.TotalMilliseconds
    $own1 = [double]$line.Groups[1].Value
    $external.Add($ms)
    $selfReported.Add($own1)
    Write-Host ("run {0}: 外部 {1,7:F1} ms   自报 {2,7:F1} ms" -f $i, $ms, $own1)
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
