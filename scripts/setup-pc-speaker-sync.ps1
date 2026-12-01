<#
.SYNOPSIS
    Safely verifies and installs (or uninstalls) the official SignPath-signed
    open-source MIT Virtual Audio Driver ("Virtual Audio Driver by MTT") for
    0 ms synchronized PC speaker + phone playback on Windows 11 (Build 22000+).

.PARAMETER VerifyOnly
    Verifies file SHA-256 hashes, Authenticode signatures, and script bindings
    without requesting elevation or changing any Windows drivers.

.PARAMETER Uninstall
    Removes the ROOT\VirtualAudioDriver device node and deletes its driver
    package from Windows Driver Store cleanly.
#>
param(
    [switch]$VerifyOnly,
    [switch]$Uninstall
)

$ErrorActionPreference = "Stop"

$PinnedZipUrl = "https://github.com/VirtualDrivers/Virtual-Audio-Driver/releases/download/25.7.14/Virtual.Audio.Driver.Signed.-.25.7.14.zip"
$PinnedZipSha = "DD10560994DE65A7E587FB8B93C0D7E9838292D9C3566A0976C2786D727292BD"
$ExpectedHashes = @{
    "virtualaudiodriver.cat" = "F741CF334FADC0D3D6532B40500375D940DC39BE3E0D7C4B9701818ED848F9DD"
    "VirtualAudioDriver.inf" = "6F6CC136628CE881DE12156A96E70B3B27A991CC52561D79D2F6E7D13DF8233E"
    "VirtualAudioDriver.sys" = "646317270884B1052219A1F97C9D455F07DC7FF92BEAECF9B79BCBBB855DDE7A"
}

$SetupApiSource = @"
using System;
using System.Runtime.InteropServices;
using System.Text;

public static class VirtualDriverSetup {
    [StructLayout(LayoutKind.Sequential)]
    struct SP_DEVINFO_DATA {
        public uint cbSize;
        public Guid ClassGuid;
        public uint DevInst;
        public IntPtr Reserved;
    }

    [DllImport("setupapi.dll", CharSet = CharSet.Unicode, SetLastError = true)]
    static extern IntPtr SetupDiCreateDeviceInfoList(ref Guid ClassGuid, IntPtr hwndParent);

    [DllImport("setupapi.dll", CharSet = CharSet.Unicode, SetLastError = true)]
    static extern bool SetupDiCreateDeviceInfo(
        IntPtr DeviceInfoSet,
        string DeviceName,
        ref Guid ClassGuid,
        string DeviceDescription,
        IntPtr hwndParent,
        uint CreationFlags,
        ref SP_DEVINFO_DATA DeviceInfoData);

    [DllImport("setupapi.dll", CharSet = CharSet.Unicode, SetLastError = true)]
    static extern bool SetupDiSetDeviceRegistryProperty(
        IntPtr DeviceInfoSet,
        ref SP_DEVINFO_DATA DeviceInfoData,
        uint Property,
        byte[] PropertyBuffer,
        uint PropertyBufferSize);

    [DllImport("setupapi.dll", SetLastError = true)]
    static extern bool SetupDiCallClassInstaller(
        uint InstallFunction,
        IntPtr DeviceInfoSet,
        ref SP_DEVINFO_DATA DeviceInfoData);

    [DllImport("setupapi.dll", SetLastError = true)]
    static extern bool SetupDiDestroyDeviceInfoList(IntPtr DeviceInfoSet);

    [DllImport("newdev.dll", CharSet = CharSet.Unicode, SetLastError = true)]
    static extern bool UpdateDriverForPlugAndPlayDevices(
        IntPtr hwndParent,
        string HardwareId,
        string FullInfPath,
        uint InstallFlags,
        out bool bRebootRequired);

    public static bool InstallRootAudioDriver(string hardwareId, string infPath) {
        Guid mediaClass = new Guid("4d36e96c-e325-11ce-bfc1-08002be10318");
        IntPtr devInfoSet = SetupDiCreateDeviceInfoList(ref mediaClass, IntPtr.Zero);
        if (devInfoSet == new IntPtr(-1)) {
            throw new System.ComponentModel.Win32Exception(Marshal.GetLastWin32Error());
        }
        try {
            SP_DEVINFO_DATA devData = new SP_DEVINFO_DATA();
            devData.cbSize = (uint)Marshal.SizeOf(typeof(SP_DEVINFO_DATA));
            if (!SetupDiCreateDeviceInfo(devInfoSet, "MEDIA", ref mediaClass, null, IntPtr.Zero, 1, ref devData)) {
                throw new System.ComponentModel.Win32Exception(Marshal.GetLastWin32Error());
            }
            byte[] hwBytes = Encoding.Unicode.GetBytes(hardwareId + "\0\0");
            if (!SetupDiSetDeviceRegistryProperty(devInfoSet, ref devData, 1, hwBytes, (uint)hwBytes.Length)) {
                throw new System.ComponentModel.Win32Exception(Marshal.GetLastWin32Error());
            }
            if (!SetupDiCallClassInstaller(0x19, devInfoSet, ref devData)) {
                throw new System.ComponentModel.Win32Exception(Marshal.GetLastWin32Error());
            }
        } finally {
            SetupDiDestroyDeviceInfoList(devInfoSet);
        }

        bool rebootRequired = false;
        if (!UpdateDriverForPlugAndPlayDevices(IntPtr.Zero, hardwareId, infPath, 1, out rebootRequired)) {
            throw new System.ComponentModel.Win32Exception(Marshal.GetLastWin32Error());
        }
        return rebootRequired;
    }
}
"@

function Test-DriverPackageSecurity([string]$DriverFolder) {
    foreach ($fileName in $ExpectedHashes.Keys) {
        $fullPath = Join-Path $DriverFolder $fileName
        if (-not (Test-Path $fullPath)) {
            throw "Missing required driver file: $fullPath"
        }
        $actualHash = (Get-FileHash $fullPath -Algorithm SHA256).Hash
        if ($actualHash -ne $ExpectedHashes[$fileName]) {
            throw "SHA-256 verification failed for $fileName! Expected $($ExpectedHashes[$fileName]), got $actualHash."
        }
    }

    foreach ($signedFile in @("virtualaudiodriver.cat", "VirtualAudioDriver.sys")) {
        $sig = Get-AuthenticodeSignature (Join-Path $DriverFolder $signedFile)
        if ($sig.Status -ne "Valid") {
            throw "Authenticode signature check failed for $signedFile (Status: $($sig.Status)). Aborting for safety."
        }
        if ($sig.SignerCertificate.Subject -notlike "*SignPath Foundation*") {
            throw "Unexpected certificate subject on $signedFile ($($sig.SignerCertificate.Subject)). Aborting."
        }
    }
}

function Resolve-VerifiedDriverFolder {
    $repoRoot = Split-Path -Parent $PSScriptRoot
    $candidates = @(
        (Join-Path $PSScriptRoot "drivers\virtual-audio-driver"),
        (Join-Path $repoRoot "drivers\virtual-audio-driver"),
        (Join-Path $env:LOCALAPPDATA "AudioSync\VirtualAudioDriver\Virtual Audio Driver")
    )

    foreach ($dir in $candidates) {
        if ((Test-Path (Join-Path $dir "VirtualAudioDriver.inf")) -and
            (Test-Path (Join-Path $dir "VirtualAudioDriver.sys")) -and
            (Test-Path (Join-Path $dir "virtualaudiodriver.cat"))) {
            Write-Host "Using local driver package: $dir" -ForegroundColor Gray
            Test-DriverPackageSecurity $dir
            Write-Host "Verified SHA-256 hashes & SignPath Foundation signatures cleanly." -ForegroundColor Green
            return $dir
        }
    }

    $installBase = Join-Path $env:LOCALAPPDATA "AudioSync\VirtualAudioDriver"
    New-Item -ItemType Directory -Force -Path $installBase | Out-Null
    $zipPath = Join-Path $installBase "Virtual.Audio.Driver.Signed.-.25.7.14.zip"

    Write-Host "Downloading pinned SignPath-signed Virtual-Audio-Driver (v25.7.14, MIT)..." -ForegroundColor Cyan
    Invoke-WebRequest -Uri $PinnedZipUrl -OutFile $zipPath -UseBasicParsing
    $zipHash = (Get-FileHash $zipPath -Algorithm SHA256).Hash
    if ($zipHash -ne $PinnedZipSha) {
        Remove-Item $zipPath -Force -ErrorAction SilentlyContinue
        throw "Downloaded archive SHA-256 mismatch! Expected $PinnedZipSha, got $zipHash."
    }

    Expand-Archive -Path $zipPath -DestinationPath $installBase -Force
    $infFile = Get-ChildItem -Path $installBase -Recurse -Filter "VirtualAudioDriver.inf" | Select-Object -First 1
    if (-not $infFile) {
        throw "Extracted archive did not contain VirtualAudioDriver.inf."
    }

    Test-DriverPackageSecurity $infFile.DirectoryName
    Write-Host "Verified SHA-256 hashes & SignPath Foundation signatures cleanly." -ForegroundColor Green
    return $infFile.DirectoryName
}

function Test-IsAdmin {
    $id = [Security.Principal.WindowsIdentity]::GetCurrent()
    $principal = New-Object Security.Principal.WindowsPrincipal($id)
    return $principal.IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)
}

Write-Host "=== AudioSync PC Speaker Sync Setup ===" -ForegroundColor Cyan

# Check P/Invoke compilation cleanly even in -VerifyOnly mode
Add-Type -TypeDefinition $SetupApiSource -Language CSharp

if ($VerifyOnly) {
    $dir = Resolve-VerifiedDriverFolder
    Write-Host "VerifyOnly succeeded for driver folder: $dir" -ForegroundColor Green
    exit 0
}

$build = [int](Get-ItemProperty "HKLM:\SOFTWARE\Microsoft\Windows NT\CurrentVersion").CurrentBuildNumber
if (-not $Uninstall -and $build -lt 22000) {
    Write-Warning "Detected Windows Build $build. The MIT Virtual Audio Driver targets Windows 11 (Build 22000+)."
    Write-Host "On Windows 10, install free VB-Audio Virtual Cable (https://vb-audio.com/Cable/) and set 'CABLE Input' as your Default Output Device." -ForegroundColor Yellow
    exit 1
}

if (-not (Test-IsAdmin)) {
    Write-Host "Requesting Administrator approval (UAC) to configure the audio driver..." -ForegroundColor Yellow
    $argList = @("-NoProfile", "-ExecutionPolicy", "Bypass", "-File", "`"$PSCommandPath`"")
    if ($Uninstall) { $argList += "-Uninstall" }
    Start-Process powershell.exe -Verb RunAs -ArgumentList $argList -Wait
    exit 0
}

if ($Uninstall) {
    Write-Host "Removing AudioSync virtual audio driver if present..." -ForegroundColor Yellow
    $devs = Get-PnpDevice -ErrorAction SilentlyContinue | Where-Object { $_.InstanceId -like "ROOT\VIRTUALAUDIODRIVER*" }
    foreach ($d in $devs) {
        Write-Host "Removing device $($d.InstanceId)..."
        pnputil /remove-device "$($d.InstanceId)" | Out-Host
    }
    $oemInfs = pnputil /enum-drivers | Select-String -Pattern "Original Name:\s+virtualaudiodriver\.inf" -Context 1,0
    foreach ($match in $oemInfs) {
        if ($match.Context.PreContext[0] -match "(oem\d+\.inf)") {
            Write-Host "Removing driver store package $($Matches[1])..."
            pnputil /delete-driver $Matches[1] /uninstall /force | Out-Host
        }
    }
    Write-Host "Uninstall complete." -ForegroundColor Green
    exit 0
}

$existing = Get-PnpDevice -ErrorAction SilentlyContinue | Where-Object { $_.InstanceId -like "ROOT\VIRTUALAUDIODRIVER*" -and $_.Status -eq "OK" } | Select-Object -First 1
if ($existing) {
    Write-Host "'Virtual Audio Driver by MTT' is already installed and healthy!" -ForegroundColor Green
} else {
    $driverFolder = Resolve-VerifiedDriverFolder
    $infPath = Join-Path $driverFolder "VirtualAudioDriver.inf"
    Write-Host "Installing signed Virtual Audio Driver by MTT silently via Windows SetupAPI..." -ForegroundColor Yellow
    $reboot = [VirtualDriverSetup]::InstallRootAudioDriver("ROOT\VirtualAudioDriver", $infPath)
    Write-Host "Driver installed cleanly! (Reboot required: $reboot)" -ForegroundColor Green
}

Write-Host ""
Write-Host "Next 10-second step:" -ForegroundColor Cyan
Write-Host "  1. Windows Sound Settings will open now -> select 'Virtual Audio Driver by MTT' as your Output Device."
Write-Host "  2. Launch AudioSync Hub -> click START AUDIO BROADCAST -> your PC speakers and all phones stay synced at 0 ms!"
Start-Process "ms-settings:sound"
