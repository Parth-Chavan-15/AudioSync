<#
.SYNOPSIS
    Downloads the official MIT-licensed, SignPath-signed Virtual-Audio-Driver release
    so Windows can route system audio into a virtual sink while AudioSync Hub mirrors
    delayed synced audio to physical PC speakers and all Android phones together.
#>

$ErrorActionPreference = "Stop"

$InstallDir = Join-Path $env:LOCALAPPDATA "AudioSync\VirtualAudioDriver"
New-Item -ItemType Directory -Force -Path $InstallDir | Out-Null

Write-Host "Fetching latest open-source MIT release from VirtualDrivers/Virtual-Audio-Driver..." -ForegroundColor Cyan
$release = Invoke-RestMethod -Uri "https://api.github.com/repos/VirtualDrivers/Virtual-Audio-Driver/releases/latest" -Headers @{ "User-Agent" = "AudioSync-Setup" }
$asset = $release.assets | Where-Object { $_.name -like "*.zip" } | Select-Object -First 1

if (-not $asset) {
    throw "Could not find a .zip driver archive in the latest VirtualDrivers/Virtual-Audio-Driver release."
}

$zipPath = Join-Path $InstallDir $asset.name
Write-Host "Downloading $($asset.name)..." -ForegroundColor Yellow
Invoke-WebRequest -Uri $asset.browser_download_url -OutFile $zipPath

Write-Host "Extracting driver files to $InstallDir..." -ForegroundColor Yellow
Expand-Archive -Path $zipPath -DestinationPath $InstallDir -Force

$infFile = Get-ChildItem -Path $InstallDir -Recurse -Filter "VirtualAudioDriver.inf" | Select-Object -First 1
if (-not $infFile) {
    throw "Extracted archive did not contain VirtualAudioDriver.inf."
}

Write-Host ""
Write-Host "Driver ready at: $($infFile.DirectoryName)" -ForegroundColor Green
Write-Host "Follow the Windows Add Hardware Wizard opening now:" -ForegroundColor White
Write-Host "  1. Click Next -> 'Install the hardware that I manually select from a list (Advanced)' -> Next"
Write-Host "  2. Select 'Sound, video and game controllers' -> Next -> Have Disk..."
Write-Host "  3. Paste/Browse to: $($infFile.FullName)"
Write-Host "  4. Finish installation, then set the new Virtual Speaker as Windows Default Output."
Write-Host ""
Write-Host "Once complete, restart AudioSync Hub broadcast: PC speakers and all phones will sync automatically!" -ForegroundColor Cyan

Start-Process explorer.exe -ArgumentList $infFile.DirectoryName
Start-Process hdwwiz.exe
