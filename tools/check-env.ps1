<#
.SYNOPSIS
    检查 FeatherOCR 开发环境是否就位，列出缺失项。
.DESCRIPTION
    只读检查，不安装、不修改任何东西。任一项缺失则退出码为 1。
.EXAMPLE
    pwsh -File tools/check-env.ps1
#>
[CmdletBinding()]
param()

$ErrorActionPreference = 'Continue'
$root = Split-Path -Parent $PSScriptRoot
$script:failures = 0

function Ok([string]$msg)   { Write-Host '  [ OK ] ' -ForegroundColor Green  -NoNewline; Write-Host $msg }
function Miss([string]$msg) { Write-Host '  [MISS] ' -ForegroundColor Yellow -NoNewline; Write-Host $msg; $script:failures++ }
function Info([string]$msg) { Write-Host '  [info] ' -NoNewline; Write-Host $msg }

Write-Host "`n== 1. Rust 工具链 ==" -ForegroundColor Cyan
foreach ($tool in 'rustc', 'cargo', 'rustfmt', 'cargo-clippy') {
    $cmd = Get-Command $tool -ErrorAction SilentlyContinue
    if ($cmd) {
        $ver = try { ((& $tool --version 2>&1 | Select-Object -First 1) | Out-String).Trim() } catch { '' }
        # rustup 代理存在但工具链没装时，--version 会输出 error:，不能算 OK
        if ($ver -and $ver -notmatch '(?i)error|not configured|no default') {
            Ok ("{0,-13} {1}" -f $tool, $ver)
        } else {
            Miss ("{0,-13} 仅找到 rustup 代理，工具链未装好 → 见 docs/dev-setup.md 第 1 节" -f $tool)
        }
    } else {
        Miss ("{0,-13} 未找到 → 见 docs/dev-setup.md 第 1 节" -f $tool)
    }
}
$rh = if ($env:RUSTUP_HOME) { $env:RUSTUP_HOME } else { '(默认，在 C 盘)' }
$ch = if ($env:CARGO_HOME) { $env:CARGO_HOME } else { '(默认，在 C 盘)' }
Info "RUSTUP_HOME = $rh   CARGO_HOME = $ch"

Write-Host "`n== 2. MSVC 编译工具 ==" -ForegroundColor Cyan
$vswhere = Join-Path ${env:ProgramFiles(x86)} 'Microsoft Visual Studio\Installer\vswhere.exe'
$linkOnPath = [bool](Get-Command link.exe -ErrorAction SilentlyContinue)
$inst = $null
if (Test-Path $vswhere) {
    $inst = & $vswhere -latest -products * -requires Microsoft.VisualStudio.Component.VC.Tools.x86.x64 -property installationPath 2>$null
}
if ($inst) {
    Ok "VS Build Tools / Visual Studio C++ 工具: $inst"
} else {
    # vswhere 可能查不到未注册的安装（本机就是这样），直接查文件兜底
    $vsRoot = Join-Path ${env:ProgramFiles(x86)} 'Microsoft Visual Studio\2022\BuildTools\VC\Tools\MSVC'
    $link = $null
    if (Test-Path $vsRoot) {
        $link = Get-ChildItem $vsRoot -Recurse -Filter link.exe -ErrorAction SilentlyContinue |
                Where-Object { $_.FullName -match '\\Hostx64\\x64\\' } | Select-Object -First 1
    }
    $sdk = Test-Path (Join-Path ${env:ProgramFiles(x86)} 'Windows Kits\10\Lib')
    if ($link -and $sdk) {
        Ok ("MSVC 工具链: {0}（vswhere 未注册，但文件齐全）" -f (Split-Path $link.DirectoryName -Parent))
    } elseif ($linkOnPath) {
        Ok 'link.exe 在 PATH 中（假定 MSVC 可用）'
    } else {
        Miss '未检测到 MSVC 编译工具 → 见 docs/dev-setup.md 第 2 节'
    }
}

Write-Host "`n== 3. ONNX Runtime ==" -ForegroundColor Cyan
$ort = @(
    @{ Name = 'CPU 版';       Dir = 'vendor/onnxruntime/cpu';       Files = @('onnxruntime.dll') },
    @{ Name = 'DirectML 版';  Dir = 'vendor/onnxruntime/directml';  Files = @('onnxruntime.dll', 'DirectML.dll') }
)
foreach ($o in $ort) {
    $missing = $o.Files | Where-Object { -not (Test-Path (Join-Path $root "$($o.Dir)/$_")) }
    if ($missing) { Miss ("{0}: 缺 {1}  ({2})" -f $o.Name, ($missing -join ', '), $o.Dir) }
    else { Ok ("{0}: 齐全 ({1})" -f $o.Name, $o.Dir) }
}
if ($env:ORT_DYLIB_PATH) { Info "ORT_DYLIB_PATH = $env:ORT_DYLIB_PATH" }

Write-Host "`n== 4. 模型 ==" -ForegroundColor Cyan
$models = @(
    @{ Dir = 'models/pp-ocrv5-mobile'; Files = @('ch_PP-OCRv5_det_mobile.onnx', 'ch_PP-OCRv5_rec_mobile.onnx', 'ch_PP-LCNet_x0_25_textline_ori_cls_mobile.onnx', 'ppocrv5_dict.txt'); Label = 'PP-OCRv5 mobile（必需）' },
    @{ Dir = 'models/pp-ocrv4-mobile'; Files = @('ch_PP-OCRv4_det_mobile.onnx', 'ch_PP-OCRv4_rec_mobile.onnx', 'ppocr_keys_v1.txt');                                        Label = 'PP-OCRv4 mobile（对比用）' }
)
foreach ($m in $models) {
    $missing = $m.Files | Where-Object { -not (Test-Path (Join-Path $root "$($m.Dir)/$_")) }
    if ($missing) { Miss ("{0}: 缺 {1}  → 运行 tools/fetch-models.ps1" -f $m.Label, ($missing -join ', ')) }
    else { Ok "$($m.Label): 齐全" }
}

Write-Host "`n== 5. 其他 ==" -ForegroundColor Cyan
$git = Get-Command git -ErrorAction SilentlyContinue
if ($git) { Ok ("git " + ((& git --version) -replace '^git version', '').Trim()) } else { Miss 'git 未找到' }
$gitName = & git config --global user.name 2>$null
if ($gitName) { Ok "git 身份: $gitName" } else { Miss 'git 用户名/邮箱未配置 → 见 docs/dev-setup.md 附录' }
$pwshVer = $PSVersionTable.PSVersion.ToString()
Ok "PowerShell $pwshVer"

Write-Host ''
if ($script:failures -eq 0) {
    Write-Host '环境就绪。下一步: cargo build --workspace' -ForegroundColor Green
    exit 0
} else {
    Write-Host ("共 {0} 项缺失，按提示补齐后重新运行本脚本。" -f $script:failures) -ForegroundColor Yellow
    exit 1
}
