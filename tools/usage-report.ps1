<#
.SYNOPSIS
    聚合本地使用埋点 usage.jsonl：真实场景的耗时分布、模型加载率、预热效果、取消率等。
.DESCRIPTION
    读取 %APPDATA%\FeatherOCR\usage.jsonl（连同轮转文件 usage-*.jsonl），
    输出识别事件的 p50/p95/max、分阶段耗时、预热效果、按面积分桶、触发来源分布、启动耗时。
    字段由 app 的 telemetry.rs 写入（只记指标不记内容），说明见 docs/testing.md。

    口径说明：
    - e2e_ms 是『按下快捷键 → 出字』，包含用户拖选区的时间（可能几分钟甚至挂机数小时），
      不代表程序响应速度，本脚本不再把它当作端到端耗时。
    - 『松手→出字』= infer_wait_ms（松手提交识别 → 出字），才是用户实际等待的时间。
      新埋点直接记录；旧埋点没有该字段，用 e2e_ms - capture_ms 估算（同样扣掉了拖选时间）。
    - capture_ms 是选区交互 + 抓屏（人的操作时间）；超过 -MaxInteractSec 的视为挂机，
      不进入交互耗时统计，只单独计数。
    - bench 自检抓屏不走真实使用路径，默认不参与耗时与冷识别率统计，-IncludeBench 可纳入。
    - prewarm_hit：本次识别之前按键触发了预热；prewarm_lead_ms：预热被处理 → 识别提交被取走的间隔。
      领先时间应不短于模型加载耗时（约 370 ms），否则加载没能被完全藏进拖选里。
.EXAMPLE
    powershell -File tools/usage-report.ps1             # 全部数据
    powershell -File tools/usage-report.ps1 -Days 14    # 最近 14 天
    powershell -File tools/usage-report.ps1 -Path D:\backup\usage.jsonl
    powershell -File tools/usage-report.ps1 -IncludeBench
#>
[CmdletBinding()]
param(
    # 只统计最近 N 天（0 = 全部）
    [int]$Days = 0,
    # 日志路径（默认 %APPDATA%\FeatherOCR\usage.jsonl）
    [string]$Path = '',
    # 选区交互超过该秒数视为挂机/离开，不进入交互耗时统计
    [double]$MaxInteractSec = 600,
    # 预热领先时间低于该值（ms）视为『没来得及藏住加载』（约等于一次模型加载耗时）
    [double]$LoadRefMs = 400,
    # 把 bench 自检事件也计入统计
    [switch]$IncludeBench
)
$ErrorActionPreference = 'Stop'
if (-not $Path) { $Path = Join-Path $env:APPDATA 'FeatherOCR\usage.jsonl' }
$dir = Split-Path -Parent $Path
$files = @()
if (Test-Path $Path) { $files += $Path }
$files += @(Get-ChildItem $dir -Filter 'usage-*.jsonl' -File -ErrorAction SilentlyContinue | Sort-Object Name | ForEach-Object FullName)

if ($files.Count -eq 0) {
    Write-Host ('没有埋点日志：' + $Path)
    Write-Host '先运行 FeatherOCR 识别几次（设置里开启『本地使用统计』）。'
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
    Write-Host ('时间窗：最近 {0} 天' -f $Days)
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
# 对每个事件取值（脚本块接收事件），丢掉 null，返回 double 数组
function Col($items, [scriptblock]$f) {
    [double[]]@($items | ForEach-Object { & $f $_ } | Where-Object { $null -ne $_ })
}
# 用户松手后的实际等待：新埋点直接取 infer_wait_ms；旧埋点用 e2e_ms - capture_ms 估算
function WaitOf($e) {
    if ($null -ne $e.infer_wait_ms) { return [double]$e.infer_wait_ms }
    if ($null -ne $e.e2e_ms -and $null -ne $e.capture_ms) {
        return [math]::Max(0.0, [double]$e.e2e_ms - [double]$e.capture_ms)
    }
    return $null
}

$rec = @($events | Where-Object { $_.kind -eq 'recognize' })
$ok = @($rec | Where-Object { $_.ok })
$fail = @($rec | Where-Object { -not $_.ok })
$cancel = @($events | Where-Object { $_.kind -eq 'selection_cancel' })
$start = @($events | Where-Object { $_.kind -eq 'start' })

$maxInteractMs = $MaxInteractSec * 1000
$benchOk = @($ok | Where-Object { $_.trigger -eq 'bench' })
if ($IncludeBench) { $real = $ok } else { $real = @($ok | Where-Object { $_.trigger -ne 'bench' }) }
$idleSel = @($real | Where-Object { $null -ne $_.capture_ms -and [double]$_.capture_ms -gt $maxInteractMs })
$idleCancel = @($cancel | Where-Object { $null -ne $_.capture_ms -and [double]$_.capture_ms -gt $maxInteractMs })

Write-Host ''
Write-Host '===== 总览 =====' -ForegroundColor Cyan
[pscustomobject]@{
    识别次数 = $rec.Count
    成功 = $ok.Count
    失败 = $fail.Count
    空结果 = @($ok | Where-Object { $_.chars -eq 0 }).Count
    'bench自检' = $benchOk.Count
    '挂机选区' = $idleSel.Count
    取消次数 = $cancel.Count
    '挂机取消' = $idleCancel.Count
    启动次数 = $start.Count
} | Format-Table -AutoSize | Out-Host
if ($rec.Count -gt 0 -and ($rec.Count + $cancel.Count) -gt 0) {
    $rate = [math]::Round(100.0 * $cancel.Count / ($rec.Count + $cancel.Count), 1)
    Write-Host ('取消率：{0}%（选了但没确认——如果偏高，检查覆盖层交互体验；其中挂机超过 {1:N0}s 的取消 {2} 次）' -f $rate, $MaxInteractSec, $idleCancel.Count)
}

if ($real.Count -gt 0) {
    $newN = @($real | Where-Object { $null -ne $_.infer_wait_ms }).Count
    $interact = @($real | Where-Object { $null -ne $_.capture_ms -and [double]$_.capture_ms -gt 0 -and [double]$_.capture_ms -le $maxInteractMs })
    $withEngine = @($real | Where-Object { $null -ne $_.infer_wait_ms -and $null -ne $_.total_ms })

    Write-Host ''
    Write-Host '===== 耗时（ms，成功事件）=====' -ForegroundColor Cyan
    @(
        StatsLine '松手→出字（用户实际等待）' (Col $real { param($e) WaitOf $e })
        StatsLine ('选区交互+抓屏（<={0:N0}s，人的操作时间）' -f $MaxInteractSec) (Col $interact { param($e) $e.capture_ms })
        StatsLine '引擎总耗时' (Col $real { param($e) $e.total_ms })
        StatsLine '松手等待 - 引擎耗时（IPC/预热残余）' (Col $withEngine { param($e) [double]$e.infer_wait_ms - [double]$e.total_ms })
        StatsLine '检测 det' (Col $real { param($e) $e.det_ms })
        StatsLine '识别 rec' (Col $real { param($e) $e.rec_ms })
        StatsLine '识别-推理 rec_infer' (Col $real { param($e) $e.rec_infer_ms })
        StatsLine '后处理 post' (Col $real { param($e) $e.post_ms })
    ) | Format-Table -AutoSize | Out-Host
    Write-Host ('口径：{0} 条新埋点直接记录 infer_wait_ms；{1} 条旧埋点用 e2e_ms - capture_ms 估算。bench 自检默认不计入。' -f $newN, ($real.Count - $newN))

    $loaded = @($real | Where-Object { $_.loaded })
    $rate = [math]::Round(100.0 * $loaded.Count / $real.Count, 1)
    $avgLoad = ($loaded | ForEach-Object { $_.load_ms } | Measure-Object -Average).Average
    Write-Host ('冷识别率（触发模型加载）：{0}%（{1}/{2}）  平均加载耗时 {3} ms' -f $rate, $loaded.Count, $real.Count, [math]::Round([double]$avgLoad, 1))
    Write-Host '  → 冷识别率偏高说明空闲退出太勤（或使用间隔长）；是否被预热藏住，看下面『预热效果』'

    Write-Host ''
    Write-Host '===== 预热效果（仅含 prewarm 字段的新埋点）=====' -ForegroundColor Cyan
    $pw = @($real | Where-Object { $null -ne $_.prewarm_hit })
    if ($pw.Count -eq 0) {
        Write-Host '还没有新埋点：用更新后的版本识别几次再看。'
    } else {
        $hit = @($pw | Where-Object { $_.prewarm_hit })
        $miss = @($pw | Where-Object { -not $_.prewarm_hit })
        @(
            StatsLine ('预热在前，松手等待（其中仍触发加载 {0} 次）' -f @($hit | Where-Object { $_.loaded }).Count) (Col $hit { param($e) WaitOf $e })
            StatsLine ('无预热，松手等待（其中触发加载 {0} 次）' -f @($miss | Where-Object { $_.loaded }).Count) (Col $miss { param($e) WaitOf $e })
            StatsLine '预热领先时间（预热→识别提交，ms）' (Col $hit { param($e) $e.prewarm_lead_ms })
        ) | Format-Table -AutoSize | Out-Host
        if ($hit.Count -gt 0) {
            $short = @($hit | Where-Object { $null -ne $_.prewarm_lead_ms -and [double]$_.prewarm_lead_ms -lt $LoadRefMs })
            Write-Host ('预热领先不足 {0:N0} ms（可能没藏住加载）：{1}/{2} 次' -f $LoadRefMs, $short.Count, $hit.Count)
        }
    }

    Write-Host ''
    Write-Host '===== 按截图面积分桶（松手→出字 ms）=====' -ForegroundColor Cyan
    $bucket = {
        param($lo, $hi, $label)
        $sel = @($real | Where-Object { $null -ne $_.w -and ($_.w * $_.h) -ge $lo -and ($_.w * $_.h) -lt $hi })
        StatsLine $label (Col $sel { param($e) WaitOf $e })
    }
    @(
        & $bucket 0 100000 '小（<0.1MP，常见取字）'
        & $bucket 100000 500000 '中（0.1–0.5MP）'
        & $bucket 500000 ([double]::MaxValue) '大（>0.5MP，整屏/多栏）'
    ) | Format-Table -AutoSize | Out-Host

    Write-Host ''
    Write-Host '===== 结果规模与来源分布 =====' -ForegroundColor Cyan
    $chars = [double[]]($real | ForEach-Object { $_.chars } | Where-Object { $null -ne $_ })
    if ($chars.Count -gt 0) {
        $s = $chars | Sort-Object
        Write-Host ('识别字符数：p50 {0} · p95 {1} · max {2}' -f (Pctl $s 0.5), (Pctl $s 0.95), $s[-1])
    }
    $real | Group-Object trigger | Sort-Object Count -Descending |
        ForEach-Object { Write-Host ('触发来源 {0,-14} {1,4} 次' -f $_.Name, $_.Count) }
    $real | Group-Object provider | Sort-Object Count -Descending |
        ForEach-Object { Write-Host ('推理设备 {0,-14} {1,4} 次' -f $_.Name, $_.Count) }
}

if ($fail.Count -gt 0) {
    Write-Host ''
    Write-Host '===== 失败原因 Top =====' -ForegroundColor Cyan
    $fail | Group-Object error | Sort-Object Count -Descending | Select-Object -First 5 |
        ForEach-Object { Write-Host ('{0,4} 次  {1}' -f $_.Count, $_.Name) }
}

if ($start.Count -gt 0) {
    Write-Host ''
    Write-Host '===== 启动 =====' -ForegroundColor Cyan
    $tr = [double[]]($start | ForEach-Object { $_.tray_ready_ms } | Where-Object { $null -ne $_ })
    $s = StatsLine '托盘就绪（内部自报）' $tr
    $s | Format-Table -AutoSize | Out-Host
    $start | Group-Object version | Sort-Object Count -Descending |
        ForEach-Object { Write-Host ('版本 {0,-12} {1,4} 次启动' -f $_.Name, $_.Count) }
}

Write-Host ''
Write-Host ('日志文件：' + [string]::Join(', ', ($files | ForEach-Object { Split-Path -Leaf $_ })))
Write-Host '分析窗口外的原始数据可直接按 JSONL 逐行处理。'
