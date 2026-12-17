# Direct Windows CLI installer for Anything (GPL-3.0)
# Usage: irm https://hrshd1eux.github.io/anything/install.ps1 | iex
param(
    [switch]$Setup,
    [string]$InstallDir = (Join-Path $env:LOCALAPPDATA "Programs\Anything")
)

$ErrorActionPreference = "Stop"
$Repo = "HrshD1eux/anything"
$Release = Invoke-RestMethod -Uri "https://api.github.com/repos/$Repo/releases/latest" -Headers @{ "User-Agent" = "anything-installer" }
$Tag = $Release.tag_name
$Ver = $Tag.TrimStart("v")

if ($Setup) {
    $asset = $Release.assets | Where-Object { $_.name -like "*-win64-setup.exe" } | Select-Object -First 1
    if (-not $asset) { throw "Windows setup installer not found in release $Tag" }
    $out = Join-Path ([System.IO.Path]::GetTempPath()) $asset.name
    Write-Host "Downloading $($asset.name) ($Tag)..."
    Invoke-WebRequest -Uri $asset.browser_download_url -OutFile $out
    Write-Host "Launching setup installer..."
    Start-Process -FilePath $out -Wait
    return
}

$zipAsset = $Release.assets | Where-Object { $_.name -like "*-win64-portable.zip" } | Select-Object -First 1
if (-not $zipAsset) { throw "Windows portable archive not found in release $Tag" }

$sumsAsset = $Release.assets | Where-Object { $_.name -eq "SHA256SUMS.txt" } | Select-Object -First 1
$tmpZip = Join-Path ([System.IO.Path]::GetTempPath()) $zipAsset.name
Write-Host "Downloading $($zipAsset.name) ($Tag)..."
Invoke-WebRequest -Uri $zipAsset.browser_download_url -OutFile $tmpZip

if ($sumsAsset) {
    $sumsText = (Invoke-WebRequest -Uri $sumsAsset.browser_download_url).Content
    foreach ($line in ($sumsText -split "`n")) {
        if ($line -match "^([0-9a-fA-F]{64})\s+\*?$([regex]::Escape($zipAsset.name))$") {
            $expected = $Matches[1].ToLowerInvariant()
            $actual = (Get-FileHash -Algorithm SHA256 -Path $tmpZip).Hash.ToLowerInvariant()
            if ($actual -ne $expected) {
                throw "SHA-256 verification failed for $($zipAsset.name): expected $expected, got $actual"
            }
            Write-Host "Verified SHA-256: $actual"
        }
    }
}

New-Item -ItemType Directory -Force -Path $InstallDir | Out-Null
Expand-Archive -Path $tmpZip -DestinationPath $InstallDir -Force
Remove-Item -Force $tmpZip -ErrorAction SilentlyContinue

$userPath = [Environment]::GetEnvironmentVariable("Path", "User")
if (-not ($userPath -split ";" | Where-Object { $_ -eq $InstallDir })) {
    [Environment]::SetEnvironmentVariable("Path", ($userPath.TrimEnd(";") + ";" + $InstallDir), "User")
    $env:Path = $env:Path.TrimEnd(";") + ";" + $InstallDir
    Write-Host "Added $InstallDir to user PATH."
}

Write-Host "Installed Anything $Ver to $InstallDir"
Write-Host "Run 'anything' (or install the NTFS service as Admin: '$InstallDir\anything-service.exe --install')."
