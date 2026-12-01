<#
.SYNOPSIS
    下载 FeatherOCR 所需的 OCR 模型到 models/ 目录。
.DESCRIPTION
    来源：RapidOCR 在魔搭（ModelScope）托管的 ONNX 转换版 + PaddleOCR 官方仓库的字典文件。
    已知 SHA256 的文件会做校验；校验失败会删除文件并以非零退出。
    用 -Mirror GitHub 切换到 Hugging Face 镜像（模型）。
.EXAMPLE
    pwsh -File tools/fetch-models.ps1
    pwsh -File tools/fetch-models.ps1 -Force    # 已存在的也重新下载
#>
[CmdletBinding()]
param(
    [switch]$Force
)

$ErrorActionPreference = 'Stop'
$root = Split-Path -Parent $PSScriptRoot
$ms = 'https://www.modelscope.cn/models/RapidAI/RapidOCR/resolve/v3.10.0/onnx'
$paddleRaw = 'https://raw.githubusercontent.com/PaddlePaddle/PaddleOCR/main/ppocr/utils'

# Dir 相对 models/。
# Sha256 来源：v5 det/rec 为 RapidOCR 官方公布的值；其余为 2026-11-30 首次下载时记录的值（上游未公布）。
# 字典文件跟踪的是 PaddleOCR 的 main 分支：若校验失败，说明上游改了字典 —— 字典必须与识别模型的
# 输出维度严格对应（v5: 18383 字 + blank = 18384），不要盲目更新哈希，先确认模型是否也要换。
$files = @(
    @{ Dir = 'pp-ocrv5-mobile'; Name = 'ch_PP-OCRv5_det_mobile.onnx';                 Url = "$ms/PP-OCRv5/det/ch_PP-OCRv5_det_mobile.onnx";                 Sha256 = '4d97c44a20d30a81aad087d6a396b08f786c4635742afc391f6621f5c6ae78ae' },
    @{ Dir = 'pp-ocrv5-mobile'; Name = 'ch_PP-OCRv5_rec_mobile.onnx';                 Url = "$ms/PP-OCRv5/rec/ch_PP-OCRv5_rec_mobile.onnx";                 Sha256 = '5825fc7ebf84ae7a412be049820b4d86d77620f204a041697b0494669b1742c5' },
    @{ Dir = 'pp-ocrv5-mobile'; Name = 'ch_PP-LCNet_x0_25_textline_ori_cls_mobile.onnx'; Url = "$ms/PP-OCRv5/cls/ch_PP-LCNet_x0_25_textline_ori_cls_mobile.onnx"; Sha256 = '54379ae5174d026780215fc748a7f31910dee36818e63d49e17dc598ecc82df7' },
    @{ Dir = 'pp-ocrv5-mobile'; Name = 'ppocrv5_dict.txt';                             Url = "$paddleRaw/dict/ppocrv5_dict.txt";                              Sha256 = 'd1979e9f794c464c0d2e0b70a7fe14dd978e9dc644c0e71f14158cdf8342af1b' },
    @{ Dir = 'pp-ocrv4-mobile'; Name = 'ch_PP-OCRv4_det_mobile.onnx';                 Url = "$ms/PP-OCRv4/det/ch_PP-OCRv4_det_mobile.onnx";                 Sha256 = 'd2a7720d45a54257208b1e13e36a8479894cb74155a5efe29462512d42f49da9' },
    @{ Dir = 'pp-ocrv4-mobile'; Name = 'ch_PP-OCRv4_rec_mobile.onnx';                 Url = "$ms/PP-OCRv4/rec/ch_PP-OCRv4_rec_mobile.onnx";                 Sha256 = '48fc40f24f6d2a207a2b1091d3437eb3cc3eb6b676dc3ef9c37384005483683b' },
    @{ Dir = 'pp-ocrv4-mobile'; Name = 'ppocr_keys_v1.txt';                           Url = "$paddleRaw/ppocr_keys_v1.txt";                                 Sha256 = 'a1c84d9bdb9ab29043c58896224d32941783eb821629618416dcb08f12886492' }
)

$ProgressPreference = 'SilentlyContinue'
# Windows PowerShell 5.1 默认可能不启用 TLS 1.2，导致下载握手失败
[Net.ServicePointManager]::SecurityProtocol = [Net.ServicePointManager]::SecurityProtocol -bor [Net.SecurityProtocolType]::Tls12
$failed = 0
foreach ($f in $files) {
    $dir = Join-Path $root "models/$($f.Dir)"
    $dst = Join-Path $dir $f.Name
    New-Item -ItemType Directory -Force -Path $dir | Out-Null

    if ((Test-Path $dst) -and -not $Force) { Write-Host "[skip] 已存在 $($f.Dir)/$($f.Name)"; continue }

    Write-Host "[get ] $($f.Url)"
    try {
        Invoke-WebRequest -Uri $f.Url -OutFile $dst -UseBasicParsing -TimeoutSec 600 -Headers @{ 'User-Agent' = 'Mozilla/5.0' }
    } catch {
        Write-Warning "下载失败: $($_.Exception.Message)"
        Remove-Item $dst -Force -ErrorAction SilentlyContinue
        $failed++
        continue
    }

    $hash = (Get-FileHash -LiteralPath $dst -Algorithm SHA256).Hash.ToLowerInvariant()
    $size = [math]::Round((Get-Item $dst).Length / 1KB, 1)
    if ($f.Sha256) {
        if ($hash -eq $f.Sha256) { Write-Host ("       [ OK ] {0} KB  SHA256 校验通过" -f $size) }
        else {
            Write-Warning "SHA256 不匹配！期望 $($f.Sha256) 实际 $hash，已删除"
            Remove-Item $dst -Force
            $failed++
        }
    } else {
        Write-Host ("       [info] {0} KB  SHA256 = {1}（来源未公布校验值，请核对后登记到本脚本）" -f $size, $hash)
    }
}

Write-Host ''
if ($failed -eq 0) { Write-Host '模型下载完成。' -ForegroundColor Green; exit 0 }
Write-Host "$failed 个文件失败，请检查网络后重试。" -ForegroundColor Yellow
exit 1
