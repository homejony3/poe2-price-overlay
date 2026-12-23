$ErrorActionPreference = 'Stop'
. C:\toolsAI\env.ps1
$root = Split-Path -Parent $PSScriptRoot
Set-Location $root
cargo build --release --workspace
$exe = Join-Path $root 'target\release\poe2-price-overlay.exe'
if (Test-Path $exe) {
    $sizeMB = [math]::Round((Get-Item $exe).Length / 1MB, 2)
    Write-Host "Built PoE2 Price Overlay: $exe ($sizeMB MB)" -ForegroundColor Green
} else {
    throw "Expected binary not found at $exe"
}
