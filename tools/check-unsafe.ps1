<#
.SYNOPSIS
    架构约束检查：unsafe 代码只允许出现在白名单文件里。
.DESCRIPTION
    对应 docs/architecture.md 的设计约束 4。实际落地形态是：
    每个 crate 根 #![deny(unsafe_code)]，个别模块用 allow(unsafe_code) 显式豁免。
    本脚本把"哪些文件可以豁免"变成一份受检视的白名单，防止 unsafe 悄悄扩散。

    三条规则：
    1. 每个 crate 根必须有 #![deny(unsafe_code)]。
    2. unsafe 代码与 allow(unsafe_code) 只能出现在白名单文件。
    3. 含 unsafe 的白名单文件必须至少有一条 SAFETY 注释。

    想新增 unsafe 文件：先想清楚能不能安全地写；确需新增时，
    把文件加进 $unsafeWhitelist 并说明理由（提交说明/评审意见）。
.EXAMPLE
    powershell -File tools/check-unsafe.ps1
#>
[CmdletBinding()]
param()
$ErrorActionPreference = 'Stop'
$root = Split-Path -Parent $PSScriptRoot
Set-Location $root

# 规则 1：四个 crate 根（engine/capture 的 lib.rs，app/bench 的 main.rs）
$crateRoots = @(
    'crates/engine/src/lib.rs',
    'crates/capture/src/lib.rs',
    'crates/app/src/main.rs',
    'crates/bench/src/main.rs'
)

# 规则 2：允许出现 unsafe 的文件（相对路径，正斜杠）。
# engine 全 crate 无 unsafe，刻意不在白名单里 —— 请保持。
$unsafeWhitelist = @(
    'crates/capture/src/grab.rs',        # GDI 屏幕捕获
    'crates/capture/src/monitor.rs',     # 多显示器/DPI 枚举
    'crates/capture/src/selection.rs',  # Win32 选区覆盖层窗口
    'crates/capture/src/wake.rs',        # 自动复位唤醒事件（选区循环 / 托盘消息泵共用）
    'crates/app/src/main.rs',            # EmptyWorkingSet / 进程内存计数
    'crates/app/src/tray_loop.rs',       # 托盘消息泵
    'crates/app/src/single_instance.rs', # 命名互斥体单实例
    'crates/app/src/hotkey.rs',          # 快捷键消息循环
    'crates/app/src/clipboard_watch.rs', # 剪贴板序号查询（GetClipboardSequenceNumber）
    'crates/app/src/console.rs',         # 命令行模式附着父进程控制台（AttachConsole）
    'crates/app/src/toast.rs',           # 识别进度浮标（GDI 小窗口）
    'crates/app/src/fonts.rs',           # 字体只读 mmap
    'crates/bench/src/main.rs'           # 进程内存计数
)

# unsafe 的实际语法形态：unsafe 块 / unsafe fn / unsafe impl / unsafe trait / 豁免属性
$unsafePattern = 'allow\(unsafe_code\)|unsafe\s*(\{|fn|impl|trait)'

# 需要 SAFETY 注释的真实 unsafe 语法（不含 allow 属性本身）
$unsafeSyntax = 'unsafe\s*(\{|fn|impl|trait)'

function ToRel([string]$path) {
    return ($path.Substring($root.Length + 1) -replace '\\', '/')
}

$errors = New-Object System.Collections.Generic.List[string]

# --- 规则 1：crate 根必须 deny unsafe ---
foreach ($r in $crateRoots) {
    $p = Join-Path $root $r
    if (-not (Test-Path $p)) { $errors.Add("crate 根不存在：$r"); continue }
    if (-not (Select-String -Path $p -Pattern 'deny\(unsafe_code\)' -Quiet)) {
        $errors.Add("$r 缺少 #![deny(unsafe_code)]（crate 根必须显式拒绝 unsafe）")
    }
}

# --- 规则 2 + 3：扫描 crates/ 下全部 .rs ---
$files = Get-ChildItem -Path (Join-Path $root 'crates') -Recurse -Filter '*.rs'
$used = New-Object System.Collections.Generic.HashSet[string]
foreach ($f in $files) {
    $rel = ToRel $f.FullName
    $lines = @(Get-Content -LiteralPath $f.FullName -Encoding UTF8)
    $hasUnsafe = $false
    foreach ($l in $lines) { if ($l -match $unsafePattern) { $hasUnsafe = $true; break } }
    if (-not $hasUnsafe) { continue }
    $used.Add($rel) | Out-Null
    if ($unsafeWhitelist -notcontains $rel) {
        $errors.Add("$rel 含 unsafe 或 allow(unsafe_code)，但不在白名单里（tools/check-unsafe.ps1）")
    }
    # 规则 3：每一处 unsafe 都要有 SAFETY 注释（该行前 8 行到后 2 行内），而不是整个文件出现一次就算
    $sites = 0
    for ($i = 0; $i -lt $lines.Count; $i++) {
        $line = $lines[$i]
        if ($line.TrimStart().StartsWith('//')) { continue }
        if ($line -notmatch $unsafeSyntax) { continue }
        $sites++
        $from = [Math]::Max(0, $i - 8)
        $to = [Math]::Min($lines.Count - 1, $i + 2)
        $window = $lines[$from..$to] -join "`n"
        if ($window -cnotmatch 'SAFETY|# Safety') {
            $errors.Add(("{0}:{1} unsafe 处缺少 SAFETY 注释（须在其前 8 行或后 2 行内说明理由）：{2}" -f $rel, ($i + 1), $line.Trim()))
        }
    }
    if ($sites -eq 0 -and $hasUnsafe) { $unsafeSitesNote = $true }
}

# --- 白名单反向检查：列出的文件必须真实存在 ---
foreach ($w in $unsafeWhitelist) {
    if (-not (Test-Path (Join-Path $root $w))) {
        $errors.Add("白名单文件不存在：$w（请更新 tools/check-unsafe.ps1）")
    }
}

if ($errors.Count -gt 0) {
    Write-Host "unsafe 架构约束检查：失败（$($errors.Count) 项）" -ForegroundColor Red
    $errors | ForEach-Object { Write-Host "  - $_" -ForegroundColor Red }
    exit 1
}
Write-Host "unsafe 架构约束检查：通过（unsafe 集中在 $($used.Count) 个白名单文件，均带 SAFETY 注释）" -ForegroundColor Green
exit 0
