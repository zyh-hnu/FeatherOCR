<#
.SYNOPSIS
  Build and sign the update manifest (latest.json + latest.json.sig) for a release zip.
.DESCRIPTION
  The app only accepts a manifest whose detached ed25519 signature (latest.json.sig) verifies
  against the public key embedded in crates/app/src/update.rs (UPDATE_PUBKEY_HEX).
  The private seed lives OUTSIDE the repo (default: %USERPROFILE%\.featherocr\update-signing.seed).
  Back it up; if it is lost, a new key must ship in a new release before updates work again.
.EXAMPLE
  .\tools\make-update-manifest.ps1 -Zip dist\FeatherOCR-0.1.1-win64.zip -Version 0.1.1 -Notes 'fixes'
#>
param(
    [Parameter(Mandatory)][string]$Zip,
    [Parameter(Mandatory)][string]$Version,
    [string]$Notes = '',
    [string]$SeedFile = (Join-Path $env:USERPROFILE '.featherocr\update-signing.seed'),
    [string]$OutDir
)
$ErrorActionPreference = 'Stop'
$root = Split-Path -Parent $PSScriptRoot

if (-not (Test-Path -LiteralPath $Zip)) { throw "zip not found: $Zip" }
$zipFull = (Resolve-Path -LiteralPath $Zip).Path
$zipName = Split-Path -Leaf $zipFull
if ($zipName -notmatch '^[A-Za-z0-9._+-]+\.zip$') {
    throw "zip file name must only contain ASCII letters, digits and . _ + - : $zipName"
}
if (-not (Test-Path -LiteralPath $SeedFile)) {
    throw "signing seed not found: $SeedFile (generate one: 32 random bytes as 64 hex chars)"
}
if (-not $OutDir) { $OutDir = Split-Path -Parent $zipFull }

$sha = (Get-FileHash -LiteralPath $zipFull -Algorithm SHA256).Hash.ToLowerInvariant()
$manifest = [ordered]@{ version = $Version; notes = $Notes; zip = $zipName; sha256 = $sha } | ConvertTo-Json
$latest = Join-Path $OutDir 'latest.json'
[IO.File]::WriteAllText($latest, $manifest, (New-Object Text.UTF8Encoding($false)))

Push-Location $root
try {
    cargo run -q -p featherocr-app --example sign_manifest -- sign $SeedFile $latest
    if ($LASTEXITCODE -ne 0) { throw 'signing failed' }
} finally { Pop-Location }

Write-Host "[ok] $latest"
Write-Host "[ok] $latest.sig"
Write-Host "Publish latest.json, latest.json.sig and $zipName together over https (or a UNC/local path)."
