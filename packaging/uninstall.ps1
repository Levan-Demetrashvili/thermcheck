<#
.SYNOPSIS
    Removes ThermCheck for the current user.

.DESCRIPTION
    Closes the app, removes the program folder, shortcuts, the Settings > Apps
    entry and the "Start with Windows" entry. Your settings and history in
    %APPDATA%\ThermCheck are kept unless you pass -RemoveData.

.EXAMPLE
    powershell -ExecutionPolicy Bypass -File uninstall.ps1
.EXAMPLE
    powershell -ExecutionPolicy Bypass -File uninstall.ps1 -RemoveData
#>
[CmdletBinding()]
param(
    [string]$InstallDir = (Join-Path $env:LOCALAPPDATA 'Programs\ThermCheck'),
    [string]$StartMenuDir = (Join-Path $env:APPDATA 'Microsoft\Windows\Start Menu\Programs'),
    [switch]$RemoveData,
    # For testing: don't touch the registry or the real data folder
    [switch]$NoRegister
)

$ErrorActionPreference = 'Stop'
$AppName = 'ThermCheck'
$target = Join-Path $InstallDir 'ThermCheck.exe'

Write-Host "Removing $AppName from $InstallDir"

Get-Process -Name 'ThermCheck' -ErrorAction SilentlyContinue |
    Where-Object { $_.Path -and ($_.Path -ieq $target) } |
    ForEach-Object {
        Write-Host '  Closing the running copy...'
        $_ | Stop-Process -Force
        $_.WaitForExit(5000) | Out-Null
    }

foreach ($lnk in @(
        (Join-Path $StartMenuDir "$AppName.lnk"),
        (Join-Path ([Environment]::GetFolderPath('Desktop')) "$AppName.lnk"))) {
    if (Test-Path $lnk) {
        # only remove shortcuts that point at this install
        $shell = New-Object -ComObject WScript.Shell
        if ($shell.CreateShortcut($lnk).TargetPath -ieq $target) {
            Remove-Item $lnk -Force
            Write-Host "  Removed shortcut $lnk"
        }
    }
}

if (-not $NoRegister) {
    Remove-Item 'HKCU:\Software\Microsoft\Windows\CurrentVersion\Uninstall\ThermCheck' -Recurse -Force -ErrorAction SilentlyContinue
    $run = 'HKCU:\Software\Microsoft\Windows\CurrentVersion\Run'
    $entry = (Get-ItemProperty -Path $run -Name 'ThermCheck' -ErrorAction SilentlyContinue).ThermCheck
    if ($entry -and $entry -like "*$target*") {
        Remove-ItemProperty -Path $run -Name 'ThermCheck'
        Write-Host '  Removed "Start with Windows"'
    }
    if ($RemoveData) {
        Remove-Item (Join-Path $env:APPDATA 'ThermCheck') -Recurse -Force -ErrorAction SilentlyContinue
        Write-Host '  Removed settings and history'
    }
}

if (Test-Path $InstallDir) {
    Remove-Item $InstallDir -Recurse -Force
}
Write-Host "Done. $AppName has been removed."
if (-not $RemoveData) { Write-Host "Your settings and history are still in $env:APPDATA\ThermCheck" }
