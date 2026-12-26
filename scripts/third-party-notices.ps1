param(
    [Parameter(Mandatory = $true)][string]$OutputPath,
    [Parameter(Mandatory = $true)][string]$MakeNsis,
    [Parameter(Mandatory = $true)][string]$WixBin
)

$ErrorActionPreference = 'Stop'
$root = Split-Path -Parent $PSScriptRoot
$target = 'x86_64-pc-windows-gnu'

Push-Location $root
try {
    $metadataJson = cargo metadata --format-version 1 --locked --filter-platform $target
    if ($LASTEXITCODE -ne 0) { throw "Cargo metadata failed with exit code $LASTEXITCODE" }
    $metadata = $metadataJson | ConvertFrom-Json
    $tree = cargo tree --locked --target $target -p poe2-price-overlay -e normal,build --prefix none --format '{p}'
    if ($LASTEXITCODE -ne 0) { throw "Cargo tree failed with exit code $LASTEXITCODE" }
    $sysroot = rustc --print sysroot
    if ($LASTEXITCODE -ne 0) { throw "Rust toolchain lookup failed with exit code $LASTEXITCODE" }

    $rustDocs = Join-Path $sysroot 'share\doc\rust'
    $boostPackage = $metadata.packages | Where-Object name -eq 'error-code'
    $boostLicense = Join-Path (Split-Path -Parent $boostPackage.manifest_path) 'LICENSE'
    $apacheLicense = Join-Path $rustDocs 'licenses\Apache-2.0.txt'

    $seen = @{}
    $texts = [ordered]@{}
    $index = foreach ($pkg in ($metadata.packages | Sort-Object name, version)) {
        $packagePattern = [regex]::Escape("$($pkg.name) v$($pkg.version)")
        if (-not $pkg.source -or -not ($tree -match "^$packagePattern(?:\s|$)")) { continue }

        $pkgDir = Split-Path -Parent $pkg.manifest_path
        $files = @(Get-ChildItem -LiteralPath $pkgDir -File | Where-Object Name -Match '^(?:licen[cs]e|copying|notice|copyright|unlicense)(?:$|[-_.])')
        if ($pkg.license_file) {
            $files += Get-Item -LiteralPath (Join-Path $pkgDir $pkg.license_file)
        }

        if ($pkg.name -eq 'epaint_default_fonts') {
            foreach ($name in @('emoji-icon-font-mit-license.txt', 'Hack-Regular.txt', 'OFL.txt', 'UFL.txt')) {
                $files += Get-Item -LiteralPath (Join-Path $pkgDir "fonts\$name")
            }
        }
        if ($pkg.name -eq 'clipboard-win' -and $pkg.license -eq 'BSL-1.0' -and !$files) {
            $files += Get-Item -LiteralPath $boostLicense
        }
        if ($pkg.name -in @('constify', 'ecolor', 'egui', 'egui-winit', 'emath', 'epaint', 'epaint_default_fonts', 'profiling') -and
            $pkg.license -match 'MIT OR Apache-2.0' -and -not ($files.Name -match '^LICEN[CS]E')) {
            # These crates omit their Apache-2.0 text from the registry upload.
            $files += Get-Item -LiteralPath $apacheLicense
        }
        if (!$files) { throw "No license text found for $($pkg.name) $($pkg.version) ($($pkg.license))" }
        $references = foreach ($file in ($files | Sort-Object FullName -Unique)) {
            $hash = (Get-FileHash -LiteralPath $file.FullName -Algorithm SHA256).Hash
            if (!$seen.ContainsKey($hash)) {
                $label = "[$($texts.Count + 1)] $($file.Name)"
                $seen[$hash] = $label
                $texts[$label] = Get-Content -Raw -LiteralPath $file.FullName -Encoding utf8
            }
            $seen[$hash]
        }
        "$($pkg.name) $($pkg.version) - $($pkg.license) - $($references -join ', ')"
        if ($pkg.repository) { "  $($pkg.repository)" }
    }

    $content = @(
        Get-Content -Raw -LiteralPath (Join-Path $root 'THIRD-PARTY-NOTICES.md')
        "Cargo dependency notices for $target (normal and build dependency graph)"
        $index
        ''
    )
    foreach ($entry in $texts.GetEnumerator()) {
        $content += $entry.Key, $entry.Value, ''
    }
    $content += 'Rust toolchain notices', 'https://github.com/rust-lang/rust'
    foreach ($file in (Get-ChildItem -LiteralPath (Join-Path $rustDocs 'licenses') -File | Sort-Object Name)) {
        $content += $file.Name, (Get-Content -Raw -LiteralPath $file.FullName -Encoding utf8)
    }
    $content += 'NSIS installer runtime', 'https://nsis.sourceforge.io/Development',
        (Get-Content -Raw -LiteralPath (Join-Path (Split-Path -Parent $MakeNsis) 'COPYING') -Encoding utf8),
        'WiX installer runtime', 'https://github.com/wixtoolset/wix3',
        (Get-Content -Raw -LiteralPath (Join-Path $WixBin 'LICENSE.TXT') -Encoding utf8)

    Set-Content -LiteralPath $OutputPath -Value $content -Encoding utf8
} finally {
    Pop-Location
}
