<#
.SYNOPSIS
    Helps configure Option B (Synced PC Speakers + Phones at 0 ms offset) safely
    on Secure-Boot Windows 10/11 PCs, and cleanly removes any prior test/Virtual
    Audio Driver ("Virtual Audio Driver by MTT") remnants via -Uninstall.

.PARAMETER Uninstall
    Removes any installed Virtual Audio Driver by MTT device node (including
    ROOT\MEDIA\0000 with Hardware ID ROOT\VirtualAudioDriver) and purges its
    oem*.inf package from Windows Driver Store.

.PARAMETER OpenVBCable
    Opens the official VB-Audio Virtual Cable download page (Microsoft WHQL
    signed, works on Windows 10 & 11 with Secure Boot enabled).
#>
param(
    [switch]$Uninstall,
    [switch]$OpenVBCable
)

$ErrorActionPreference = "Stop"

function Test-IsAdmin {
    $id = [Security.Principal.WindowsIdentity]::GetCurrent()
    $principal = New-Object Security.Principal.WindowsPrincipal($id)
    return $principal.IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)
}

Write-Host "=== AudioSync PC Speaker Sync Helper ===" -ForegroundColor Cyan

if ($Uninstall) {
    if (-not (Test-IsAdmin)) {
        Write-Host "Requesting Administrator approval (UAC) to clean up driver..." -ForegroundColor Yellow
        Start-Process powershell.exe -Verb RunAs -ArgumentList @("-NoProfile", "-ExecutionPolicy", "Bypass", "-File", "`"$PSCommandPath`"", "-Uninstall") -Wait
        exit 0
    }

    $devs = Get-PnpDevice -ErrorAction SilentlyContinue | Where-Object {
        ($_.InstanceId -like "ROOT\VIRTUALAUDIODRIVER*") -or
        ($_.HardwareID -contains "ROOT\VirtualAudioDriver") -or
        ($_.FriendlyName -eq "Virtual Audio Driver by MTT")
    }
    foreach ($d in $devs) {
        Write-Host "Removing device $($d.InstanceId) ($($d.FriendlyName))..." -ForegroundColor Yellow
        pnputil /remove-device "$($d.InstanceId)" | Out-Host
    }

    $oemInfs = pnputil /enum-drivers | Select-String -Pattern "Original Name:\s+virtualaudiodriver\.inf" -Context 1,0
    foreach ($match in $oemInfs) {
        if ($match.Context.PreContext[0] -match "(oem\d+\.inf)") {
            Write-Host "Removing driver store package $($Matches[1])..." -ForegroundColor Yellow
            pnputil /delete-driver $Matches[1] /uninstall /force | Out-Host
        }
    }

    Write-Host "Cleanup complete." -ForegroundColor Green
    exit 0
}

# Check if VB-Audio Virtual Cable is already installed
$cable = Get-PnpDevice -ErrorAction SilentlyContinue | Where-Object {
    $_.FriendlyName -like "*VB-Audio Virtual Cable*" -and $_.Status -eq "OK"
} | Select-Object -First 1

if ($cable) {
    Write-Host "VB-Audio Virtual Cable is already installed and healthy!" -ForegroundColor Green
    Write-Host "Opening Windows Sound Settings -> choose 'CABLE Input (VB-Audio Virtual Cable)' as Default Output." -ForegroundColor Cyan
    Start-Process "ms-settings:sound"
    exit 0
}

Write-Host ""
Write-Host "For 100% Secure-Boot safety on Windows 10 & 11 (without disabling Driver Signature Enforcement):" -ForegroundColor White
Write-Host "  1. Download VB-Cable (free, official Microsoft WHQL signed) from: https://vb-audio.com/Cable/" -ForegroundColor Yellow
Write-Host "  2. Extract the zip -> right-click VBCABLE_Setup_x64.exe -> Run as administrator -> reboot once." -ForegroundColor Yellow
Write-Host "  3. Set 'CABLE Input (VB-Audio Virtual Cable)' as your Default Output in Windows Sound Settings." -ForegroundColor Yellow
Write-Host "  4. Start Broadcast in AudioSync Hub — PC speakers and all phones stay synced at 0 ms!" -ForegroundColor Cyan
Write-Host ""

if ($OpenVBCable) {
    Start-Process "https://vb-audio.com/Cable/"
}
