<#
.SYNOPSIS
    聚合本地使用埋点 usage.jsonl：真实场景的耗时分布、模型加载率、取消率等。
.DESCRIPTION
    读取 %APPDATA%\FeatherOCR\usage.jsonl（连同轮转文件 usage-*.jsonl），
    输出识别事件的 p50/p95/max、分阶段耗时、按面积分桶、触发来源分布、启动耗时。
    字段由 app 的 telemetry.rs 写入（只记指标不记内容），说明见 docs/testing.md。
.EXAMPLE
    powershell -File tools/usage-report.ps1             # 全部数据
    powershell -File tools/usage-report.ps1 -Days 14    # 最近 14 天
    powershell -File tools/usage-report.ps1 -Path D:\backup\usage.jsonl
#>
[CmdletBinding()]
param(
    # 只统计最近 N 天（0 = 全部）
    [int]$Days = 0,
    # 日志路径（默认 %APPDATA%\FeatherOCR\usage.jsonl）
    [string]$Path = ''
)
$ErrorActionPreference = 'Stop'
if (-not $Path) { $Path = Join-Path $env:APPDATA 'FeatherOCR\usage.jsonl' }
$dir = Split-Path -Parent $Path
$files = @()
if (Test-Path $Path) { $files += $Path }
$files += @(Get-ChildItem $dir -Filter 'usage-*.jsonl' -File -ErrorAction SilentlyContinue | Sort-Object Name | ForEach-Object FullName)

if ($files.Count -eq 0) {
    Write-Host "没有埋点日志：$Path`n先运行 FeatherOCR 识别几次（设置里开启『本地使用统计』）。"
    exit 0
}

$events = foreach ($f in $files) {
    foreach ($line in (Get-Content $f -ErrorAction SilentlyContinue)) {
        if ($line.Trim()) { try { $line | ConvertFrom-Json } catch { } }
    }
}
if ($Days -gt 0) {
    $cutoff = [DateTimeOffset]::Now.ToUnixTimeMilliseconds() - $Days * 86400000
    $events = $events | Where-Object { $_.ms -ge $cutoff }
    Write-Host "时间窗：最近 $Days 天"
}

function Pctl([object[]]$sorted, [double]$q) {
    if ($sorted.Count -eq 0) { return $null }
    $idx = [math]::Min($sorted.Count - 1, [math]::Floor(($sorted.Count - 1) * $q))
    return [double]$sorted[$idx]
}
function StatsLine([string]$name, [double[]]$v) {
    if (-not $v -or $v.Count -eq 0) { return [pscustomobject]@{ 指标 = $name; n = 0; p50 = $null; p95 = $null; max = $null; 均值 = $null } }
    $s = $v | Sort-Object
    [pscustomobject]@{
        指标  = $name
        n     = $v.Count
        p50   = [math]::Round((Pctl $s 0.50), 1)
        p95   = [math]::Round((Pctl $s 0.95), 1)
        max   = [math]::Round([double]$s[-1], 1)
        均值   = [math]::Round(($v | Measure-Object -Average).Average, 1)
    }
}

$rec = @($events | Where-Object { $_.kind -eq 'recognize' })
$ok = @($rec | Where-Object { $_.ok })
$fail = @($rec | Where-Object { -not $_.ok })
$cancel = @($events | Where-Object { $_.kind -eq 'selection_cancel' })
$start = @($events | Where-Object { $_.kind -eq 'start' })

Write-Host "`n===== 总览 =====" -ForegroundColor Cyan
[pscustomobject]@{
    识别次数   = $rec.Count
    成功     = $ok.Count
    失败     = $fail.Count
    空结果   = @($ok | Where-Object { $_.chars -eq 0 }).Count
    取消次数   = $cancel.Count
    启动次数   = $start.Count
} | Format-Table -AutoSize | Out-Host
if ($rec.Count -gt 0 -and ($rec.Count + $cancel.Count) -gt 0) {
    $rate = [math]::Round(100.0 * $cancel.Count / ($rec.Count + $cancel.Count), 1)
    Write-Host "取消率：$rate%（选了但没确认——如果偏高，检查覆盖层交互体验）"
}

if ($ok.Count -gt 0) {
    Write-Host "`n===== 耗时（ms，成功事件）=====" -ForegroundColor Cyan
    @(
        StatsLine '端到端（截图→出字）' ([double[]]($ok | ForEach-Object { $_.e2e_ms } | Where-Object { $null -ne $_ }))
        StatsLine '选区覆盖层（交互+抓屏）' ([double[]]($ok | ForEach-Object { $_.capture_ms } | Where-Object { $null -ne $_ }))
        StatsLine '引擎总耗时' ([double[]]($ok | ForEach-Object { $_.total_ms } | Where-Object { $null -ne $_ }))
        StatsLine '检测 det' ([double[]]($ok | ForEach-Object { $_.det_ms } | Where-Object { $null -ne $_ }))
        StatsLine '识别 rec' ([double[]]($ok | ForEach-Object { $_.rec_ms } | Where-Object { $null -ne $_ }))
        StatsLine '识别-推理 rec_infer' ([double[]]($ok | ForEach-Object { $_.rec_infer_ms } | Where-Object { $null -ne $_ }))
        StatsLine '后处理 post' ([double[]]($ok | ForEach-Object { $_.post_ms } | Where-Object { $null -ne $_ }))
    ) | Format-Table -AutoSize | Out-Host

    $loaded = @($ok | Where-Object { $_.loaded })
    if ($ok.Count -gt 0) {
        $rate = [math]::Round(100.0 * $loaded.Count / $ok.Count, 1)
        Write-Host "冷识别率（触发模型加载）：$rate%   平均加载耗时 $((($loaded | ForEach-Object { $_.load_ms } | Measure-Object -Average).Average) ) ms"
        Write-Host "  → 冷识别率偏高说明空闲卸载太勤（或使用间隔长），可调大『空闲卸载秒数』"
    }

    Write-Host "`n===== 按截图面积分桶（端到端 ms）=====" -ForegroundColor Cyan
    $bucket = {
        param($lo, $hi, $label)
        $sel = @($ok | Where-Object { $null -ne $_.w -and ($_.w * $_.h) -ge $lo -and ($_.w * $_.h) -lt $hi })
        $s = [double[]]($sel | ForEach-Object { $_.e2e_ms } | Where-Object { $null -ne $_ })
        StatsLine $label $s
    }
    @(
        & $bucket 0 100000 '小（<0.1MP，常见取字）'
        & $bucket 100000 500000 '中（0.1–0.5MP）'
        & $bucket 500000 ([double]::MaxValue) '大（>0.5MP，整屏/多栏）'
    ) | Format-Table -AutoSize | Out-Host

    Write-Host "`n===== 结果规模与来源分布 =====" -ForegroundColor Cyan
    $chars = [double[]]($ok | ForEach-Object { $_.chars } | Where-Object { $null -ne $_ })
    if ($chars.Count -gt 0) {
        $s = $chars | Sort-Object
        Write-Host ("识别字符数：p50 {0} · p95 {1} · max {2}" -f (Pctl $s 0.5), (Pctl $s 0.95), $s[-1])
    }
    $ok | Group-Object trigger | Sort-Object Count -Descending |
        ForEach-Object { Write-Host ("触发来源 {0,-14} {1,4} 次" -f $_.Name, $_.Count) }
    $ok | Group-Object provider | Sort-Object Count -Descending |
        ForEach-Object { Write-Host ("推理设备 {0,-14} {1,4} 次" -f $_.Name, $_.Count) }
}

if ($fail.Count -gt 0) {
    Write-Host "`n===== 失败原因 Top =====" -ForegroundColor Cyan
    $fail | Group-Object error | Sort-Object Count -Descending | Select-Object -First 5 |
        ForEach-Object { Write-Host ("{0,4} 次  {1}" -f $_.Count, $_.Name) }
}

if ($start.Count -gt 0) {
    Write-Host "`n===== 启动 =====" -ForegroundColor Cyan
    $tr = [double[]]($start | ForEach-Object { $_.tray_ready_ms } | Where-Object { $null -ne $_ })
    $s = StatsLine '托盘就绪（内部自报）' $tr
    $s | Format-Table -AutoSize | Out-Host
    $start | Group-Object version | Sort-Object Count -Descending |
        ForEach-Object { Write-Host ("版本 {0,-12} {1,4} 次启动" -f $_.Name, $_.Count) }
}

Write-Host "`n日志文件：$([string]::Join(', ', ($files | ForEach-Object { Split-Path -Leaf $_ })))"
Write-Host "分析窗口外的原始数据可直接按 JSONL 逐行处理。"
