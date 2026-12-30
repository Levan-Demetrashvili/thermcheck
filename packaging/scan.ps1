<#
.SYNOPSIS
    Scans files with Microsoft Defender. Stops with an error unless every file is clean.

.DESCRIPTION
    Report only: nothing is removed or quarantined. With -DisableRemediation Defender also
    ignores folder exclusions and looks inside archives.
#>
[CmdletBinding()]
param([Parameter(Mandatory)][string[]]$Path)

$ErrorActionPreference = 'Stop'
$defender = Join-Path $env:ProgramFiles 'Windows Defender\MpCmdRun.exe'
if (-not (Test-Path $defender)) { throw 'Microsoft Defender not found, so the files were not scanned' }

foreach ($p in $Path) {
    $file = (Resolve-Path -LiteralPath $p).ProviderPath
    $output = & $defender -Scan -ScanType 3 -File $file -DisableRemediation
    # 0 = clean; 2 = a threat was found, or the scan itself failed
    if ($LASTEXITCODE -ne 0) {
        $output | Write-Host
        throw "Defender found a threat in $file, or couldn't scan it (exit $LASTEXITCODE)"
    }
    Write-Host "Clean: $file"
}
