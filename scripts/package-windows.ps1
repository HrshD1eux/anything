<#
.SYNOPSIS
    Stages a Windows x64 portable zip and Inno Setup installer for Anything.
.DESCRIPTION
    Builds release binaries (`anything.exe`, `anything-service.exe`, `anything-cli.exe`),
    stages `dist/Anything-<ver>-win64-portable.zip`, and compiles `packaging/windows/anything.iss`
    into `dist/Anything-<ver>-win64-setup.exe` using Inno Setup 6 (`ISCC.exe`).
#>
param(
    [string]$Version = "",
    [string]$DistDir = "dist",
    [switch]$SkipBuild,
    [switch]$RequireInstaller
)

$ErrorActionPreference = "Stop"

if ([string]::IsNullOrWhiteSpace($Version)) {
    $cargo = Get-Content -Raw "Cargo.toml"
    if ($cargo -match 'version\s*=\s*"(\d+\.\d+\.\d+)"') {
        $Version = $Matches[1]
    } else {
        throw "Could not determine version from Cargo.toml"
    }
}

if (-not $SkipBuild) {
    cargo build --release --workspace
    if ($LASTEXITCODE -ne 0) { throw "cargo build --release --workspace failed" }
}

New-Item -ItemType Directory -Force -Path $DistDir | Out-Null

$portableDir = Join-Path $DistDir "Anything-$Version-win64-portable"
if (Test-Path $portableDir) { Remove-Item -Recurse -Force $portableDir }
New-Item -ItemType Directory -Force -Path $portableDir | Out-Null

Copy-Item -Force "target\release\anything.exe" "$portableDir\anything.exe"
Copy-Item -Force "target\release\anything-service.exe" "$portableDir\anything-service.exe"
Copy-Item -Force "target\release\anything-cli.exe" "$portableDir\anything-cli.exe"
Copy-Item -Force "README.md" "$portableDir\README.md"
Copy-Item -Force "LICENSE" "$portableDir\LICENSE"

@"
# Run as Administrator to install and start AnythingService
Start-Process -FilePath (Join-Path `$PSScriptRoot "anything-service.exe") -ArgumentList "--install" -Verb RunAs
"@ | Set-Content -Encoding UTF8 "$portableDir\install-service.ps1"

@"
# Run as Administrator to stop and remove AnythingService
Start-Process -FilePath (Join-Path `$PSScriptRoot "anything-service.exe") -ArgumentList "--uninstall" -Verb RunAs
"@ | Set-Content -Encoding UTF8 "$portableDir\uninstall-service.ps1"

$zipPath = Join-Path $DistDir "Anything-$Version-win64-portable.zip"
if (Test-Path $zipPath) { Remove-Item -Force $zipPath }
Compress-Archive -Path "$portableDir\*" -DestinationPath $zipPath
Write-Host "Created portable archive: $zipPath"

# Locate Inno Setup Compiler (ISCC.exe)
$iscc = $null
$cmd = Get-Command iscc -ErrorAction SilentlyContinue
if ($cmd) {
    $iscc = $cmd.Source
} else {
    foreach ($candidate in @(
        "${env:ProgramFiles(x86)}\Inno Setup 6\ISCC.exe",
        "$env:ProgramFiles\Inno Setup 6\ISCC.exe"
    )) {
        if (Test-Path $candidate) { $iscc = $candidate; break }
    }
}

if ($iscc) {
    $rootAbs = (Resolve-Path ".").Path
    $distAbs = (Resolve-Path $DistDir).Path
    & $iscc "/DAppVersion=$Version" "/DSourceDir=$rootAbs" "/DOutputDir=$distAbs" "packaging\windows\anything.iss"
    if ($LASTEXITCODE -ne 0) { throw "ISCC failed with exit code $LASTEXITCODE" }
    Write-Host "Created Windows setup installer: $(Join-Path $DistDir "Anything-$Version-win64-setup.exe")"
} elseif ($RequireInstaller) {
    throw "Inno Setup 6 (ISCC.exe) not found; cannot build Windows setup.exe"
} else {
    Write-Warning "Inno Setup 6 (ISCC.exe) not found; skipped .exe installer generation."
}
