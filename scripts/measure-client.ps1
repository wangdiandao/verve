#requires -Version 7.0
<#
.SYNOPSIS
    Sample Windows process trees for a desktop client and its optional service.
.DESCRIPTION
    Emits one record per tree per interval. See docs/development.md for the
    comparison protocol. Reads counters only, without launching any clients.
#>
[CmdletBinding()]
param(
    [Parameter(Mandatory)] [string] $Client,
    [Parameter(Mandatory)] [string] $Version,
    [Parameter(Mandatory)] [string] $Kernel,
    [Parameter(Mandatory)] [string] $Scenario,
    [Parameter(Mandatory)] [ValidateRange(1, [int]::MaxValue)] [int] $ClientId,
    [ValidateRange(1, [int]::MaxValue)] [int] $ServiceId,
    [ValidateRange(1, 86400)] [int] $Intervals = 30,
    [ValidateRange(250, 60000)] [int] $IntervalMs = 1000
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
if (!$IsWindows) { throw 'Windows is required.' }
if ($ClientId -eq $ServiceId) { throw 'Client and service PIDs must differ.' }

$roots = [ordered]@{ Client = $ClientId }
if ($ServiceId) { $roots.Service = $ServiceId }
$properties = @(
    'ProcessId', 'ParentProcessId', 'CreationDate', 'Name',
    'KernelModeTime', 'UserModeTime', 'WorkingSetSize', 'PrivatePageCount', 'HandleCount'
)

function Get-ClientSnapshot {
    param([hashtable] $PreviousOwners)

    $request = [System.Diagnostics.Stopwatch]::GetTimestamp()
    $processes = Get-CimInstance -ClassName Win32_Process -Property $properties
    $time = [System.Diagnostics.Stopwatch]::GetTimestamp()
    $utc = [datetime]::UtcNow.ToString('o')
    $byId = @{}
    $children = @{}
    foreach ($process in $processes) {
        $id = [int]$process.ProcessId
        $parent = [int]$process.ParentProcessId
        $byId[$id] = $process
        if (!$children.ContainsKey($parent)) {
            $children[$parent] = [Collections.Generic.List[int]]::new()
        }
        $children[$parent].Add($id)
    }

    # Seed both roots before walking descendants so an explicitly named service
    # belongs to its own tree even when started by the desktop process.
    $owners = @{}
    $pending = [Collections.Generic.Queue[int]]::new()
    foreach ($tree in $roots.Keys) {
        $id = $roots[$tree]
        if (!$byId.ContainsKey($id) -or !$byId[$id].CreationDate) {
            throw "Cannot observe $tree root PID $id."
        }
        $owners[$id] = $tree
        $pending.Enqueue($id)
    }
    # Retain previously observed children after an intermediate launcher exits.
    foreach ($id in $PreviousOwners.Keys) {
        if ($byId.ContainsKey($id) -and $byId[$id].CreationDate -eq $PreviousOwners[$id].Started) {
            if (!$owners.ContainsKey($id)) {
                $owners[$id] = $PreviousOwners[$id].Tree
                $pending.Enqueue($id)
            }
        } elseif ($id -in $roots.Values) {
            throw "Root PID $id has been reused."
        }
    }
    while ($pending.Count) {
        $id = $pending.Dequeue()
        foreach ($child in $children[$id]) {
            if ($owners.ContainsKey($child)) { continue }
            if (!$byId[$child].CreationDate) { throw "Missing creation time for PID $child." }
            # A stale parent PID can now point to a younger, unrelated process.
            if ($byId[$child].CreationDate -lt $byId[$id].CreationDate) { continue }
            $owners[$child] = $owners[$id]
            $pending.Enqueue($child)
        }
    }

    $members = @{}
    $totals = @{}
    foreach ($tree in $roots.Keys) {
        $totals[$tree] = @{
            CpuTicks = 0L; PrivateBytes = 0L; WorkingSetBytes = 0L; Handles = 0L
            Members = [Collections.Generic.List[string]]::new()
        }
    }
    foreach ($id in ($owners.Keys | Sort-Object)) {
        $process = $byId[$id]
        $tree = $owners[$id]
        foreach ($field in $properties) {
            if ($null -eq $process.$field) { throw "Missing $field for PID $id." }
        }
        $members[$id] = @{ Tree = $tree; Started = $process.CreationDate }
        $total = $totals[$tree]
        $total.CpuTicks += $process.KernelModeTime + $process.UserModeTime
        $total.PrivateBytes += $process.PrivatePageCount
        $total.WorkingSetBytes += $process.WorkingSetSize
        $total.Handles += $process.HandleCount
        $total.Members.Add("$id/$($process.Name)/$($process.CreationDate.Ticks)")
    }
    return @{ Request = $request; Time = $time; Utc = $utc; Owners = $members; Totals = $totals }
}

$logical = (Get-CimInstance -ClassName Win32_ComputerSystem -Property NumberOfLogicalProcessors).NumberOfLogicalProcessors
$frequency = [System.Diagnostics.Stopwatch]::Frequency
$previous = Get-ClientSnapshot @{}
$start = $previous.Time
for ($sample = 1; $sample -le $Intervals; $sample++) {
    # Budget for the preceding CIM query and for time spent by the output pipeline.
    $spent = ([System.Diagnostics.Stopwatch]::GetTimestamp() - $previous.Request) * 1000.0 / $frequency
    if ($spent -lt $IntervalMs) { Start-Sleep -Milliseconds ([math]::Ceiling($IntervalMs - $spent)) }
    $current = Get-ClientSnapshot $previous.Owners
    $seconds = ($current.Time - $previous.Time) / $frequency
    foreach ($tree in $roots.Keys) {
        $before = $previous.Totals[$tree]
        $after = $current.Totals[$tree]
        $changed = ($before.Members -join ';') -cne ($after.Members -join ';')
        $cpu = if (!$changed) {
            $delta = $after.CpuTicks - $before.CpuTicks
            [math]::Round(100.0 * $delta / [timespan]::TicksPerSecond / $seconds / $logical, 4)
        }
        [pscustomobject]@{
            Client = $Client
            Version = $Version
            Kernel = $Kernel
            Scenario = $Scenario
            OS = [Environment]::OSVersion.VersionString
            LogicalProcessors = $logical
            Sample = $sample
            Utc = $current.Utc
            ElapsedMs = [math]::Round(($current.Time - $start) * 1000.0 / $frequency, 2)
            IntervalMs = [math]::Round($seconds * 1000, 2)
            QueryMs = [math]::Round(($current.Time - $current.Request) * 1000.0 / $frequency, 2)
            Tree = $tree
            RootId = $roots[$tree]
            Members = $after.Members -join ';'
            MembershipChanged = $changed
            CpuPercent = $cpu
            PrivateBytes = $after.PrivateBytes
            WorkingSetBytes = $after.WorkingSetBytes
            Handles = $after.Handles
        }
    }
    $previous = $current
}
