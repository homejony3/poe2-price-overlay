$ErrorActionPreference = 'Stop'
. C:\toolsAI\env.ps1
$root = Split-Path -Parent $PSScriptRoot
Set-Location $root
cargo test --workspace
