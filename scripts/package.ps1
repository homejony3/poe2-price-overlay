$ErrorActionPreference = "Stop"
$root = Split-Path -Parent $PSScriptRoot
Set-Location $root

if (Test-Path "C:\toolsAI\env.ps1") {
    . "C:\toolsAI\env.ps1"
}

$exe = Join-Path $root "target\release\poe2-price-overlay.exe"
if (-not (Test-Path $exe)) {
    Write-Output "Release binary missing; running scripts\build.ps1..."
    & (Join-Path $PSScriptRoot "build.ps1")
    if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }
}

$dist = Join-Path $root "dist"
New-Item -ItemType Directory -Force -Path $dist | Out-Null

$installerDir = Join-Path $root "installer"
$makensis = "C:\toolsAI\nsis\makensis.exe"
$candle = "C:\toolsAI\wix314\candle.exe"
$light = "C:\toolsAI\wix314\light.exe"

Write-Output "Building NSIS .exe installer..."
Push-Location $installerDir
try {
    & $makensis /V2 "poe2-price-overlay.nsi"
    if ($LASTEXITCODE -ne 0) { throw "NSIS build failed with exit code $LASTEXITCODE" }

    Write-Output "Building WiX .msi installer..."
    $wixObj = Join-Path $dist "poe2-price-overlay.wixobj"
    $msiOut = Join-Path $dist "PoE2-Price-Overlay-0.1.10-x64.msi"
    & $candle -nologo -arch x64 -out $wixObj "poe2-price-overlay.wxs"
    if ($LASTEXITCODE -ne 0) { throw "WiX candle failed with exit code $LASTEXITCODE" }

    & $light -nologo -ext WixUIExtension -out $msiOut $wixObj
    if ($LASTEXITCODE -ne 0) { throw "WiX light failed with exit code $LASTEXITCODE" }

    Remove-Item -Force -ErrorAction SilentlyContinue $wixObj
    Remove-Item -Force -ErrorAction SilentlyContinue (Join-Path $dist "PoE2-Price-Overlay-0.1.10-x64.wixpdb")
} finally {
    Pop-Location
}

Write-Output ""
Write-Output "Built installers:"
Get-ChildItem $dist -File | ForEach-Object {
    $hash = (Get-FileHash $_.FullName -Algorithm SHA256).Hash
    $mb = [math]::Round($_.Length / 1MB, 2)
    Write-Output "  $($_.Name) ($mb MB) SHA256: $hash"
}
