<#
.SYNOPSIS
    Downloads, SHA-256 verifies, and installs the default GeoData databases for Windows packaging.

.DESCRIPTION
    Downloads `Country.mmdb` (`geoip.metadb`), `GeoIP.dat` (`geoip.dat`), `GeoSite.dat`
    (`geosite.dat`), and `ASN.mmdb` (`GeoLite2-ASN.mmdb`) from the `MetaCubeX/meta-rules-dat`
    release with a jsDelivr CDN fallback, strictly verifies each file against its published
    `.sha256sum` checksum and binary format marker, and atomically writes it into `-OutDir`.

.PARAMETER OutDir
    Destination directory for the geo database files. Defaults to `<repo>/target/debug/geodata`.

.PARAMETER Force
    Re-download and overwrite existing geo database files even when valid copies already exist.

.PARAMETER VerifyOnly
    Verify that every default geo database already exists in `-OutDir` and passes format validation
    without downloading.
#>
[CmdletBinding()]
param(
    [string]$OutDir = "",
    [switch]$Force,
    [switch]$VerifyOnly
)

Set-StrictMode -Version Latest
$ErrorActionPreference = "Stop"

$scriptDir = Split-Path -Parent $MyInvocation.MyCommand.Path
$repoRoot = Split-Path -Parent $scriptDir

if ([string]::IsNullOrWhiteSpace($OutDir)) {
    $OutDir = Join-Path (Join-Path (Join-Path $repoRoot "target") "debug") "geodata"
}

$maxGeoFileBytes = 128L * 1024L * 1024L
$sources = @(
    "https://github.com/MetaCubeX/meta-rules-dat/releases/download/latest",
    "https://cdn.jsdelivr.net/gh/MetaCubeX/meta-rules-dat@release"
)
$geoFiles = @(
    @{ Name = "Country.mmdb"; Upstream = "geoip.metadb";      Format = "mmdb" },
    @{ Name = "GeoIP.dat";    Upstream = "geoip.dat";         Format = "dat"  },
    @{ Name = "GeoSite.dat";  Upstream = "geosite.dat";       Format = "dat"  },
    @{ Name = "ASN.mmdb";     Upstream = "GeoLite2-ASN.mmdb"; Format = "mmdb" }
)

function Test-GeoFileFormat {
    param(
        [string]$Path,
        [string]$Format
    )

    if (-not (Test-Path -LiteralPath $Path -PathType Leaf)) {
        return $false
    }
    $info = Get-Item -LiteralPath $Path
    if ($info.Length -le 0 -or $info.Length -gt $maxGeoFileBytes) {
        return $false
    }

    $stream = [System.IO.File]::OpenRead($Path)
    try {
        if ($Format -eq "dat") {
            return $stream.ReadByte() -eq 0x0A
        }
        if ($Format -eq "mmdb") {
            # MaxMind DB metadata marker: \xAB\xCD\xEFMaxMind.com within the last 128 KiB.
            $marker = [byte[]]@(0xAB, 0xCD, 0xEF, 0x4D, 0x61, 0x78, 0x4D, 0x69, 0x6E, 0x64, 0x2E, 0x63, 0x6F, 0x6D)
            $tailLen = [int][Math]::Min($info.Length, 128L * 1024L)
            $null = $stream.Seek($info.Length - $tailLen, [System.IO.SeekOrigin]::Begin)
            $buf = New-Object byte[] $tailLen
            $offset = 0
            while ($offset -lt $tailLen) {
                $read = $stream.Read($buf, $offset, $tailLen - $offset)
                if ($read -le 0) { break }
                $offset += $read
            }
            $limit = $offset - $marker.Length
            for ($i = 0; $i -le $limit; $i++) {
                if ($buf[$i] -ne $marker[0]) { continue }
                $matched = $true
                for ($j = 1; $j -lt $marker.Length; $j++) {
                    if ($buf[$i + $j] -ne $marker[$j]) {
                        $matched = $false
                        break
                    }
                }
                if ($matched) { return $true }
            }
            return $false
        }
        return $false
    } finally {
        $stream.Dispose()
    }
}

function Parse-Sha256Sum {
    param(
        [string]$Text,
        [string]$FileName
    )

    $first = $null
    foreach ($line in ($Text -split "`r?`n")) {
        $trimmed = $line.Trim()
        if ([string]::IsNullOrWhiteSpace($trimmed)) { continue }
        $parts = $trimmed -split '\s+'
        if ($parts.Length -lt 1) { continue }
        $digest = $parts[0].ToLowerInvariant()
        if ($digest -notmatch '^[0-9a-f]{64}$') { continue }
        if ($parts.Length -ge 2) {
            $name = $parts[1].TrimStart('*')
            $leaf = ($name -split '[/\\]')[-1]
            if ($leaf -eq $FileName) {
                return $digest
            }
        }
        if ($null -eq $first) {
            $first = $digest
        }
    }
    return $first
}

function Invoke-DownloadFile {
    param(
        [string]$Url,
        [string]$Destination,
        [int]$TimeoutSec = 300
    )

    $curlCmd = Get-Command "curl.exe" -ErrorAction SilentlyContinue
    if ($null -ne $curlCmd) {
        & $curlCmd.Source -fL --retry 3 --connect-timeout 15 --max-time $TimeoutSec --silent --show-error -o $Destination $Url
        if ($LASTEXITCODE -ne 0) {
            throw "curl.exe failed with exit code $LASTEXITCODE while downloading $Url"
        }
        return
    }

    $prevProgress = $ProgressPreference
    $ProgressPreference = "SilentlyContinue"
    try {
        try {
            [Net.ServicePointManager]::SecurityProtocol = [Net.ServicePointManager]::SecurityProtocol -bor [Net.SecurityProtocolType]::Tls12
        } catch {
            # Modern .NET / PowerShell 7 manages TLS automatically.
        }
        Invoke-WebRequest -Uri $Url -OutFile $Destination -UseBasicParsing -TimeoutSec $TimeoutSec
    } finally {
        $ProgressPreference = $prevProgress
    }
}

if ($VerifyOnly) {
    foreach ($file in $geoFiles) {
        $dest = Join-Path $OutDir $file.Name
        if (-not (Test-GeoFileFormat -Path $dest -Format $file.Format)) {
            Write-Error "Verification failed for '$dest' (missing or invalid $($file.Format) database)."
            exit 1
        }
        Write-Host "Verified $dest"
    }
    exit 0
}

if (-not (Test-Path -LiteralPath $OutDir)) {
    New-Item -ItemType Directory -Path $OutDir -Force | Out-Null
}

$tempDir = Join-Path ([System.IO.Path]::GetTempPath()) ("verve-geodata-fetch-" + [Guid]::NewGuid().ToString("N"))
$stagedPath = $null

try {
    New-Item -ItemType Directory -Path $tempDir -Force | Out-Null

    foreach ($file in $geoFiles) {
        $dest = Join-Path $OutDir $file.Name
        if (-not $Force -and (Test-GeoFileFormat -Path $dest -Format $file.Format)) {
            Write-Host "GeoData $($file.Name) already present and valid at $dest"
            continue
        }

        $downloaded = $false
        $errors = @()

        foreach ($source in $sources) {
            $base = $source.TrimEnd('/')
            $dataUrl = "$base/$($file.Upstream)"
            $sumUrl = "$dataUrl.sha256sum"
            $tmpSum = Join-Path $tempDir ("$($file.Upstream).sha256sum." + [Guid]::NewGuid().ToString("N"))
            $tmpData = Join-Path $tempDir ("$($file.Upstream)." + [Guid]::NewGuid().ToString("N"))

            try {
                Write-Host "Downloading $($file.Name) from $dataUrl ..."
                Invoke-DownloadFile -Url $sumUrl -Destination $tmpSum -TimeoutSec 30
                $sumText = Get-Content -LiteralPath $tmpSum -Raw -Encoding UTF8
                $expectedSha256 = Parse-Sha256Sum -Text $sumText -FileName $file.Upstream
                if ([string]::IsNullOrWhiteSpace($expectedSha256)) {
                    throw "$($file.Upstream).sha256sum did not contain a valid SHA-256 digest"
                }

                Invoke-DownloadFile -Url $dataUrl -Destination $tmpData -TimeoutSec 300

                $actualSha256 = (Get-FileHash -LiteralPath $tmpData -Algorithm SHA256).Hash.ToLowerInvariant()
                if ($actualSha256 -ne $expectedSha256) {
                    throw "SHA-256 mismatch for $($file.Upstream): expected $expectedSha256, got $actualSha256"
                }
                if (-not (Test-GeoFileFormat -Path $tmpData -Format $file.Format)) {
                    throw "$($file.Upstream) failed $($file.Format) format sanity check"
                }

                $stagedPath = Join-Path $OutDir ("$($file.Name).tmp." + [Guid]::NewGuid().ToString("N"))
                Copy-Item -LiteralPath $tmpData -Destination $stagedPath -Force
                Move-Item -LiteralPath $stagedPath -Destination $dest -Force
                $stagedPath = $null

                Write-Host "Installed $($file.Name) (SHA-256: $actualSha256)"
                $downloaded = $true
                break
            } catch {
                Write-Warning "Failed to fetch $($file.Name) from $($source): $_"
                $errors += "$($source): $_"
            } finally {
                Remove-Item -LiteralPath $tmpSum -Force -ErrorAction SilentlyContinue
                Remove-Item -LiteralPath $tmpData -Force -ErrorAction SilentlyContinue
            }
        }

        if (-not $downloaded) {
            throw "Failed to fetch $($file.Name) from all sources: $($errors -join ' | ')"
        }
    }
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
