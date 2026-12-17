<#
.SYNOPSIS
    Stages a portable Windows x64 distribution folder and zip for Anything.
.DESCRIPTION
    Builds release binaries (`anything.exe`, `anything-service.exe`, `anything-cli.exe`) and packages
    them with install/uninstall service helpers into `dist/Anything-win64`.
    Note: Production distribution to end-users should Authenticode-sign the three
    executables (`signtool sign ...`) to prevent Windows SmartScreen prompts.
#>
param(
    [string]$OutDir = "dist\Anything-win64"
)

$ErrorActionPreference = "Stop"

cargo build --release --workspace

New-Item -ItemType Directory -Force -Path $OutDir | Out-Null
Copy-Item -Force "target\release\anything.exe" "$OutDir\anything.exe"
Copy-Item -Force "target\release\anything-service.exe" "$OutDir\anything-service.exe"
Copy-Item -Force "target\release\anything-cli.exe" "$OutDir\anything-cli.exe"
Copy-Item -Force "README.md" "$OutDir\README.md"

@"
# Run as Administrator to install and start AnythingService
Start-Process -FilePath (Join-Path `$PSScriptRoot "anything-service.exe") -ArgumentList "--install" -Verb RunAs
"@ | Set-Content -Encoding UTF8 "$OutDir\install-service.ps1"

@"
# Run as Administrator to stop and remove AnythingService
Start-Process -FilePath (Join-Path `$PSScriptRoot "anything-service.exe") -ArgumentList "--uninstall" -Verb RunAs
"@ | Set-Content -Encoding UTF8 "$OutDir\uninstall-service.ps1"

$zipPath = "$OutDir.zip"
if (Test-Path $zipPath) { Remove-Item -Force $zipPath }
Compress-Archive -Path "$OutDir\*" -DestinationPath $zipPath

Write-Host "Packaged distribution to $OutDir and $zipPath"
