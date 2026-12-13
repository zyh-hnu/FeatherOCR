<#
.SYNOPSIS
    一键跑全部测试：格式、clippy、单元/集成测试；本机有模型时再跑模型测试与性能测试。
.DESCRIPTION
    对应 docs/testing.md 的"提交前三道门"加上模型测试。任何一步失败立即停止并以非零退出。
.EXAMPLE
    powershell -File tools/test.ps1            # 全部（含模型测试）
    powershell -File tools/test.ps1 -Fast      # 跳过模型测试与 release 构建
#>
[CmdletBinding()]
param(
    [switch]$Fast
)

$ErrorActionPreference = 'Stop'
$root = Split-Path -Parent $PSScriptRoot
Set-Location $root
$env:CARGO_TERM_COLOR = 'never'
$jobs = if ($env:CARGO_BUILD_JOBS) { $env:CARGO_BUILD_JOBS } else { '3' }

function Step([string]$title, [scriptblock]$body) {
    Write-Host "`n==> $title" -ForegroundColor Cyan
    $sw = [Diagnostics.Stopwatch]::StartNew()
    & $body
    if ($LASTEXITCODE -ne 0) { throw "失败：$title（退出码 $LASTEXITCODE）" }
    Write-Host ("    完成，{0:N0}s" -f $sw.Elapsed.TotalSeconds) -ForegroundColor Green
}

try {
    Step 'cargo fmt --all -- --check' { cargo fmt --all -- --check }
    Step 'cargo clippy --workspace --all-targets -D warnings' { cargo clippy --workspace --all-targets -j $jobs -- -D warnings }
    Step 'cargo test --workspace' { cargo test --workspace -j $jobs }
    if (-not $Fast) {
        $models = Test-Path (Join-Path $root 'models\pp-ocrv5-mobile\ch_PP-OCRv5_rec_mobile.onnx')
        $dll = Test-Path (Join-Path $root 'vendor\onnxruntime\cpu\onnxruntime.dll')
        if ($models -and $dll) {
            # 只跑门禁相关目标；model_sweep / model_dump / model_cls_probe 是手动实验（sweep 约 9 分钟），不进门禁
            Step 'cargo test -p featherocr-engine --release --lib --test model_fixtures --test model_screenshots -- --include-ignored（含模型测试与性能）' {
                cargo test -p featherocr-engine --release -j $jobs --lib --test model_fixtures --test model_screenshots -- --include-ignored
            }
            # 应用层的引擎子进程集成测试同样需要模型，日常 cargo test 不会跑到
            Step 'cargo test -p featherocr-app --release --test engine_worker -- --include-ignored' {
                cargo test -p featherocr-app --release -j $jobs --test engine_worker -- --include-ignored
            }
        } else {
            Write-Host "`n跳过模型测试：models/ 或 vendor/onnxruntime/cpu/onnxruntime.dll 不存在" -ForegroundColor Yellow
        }
        # 屏幕捕获测试需要真实桌面会话（无桌面的 CI 上会失败，已标 #[ignore]）：交互式会话里显式跑
        if ([Environment]::UserInteractive -and -not $env:CI) {
            Step 'cargo test -p featherocr-capture -- --ignored（需要真实桌面）' {
                cargo test -p featherocr-capture -j $jobs -- --ignored
            }
        } else {
            Write-Host "`n跳过桌面捕获测试：非交互式会话或 CI 环境" -ForegroundColor Yellow
        }
    }
    Write-Host "`n全部通过。" -ForegroundColor Green
    exit 0
} catch {
    Write-Host "`n$($_.Exception.Message)" -ForegroundColor Red
    exit 1
}
