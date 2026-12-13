<#
.SYNOPSIS
    打包发行版：exe + onnxruntime.dll + 模型 → dist/FeatherOCR-<版本>-win64.zip
.DESCRIPTION
    产出布局（解压即用，无需安装）：
        FeatherOCR/
          featherocr-app.exe      主程序（托盘常驻）
          onnxruntime.dll         CPU 版 ONNX Runtime（与 exe 同目录，程序会自动找到）
          models/pp-ocrv5-mobile/ 检测 / 识别 / 方向分类模型 + 字典
          LICENSE                 MIT（含模型 Apache-2.0 声明）
          使用说明.txt
    配置文件在 %APPDATA%\FeatherOCR\config.json，首次运行自动生成。
    验证：解压到临时目录后运行 --bench，确认发行布局可完整识别。
.EXAMPLE
    powershell -File tools/package.ps1
#>
[CmdletBinding()]
param(
    [switch]$SkipVerify   # 跳过解压验证（快）
)
$ErrorActionPreference = 'Stop'
$root = Split-Path -Parent $PSScriptRoot

# ---- 版本号（workspace.package.version）----
$version = (Select-String -Path (Join-Path $root 'Cargo.toml') -Pattern '^version\s*=\s*"([^"]+)"' |
    Select-Object -First 1).Matches[0].Groups[1].Value
$name = "FeatherOCR-$version-win64"
$dist = Join-Path $root 'dist'
$stage = Join-Path $dist $name
$zip = Join-Path $dist "$name.zip"

# ---- 前置检查 ----
$exe = Join-Path $root 'target\release\featherocr-app.exe'
$dll = Join-Path $root 'vendor\onnxruntime\cpu\onnxruntime.dll'
$models = Join-Path $root 'models\pp-ocrv5-mobile'
foreach ($p in @($exe, $dll)) {
    if (-not (Test-Path $p)) { throw "缺少 $p —— 先 cargo build --release -p featherocr-app" }
}
foreach ($f in @(
        'ch_PP-OCRv5_det_mobile.onnx', 'ch_PP-OCRv5_rec_mobile.onnx',
        'ch_PP-LCNet_x0_25_textline_ori_cls_mobile.onnx', 'ppocrv5_dict.txt')) {
    if (-not (Test-Path (Join-Path $models $f))) {
        throw "缺少模型文件 $f —— 先运行 powershell -File tools/fetch-models.ps1"
    }
}

# ---- 组装 ----
# 正在运行的 exe 无法删除：先结束从 dist 目录启动的实例（托盘常驻进程会占用文件）
Get-Process featherocr-app -ErrorAction SilentlyContinue |
    Where-Object { $_.Path -and $_.Path.StartsWith($stage, [System.StringComparison]::OrdinalIgnoreCase) } |
    ForEach-Object { Write-Host "[stop] 结束占用发行目录的进程 $($_.Id)"; Stop-Process -Id $_.Id -Force; $_.WaitForExit(5000) | Out-Null }
if (Test-Path $stage) { Remove-Item $stage -Recurse -Force }
New-Item -ItemType Directory -Force -Path (Join-Path $stage 'models') | Out-Null
Copy-Item $exe $stage
Copy-Item $dll $stage
Copy-Item $models (Join-Path $stage 'models\pp-ocrv5-mobile') -Recurse
Copy-Item (Join-Path $root 'LICENSE') $stage
Copy-Item (Join-Path $root 'FAQ.txt') $stage
@(
    "FeatherOCR v$version —— 截图取字（Windows x64）",
    "",
    "用法：双击 featherocr-app.exe，程序常驻系统托盘。",
    "  - 默认快捷键 Ctrl+Alt+S（被占用时自动回退 Ctrl+Alt+F9 / F9）",
    "  - 托盘右键菜单：截图 / 设置 / 退出；双击托盘图标 = 截图",
    "  - 框选文字 → 识别结果自动复制到剪贴板并弹窗显示",
    "",
    "配置：%APPDATA%\FeatherOCR\config.json（快捷键 / 自动复制 / 推理设备 / 空闲卸载秒数）",
    "日志：%APPDATA%\FeatherOCR\logs\featherocr.log（按大小轮转，保留最近 5 个；程序为 GUI 子系统，运行日志只写该文件，不输出到控制台）",
    "问题排查：见同目录 FAQ.txt",
    "更新：设置页配置更新源（https 或本地路径，含 latest.json、latest.json.sig 与发行 zip），检查→签名与 SHA256 校验→自动重启完成更新",
    "说明：模型来自 PaddleOCR（Apache-2.0），程序 MIT；详见 LICENSE。"
) | Set-Content (Join-Path $stage '使用说明.txt') -Encoding UTF8

# ---- 压缩（zip 内含顶层 FeatherOCR 文件夹，解压不会散落）----
if (Test-Path $zip) { Remove-Item $zip -Force }
# 用 .NET ZipFile 显式 UTF-8 条目名 + 最佳压缩：PowerShell 5.1 的 Compress-Archive 对非 ASCII 文件名
# （使用说明.txt）可能写系统代码页而不置 UTF-8 标志，在其他系统解压会乱码
Add-Type -AssemblyName System.IO.Compression.FileSystem
# 不用 CreateFromDirectory：PowerShell 5.1 下它会把条目名写成反斜杠，这里逐文件写入并统一正斜杠
Add-Type -AssemblyName System.IO.Compression
$zfs = [System.IO.File]::Open($zip, [System.IO.FileMode]::Create)
# 不显式传编码：.NET Framework 对非 ASCII 条目名默认写 UTF-8 并置 bit 11；显式传 UTF8Encoding 反而不置该标志
$zarc = New-Object System.IO.Compression.ZipArchive($zfs, [System.IO.Compression.ZipArchiveMode]::Create, $false)
try {
    $base = $dist.TrimEnd('\') + '\'
    foreach ($zf in (Get-ChildItem $stage -Recurse -File)) {
        $entryName = $zf.FullName.Substring($base.Length).Replace('\', '/')
        [void][System.IO.Compression.ZipFileExtensions]::CreateEntryFromFile($zarc, $zf.FullName, $entryName, [System.IO.Compression.CompressionLevel]::Optimal)
    }
} finally { $zarc.Dispose(); $zfs.Dispose() }
$za = [System.IO.Compression.ZipFile]::OpenRead($zip)
try { $names = @($za.Entries | ForEach-Object { $_.FullName }) } finally { $za.Dispose() }
if ($names -notcontains "$name/使用说明.txt") { throw "打包验证失败：zip 内缺少 $name/使用说明.txt（前几个条目：$(($names | Select-Object -First 5) -join ', ')）" }
if (@($names | Where-Object { $_ -match '\\' }).Count -gt 0) { throw '打包验证失败：zip 条目名含反斜杠' }
$zipSize = (Get-Item $zip).Length / 1MB
Write-Host ("[ok] {0}  {1:N1} MB" -f $zip, $zipSize)
Get-ChildItem $stage -Recurse -File |
    ForEach-Object { Write-Host ("     {0,10:N0} B  {1}" -f $_.Length, $_.FullName.Substring($stage.Length + 1)) }

# ---- 解压验证：发行布局能完整识别 ----
if (-not $SkipVerify) {
    $verify = Join-Path $env:TEMP "featherocr-verify-$version"
    if (Test-Path $verify) { Remove-Item $verify -Recurse -Force }
    Expand-Archive $zip $verify
    Write-Host "`n[verify] 在 $verify 运行 --bench（发行布局 + 真实识别）…"
    # release 是 GUI 子系统：`& exe` 不会等待、也拿不到输出，改用 Start-Process -Wait 重定向到文件
    $outF = Join-Path $env:TEMP "featherocr-bench-out.txt"
    $errF = Join-Path $env:TEMP "featherocr-bench-err.txt"
    Remove-Item $outF, $errF -Force -ErrorAction SilentlyContinue
    $null = Start-Process -FilePath (Join-Path $verify "$name\featherocr-app.exe") -ArgumentList '--bench' -Wait -PassThru -NoNewWindow -RedirectStandardOutput $outF -RedirectStandardError $errF
    $benchOut = @(Get-Content $outF -ErrorAction SilentlyContinue) + @(Get-Content $errF -ErrorAction SilentlyContinue)
    $benchLine = $benchOut | Select-String -Pattern '^\{.*\}' | Select-Object -First 1
    if (-not $benchLine) {
        $benchOut | ForEach-Object { Write-Host "  $_" }
        throw "打包验证失败：--bench 无输出"
    }
    Write-Host ("[verify] $benchLine")
    $json = $benchLine.Line | ConvertFrom-Json
    if ($json.warm_text_len -lt 1) { throw "打包验证失败：识别结果为空" }
    Write-Host "[verify] 通过：发行包可正常识别（文本 $($json.warm_text_len) 字符）"
    Remove-Item $verify -Recurse -Force
}
Write-Host "`n完成：$zip"
