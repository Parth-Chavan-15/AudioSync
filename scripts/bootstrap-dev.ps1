<#
.SYNOPSIS
    Bootstraps a clean AudioSync developer environment on Windows.

.DESCRIPTION
    Verifies required toolchains (Rust, Node.js, Android SDK/NDK) and
    automatically installs all 4 Rust Android compilation targets plus
    npm dependencies for both audio_hub and audio_node_mobile.
#>

$ErrorActionPreference = "Stop"

$RepoRoot = Split-Path -Parent $PSScriptRoot
Write-Host "=== AudioSync Developer Environment Bootstrap ===" -ForegroundColor Cyan

# 1. Verify core tools
foreach ($cmd in @("rustup", "cargo", "node", "npm")) {
    if (-not (Get-Command $cmd -ErrorAction SilentlyContinue)) {
        throw "Missing required tool '$cmd' in PATH. Install it first and re-run."
    }
}

# 2. Add all 4 Rust targets for Android builds
$targets = @(
    "aarch64-linux-android",
    "armv7-linux-androideabi",
    "i686-linux-android",
    "x86_64-linux-android"
)
Write-Host "[1/4] Adding Rust Android targets..." -ForegroundColor Yellow
rustup target add @targets

# 3. Install npm packages cleanly for both Tauri apps
Write-Host "[2/4] Installing npm dependencies for Windows Hub (audio_hub)..." -ForegroundColor Yellow
Push-Location (Join-Path $RepoRoot "audio_hub")
try {
    npm ci
} finally {
    Pop-Location
}

Write-Host "[3/4] Installing npm dependencies for Android Node (audio_node_mobile)..." -ForegroundColor Yellow
Push-Location (Join-Path $RepoRoot "audio_node_mobile")
try {
    npm ci
} finally {
    Pop-Location
}

# 4. Check Android SDK / NDK / Java hints without mutating system SDK
Write-Host "[4/4] Checking Android SDK & NDK environment variables..." -ForegroundColor Yellow
$sdk = if ($env:ANDROID_HOME) { $env:ANDROID_HOME } elseif ($env:ANDROID_SDK_ROOT) { $env:ANDROID_SDK_ROOT } else { "$env:LOCALAPPDATA\Android\Sdk" }
if (Test-Path $sdk) {
    Write-Host "  Found Android SDK: $sdk" -ForegroundColor Green
} else {
    Write-Warning "Android SDK not found at '$sdk'. Install Android Studio Command-line Tools & NDK 27+ if building the Android APK locally."
}

if ($env:NDK_HOME -and (Test-Path $env:NDK_HOME)) {
    Write-Host "  Found NDK_HOME:    $env:NDK_HOME" -ForegroundColor Green
} else {
    Write-Host "  Note: Set NDK_HOME to your Android NDK folder (e.g. $sdk\ndk\27.x) before running 'npm run tauri android build'." -ForegroundColor DarkGray
}

Write-Host ""
Write-Host "Bootstrap complete! Quick commands:" -ForegroundColor Green
Write-Host "  Run workspace tests: cargo test --workspace"
Write-Host "  Dev Windows Hub:     cd audio_hub; npm run tauri dev"
Write-Host "  Build Android APK:   cd audio_node_mobile; npm run tauri android build -- --apk"
