# Exercise only the ownership predicates. No processes or service registrations are modified.
$ErrorActionPreference = 'Stop'
. "$PSScriptRoot\..\..\packaging\windows\nsis\maintenance.ps1"

function Get-CimInstance($ClassName, $Filter) {
    if ($ClassName -ne 'Win32_Process' -or $Filter -ne 'ProcessId=42') { throw 'Unexpected CIM query' }
    return @{ProcessId = 42; CommandLine = $clientCommand}
}
function Invoke-CimMethod($InputObject, $MethodName) {
    if ($InputObject.ProcessId -ne 42 -or $MethodName -ne 'GetOwnerSid') { throw 'Unexpected CIM method' }
    return @{ReturnValue = 0; Sid = 'current'}
}

$clientCommand = '"C:\Program Files\Verve\verve-app.exe" --silent'
$directory = 'C:\Program Files\Verve'
$programData = 'C:\ProgramData'
$client = @{Path = "$directory\verve-app.exe"; SessionId = 3; Id = 42}
if (!(Test-VerveClientOwner $client $directory 3 'current')) { throw 'Expected matching client' }
if (Test-VerveClientOwner $client $directory 3 'someone-else') { throw 'Accepted a different account' }
if (Test-VerveClientOwner $client $directory 2 'current') { throw 'Accepted a different session' }
if (Test-VerveClientOwner $client 'C:\Portable' 3 'current') { throw 'Accepted an unrelated copy' }

foreach ($arg in @('--data-dir=C:\temp', '--data-dir "D:\Copy"', '"--data-dir=D:\Some Folder"')) {
    $clientCommand = "verve-app.exe $arg"
    if (Test-VerveClientOwner $client $directory 3 'current') { throw 'Accepted a custom data directory' }
}

foreach ($command in @('"C:\Program Files\Verve\verve-service.exe" --run', 'C:\Program Files\Verve\verve-service.exe')) {
    if (!(Test-VerveServiceOwner $directory $command)) { throw "Missed service $command" }
}
foreach ($command in @('C:\Portable\verve-service.exe', '"C:\Program Files\Verve-old\verve-service.exe"', 'C:\Program Files\Verve\verve-service.exe.old', '')) {
    if (Test-VerveServiceOwner $directory $command) { throw "Accepted different service $command" }
}
foreach ($image in @("$directory\mihomo.exe", "$directory\verve-service.exe", "$programData\Verve\run\mihomo.exe")) {
    if (!(Test-VerveWorkerPath $directory $programData $image)) { throw "Missed worker $image" }
}
foreach ($image in @("$directory-old\mihomo.exe", "$directory\portable\mihomo.exe", "$programData\Verve-old\mihomo.exe", 'C:\Other\verve-service.exe', '')) {
    if (Test-VerveWorkerPath $directory $programData $image) { throw "Accepted different worker $image" }
}
Write-Output 'Windows maintenance ownership checks passed'
