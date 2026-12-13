<#
.SYNOPSIS
    Installs ThermCheck for the current user (no administrator rights needed).

.DESCRIPTION
    Copies ThermCheck.exe to %LOCALAPPDATA%\Programs\ThermCheck, adds a Start menu
    shortcut (and optionally a desktop one), and registers the app under
    Settings > Apps so it can be uninstalled normally. Running it again upgrades
    an existing install in place; settings and history are kept.

.EXAMPLE
    powershell -ExecutionPolicy Bypass -File install.ps1
.EXAMPLE
    powershell -ExecutionPolicy Bypass -File install.ps1 -DesktopShortcut -Launch
#>
[CmdletBinding()]
param(
    [string]$InstallDir = (Join-Path $env:LOCALAPPDATA 'Programs\ThermCheck'),
    [string]$StartMenuDir = (Join-Path $env:APPDATA 'Microsoft\Windows\Start Menu\Programs'),
    [switch]$DesktopShortcut,
    [switch]$Launch,
    # For testing: don't touch the registry (Apps list / startup entry)
    [switch]$NoRegister
)

$ErrorActionPreference = 'Stop'
$AppName = 'ThermCheck'
$ExeName = 'ThermCheck.exe'
$Source = $PSScriptRoot

$exeSource = Join-Path $Source $ExeName
if (-not (Test-Path $exeSource)) {
    throw "Can't find $ExeName next to this script ($Source)."
}
$version = (Get-Content (Join-Path $Source 'VERSION') -ErrorAction SilentlyContinue | Select-Object -First 1)
if (-not $version) { $version = '0.0.0' }

Write-Host "Installing $AppName $version to $InstallDir"

# Close a running copy from this install folder so its file can be replaced
$target = Join-Path $InstallDir $ExeName
Get-Process -Name 'ThermCheck' -ErrorAction SilentlyContinue |
    Where-Object { $_.Path -and ($_.Path -ieq $target) } |
    ForEach-Object {
        Write-Host '  Closing the running copy...'
        $_ | Stop-Process -Force
        $_.WaitForExit(5000) | Out-Null
    }

New-Item -ItemType Directory -Force -Path $InstallDir | Out-Null
foreach ($f in @($ExeName, 'uninstall.ps1', 'README.md', 'VERSION')) {
    $p = Join-Path $Source $f
    if (Test-Path $p) { Copy-Item $p -Destination $InstallDir -Force }
}

function New-Shortcut([string]$Path, [string]$TargetPath, [string]$WorkDir) {
    $shell = New-Object -ComObject WScript.Shell
    $lnk = $shell.CreateShortcut($Path)
    $lnk.TargetPath = $TargetPath
    $lnk.WorkingDirectory = $WorkDir
    $lnk.IconLocation = "$TargetPath,0"
    $lnk.Description = 'Find out why your laptop or PC is slow, hot or loud'
    $lnk.Save()
}

New-Item -ItemType Directory -Force -Path $StartMenuDir | Out-Null
New-Shortcut -Path (Join-Path $StartMenuDir "$AppName.lnk") -TargetPath $target -WorkDir $InstallDir
Write-Host '  Added Start menu shortcut'
if ($DesktopShortcut) {
    New-Shortcut -Path (Join-Path ([Environment]::GetFolderPath('Desktop')) "$AppName.lnk") -TargetPath $target -WorkDir $InstallDir
    Write-Host '  Added desktop shortcut'
}

if (-not $NoRegister) {
    $key = 'HKCU:\Software\Microsoft\Windows\CurrentVersion\Uninstall\ThermCheck'
    New-Item -Path $key -Force | Out-Null
    $uninstall = "powershell.exe -NoProfile -ExecutionPolicy Bypass -File `"$(Join-Path $InstallDir 'uninstall.ps1')`""
    $sizeKb = [int]((Get-Item $target).Length / 1KB)
    $values = @{
        DisplayName     = $AppName
        DisplayVersion  = $version
        Publisher       = $AppName
        InstallLocation = $InstallDir
        DisplayIcon     = "$target,0"
        UninstallString = $uninstall
    }
    foreach ($k in $values.Keys) { Set-ItemProperty -Path $key -Name $k -Value $values[$k] }
    Set-ItemProperty -Path $key -Name EstimatedSize -Value $sizeKb -Type DWord
    Set-ItemProperty -Path $key -Name NoModify -Value 1 -Type DWord
    Set-ItemProperty -Path $key -Name NoRepair -Value 1 -Type DWord
    Write-Host '  Registered in Settings > Apps'

    # If "Start with Windows" was turned on from another copy, point it here
    $run = 'HKCU:\Software\Microsoft\Windows\CurrentVersion\Run'
    if (Get-ItemProperty -Path $run -Name 'ThermCheck' -ErrorAction SilentlyContinue) {
        Set-ItemProperty -Path $run -Name 'ThermCheck' -Value "`"$target`" --tray"
        Write-Host '  Updated "Start with Windows" to use this copy'
    }
}

Write-Host "Done. Open $AppName from the Start menu."
if ($Launch) { Start-Process -FilePath $target -WorkingDirectory $InstallDir }
