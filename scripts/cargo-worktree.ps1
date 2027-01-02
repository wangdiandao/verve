#requires -Version 7.0
Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$root = git rev-parse --show-toplevel
if ($LASTEXITCODE -ne 0 -or !$root) { throw 'Run from a Git worktree.' }
foreach ($arg in $args) {
    if ($arg -eq '--') { break }
    if ($arg -match '^--(target-dir|build-dir|artifact-dir|config)(=|$)') {
        throw "Cargo worktree builds manage output paths and configuration overrides: $arg"
    }
}

# Set overrides on the child only. PowerShell runspaces share the caller's environment.
$info = [Diagnostics.ProcessStartInfo]::new('cargo')
$info.UseShellExecute = $false
$info.RedirectStandardOutput = $true
$info.WorkingDirectory = $PWD.ProviderPath
$target = Join-Path $root 'target'
$info.Environment['CARGO_TARGET_DIR'] = $target
$info.Environment['CARGO_BUILD_BUILD_DIR'] = $target
foreach ($arg in $args) { $info.ArgumentList.Add($arg) }
$process = [Diagnostics.Process]::Start($info)
try {
    while ($null -ne ($line = $process.StandardOutput.ReadLine())) { $line }
    $process.WaitForExit()
    $code = $process.ExitCode
} finally {
    $process.Dispose()
}
exit $code
