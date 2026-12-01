<#
.SYNOPSIS
    Downloads, SHA-256 verifies, and installs the pinned Mihomo sidecar binary for Windows.

.DESCRIPTION
    Reads scripts/mihomo-sidecar.json, downloads the official MetaCubeX/mihomo archive for the
    selected Windows architecture into a temporary directory, strictly verifies its SHA-256
    checksum before extraction, atomically places mihomo.exe into -OutDir, and validates
    execution with `mihomo.exe -v`.

.PARAMETER OutDir
    Destination directory for `mihomo.exe`. Defaults to `<repo>/target/debug`.

.PARAMETER Arch
    Target Windows architecture (`amd64` / `x86_64` or `arm64` / `aarch64`). Auto-detected if omitted.

.PARAMETER Force
    Re-download and overwrite an existing `mihomo.exe` even when it already matches the pinned version.

.PARAMETER VerifyOnly
    Verify that `$OutDir\mihomo.exe` already exists and reports the pinned version without downloading.
#>
[CmdletBinding()]
param(
    [string]$OutDir = "",
    [string]$Arch = "",
    [switch]$Force,
    [switch]$VerifyOnly
)

Set-StrictMode -Version Latest
$ErrorActionPreference = "Stop"

$scriptDir = Split-Path -Parent $MyInvocation.MyCommand.Path
$repoRoot = Split-Path -Parent $scriptDir
$manifestPath = Join-Path $scriptDir "mihomo-sidecar.json"

if (-not (Test-Path -LiteralPath $manifestPath)) {
    Write-Error "Pinned manifest not found: $manifestPath"
    exit 1
}

$manifest = Get-Content -LiteralPath $manifestPath -Raw -Encoding UTF8 | ConvertFrom-Json
$pinnedVersion = [string]$manifest.version
if ([string]::IsNullOrWhiteSpace($pinnedVersion)) {
    Write-Error "Manifest is missing required field 'version'."
    exit 1
}

if ([string]::IsNullOrWhiteSpace($OutDir)) {
    $OutDir = Join-Path (Join-Path $repoRoot "target") "debug"
}

function Resolve-TargetKey {
    param([string]$RequestedArch)

    $raw = $RequestedArch
    if ([string]::IsNullOrWhiteSpace($raw)) {
        try {
            $raw = [System.Runtime.InteropServices.RuntimeInformation]::OSArchitecture.ToString()
        } catch {
            $raw = $env:PROCESSOR_ARCHITECTURE
        }
    }

    switch ($raw.Trim().ToLowerInvariant()) {
        "amd64"   { return "windows-x86_64" }
        "x64"     { return "windows-x86_64" }
        "x86_64"  { return "windows-x86_64" }
        "arm64"   { return "windows-aarch64" }
        "aarch64" { return "windows-aarch64" }
        default {
            throw "Unsupported Windows architecture '$raw'. Expected amd64/x86_64 or arm64/aarch64."
        }
    }
}

function Test-MihomoVersion {
    param(
        [string]$BinaryPath,
        [string]$ExpectedVersion
    )

    if (-not (Test-Path -LiteralPath $BinaryPath -PathType Leaf)) {
        return @{ Ok = $false; Output = "" }
    }

    $output = (& $BinaryPath -v 2>&1 | Out-String).Trim()
    $exitCode = $LASTEXITCODE
    $ok = ($exitCode -eq 0) -and ($output -like "*$ExpectedVersion*")
    return @{ Ok = $ok; Output = $output }
}

$targetKey = Resolve-TargetKey -RequestedArch $Arch
$target = $manifest.targets.$targetKey
if ($null -eq $target) {
    Write-Error "Target '$targetKey' not found in $manifestPath"
    exit 1
}

$expectedSha256 = ([string]$target.sha256).Trim().ToLowerInvariant()
if ($expectedSha256 -notmatch '^[0-9a-f]{64}$') {
    Write-Error "Invalid SHA-256 digest in manifest for '$targetKey': $expectedSha256"
    exit 1
}

$destBinary = Join-Path $OutDir ([string]$target.binary)

if ($VerifyOnly) {
    $check = Test-MihomoVersion -BinaryPath $destBinary -ExpectedVersion $pinnedVersion
    if (-not $check.Ok) {
        Write-Error "Verification failed for '$destBinary' (expected $pinnedVersion). Output: $($check.Output)"
        exit 1
    }
    Write-Host "Verified $destBinary ($pinnedVersion): $($check.Output)"
    exit 0
}

if (-not $Force) {
    $existing = Test-MihomoVersion -BinaryPath $destBinary -ExpectedVersion $pinnedVersion
    if ($existing.Ok) {
        Write-Host "Pinned Mihomo $pinnedVersion already present at $destBinary"
        exit 0
    }
}

if (-not (Test-Path -LiteralPath $OutDir)) {
    New-Item -ItemType Directory -Path $OutDir -Force | Out-Null
}

$tempDir = Join-Path ([System.IO.Path]::GetTempPath()) ("verve-mihomo-fetch-" + [Guid]::NewGuid().ToString("N"))
$stagedPath = $null

try {
    New-Item -ItemType Directory -Path $tempDir -Force | Out-Null
    $archivePath = Join-Path $tempDir ([string]$target.asset)

    Write-Host "Downloading Mihomo $pinnedVersion ($targetKey) from $($target.url) ..."
    $curlCmd = Get-Command "curl.exe" -ErrorAction SilentlyContinue
    if ($null -ne $curlCmd) {
        & $curlCmd.Source -fL --retry 3 --connect-timeout 30 --silent --show-error -o $archivePath ([string]$target.url)
        if ($LASTEXITCODE -ne 0) {
            throw "curl.exe failed with exit code $LASTEXITCODE while downloading $($target.url)"
        }
    } else {
        $prevProgress = $ProgressPreference
        $ProgressPreference = "SilentlyContinue"
        try {
            try {
                [Net.ServicePointManager]::SecurityProtocol = [Net.ServicePointManager]::SecurityProtocol -bor [Net.SecurityProtocolType]::Tls12
            } catch {
                # Modern .NET Core / PowerShell 7 manages TLS automatically.
            }
            Invoke-WebRequest -Uri ([string]$target.url) -OutFile $archivePath -UseBasicParsing -TimeoutSec 120
        } finally {
            $ProgressPreference = $prevProgress
        }
    }

    $actualSha256 = (Get-FileHash -LiteralPath $archivePath -Algorithm SHA256).Hash.ToLowerInvariant()
    if ($actualSha256 -ne $expectedSha256) {
        throw "SHA-256 checksum mismatch for $($target.asset)! Expected: $expectedSha256, Actual: $actualSha256"
    }
    Write-Host "Verified SHA-256: $actualSha256"

    $extractDir = Join-Path $tempDir "extracted"
    New-Item -ItemType Directory -Path $extractDir -Force | Out-Null
    Expand-Archive -LiteralPath $archivePath -DestinationPath $extractDir -Force

    $extractedExe = Get-ChildItem -LiteralPath $extractDir -Recurse -Filter "*.exe" | Select-Object -First 1
    if ($null -eq $extractedExe) {
        throw "No .exe binary found inside downloaded archive $($target.asset)"
    }

    $stagedPath = Join-Path $OutDir ("mihomo.exe.tmp." + [Guid]::NewGuid().ToString("N"))
    Copy-Item -LiteralPath $extractedExe.FullName -Destination $stagedPath -Force
    Move-Item -LiteralPath $stagedPath -Destination $destBinary -Force
    $stagedPath = $null

    $check = Test-MihomoVersion -BinaryPath $destBinary -ExpectedVersion $pinnedVersion
    if (-not $check.Ok) {
        throw "Installed binary failed version check (expected $pinnedVersion): $($check.Output)"
    }

    Write-Host "Installed Mihomo $pinnedVersion to $destBinary"
    Write-Host $check.Output
} catch {
    Write-Error $_
    exit 1
} finally {
    if ($null -ne $stagedPath -and (Test-Path -LiteralPath $stagedPath)) {
        Remove-Item -LiteralPath $stagedPath -Force -ErrorAction SilentlyContinue
    }
    if (Test-Path -LiteralPath $tempDir) {
        Remove-Item -LiteralPath $tempDir -Recurse -Force -ErrorAction SilentlyContinue
    }
}
