#requires -Version 7.0
Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$wrapper = (Resolve-Path (Join-Path $PSScriptRoot '../cargo-worktree.ps1')).Path
$fixture = Join-Path ([IO.Path]::GetTempPath()) "verve cargo $([guid]::NewGuid())"
$main = Join-Path $fixture 'main'
$linked = Join-Path $fixture 'linked'
$shared = Join-Path $fixture 'shared'
New-Item -ItemType Directory -Path "$main/src" | Out-Null
$oldTarget = $env:CARGO_TARGET_DIR
$oldBuild = $env:CARGO_BUILD_BUILD_DIR
Push-Location -LiteralPath $main
try {
    git init --quiet
    if ($LASTEXITCODE) { throw 'Cannot initialize fixture.' }
    Set-Content Cargo.toml "[package]`nname='probe'`nversion='0.1.0'`nedition='2021'"
    $source = 'fn main() { println!("{} {:?}", "first", std::env::args().skip(1).collect::<Vec<_>>()); }'
    Set-Content src/main.rs $source
    git add Cargo.toml src/main.rs
    git -c user.name=Fixture -c user.email=fixture@example.invalid commit --quiet --no-gpg-sign -m fixture
    if ($LASTEXITCODE) { throw 'Cannot commit fixture.' }
    git worktree add --quiet --detach $linked HEAD
    if ($LASTEXITCODE) { throw 'Cannot create linked worktree.' }
    Set-Content "$linked/src/main.rs" ($source.Replace('first', 'other'))
    (Get-Item "$linked/src/main.rs").LastWriteTimeUtc = (Get-Item src/main.rs).LastWriteTimeUtc

    $env:CARGO_TARGET_DIR = $shared
    $env:CARGO_BUILD_BUILD_DIR = $shared
    $results = @($main, $linked) | ForEach-Object -Parallel {
        $ErrorActionPreference = 'Stop'
        Set-Location -LiteralPath "$_/src"
        $script = $using:wrapper
        $expected = Join-Path $_ 'target'
        $metadata = & $script metadata --offline --no-deps --format-version 1 | ConvertFrom-Json
        foreach ($path in $metadata.target_directory, $metadata.build_directory) {
            if ([IO.Path]::GetFullPath($path) -ne [IO.Path]::GetFullPath($expected)) {
                throw "Unexpected Cargo directory $path"
            }
        }
        $output = & $script run --quiet --offline '--' --config 'two words'
        if ($LASTEXITCODE -ne 0) { throw 'Cargo run failed.' }
        $messages = & $script build --offline --message-format=json | ConvertFrom-Json
        if ($LASTEXITCODE -ne 0 -or !($messages | Where-Object { $_.reason -eq 'compiler-artifact' -and $_.fresh })) {
            throw 'The second build must reuse local artifacts.'
        }
        $label = if ($_ -eq $using:main) { 'first' } else { 'other' }
        $output -eq ($label + ' ["--config", "two words"]')
    }
    if (@($results).Count -ne 2 -or $results -contains $false -or (Test-Path $shared)) {
        throw 'Worktree builds interfered with each other.'
    }
    if ($env:CARGO_TARGET_DIR -ne $shared -or $env:CARGO_BUILD_BUILD_DIR -ne $shared) {
        throw 'Caller environment changed.'
    }
    $native = pwsh -NoProfile -File $wrapper run --quiet --offline -- --include-ignored
    if ($LASTEXITCODE -ne 0 -or $native -ne 'first ["--include-ignored"]') {
        throw 'Native invocation dropped the test argument separator.'
    }
    pwsh -NoProfile -File $wrapper build --offline --package absent 2>$null
    if ($LASTEXITCODE -eq 0) { throw 'Missing failure exit code.' }
    $global:LASTEXITCODE = 0
    $rejected = $false
    try { & $wrapper build --target-dir $shared } catch { $rejected = $true }
    if (!$rejected) { throw 'Accepted a shared target override.' }
} finally {
    $env:CARGO_TARGET_DIR = $oldTarget
    $env:CARGO_BUILD_BUILD_DIR = $oldBuild
    Pop-Location
    if ((Resolve-Path -LiteralPath $fixture).Path -eq $fixture) {
        Remove-Item -LiteralPath $fixture -Recurse -Force
    }
}
