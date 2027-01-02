#requires -Version 7.0
# Use real commits so Git rename detection and path quoting are covered.
Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$detect = Join-Path $PSScriptRoot '../ci-changes.ps1'

function Save-FixtureCommit {
    git add --all
    if ($LASTEXITCODE) { throw 'Cannot stage fixture.' }
    git -c user.name=Fixture -c user.email=fixture@example.invalid commit --quiet --no-gpg-sign -m fixture
    if ($LASTEXITCODE) { throw 'Cannot commit fixture.' }
}

function Assert-RustChecks([bool] $Expected, [string] $Base = 'HEAD~1', [string] $Event = 'pull_request') {
    $actual = & $detect -Event $Event -Base $Base
    if ($actual -isnot [bool] -or $actual -ne $Expected) {
        throw "Expected Rust checks = $Expected for $Event from $Base, got $actual."
    }
}

$fixture = Join-Path ([IO.Path]::GetTempPath()) "verve-ci-$([guid]::NewGuid())"
New-Item -ItemType Directory -Path $fixture | Out-Null
Push-Location -LiteralPath $fixture
try {
    git init --quiet
    if ($LASTEXITCODE) { throw 'Cannot initialize fixture.' }
    New-Item -ItemType Directory -Path assets, docs, crates, .github/ISSUE_TEMPLATE -Force | Out-Null
    'baseline' | Set-Content README.md
    Save-FixtureCommit

    $failed = $false
    try {
        & $detect -Event pull_request -Base missing-commit 2>$null
    } catch {
        $failed = $true
    }
    if (!$failed) { throw 'Git errors must stop the job.' }
    Assert-RustChecks $true -Base HEAD
    Assert-RustChecks $true -Base ''

    'text' | Set-Content README.md, docs/guide.md, 'docs/中文 guide.md', .github/ISSUE_TEMPLATE/bug.yml
    Save-FixtureCommit
    Assert-RustChecks $false
    Assert-RustChecks $true -Event push
    Assert-RustChecks $true -Event workflow_dispatch

    'image' | Set-Content assets/verve-icon.png
    Save-FixtureCommit
    Assert-RustChecks $true

    Move-Item -LiteralPath assets/verve-icon.png -Destination docs/renamed.md
    Save-FixtureCommit
    Assert-RustChecks $true

    'contract' | Set-Content crates/CONTRACT_V1.md
    Save-FixtureCommit
    Assert-RustChecks $true

    'changed' | Set-Content docs/guide.md, docs/build.rs
    Save-FixtureCommit
    Assert-RustChecks $true
} finally {
    Pop-Location
    if ((Resolve-Path -LiteralPath $fixture).Path -eq $fixture) {
        Remove-Item -LiteralPath $fixture -Recurse -Force
    }
}
