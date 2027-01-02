# Run only from the private NSIS extraction directory. Return 10 if the client was running.
[CmdletBinding()]
param([ValidateSet('Prepare', 'StopWorkers')][string]$Action)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'

function Test-VerveServiceOwner([string]$Directory, [string]$Command) {
    $path = Join-Path $Directory 'verve-service.exe'
    $commandLine = $Command.Trim()
    foreach ($candidate in @(('"' + $path + '"'), $path)) {
        if ($commandLine -eq $candidate -or $commandLine.StartsWith($candidate + ' ', [StringComparison]::OrdinalIgnoreCase)) {
            return $true
        }
    }
    return $false
}

function Test-VerveClientOwner($Client, [string]$Directory, [int]$Session, [string]$OwnerSid) {
    if ($Client.Path -ne (Join-Path $Directory 'verve-app.exe') -or $Client.SessionId -ne $Session) { return $false }
    $record = Get-CimInstance Win32_Process -Filter "ProcessId=$($Client.Id)"
    if (!$record) { return $Client.HasExited }
    # A custom data directory has a different takeover record. Let that client restore it on exit.
    if (!$record.CommandLine -or $record.CommandLine -match '(?:^|[\s"])--data-dir(?:[\s"=]|$)') { return $false }
    $owner = Invoke-CimMethod -InputObject $record -MethodName GetOwnerSid
    return $owner.ReturnValue -eq 0 -and $owner.Sid -eq $OwnerSid
}

function Test-VerveWorkerPath([string]$Directory, [string]$ProgramData, [string]$Image) {
    if (!$Image) { return $false }
    if ($Image -eq (Join-Path $Directory 'verve-service.exe') -or $Image -eq (Join-Path $Directory 'mihomo.exe')) {
        return $true
    }
    $staged = (Join-Path $ProgramData 'Verve') + '\'
    return [IO.Path]::GetFileName($Image) -eq 'mihomo.exe' -and $Image.StartsWith($staged, [StringComparison]::OrdinalIgnoreCase)
}

if ($MyInvocation.InvocationName -eq '.') { return }
if (!$Action -or !$env:VERVE_NSIS_INSTDIR) { exit 1 }
$directory = [IO.Path]::GetFullPath($env:VERVE_NSIS_INSTDIR)
if (Test-Path -LiteralPath (Join-Path $directory '.portable')) { exit 1 }
$service = Get-CimInstance Win32_Service -Filter "Name='verve-service'"
if ($service -and !(Test-VerveServiceOwner $directory $service.PathName)) { exit 1 }

if ($Action -eq 'StopWorkers') {
    foreach ($worker in Get-Process -Name 'verve-service','mihomo' -ErrorAction SilentlyContinue) {
        if (Test-VerveWorkerPath $directory $env:ProgramData $worker.Path) {
            if (!$worker.HasExited) { $worker.Kill() }
            if (!$worker.WaitForExit(4000)) { exit 1 }
        }
    }
    exit 0
}

$clients = @(Get-Process -Name 'verve-app' -ErrorAction SilentlyContinue)
if ($clients.Count -and $env:VERVE_DATA_DIR) { exit 1 }
$session = [Diagnostics.Process]::GetCurrentProcess().SessionId
$ownerSid = [Security.Principal.WindowsIdentity]::GetCurrent().User.Value
foreach ($client in $clients) {
    if (!(Test-VerveClientOwner $client $directory $session $ownerSid)) { exit 1 }
}
foreach ($client in $clients) {
    if ($client.HasExited) { continue }
    $null = $client.CloseMainWindow()
    if (!$client.WaitForExit(4000)) {
        $client.Kill()
        if (!$client.WaitForExit(4000)) { exit 1 }
    }
}
if ($clients.Count) { exit 10 }
exit 0
