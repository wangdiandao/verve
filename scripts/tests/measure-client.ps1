#requires -Version 7.0
# Deterministic process snapshots exercise tree ownership without timing real exits.
Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$fixture = @{ Frame = 0 }

function New-ProcessFixture([int] $Id, [int] $Parent, [int] $Started) {
    [pscustomobject]@{
        ProcessId = $Id
        ParentProcessId = $Parent
        Name = 'mock'
        CreationDate = [datetime]::new(2020, 1, 1).AddSeconds($Started)
        KernelModeTime = 0L
        UserModeTime = $fixture.Frame * 10000L
        PrivatePageCount = 1024L
        WorkingSetSize = 256L
        HandleCount = 3
    }
}

# Override the read-only CIM query within this test script's scope.
function Get-CimInstance($ClassName, $Property) {
    if ($ClassName -eq 'Win32_ComputerSystem') { return @{ NumberOfLogicalProcessors = 2 } }
    $fixture.Frame++
    $index = $fixture.Frame
    if ($index -lt 5) { New-ProcessFixture 1 0 10 } else { New-ProcessFixture 1 0 20 }
    if ($index -eq 1) { New-ProcessFixture 2 1 11 }
    New-ProcessFixture 3 2 12  # Survives the launcher in frame 1.
    New-ProcessFixture 4 1 7   # Older than the current owner of PID 1.
    if ($index -ge 3) { New-ProcessFixture 2 0 14 }  # Launcher PID reused.
    if ($index -ge 4) { New-ProcessFixture 5 1 16 }
    New-ProcessFixture 6 1 11  # Explicit service subtree.
    New-ProcessFixture 7 6 12
}

$scriptPath = Join-Path $PSScriptRoot '../measure-client.ps1'
$options = @{
    Client = 'fixture'; Version = '1'; Kernel = 'mock'; Scenario = 'tray'
    ClientId = 1; ServiceId = 6; IntervalMs = 250
}

$rows = @(& $scriptPath @options -Intervals 3)
$client = @($rows | Where-Object Tree -eq 'Client')
$service = @($rows | Where-Object Tree -eq 'Service')
if ($client.Count -ne 3 -or $service.Count -ne 3) { throw 'Expected one row per tree per interval.' }
if (($client.Handles -join ',') -ne '6,6,9' -or $client[1].Members -notmatch ';3/mock/') {
    throw 'Wrong ownership after launcher exit or PID reuse.'
}
if (($service.PrivateBytes -join ',') -ne '2048,2048,2048' -or $service[0].WorkingSetBytes -ne 512) {
    throw 'Service subtree totals are incorrect.'
}
if ($null -ne $client[0].CpuPercent -or $client[1].CpuPercent -le 0 -or $null -ne $client[2].CpuPercent) {
    throw 'CPU deltas require stable membership.'
}
$fixture.Frame = 3
try {
    & $scriptPath @options -Intervals 1
    throw 'Expected root PID reuse to end the run.'
} catch {
    if ($_.Exception.Message -ne 'Root PID 1 has been reused.') { throw }
}
