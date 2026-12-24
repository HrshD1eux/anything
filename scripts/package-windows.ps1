<#
.SYNOPSIS
    Stages and optionally Authenticode-signs the Windows x64 portable zip and Inno Setup installer for Anything.
.DESCRIPTION
    Builds release binaries (`anything.exe`, `anything-service.exe`, `anything-cli.exe`),
    signs them via `signtool.exe` when a PKCS#12 `.pfx` certificate is supplied (via parameters
    or `WINDOWS_CERT_PFX_BASE64` / `WINDOWS_CERT_PASSWORD`), stages
    `dist/Anything-<ver>-win64-portable.zip`, compiles `packaging/windows/anything.iss`
    into `dist/Anything-<ver>-win64-setup.exe`, and signs the setup executable.
#>
param(
    [string]$Version = "",
    [string]$AppId = $(if ($env:APP_ID) { $env:APP_ID } else { "com.hrshd1eux.anything" }),
    [string]$DistDir = "dist",
    [string]$CertPath = "",
    [string]$CertPassword = $env:WINDOWS_CERT_PASSWORD,
    [string]$TimestampUrl = $(if ($env:WINDOWS_SIGN_TIMESTAMP_URL) { $env:WINDOWS_SIGN_TIMESTAMP_URL } else { "http://timestamp.digicert.com" }),
    [switch]$SkipBuild,
    [switch]$RequireInstaller,
    [switch]$RequireSignature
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

$tempPfx = $null
if ([string]::IsNullOrWhiteSpace($CertPath) -and -not [string]::IsNullOrWhiteSpace($env:WINDOWS_CERT_PFX_BASE64)) {
    $tempPfx = Join-Path ([System.IO.Path]::GetTempPath()) ("anything-sign-" + [guid]::NewGuid().ToString("N") + ".pfx")
    [System.IO.File]::WriteAllBytes($tempPfx, [Convert]::FromBase64String($env:WINDOWS_CERT_PFX_BASE64.Trim()))
    $CertPath = $tempPfx
}

$signtool = $null
if (-not [string]::IsNullOrWhiteSpace($CertPath)) {
    $cmd = Get-Command signtool -ErrorAction SilentlyContinue
    if ($cmd) {
        $signtool = $cmd.Source
    } else {
        $kitBins = Get-ChildItem -Path "${env:ProgramFiles(x86)}\Windows Kits\*\bin\*\x64\signtool.exe" -ErrorAction SilentlyContinue | Sort-Object FullName -Descending
        if ($kitBins) { $signtool = $kitBins[0].FullName }
    }
    if (-not $signtool) {
        throw "signtool.exe not found in PATH or Windows Kits; cannot sign binaries."
    }
} elseif ($RequireSignature) {
    throw "Signing certificate not provided (pass -CertPath or set WINDOWS_CERT_PFX_BASE64)."
}

function Invoke-SignFile([string]$FilePath) {
    if ([string]::IsNullOrWhiteSpace($CertPath) -or -not $signtool) { return }
    $signArgs = @("sign", "/fd", "SHA256", "/f", $CertPath)
    if (-not [string]::IsNullOrWhiteSpace($CertPassword)) {
        $signArgs += @("/p", $CertPassword)
    }
    if (-not [string]::IsNullOrWhiteSpace($TimestampUrl)) {
        $signArgs += @("/tr", $TimestampUrl, "/td", "SHA256")
    }
    $signArgs += @("/d", "Anything ($AppId)", $FilePath)
    & $signtool @signArgs
    if ($LASTEXITCODE -ne 0 -and -not [string]::IsNullOrWhiteSpace($TimestampUrl)) {
        Write-Warning "Timestamp server $TimestampUrl failed; retrying Authenticode signature without timestamp..."
        $fallbackArgs = @("sign", "/fd", "SHA256", "/f", $CertPath)
        if (-not [string]::IsNullOrWhiteSpace($CertPassword)) {
            $fallbackArgs += @("/p", $CertPassword)
        }
        $fallbackArgs += @("/d", "Anything ($AppId)", $FilePath)
        & $signtool @fallbackArgs
    }
    if ($LASTEXITCODE -ne 0) {
        throw "signtool failed for $FilePath (exit code $LASTEXITCODE)"
    }
    $sig = Get-AuthenticodeSignature -FilePath $FilePath
    Write-Host "Signed $FilePath (Status: $($sig.Status), Subject: $($sig.SignerCertificate.Subject))"
}

try {
    foreach ($bin in @("target\release\anything.exe", "target\release\anything-service.exe", "target\release\anything-cli.exe")) {
        Invoke-SignFile $bin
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
    New-Item -ItemType Directory -Force -Path "$portableDir\locales" | Out-Null
    Copy-Item -Force "crates\anything-ui\locales\*.json" "$portableDir\locales\"
    Set-Content -Encoding UTF8 -Path "$portableDir\anything.portable" -Value "portable=true"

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
        & $iscc "/DAppVersion=$Version" "/DAppId=$AppId" "/DSourceDir=$rootAbs" "/DOutputDir=$distAbs" "packaging\windows\anything.iss"
        if ($LASTEXITCODE -ne 0) { throw "ISCC failed with exit code $LASTEXITCODE" }
        $setupPath = Join-Path $DistDir "Anything-$Version-win64-setup.exe"
        Invoke-SignFile $setupPath
        Write-Host "Created Windows setup installer: $setupPath"
    } elseif ($RequireInstaller) {
        throw "Inno Setup 6 (ISCC.exe) not found; cannot build Windows setup.exe"
    } else {
        Write-Warning "Inno Setup 6 (ISCC.exe) not found; skipped .exe installer generation."
    }
} finally {
    if ($tempPfx -and (Test-Path $tempPfx)) {
        Remove-Item -Force $tempPfx -ErrorAction SilentlyContinue
    }
}
