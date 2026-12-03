<#
.SYNOPSIS
    安装 git hooks：推送前快检查（.githooks/pre-push）。
.DESCRIPTION
    把 .githooks/ 下的脚本复制到 .git/hooks/（不用 core.hooksPath，
    以免整目录重定向后 .git/hooks/ 里其他工具装的同名钩子失效）。
    已存在的同名 hook 会拒绝覆盖，人工确认后再删。
    卸载：删除 .git/hooks/<名字> 即可；临时跳过某次推送用 git push --no-verify。
.EXAMPLE
    powershell -File tools/install-hooks.ps1
#>
[CmdletBinding()]
param()
$ErrorActionPreference = 'Stop'
$root = Split-Path -Parent $PSScriptRoot
$src = Join-Path $root '.githooks'
$dst = Join-Path $root '.git\hooks'

if (-not (Test-Path $src)) { throw "找不到 .githooks/：$src" }
if (-not (Test-Path $dst)) { throw "不是 git 仓库根目录？找不到 .git/hooks/：$dst" }

foreach ($f in Get-ChildItem $src -File) {
    $target = Join-Path $dst $f.Name
    if (Test-Path $target) {
        $same = ((Get-FileHash $target).Hash -eq (Get-FileHash $f.FullName).Hash)
        if ($same) {
            Write-Host "已安装且一致：$($f.Name)" -ForegroundColor DarkGray
            continue
        }
        throw "目标已存在且内容不同：$target`n请先人工确认（这是别的工具或手工装的同名钩子）再重试。"
    }
    Copy-Item $f.FullName $target
    Write-Host "已安装：$target" -ForegroundColor Green
}
Write-Host "`n完成。效果：git push 前自动跑 fmt 检查 / unsafe 约束 / clippy。" -ForegroundColor Green
