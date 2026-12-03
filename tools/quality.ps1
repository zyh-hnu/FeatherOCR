<#
.SYNOPSIS
    一键质量门：本地等价于 CI 的全部质量检查。
.DESCRIPTION
    检查项（按执行顺序，任何一步失败立即停止）：
      1. unsafe 架构约束（tools/check-unsafe.ps1，秒级）
      2. 格式 + clippy + 单元/集成测试 + 模型测试（tools/test.ps1）
      3. 文档构建（RUSTDOCFLAGS=-D warnings，防坏掉的文档链接）
      4. cargo-deny：依赖漏洞（advisories）/ 许可证（licenses）/ 版本（bans）/ 来源（sources）
    与 CI（.github/workflows/ci.yml）的 job 一一对应。本地先跑省时间，CI 再兜底。
    各项原理与取舍见 docs/quality.md。
.EXAMPLE
    powershell -File tools/quality.ps1          # 全部检查（含模型测试，需本机有模型与 dll）
    powershell -File tools/quality.ps1 -Fast     # 跳过模型测试与 release 构建
#>
[CmdletBinding()]
param(
    # 透传给 tools/test.ps1：跳过模型测试与 release 构建
    [switch]$Fast
)

$ErrorActionPreference = 'Stop'
$root = Split-Path -Parent $PSScriptRoot
Set-Location $root
$env:CARGO_TERM_COLOR = 'never'
$env:NO_COLOR = '1'

$results = New-Object System.Collections.Generic.List[object]
function Step([string]$title, [scriptblock]$body) {
    Write-Host "`n==> $title" -ForegroundColor Cyan
    $sw = [Diagnostics.Stopwatch]::StartNew()
    & $body
    if ($LASTEXITCODE -ne 0) { throw "失败：$title（退出码 $LASTEXITCODE）" }
    $script:results.Add([pscustomobject]@{ 检查 = $title; 耗时秒 = [math]::Round($sw.Elapsed.TotalSeconds) })
    Write-Host "    ✓ 完成，$([math]::Round($sw.Elapsed.TotalSeconds))s" -ForegroundColor Green
}

try {
    # 1. unsafe 架构约束（独立进程跑：脚本内有 exit）
    Step 'unsafe 架构约束（check-unsafe.ps1）' {
        powershell -NoProfile -File (Join-Path $PSScriptRoot 'check-unsafe.ps1')
    }

    # 2. 三道门 + 模型测试（独立进程跑：脚本内有 exit）
    Step '格式 + clippy + 测试（tools/test.ps1）' {
        $testArgs = @('-NoProfile', '-File', (Join-Path $PSScriptRoot 'test.ps1'))
        if ($Fast) { $testArgs += '-Fast' }
        powershell @testArgs
    }

    # 3. 文档构建：坏掉的 intra-doc 链接等直接失败
    Step 'cargo doc（RUSTDOCFLAGS=-D warnings）' {
        $env:RUSTDOCFLAGS = '-D warnings'
        cargo doc --workspace --no-deps --document-private-items --quiet
    }

    # 4. 依赖供应链检查
    Step 'cargo deny check（漏洞/许可证/版本/来源）' {
        # 2>&1 捕获时 PS5.1 会把原生命令的 stderr 行转成 ErrorRecord，EAP=Stop 会误杀，
        # 因此本步内临时放开，结束/抛错前由 finally 恢复。
        $prev = $ErrorActionPreference
        $ErrorActionPreference = 'Continue'
        try {
            # 用 cargo 子命令方式探测：cargo 会在 CARGO_HOME\bin 里找子命令，不依赖 PATH
            cargo deny --version *> $null
            if ($LASTEXITCODE -ne 0) {
                Write-Host '未安装 cargo-deny。安装：cargo install cargo-deny --locked' -ForegroundColor Red
                throw 'cargo-deny 不可用'
            }
            $out = cargo deny check 2>&1 | Out-String
            $code = $LASTEXITCODE
            if ($code -eq 0) { return }
            # 区分失败原因：只是 RustSec 数据库拉取失败（github.com 网络不通）时本地降级，
            # CI 的 deny job 与每日 audit（audit.yml）用可靠网络兜底漏洞检查。
            $fetchFail = $out -match 'failed to fetch advisory database|Connection was reset|unable to access'
            $rest = cargo deny check licenses bans sources 2>&1 | Out-String
            $restCode = $LASTEXITCODE
            if ($fetchFail -and $restCode -eq 0) {
                Write-Host '⚠ RustSec advisory 数据库拉取失败（网络问题），本地跳过漏洞检查；CI 的 deny job 与每日 audit 会兜底。' -ForegroundColor Yellow
                return
            }
            Write-Host $out
            Write-Host $rest
            throw "cargo deny check 失败（退出码 $code）"
        } finally {
            $ErrorActionPreference = $prev
        }
    }

    Write-Host "`n质量门全部通过 ✅" -ForegroundColor Green
    $results | Format-Table -AutoSize | Out-Host
    exit 0
} catch {
    Write-Host "`n$($_.Exception.Message)" -ForegroundColor Red
    Write-Host "已完成的检查："
    $results | Format-Table -AutoSize | Out-Host
    exit 1
}
