$ErrorActionPreference = 'Stop'
if (Test-Path -LiteralPath 'C:\toolsAI\env.ps1' -PathType Leaf) {
    . C:\toolsAI\env.ps1
}
$root = Split-Path -Parent $PSScriptRoot
$expected = Join-Path $root 'target\release\poe2-price-overlay.exe'

Push-Location $root
try {
    $executables = cargo build --release --workspace --locked --target-dir target --message-format json | ForEach-Object {
        $message = $_ | ConvertFrom-Json
        if ($message.reason -eq 'compiler-message' -and $message.message.rendered) {
            [Console]::Error.Write($message.message.rendered)
        }
        if ($message.reason -eq 'compiler-artifact' -and $message.target.name -eq 'poe2-price-overlay' -and $message.executable) {
            [System.IO.Path]::GetFullPath($message.executable)
        }
    }
    if ($LASTEXITCODE -ne 0) { throw "Cargo release build failed with exit code $LASTEXITCODE" }
    if ($expected -notin $executables) {
        throw "Cargo did not build the expected executable at $expected"
    }

    $exe = Get-Item -LiteralPath $expected
    if ($exe.PSIsContainer -or $exe.Length -eq 0) {
        throw "Expected a nonempty executable at $expected"
    }
    $sizeMB = [math]::Round($exe.Length / 1MB, 2)
    Write-Host "Built PoE2 Price Overlay: $expected ($sizeMB MB)" -ForegroundColor Green
} finally {
    Pop-Location
}
