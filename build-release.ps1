<#
.SYNOPSIS
    Checks, tests, builds and packages ThermCheck.

.DESCRIPTION
    1. cargo fmt --check
    2. cargo clippy (warnings are errors)
    3. cargo test
    4. cargo build --release
    5. dist\ThermCheck-<version>\ with the exe, installer and README,
       plus dist\ThermCheck-<version>-win64.zip (portable) and
       dist\ThermCheck-<version>-setup.exe (Inno Setup 6), each with a SHA-256 checksum.
    6. Microsoft Defender scan of the exe, zip and setup.exe
    Stops at the first failure. Never launches the app.

.EXAMPLE
    powershell -ExecutionPolicy Bypass -File build-release.ps1
#>
[CmdletBinding()]
param([switch]$SkipChecks)

$ErrorActionPreference = 'Stop'
Set-Location $PSScriptRoot
$env:Path = "$env:USERPROFILE\.cargo\bin;$env:Path"

function Step([string]$Name, [scriptblock]$Body) {
    Write-Host "==> $Name" -ForegroundColor Cyan
    & $Body
    if ($LASTEXITCODE -ne 0) { throw "$Name failed (exit $LASTEXITCODE)" }
}

$version = (Select-String -Path Cargo.toml -Pattern '^version\s*=\s*"([^"]+)"' | Select-Object -First 1).Matches[0].Groups[1].Value
Write-Host "ThermCheck $version" -ForegroundColor Green

if (-not $SkipChecks) {
    Step 'Formatting' { cargo fmt --check }
    Step 'Lints (clippy)' { cargo clippy --all-targets --quiet -- -D warnings }
    Step 'Tests' { cargo test --quiet }
}
Step 'Release build' { cargo build --release --quiet }

$targetDir = (cargo metadata --format-version 1 --no-deps | ConvertFrom-Json).target_directory
$exe = Join-Path $targetDir 'release\ThermCheck.exe'

$pkgName = "ThermCheck-$version"
$pkg = Join-Path 'dist' $pkgName
if (Test-Path $pkg) { Remove-Item $pkg -Recurse -Force }
New-Item -ItemType Directory -Force -Path $pkg | Out-Null
Copy-Item $exe $pkg
Copy-Item packaging\install.ps1, packaging\uninstall.ps1, packaging\install.cmd, README.md, LICENSE $pkg
Set-Content -Path (Join-Path $pkg 'VERSION') -Value $version -Encoding ascii

$zip = Join-Path 'dist' "$pkgName-win64.zip"
if (Test-Path $zip) { Remove-Item $zip -Force }
Compress-Archive -Path (Join-Path $pkg '*') -DestinationPath $zip
$hash = (Get-FileHash $zip -Algorithm SHA256).Hash.ToLower()
Set-Content -Path "$zip.sha256" -Value "$hash  $pkgName-win64.zip" -Encoding ascii

# Installer (setup.exe) with Inno Setup 6
$iscc = @(
    (Get-Command iscc.exe -ErrorAction SilentlyContinue).Source,
    "$env:LOCALAPPDATA\Programs\Inno Setup 6\ISCC.exe",
    "${env:ProgramFiles(x86)}\Inno Setup 6\ISCC.exe",
    "$env:ProgramFiles\Inno Setup 6\ISCC.exe"
) | Where-Object { $_ -and (Test-Path $_) } | Select-Object -First 1
$setup = $null
if ($iscc) {
    $ico = Join-Path $targetDir 'release\ThermCheck.ico'
    $distFull = (Resolve-Path 'dist').Path
    Step 'Installer (Inno Setup)' {
        & $iscc /Q "/DAppVersion=$version" "/DExeFile=$exe" "/DIconFile=$ico" `
            "/DReadmeFile=$PSScriptRoot\README.md" "/DLicenseFile=$PSScriptRoot\LICENSE" `
            "/DOutputDir=$distFull" packaging\ThermCheck.iss
    }
    $setup = Join-Path 'dist' "ThermCheck-$version-setup.exe"
    $setupHash = (Get-FileHash $setup -Algorithm SHA256).Hash.ToLower()
    Set-Content -Path "$setup.sha256" -Value "$setupHash  ThermCheck-$version-setup.exe" -Encoding ascii
} else {
    Write-Warning 'Inno Setup 6 not found: skipping setup.exe (winget install JRSoftware.InnoSetup)'
}

Write-Host '==> Virus scan (Microsoft Defender)' -ForegroundColor Cyan
& "$PSScriptRoot\packaging\scan.ps1" -Path (@((Join-Path $pkg 'ThermCheck.exe'), $zip, $setup) | Where-Object { $_ })

$size = '{0:N1} MB' -f ((Get-Item (Join-Path $pkg 'ThermCheck.exe')).Length / 1MB)
Write-Host ''
Write-Host "Package: $pkg  (exe $size)" -ForegroundColor Green
Write-Host "Zip:     $zip"
Write-Host "SHA-256: $hash"
if ($setup) {
    Write-Host "Setup:   $setup" -ForegroundColor Green
    Write-Host "SHA-256: $setupHash"
}
