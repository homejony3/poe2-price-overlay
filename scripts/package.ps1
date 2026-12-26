param(
    [string]$MakeNsis = 'C:\toolsAI\nsis\makensis.exe',
    [string]$WixBin = 'C:\toolsAI\wix314'
)

$ErrorActionPreference = 'Stop'
if (Test-Path -LiteralPath 'C:\toolsAI\env.ps1' -PathType Leaf) {
    . C:\toolsAI\env.ps1
}
$root = Split-Path -Parent $PSScriptRoot
$MakeNsis = (Get-Command $MakeNsis -CommandType Application).Source
$candle = (Get-Command (Join-Path $WixBin 'candle.exe') -CommandType Application).Source
$WixBin = Split-Path -Parent $candle
$light = (Get-Command (Join-Path $WixBin 'light.exe') -CommandType Application).Source
$dist = Join-Path $root 'dist'
$stage = Join-Path $dist ('.package-' + [guid]::NewGuid().ToString('N'))

Push-Location $root
try {
    & (Join-Path $PSScriptRoot 'build.ps1')
    $metadataJson = cargo metadata --format-version 1 --no-deps --locked
    if ($LASTEXITCODE -ne 0) { throw "Cargo metadata failed with exit code $LASTEXITCODE" }
    $metadata = $metadataJson | ConvertFrom-Json
    $version = ($metadata.packages | Where-Object name -eq 'poe2-price-overlay').version
    if ($version -notmatch '^\d+\.\d+\.\d+$') {
        throw "Expected a three-part Cargo application version. Found '$version'."
    }

    $exe = Join-Path $root 'target\release\poe2-price-overlay.exe'
    $exeHash = (Get-FileHash -LiteralPath $exe -Algorithm SHA256).Hash
    $setupName = "PoE2-Price-Overlay-$version-Setup.exe"
    $msiName = "PoE2-Price-Overlay-$version-x64.msi"
    $hashName = "PoE2-Price-Overlay-$version-SHA256SUMS.txt"
    New-Item -ItemType Directory -Path $stage | Out-Null
    $payload = Join-Path $stage 'poe2-price-overlay.exe'
    Copy-Item -LiteralPath $exe -Destination $payload
    if ((Get-FileHash -LiteralPath $payload -Algorithm SHA256).Hash -ne $exeHash) {
        throw 'The release executable changed while staging it. Re-run packaging after the build completes.'
    }
    $noticePath = Join-Path $stage 'THIRD-PARTY-NOTICES.txt'
    & (Join-Path $PSScriptRoot 'third-party-notices.ps1') -OutputPath $noticePath -MakeNsis $MakeNsis -WixBin $WixBin

    Push-Location (Join-Path $root 'installer')
    try {
        $setup = Join-Path $stage $setupName
        Write-Output 'Building NSIS installer...'
        & $MakeNsis /V2 "/DAPP_VERSION=$version" "/DSETUP_OUTPUT=$setup" "/DNOTICE_PATH=$noticePath" "/DPAYLOAD_PATH=$payload" 'poe2-price-overlay.nsi'
        if ($LASTEXITCODE -ne 0) { throw "NSIS build failed with exit code $LASTEXITCODE" }

        $wixObj = Join-Path $stage 'poe2-price-overlay.wixobj'
        $msi = Join-Path $stage $msiName
        Write-Output 'Building WiX installer...'
        & $candle -nologo -arch x64 "-dAppVersion=$version" "-dNoticePath=$noticePath" "-dPayloadPath=$payload" -out $wixObj 'poe2-price-overlay.wxs'
        if ($LASTEXITCODE -ne 0) { throw "WiX candle failed with exit code $LASTEXITCODE" }

        & $light -nologo -ext WixUIExtension -spdb -out $msi $wixObj
        if ($LASTEXITCODE -ne 0) { throw "WiX light failed with exit code $LASTEXITCODE" }
    } finally {
        Pop-Location
    }

    foreach ($artifact in @($setup, $msi)) {
        if ((Get-Item -LiteralPath $artifact).Length -eq 0) { throw "Empty package: $artifact" }
    }
    if ((Get-FileHash -LiteralPath $exe -Algorithm SHA256).Hash -ne $exeHash) {
        throw 'The release executable changed while packaging. Re-run packaging after the build completes.'
    }
    $checksumLines = foreach ($artifact in @($setup, $msi)) {
        $hash = (Get-FileHash -LiteralPath $artifact -Algorithm SHA256).Hash.ToLowerInvariant()
        "$hash  $(Split-Path -Leaf $artifact)"
    }
    Set-Content -LiteralPath (Join-Path $stage $hashName) -Value $checksumLines -Encoding ascii

    foreach ($name in @($setupName, $msiName, $hashName)) {
        Move-Item -LiteralPath (Join-Path $stage $name) -Destination (Join-Path $dist $name) -Force
    }
    Write-Output "Release executable SHA-256: $exeHash"
    Write-Output $checksumLines
    Write-Output "Installer artifacts: $dist"
} finally {
    if (Test-Path -LiteralPath $stage -PathType Container) {
        # The unique staging directory contains only files written by this invocation.
        Get-ChildItem -LiteralPath $stage -File | Remove-Item -Force
        Remove-Item -LiteralPath $stage
    }
    Pop-Location
}
