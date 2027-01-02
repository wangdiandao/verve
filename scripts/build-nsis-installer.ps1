<#
.SYNOPSIS
    Builds the locked Windows NSIS installer (`Verve-<version>-windows-<arch>-setup.exe`), the portable
    zip (`Verve-<version>-windows-<arch>-portable.zip`) and their SHA-256 checksums.

.DESCRIPTION
    1. Resolves workspace version from Cargo.toml (unless -Version is explicitly passed).
    2. Builds `verve-app`, `verve-service` and `verve-recover` in release mode (unless -SkipBuild is set).
    3. Fetches and SHA-256 verifies the pinned Mihomo sidecar via `scripts/fetch-mihomo.ps1` and
       the default GeoData databases via `scripts/fetch-geodata.ps1`.
    4. Stages `verve-app.exe`, `verve-service.exe`, `verve-recover.exe`, `mihomo.exe`, `geodata\*`, `verve.ico`,
       `LICENSE`, and `THIRD-PARTY-LICENSES.txt`.
    5. Compiles `packaging/windows/nsis/verve.nsi` with `makensis.exe` (unless -StageOnly is set).
    6. Packs the portable zip: a top-level `Verve\` folder with the same binaries and notices plus an
       empty `.portable` marker, so Verve keeps its data in `Verve\data` next to the executable.
       Entry timestamps come from `SOURCE_DATE_EPOCH` when set.
    7. Writes `<artifact>.sha256` files and `SHA256SUMS.txt` (installer and zip) into `-OutDir`.

.PARAMETER Version
    Override semantic version (without leading `v`). Defaults to `[workspace.package].version` in Cargo.toml.

.PARAMETER Arch
    Target Windows architecture (`x64` or `arm64`). Defaults to `x64`.

.PARAMETER OutDir
    Destination directory for the compiled NSIS installer and SHA-256 manifests. Defaults to `target/nsis`.

.PARAMETER ReleaseDir
    Directory containing compiled `verve-app.exe`, `verve-service.exe` and `verve-recover.exe`. Defaults to `target/release`.

.PARAMETER SkipBuild
    Skip `cargo build --release` and reuse existing binaries in `-ReleaseDir`.

.PARAMETER StageOnly
    Stage all installer payload files and verify inputs without invoking `makensis.exe`.
#>
[CmdletBinding()]
param(
    [string]$Version = "",
    [ValidateSet("x64", "arm64")]
    [string]$Arch = "x64",
    [string]$OutDir = "",
    [string]$ReleaseDir = "",
    [switch]$SkipBuild,
    [switch]$StageOnly
)

Set-StrictMode -Version Latest
$ErrorActionPreference = "Stop"

$scriptDir = Split-Path -Parent $MyInvocation.MyCommand.Path
$repoRoot = Split-Path -Parent $scriptDir
$cargoToml = Join-Path $repoRoot "Cargo.toml"
$nsisScript = Join-Path $repoRoot "packaging\windows\nsis\verve.nsi"
$iconFile = Join-Path $repoRoot "packaging\windows\verve.ico"
$licenseFile = Join-Path $repoRoot "LICENSE"
$thirdPartyFile = Join-Path $repoRoot "assets\THIRD-PARTY-LICENSES.txt"
$fetchMihomo = Join-Path $scriptDir "fetch-mihomo.ps1"
$fetchGeodata = Join-Path $scriptDir "fetch-geodata.ps1"

if ([string]::IsNullOrWhiteSpace($Version)) {
    $tomlText = Get-Content -LiteralPath $cargoToml -Raw -Encoding UTF8
    if ($tomlText -match '(?ms)\[workspace\.package\].*?^\s*version\s*=\s*"([^"]+)"') {
        $Version = $Matches[1].Trim()
    } else {
        throw "Could not determine [workspace.package].version from $cargoToml"
    }
}
$Version = $Version.TrimStart('v', 'V')

if ([string]::IsNullOrWhiteSpace($OutDir)) {
    $OutDir = Join-Path $repoRoot "target\nsis"
} elseif (-not [System.IO.Path]::IsPathRooted($OutDir)) {
    $OutDir = Join-Path $repoRoot $OutDir
}
$OutDir = [System.IO.Path]::GetFullPath($OutDir)

if ([string]::IsNullOrWhiteSpace($ReleaseDir)) {
    $ReleaseDir = Join-Path $repoRoot "target\release"
} elseif (-not [System.IO.Path]::IsPathRooted($ReleaseDir)) {
    $ReleaseDir = Join-Path $repoRoot $ReleaseDir
}
$ReleaseDir = [System.IO.Path]::GetFullPath($ReleaseDir)

$stagingDir = Join-Path $OutDir ("staging-" + $Arch)
$installerName = "Verve-$Version-windows-$Arch-setup.exe"
$installerPath = Join-Path $OutDir $installerName
$portableName = "Verve-$Version-windows-$Arch-portable.zip"
$portablePath = Join-Path $OutDir $portableName

if (-not $SkipBuild) {
    Write-Host "Building verve-app, verve-service and verve-recover (release)..."
    Push-Location $repoRoot
    try {
        & cargo build --locked --release -p verve-app -p verve-service -p verve-core
        if ($LASTEXITCODE -ne 0) {
            throw "cargo build --release failed with exit code $LASTEXITCODE"
        }
    } finally {
        Pop-Location
    }
}

$recoverExe = Join-Path $ReleaseDir "verve-recover.exe"
$appExe = Join-Path $ReleaseDir "verve-app.exe"
$serviceExe = Join-Path $ReleaseDir "verve-service.exe"

foreach ($required in @($appExe, $serviceExe, $recoverExe, $nsisScript, $iconFile, $licenseFile, $thirdPartyFile, $fetchMihomo, $fetchGeodata)) {
    if (-not (Test-Path -LiteralPath $required -PathType Leaf)) {
        throw "Required packaging input not found: $required"
    }
}

New-Item -ItemType Directory -Path $OutDir -Force | Out-Null
if (Test-Path -LiteralPath $stagingDir) {
    Remove-Item -LiteralPath $stagingDir -Recurse -Force
}
New-Item -ItemType Directory -Path $stagingDir -Force | Out-Null

Write-Host "Staging NSIS payload in $stagingDir..."
Copy-Item -LiteralPath $recoverExe -Destination (Join-Path $stagingDir "verve-recover.exe") -Force
Copy-Item -LiteralPath $appExe -Destination (Join-Path $stagingDir "verve-app.exe") -Force
Copy-Item -LiteralPath $serviceExe -Destination (Join-Path $stagingDir "verve-service.exe") -Force
Copy-Item -LiteralPath $iconFile -Destination (Join-Path $stagingDir "verve.ico") -Force
Copy-Item -LiteralPath $licenseFile -Destination (Join-Path $stagingDir "LICENSE") -Force
Copy-Item -LiteralPath $thirdPartyFile -Destination (Join-Path $stagingDir "THIRD-PARTY-LICENSES.txt") -Force

$mihomoArch = if ($Arch -eq "arm64") { "arm64" } else { "amd64" }
& $fetchMihomo -OutDir $stagingDir -Arch $mihomoArch
if ($LASTEXITCODE -ne 0) {
    throw "fetch-mihomo.ps1 failed with exit code $LASTEXITCODE"
}

$geodataStagingDir = Join-Path $stagingDir "geodata"
& $fetchGeodata -OutDir $geodataStagingDir
if ($LASTEXITCODE -ne 0) {
    throw "fetch-geodata.ps1 failed with exit code $LASTEXITCODE"
}

if ($StageOnly) {
    Write-Host "Stage-only mode complete. Payload staged at: $stagingDir"
    exit 0
}

function Find-MakeNsis {
    $cmd = Get-Command "makensis.exe" -ErrorAction SilentlyContinue
    if ($null -ne $cmd) {
        return $cmd.Source
    }
    foreach ($candidate in @(
        "C:\Program Files (x86)\NSIS\makensis.exe",
        "C:\Program Files\NSIS\makensis.exe"
    )) {
        if (Test-Path -LiteralPath $candidate -PathType Leaf) {
            return $candidate
        }
    }
    throw "makensis.exe not found. Install NSIS 3.x (e.g. `winget install NSIS.NSIS` or `choco install nsis`) and ensure makensis.exe is on PATH."
}

$makensis = Find-MakeNsis
Write-Host "Compiling NSIS installer with $makensis -> $installerPath ..."

& $makensis `
    "/V3" `
    "/INPUTCHARSET" "UTF8" `
    "/OUTPUTCHARSET" "UTF8" `
    "/DVERSION=$Version" `
    "/DARCH=$Arch" `
    "/DSTAGING_DIR=$stagingDir" `
    "/DOUTFILE=$installerPath" `
    "/DICON_FILE=$iconFile" `
    "/DLICENSE_FILE=$licenseFile" `
    $nsisScript

if ($LASTEXITCODE -ne 0) {
    throw "makensis.exe failed with exit code $LASTEXITCODE"
}

if (-not (Test-Path -LiteralPath $installerPath -PathType Leaf)) {
    throw "Expected NSIS installer was not produced at $installerPath"
}

function New-PortableZip {
    param(
        [string]$SourceDir,
        [string]$Destination
    )
    # Fixed entry order and timestamps keep the archive reproducible for a given SOURCE_DATE_EPOCH.
    Add-Type -AssemblyName System.IO.Compression
    $timestamp = [DateTimeOffset]::new(2000, 1, 1, 0, 0, 0, [TimeSpan]::Zero)
    if (-not [string]::IsNullOrWhiteSpace($env:SOURCE_DATE_EPOCH)) {
        $timestamp = [DateTimeOffset]::FromUnixTimeSeconds([long]$env:SOURCE_DATE_EPOCH)
    }
    $files = @(
        "verve-app.exe",
        "verve-service.exe",
        "mihomo.exe",
        "geodata/Country.mmdb",
        "geodata/GeoIP.dat",
        "geodata/GeoSite.dat",
        "geodata/ASN.mmdb",
        "LICENSE",
        "THIRD-PARTY-LICENSES.txt"
    )

    if (Test-Path -LiteralPath $Destination) {
        Remove-Item -LiteralPath $Destination -Force
    }
    $stream = [System.IO.File]::Open($Destination, [System.IO.FileMode]::CreateNew)
    try {
        $zip = [System.IO.Compression.ZipArchive]::new($stream, [System.IO.Compression.ZipArchiveMode]::Create)
        try {
            # The empty marker switches Verve into portable mode (data in `Verve\data`).
            $marker = $zip.CreateEntry("Verve/.portable", [System.IO.Compression.CompressionLevel]::Optimal)
            $marker.LastWriteTime = $timestamp
            $marker.Open().Dispose()
            foreach ($name in $files) {
                $entry = $zip.CreateEntry("Verve/$name", [System.IO.Compression.CompressionLevel]::Optimal)
                $entry.LastWriteTime = $timestamp
                $out = $entry.Open()
                $srcPath = Join-Path $SourceDir ($name -replace '/', '\')
                $in = [System.IO.File]::OpenRead($srcPath)
                try {
                    $in.CopyTo($out)
                } finally {
                    $in.Dispose()
                    $out.Dispose()
                }
            }
        } finally {
            $zip.Dispose()
        }
    } finally {
        $stream.Dispose()
    }
}

Write-Host "Packing portable zip -> $portablePath ..."
New-PortableZip -SourceDir $stagingDir -Destination $portablePath

$checksumLines = @()
foreach ($artifact in @($installerPath, $portablePath)) {
    $name = Split-Path -Leaf $artifact
    $sha256 = (Get-FileHash -LiteralPath $artifact -Algorithm SHA256).Hash.ToLowerInvariant()
    $line = "$sha256  $name"
    Set-Content -LiteralPath "$artifact.sha256" -Value $line -Encoding ASCII
    $checksumLines += $line
    Write-Host "Built $name (SHA-256: $sha256)"
}
Set-Content -LiteralPath (Join-Path $OutDir "SHA256SUMS.txt") -Value $checksumLines -Encoding ASCII
