<div align="center">

<h1><img src="./assets/audiosync-logo.svg" width="46" height="46" align="absmiddle" alt="AudioSync Brand Mark" />&nbsp; AudioSync</h1>

<p><strong>Turn your Windows PC and Android phones into one perfectly synchronized wireless speaker system.</strong><br/>
Stream live desktop audio over Wi-Fi, mobile hotspots, or USB tethering with zero cables, zero manual tuning, and zero Bluetooth lag.</p>

![Rust](https://img.shields.io/badge/Rust-Engine-C2410C?style=for-the-badge&logo=rust&logoColor=white&labelColor=0F172A)
![Tauri](https://img.shields.io/badge/Tauri-2-0284C7?style=for-the-badge&logo=tauri&logoColor=white&labelColor=0F172A)
![React](https://img.shields.io/badge/React-UI-0F766E?style=for-the-badge&logo=react&logoColor=61DAFB&labelColor=0F172A)
![Windows](https://img.shields.io/badge/Windows-10%20%2F%2011-4338CA?style=for-the-badge&logo=windows&logoColor=white&labelColor=0F172A)
![Android](https://img.shields.io/badge/Android-7.0%2B-059669?style=for-the-badge&logo=android&logoColor=white&labelColor=0F172A)

[Overview](#-overview) · [Architecture](#-architecture) · [How It Works](#-interactive-flowcharts) · [The Math](#-under-the-hood) · [Setup Guide](#-complete-setup-guide) · [Troubleshooting](#-troubleshooting)

</div>

---

## ✨ Overview

**AudioSync** turns any Windows PC into a wireless master hub that captures whatever is playing on your computer — Spotify, YouTube, movies, or games — and broadcasts it in tight phase alignment to one or more Android phones over your local network.

Unlike ordinary wireless speakers or Bluetooth, phones do not simply play packets the moment they arrive. Each phone continuously calibrates its hardware clock against the PC, measures its own speaker hardware delay, and smoothly adjusts playback speed in real time — so **every device stays locked together like a single physical speaker**.

### Why AudioSync Stands Out

| Feature | What It Means for You |
| :--- | :--- |
| **Zero-Config Automatic Sync** | Click one button on your PC and one button on your phone — discovery, latency tuning, and recovery happen automatically. |
| **Glitch-Free on 2.4 GHz & Hotspots** | Automatically embeds lightweight backup audio inside every packet so dropped Wi-Fi frames heal silently with zero crackling. |
| **Tight Multi-Speaker Alignment** | Continuously measures hardware speaker delay and crystal clock drift so phones stay locked within roughly a fraction of a millisecond. |
| **PC Speakers Can Join Too** | Includes an optional one-script virtual audio setup so your Windows speakers play in lockstep right alongside your phones. |
| **Works on Almost Any Android Phone** | Supports Android 7.0+ across all processor types, waking low-latency Wi-Fi radios and switching seamlessly across audio drivers. |
| **Self-Healing Capture** | Recovers automatically across silent pauses, switching headphones/speakers, or changing network conditions. |

---

## 🏗️ Architecture

AudioSync splits the job cleanly into a **Windows Hub** (captures desktop sound and serves master clock time), a **Shared Core** (packet framing, error recovery, and clock alignment), and one or more **Android Nodes** (listen, heal dropped packets, and play in sync).

```mermaid
flowchart LR
    subgraph HUB["🖥️ Windows Audio Hub"]
        direction TB
        CAP["Desktop Capture<br/>Live System Sound"]
        SEND["Adaptive Broadcaster<br/>Auto Buffer & Backup Slices"]
        TSRV["Clock Responder<br/>Port 8080"]
        CAP --> SEND
    end

    ENGINE["📦 Shared Engine<br/>Framing, Recovery & Sync"]

    subgraph NODE["📱 Android Audio Node"]
        direction TB
        BUF["Receiver & Healer<br/>Port 8081 · Ordered Queue"]
        OUT["🔊 Synchronized Speakers<br/>Hardware-Delay Aware"]
        SYNC["Clock Calibrator<br/>Auto Discovery → Unicast"]
        BUF --> OUT
        SYNC -. "Calibration" .-> OUT
    end

    SEND -- "Audio Stream" --> BUF
    TSRV <-- "Clock Pings" --> SYNC
    HUB -.-> ENGINE
    ENGINE -.-> NODE

    style HUB fill:#3B82F6,fill-opacity:0.12,stroke:#3B82F6,stroke-width:2px
    style NODE fill:#10B981,fill-opacity:0.12,stroke:#10B981,stroke-width:2px
    style ENGINE fill:#92400E,stroke:#D97706,stroke-width:2px,color:#FFFFFF

    style CAP fill:#1E40AF,stroke:#60A5FA,stroke-width:2px,color:#FFFFFF
    style SEND fill:#0369A1,stroke:#38BDF8,stroke-width:2px,color:#FFFFFF
    style TSRV fill:#0F766E,stroke:#2DD4BF,stroke-width:2px,color:#FFFFFF
    style BUF fill:#047857,stroke:#34D399,stroke-width:2px,color:#FFFFFF
    style OUT fill:#166534,stroke:#4ADE80,stroke-width:2px,color:#FFFFFF
    style SYNC fill:#5B21B6,stroke:#A78BFA,stroke-width:2px,color:#FFFFFF
```

---

## 📊 Interactive Flowcharts

Click any section below to expand the step-by-step flow.

<details>
<summary><strong>1. End-to-End Audio Streaming Pipeline (PC → Phones)</strong></summary>

```mermaid
flowchart LR
    subgraph HUB_PIPE["🖥️ On Your PC"]
        direction TB
        SRC["🎵 Any App Sound<br/>Spotify, Browser, Media"]
        PROD["Real-Time Capture<br/>System Audio Tap"]
        CONS["Adaptive Pacer<br/>Small Sub-MTU Packets"]
        SRC --> PROD --> CONS
    end

    subgraph NODE_PIPE["📱 On Each Phone"]
        direction TB
        NET["Network Listener<br/>Packet Recovery"]
        MGR["Ordered Queue<br/>Future Playback Slots"]
        DAC["🔊 Speaker Output<br/>Phase-Locked Playback"]
        NET --> MGR --> DAC
    end

    HUB_PIPE -- "Direct Wi-Fi / Hotspot<br/>Zero Fragmentation" --> NODE_PIPE

    style HUB_PIPE fill:#F43F5E,fill-opacity:0.12,stroke:#F43F5E,stroke-width:2px
    style NODE_PIPE fill:#14B8A6,fill-opacity:0.12,stroke:#14B8A6,stroke-width:2px

    style SRC fill:#B45309,stroke:#FBBF24,stroke-width:2px,color:#FFFFFF
    style PROD fill:#BE123C,stroke:#FB7185,stroke-width:2px,color:#FFFFFF
    style CONS fill:#C2410C,stroke:#FB923C,stroke-width:2px,color:#FFFFFF
    style NET fill:#4338CA,stroke:#818CF8,stroke-width:2px,color:#FFFFFF
    style MGR fill:#0E7490,stroke:#22D3EE,stroke-width:2px,color:#FFFFFF
    style DAC fill:#047857,stroke:#34D399,stroke-width:2px,color:#FFFFFF
```

</details>

<details>
<summary><strong>2. Automatic Clock Discovery & Drift Lock Sequence</strong></summary>

```mermaid
sequenceDiagram
    participant M as 📱 Phone App
    participant H as 🖥️ PC Hub
    participant UI as 📊 Live Status

    rect rgba(59, 130, 246, 0.12)
        Note over M,UI: Step 1 — Automatic Discovery & Initial Lock (~1 Second)
        M->>H: Multi-Interface LAN / Hotspot Probe
        H->>UI: Show Connected Phone IP
        H-->>M: Direct Replies (Lock Hub Address)
        M->>UI: Best Low-Latency Replies → "LOCKED TO HUB"
    end

    rect rgba(16, 185, 129, 0.12)
        Note over M,UI: Step 2 — Continuous Background Calibration
        loop Every 350 ms While Playing
            M->>H: Sync Ping + Buffer Health Feedback
            H-->>M: Timestamped Reply + Target Buffer
            M->>UI: Weighted Clock Fit → "ACTIVE SYNC"
        end
    end
```

</details>

<details>
<summary><strong>3. PC Capture & Automatic Recovery Loop</strong></summary>

```mermaid
flowchart LR
    subgraph SETUP["🔧 Auto Setup & Recovery"]
        direction TB
        START(["Start Broadcast"])
        OUTER["Attach to Active<br/>Windows Audio Device"]
        WAIT["Brief Pause<br/>Retry Cleanly"]
        START --> OUTER
        OUTER -- "Switching Device" --> WAIT --> OUTER
    end

    subgraph CAPTURE["🎙️ Continuous Stream"]
        direction TB
        INNER["Wait for Next<br/>Audio Frame Batch"]
        PCM["Package Live Audio<br/>with Backup Slices"]
        ZERO["Stream Silence<br/>Keep Clocks Aligned"]
        INNER -- "Sound Active" --> PCM
        INNER -- "Paused / Quiet" --> ZERO
    end

    SETUP -- "Ready" --> CAPTURE
    CAPTURE -- "Headphones Unplugged<br/>Auto Rebind" --> SETUP

    style SETUP fill:#3B82F6,fill-opacity:0.12,stroke:#3B82F6,stroke-width:2px
    style CAPTURE fill:#10B981,fill-opacity:0.12,stroke:#10B981,stroke-width:2px

    style START fill:#1E40AF,stroke:#60A5FA,stroke-width:2px,color:#FFFFFF
    style OUTER fill:#0369A1,stroke:#38BDF8,stroke-width:2px,color:#FFFFFF
    style WAIT fill:#991B1B,stroke:#F87171,stroke-width:2px,color:#FFFFFF
    style INNER fill:#0F766E,stroke:#2DD4BF,stroke-width:2px,color:#FFFFFF
    style PCM fill:#166534,stroke:#4ADE80,stroke-width:2px,color:#FFFFFF
    style ZERO fill:#334155,stroke:#94A3B8,stroke-width:2px,color:#FFFFFF
```

</details>

<details>
<summary><strong>4. Mobile Playback Alignment Decision Tree</strong></summary>

```mermaid
flowchart LR
    subgraph GATE["🔒 Connection Check"]
        direction TB
        WAKE(["Speaker Hardware<br/>Requests Samples"])
        CONN{"Connected<br/>to Hub?"}
        MUTE_A["Stay Quiet<br/>Idle Mode"]
        WAKE --> CONN
        CONN -- "No" --> MUTE_A
    end

    subgraph PLAYBACK["🎚️ Phase-Locked Output"]
        direction TB
        CHK["Compare Audio Timestamp<br/>vs Physical Speaker Clock"]
        DROP["Smooth Fade Out<br/>& Clean Re-Lock"]
        MUTE_B["Fill Short Drop<br/>Preserve Timeline"]
        PLAY["🔊 Resample Smoothly<br/>Sub-Millisecond Lock"]
        CHK -- "Big Jump" --> DROP
        CHK -- "Short Gap" --> MUTE_B
        CHK -- "Aligned" --> PLAY
    end

    GATE -- "Yes · Play Next<br/>Scheduled Chunk" --> PLAYBACK

    style GATE fill:#8B5CF6,fill-opacity:0.12,stroke:#8B5CF6,stroke-width:2px
    style PLAYBACK fill:#F59E0B,fill-opacity:0.12,stroke:#F59E0B,stroke-width:2px

    style WAKE fill:#6B21A8,stroke:#C084FC,stroke-width:2px,color:#FFFFFF
    style CONN fill:#3730A3,stroke:#818CF8,stroke-width:2px,color:#FFFFFF
    style MUTE_A fill:#334155,stroke:#94A3B8,stroke-width:2px,color:#FFFFFF
    style CHK fill:#B45309,stroke:#FBBF24,stroke-width:2px,color:#FFFFFF
    style DROP fill:#BE123C,stroke:#FB7185,stroke-width:2px,color:#FFFFFF
    style MUTE_B fill:#C2410C,stroke:#FB923C,stroke-width:2px,color:#FFFFFF
    style PLAY fill:#059669,stroke:#34D399,stroke-width:2px,color:#FFFFFF
```

</details>

---

## 🔬 Under the Hood

<details>
<summary><strong>⏱️ How Two Devices Agree on the Exact Same Microsecond</strong></summary>

Every sync exchange records four microsecond timestamps — phone send ($t_1$), PC receive ($t_2$), PC send ($t_3$), and phone receive ($t_4$) — to separate network travel time from true clock difference:

$$\text{Round-Trip Delay} = (t_4 - t_1) - (t_3 - t_2)$$

$$\text{Clock Offset} = \frac{(t_2 - t_1) + (t_3 - t_4)}{2}$$

1. **Ignoring Congested Spikes:** Wi-Fi bursts slow down random packets, so the phone rejects inflated round-trip spikes, picks the fastest replies, and weights the cleanest sub-millisecond pings highest.
2. **Matching Crystal Speed:** Because a phone crystal oscillator runs slightly faster or slower than a PC crystal, AudioSync estimates relative clock drift over a sliding ~28-second window once enough span is gathered, centering the calculation on the active window so multi-hour sessions never drift.
3. **Micro-Resampling:** Rather than jumping or skipping audio samples (which creates clicks), the phone nudges its playback speed gently by fractions of a percent — imperceptible to the human ear — to stay locked to the exact speaker output time.

</details>

<details>
<summary><strong>📦 Built for 2.4 GHz Wi-Fi & Mobile Hotspots</strong></summary>

- **Zero Packet Splitting:** Each datagram stays compact (~600–1,050 bytes) so even restrictive mobile hotspots, VPNs, and 2.4 GHz routers never split packets into fragile fragments.
- **Automatic Drop Healing:** Every audio packet quietly carries compressed backups of the preceding audio slice (upgrading automatically to double-backup mode when 3+ devices connect or packet loss appears), healing lost wireless packets before your ears hear a click.
- **Smooth Self-Adjusting Buffer:** Based on live feedback from connected phones, the Hub smoothly glides lookahead headroom between **45 ms** (clean 5 GHz / USB links) and **250 ms** (busy 2.4 GHz hotspots) a few microseconds at a time so audio pitch never warbles.

</details>

<details>
<summary><strong>📱 Universal Android Support & Hardware Delay Compensation</strong></summary>

- **True Speaker Cone Timing:** Different phones have different internal audio chip delays (~12 ms to ~150+ ms). AudioSync measures each device's live hardware pipeline latency during startup, averages out hardware interrupt jitter, and compensates automatically so cheap and flagship phones hit the beat together.
- **Radio & Background Protection:** While connected, the phone app holds a low-latency Wi-Fi wake lock and background CPU wake lock so routers and battery savers do not stall audio packets when the screen turns off.
- **Multi-Network Discovery:** Automatically scans Wi-Fi, mobile hotspot bridges, and USB tethering adapters without needing manual IP configuration.

</details>

---

## 📂 Project Structure

```text
AudioSync/                        # Main workspace
├── audio_hub/                    # Windows Desktop Hub (captures PC audio & hosts clock server)
├── audio_node_mobile/            # Android Mobile App (discovers Hub, syncs clock & plays audio)
├── sync_audio_engine/            # Shared audio framing, packet recovery & synchronization core
├── scripts/                      # Windows setup helper for optional PC speaker mirroring
└── assets/                       # Project branding assets
```

---

## 🚀 Complete Setup Guide

Follow every step below from top to bottom on a **Windows 10/11 PC** and **any Android phone (Android 7.0 or newer)**. Nothing is assumed pre-configured.

### Before You Start: Install These Free Tools on Windows

Install the following prerequisites once and verify each in PowerShell:

1. **Git:** [git-scm.com](https://git-scm.com/)
2. **Visual Studio Build Tools 2022:** Download from [visualstudio.microsoft.com/visual-cpp-build-tools](https://visualstudio.microsoft.com/visual-cpp-build-tools/) and check **"Desktop development with C++"**.
3. **Rust Toolchain:** Install from [rustup.rs](https://rustup.rs/), then verify:
   ```powershell
   rustc --version
   ```
4. **Node.js (v18 or newer):** Install the LTS release from [nodejs.org](https://nodejs.org/), then verify:
   ```powershell
   node -v
   npm -v
   ```
5. **Java JDK 17:** Install Microsoft Build of OpenJDK 17 or Eclipse Temurin 17, then verify:
   ```powershell
   java -version
   ```
6. **Android Studio (only needed for SDK/NDK/ADB):** Install [Android Studio](https://developer.android.com/studio), open **SDK Manager → SDK Tools**, and install:
   - **Android SDK Platform 35** (under *SDK Platforms*)
   - **Android SDK Build-Tools**
   - **Android SDK Platform-Tools** (`adb`)
   - **NDK (Side by side)** — version **`27.0.12077973`** (or any `27.x`)

---

### Step 1 — Clone the Repository & Add Android Targets

Open PowerShell and run:

```powershell
git clone https://github.com/Parth-Chavan-15/AudioSync.git
cd AudioSync

# Add Android CPU targets so the built APK runs on every Android phone & tablet
rustup target add aarch64-linux-android armv7-linux-androideabi i686-linux-android x86_64-linux-android
```

Verify all targets are installed:
```powershell
rustup target list --installed
```

---

### Step 2 — Choose How You Want Your Speakers Setup

> [!IMPORTANT]
> Because mobile speakers buffer a tiny amount ahead (`45–250 ms`) to survive Wi-Fi interference while Windows plays local speakers immediately, pick **one** of these two ways to listen:

#### Option A — Wireless Phone Speakers Only *(Fastest, Zero Extra Software)*
1. Play any music, YouTube, or audio app on your PC.
2. Turn your PC speakers down using their **physical volume knob** (or plug in dummy headphones).
3. **Do NOT click Mute in Windows** — Windows software mute silences desktop audio capture as well.

#### Option B — Synced PC Speakers + Phones Together (`0 ms` Offset) *(Optional, Built-In Helper)*
Want your PC's own speakers to play in perfect time alongside your phones?
1. From the `AudioSync` folder, run our helper script in PowerShell:
   ```powershell
   powershell -ExecutionPolicy Bypass -File .\scripts\setup-pc-speaker-sync.ps1
   ```
2. This downloads the official open-source (MIT-licensed) **Virtual Audio Driver**, extracts it, and opens the Windows **Add Hardware Wizard** automatically. In the wizard:
   - Click **Next** → choose **"Install the hardware that I manually select from a list (Advanced)"** → **Next**
   - Select **"Sound, video and game controllers"** → **Next** → **Have Disk...**
   - Browse to the folder opened by the script, select the `.inf` driver file, and finish installation.
3. Open **Windows Settings → System → Sound** and set the new **Virtual Audio Speaker** as your **Default Output Device**.
4. *(Optional Pro Tip for Gamers)* Leave the Virtual Speaker as Windows Default so music/browsers sync across PC + phones, and open **Windows Settings → System → Sound → Volume mixer** to pin competitive games or voice calls directly to your physical speakers/headset for zero-delay gaming.

When you start broadcasting, AudioSync detects the virtual speaker automatically and plays delayed, perfectly matched audio back through your physical PC speakers at the exact same moment as your phones.

---

### Step 3 — Build & Launch the Windows Hub

#### Quick Run (Development Mode)
```powershell
cd audio_hub
npm install
npm run tauri dev
```

#### Or Build Standalone `audio_hub.exe`
```powershell
cd audio_hub
npm install
npm run tauri build -- --no-bundle
```
Your standalone app is created at `target\release\audio_hub.exe` inside the repository root.

1. Make sure audio is playing (or ready to play) on your PC.
2. Click **`START AUDIO BROADCAST`**. Status turns green: **`Broadcast Engine Initialized and Verified.`**.

> [!WARNING]
> **Check Windows Firewall (Most Common First-Time Issue):**
> - Put your PC and phone(s) on the **same Wi-Fi or Mobile Hotspot**.
> - When Windows Defender Firewall pops up, check **BOTH Private networks AND Public networks** (Windows marks Mobile Hotspots as **Public** networks by default!).
> - If you already dismissed the prompt, open **Windows Defender Firewall → Allow an app through firewall** and enable both **Private** and **Public** boxes for `audio_hub` (or allow inbound UDP ports `8080` and `8081`).

---

### Step 4 — Build & Install the Android App on Your Phone(s)

1. On your Android phone, open **Settings → About phone**, tap **Build number** 7 times to enable **Developer options**, then turn on **USB debugging** and plug your phone into your PC via USB (tap **Always allow** on the phone prompt).
   - *No USB cable?* After Step 4 creates the `.apk` file once, you can copy that `.apk` file to any Android phone over Bluetooth/Drive/USB and tap to install directly.
2. In PowerShell (adjust your NDK version number if different from `27.0.12077973`):

```powershell
$env:ANDROID_HOME = "$env:LOCALAPPDATA\Android\Sdk"
$env:NDK_HOME = "$env:ANDROID_HOME\ndk\27.0.12077973"
$env:PATH = "$env:ANDROID_HOME\platform-tools;$env:PATH"

cd audio_node_mobile
npm install

# Builds a universal APK supporting every Android phone & tablet
npm run tauri android build -- --apk --debug

# Install onto the plugged-in phone and launch it
adb install -r "src-tauri\gen\android\app\build\outputs\apk\universal\debug\app-universal-debug.apk"
adb shell am start -n com.parth.audionode/.MainActivity
```

3. Tap **`CONNECT & SYNC`** on each phone.
4. Wait ~1 second for **`ACTIVE SYNC`** (and let music play ~25–30 seconds so long-window clock drift locks in completely). Your phone IP appears as **`● SYNCED`** on the Windows Hub.

---

## 🛠️ Troubleshooting

| What You See | Why It Happens & How to Fix It |
| :--- | :--- |
| **"Hub not found on Wi-Fi / Hotspot"** | Windows Firewall blocked incoming pings on **Public** (Hotspot) or **Private** network, or router **AP/Client Isolation** is enabled (common on campus/office Wi-Fi — test on a home router or phone hotspot instead). |
| **Connected & Synced, but no audio plays** | Windows volume is muted (`0%`) instead of lowered physically on PC speakers, or an unused output device is active in Windows Sound settings. |
| **PC speakers play slightly ahead of phones** | You are running in Phones-Only mode while PC speakers are turned up. Turn PC speaker knob down, or complete **Step 2 → Option B** to sync PC speakers too. |
| **Occasional pop or crackle on 2.4 GHz** | Keep playing for ~10–15 seconds — AudioSync automatically expands its smoothing buffer and activates extra packet backups without needing any restart. |
| **Phone cannot build (`NDK not found`)** | Check the exact folder name inside `%LOCALAPPDATA%\Android\Sdk\ndk\` and update `$env:NDK_HOME` to match it. |

<details>
<summary><strong>🧪 Optional: Test Without a Phone or Windows Audio</strong></summary>

To test clock sync and packet playback locally on one PC (runs a synthetic 440 Hz metronome test broadcaster and receiver):

```powershell
# Terminal 1 (from AudioSync root)
cargo run --package sync_audio_engine --bin server

# Terminal 2 (from AudioSync root)
cargo run --package sync_audio_engine --bin client
```

</details>

---

## 🛠️ Tech Stack

| Layer | Windows Hub | Android Node |
| :--- | :--- | :--- |
| **User Interface** | React · TypeScript · Vite | React · TypeScript · Vite |
| **Desktop / Mobile Shell** | Tauri 2 (Windows) | Tauri 2 (Android) |
| **Audio Engine** | Windows Native Audio Capture & Playback | Low-Latency Native Android Audio |
| **Transport & Timing** | Shared Rust Engine (Adaptive UDP + Clock Calibration) | Shared Rust Engine (Packet Recovery + Adaptive Resampling) |

---

<div align="center">
<sub>Built with 🦀 Rust · Tauri 2 · React · Native Low-Latency Audio</sub>
</div>
