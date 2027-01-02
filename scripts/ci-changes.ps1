#requires -Version 7.0
# Print a single Boolean for the Windows job. Only a proven documentation-only PR can skip Rust.
param(
    [Parameter(Mandatory)] [string] $Event,
    [string] $Base
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'

if ($Event -cne 'pull_request' -or [string]::IsNullOrWhiteSpace($Base)) {
    return $true
}

# Include the deletion side of renames, including build inputs moved into docs/.
$files = @(git -c core.quotePath=false diff --no-renames --name-only "$Base...HEAD" --)
if ($LASTEXITCODE -ne 0) { throw "Cannot determine changes from $Base to HEAD." }
if ($files.Count -eq 0) { return $true }

foreach ($path in $files) {
    if ($path -cin @(
        'README.md', 'README.zh.md', 'CONTRIBUTING.md', 'CONTRIBUTING.zh.md',
        'SECURITY.md', 'CHANGELOG.md', 'LICENSE', '.github/pull_request_template.md'
    )) { continue }
    if ($path -cmatch '^docs/.+\.md$' -or $path -cmatch '^\.github/ISSUE_TEMPLATE/[^/]+\.ya?ml$') {
        continue
    }
    return $true
}
return $false
