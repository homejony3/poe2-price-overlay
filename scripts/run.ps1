$ErrorActionPreference = 'Stop'
if (Test-Path -LiteralPath 'C:\toolsAI\env.ps1' -PathType Leaf) {
    . C:\toolsAI\env.ps1
}
$root = Split-Path -Parent $PSScriptRoot
Set-Location $root
cargo run --release -p poe2-price-overlay
