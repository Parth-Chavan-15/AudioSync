<div align="center">

<h1><img src="./assets/audiosync-logo.svg" width="46" height="46" align="absmiddle" alt="AudioSync Brand Mark" />&nbsp; AudioSync</h1>

<p><strong>Turn your Windows PC and any number of Android phones into one perfectly synchronized wireless speaker system.</strong><br/>
Stream live desktop audio over Wi-Fi, mobile hotspots, or USB tethering with zero cables, zero manual tuning, and zero Bluetooth lag.</p>

[![Download Latest Release](https://img.shields.io/badge/Download-Latest%20Release-16A34A?style=for-the-badge&logo=github&logoColor=white&labelColor=0F172A)](https://github.com/Parth-Chavan-15/AudioSync/releases/latest)
![Windows](https://img.shields.io/badge/Windows-10%20%2F%2011-4338CA?style=for-the-badge&logo=windows&logoColor=white&labelColor=0F172A)
![Android](https://img.shields.io/badge/Android-7.0%2B%20Universal-059669?style=for-the-badge&logo=android&logoColor=white&labelColor=0F172A)
![Rust](https://img.shields.io/badge/Rust-Engine-C2410C?style=for-the-badge&logo=rust&logoColor=white&labelColor=0F172A)
![Tauri](https://img.shields.io/badge/Tauri-2-0284C7?style=for-the-badge&logo=tauri&logoColor=white&labelColor=0F172A)

[Overview](#-overview) · [Why AudioSync](#-why-audiosync) · [Architecture](#-architecture) · [How It Works](#-interactive-flowcharts) · [The Math](#-under-the-hood) · [Quick Setup](#-quick-setup) · [Security](#-security--verification) · [Troubleshooting](#-troubleshooting)

</div>

---

## ✨ Overview

**AudioSync** turns any Windows PC into a wireless broadcast hub that captures whatever is playing on your computer — Spotify, YouTube, movies, or games — and streams it in tight phase lock to **1, 2, 5, or as many Android phones and tablets as you want** on your local network.

Unlike ordinary wireless speakers or Bluetooth, phones do not simply play audio the instant packets arrive. Each connected phone continuously calibrates its hardware clock against the PC, measures its own speaker pipeline latency, and micro-adjusts playback speed automatically in real time — so **every device stays locked together like one multi-room speaker array**.

---

## ⚡ Why AudioSync

| Unique Capability | What It Does for You |
| :--- | :--- |
| **Unlimited Multi-Phone Array (`1 → Many`)** | Connect a single phone at your desk or link a whole room of Android phones and tablets at the same time — no artificial device caps. |
| **Live System-Wide Capture (Not Just Files)** | Streams *anything* playing on Windows — Spotify, YouTube, Netflix, VLC, browsers, or games — with zero file transfers or special media servers. |
| **Zero Controls, Zero Manual Tuning** | Click one button on Windows and one button on your phones. Discovery, buffer headroom, packet redundancy, and hardware drift calibration run automatically. |
| **True Speaker-Cone Alignment** | Measures each phone's real audio chip delay (~12 ms to 150+ ms) and matches crystal clock speed over a rolling window so budget phones and flagships hit the beat together. |
| **Survives 2.4 GHz Wi-Fi & Phone Hotspots** | Keeps packets compact to prevent Wi-Fi fragmentation and embeds lightweight backup audio inside every packet (automatically doubling backups when wireless loss appears or 3+ phones join). |
| **Wi-Fi, Hotspot & USB Tethering Discovery** | Finds your PC automatically across home routers, PC or phone Mobile Hotspots, and USB tethering — no IP entry needed — while locking Android Wi-Fi radios in low-latency mode even with the screen off. |
| **Optional `0 ms` PC Speaker Lockstep + Per-App Game Routing** | Want your PC's own speakers to play in perfect time alongside your phones? Pair AudioSync with free Microsoft WHQL-signed **VB-Audio Virtual Cable** (works safely on Windows 10 & 11 with Secure Boot enabled) so AudioSync holds your desktop speakers to match your phones at `0 ms` offset — while Windows Volume Mixer lets gamers keep live games and voice chat instant on a wired headset. |
| **Self-Healing Capture** | Bridges silent gaps without drifting and reattaches automatically if you plug in headphones or switch Windows audio outputs mid-playback. |

---

## 🧩 Architecture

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

## 🚀 Quick Setup *(2 Minutes, No Coding Tools Needed)*

> [!TIP]
> Works with **1, 2, 5, or 15+ Android phones & tablets simultaneously** (`Android 7.0+`) over home Wi-Fi, Mobile Hotspot, or USB Tethering.

### 1. Download & Run on Windows PC (`Windows 10 / 11`)

1. Open **[GitHub Releases](https://github.com/Parth-Chavan-15/AudioSync/releases/latest)** and download either:
   - **`AudioSync-Hub-Windows-Setup.exe`** *(standard Windows installer)*, or
   - **`AudioSync-Hub-Windows-Portable.exe`** *(single portable `.exe` — no install required)*.
2. **If Microsoft Edge warns *"isn't commonly downloaded" / `Publisher: Unknown`:**
   - Because AudioSync is free, unsigned open-source software, Edge & SmartScreen warn on brand-new releases.
   - In Edge Downloads, hover over the file → click **`...`** *(More actions)* → **`Keep`** → click **`Show more`** → **`Keep anyway`** *(or verify its hash in [Security](#-security--verification) below)*.
   - When opening the file, if **"Windows protected your PC"** appears, click **`More info`** → **`Run anyway`**.
3. Play any audio on your PC (Spotify, YouTube, browser, etc.), open AudioSync Hub, and click **`START AUDIO BROADCAST`**.
4. When **Windows Defender Firewall** prompts on first run, tick **BOTH `Private` AND `Public` networks** *(Windows labels Mobile Hotspots as **Public** networks!)*.

---

### 2. Install & Connect on Your Android Phone(s)

1. On **each phone or tablet** you want to use as a speaker, open **[GitHub Releases](https://github.com/Parth-Chavan-15/AudioSync/releases/latest)** in Chrome and download **`AudioSync-Android-Universal.apk`**.
   - Tap the downloaded `.apk` → tap **Settings → Allow from this source** if prompted → **Install**.
2. Connect your PC and **all phones** to the **same Wi-Fi or Mobile Hotspot** *(avoid college/office Wi-Fi with AP/Client Isolation)*.
3. Open **Audio Node** on each phone and tap **`CONNECT & SYNC`**.
4. Wait ~1 second for **`ACTIVE SYNC`** *(and let audio play ~25–30 seconds for full crystal clock calibration)*. Every connected phone appears live as **`● SYNCED`** inside the Windows Hub.

---

### 3. Pick How You Want to Hear Your Speakers

#### Why Is There a Tiny `45–250 ms` Gap Between Unbuffered PC Speakers and Phones?
- **Wired vs. Wireless Physics:** Standard PC speakers play sound immediately over wire, while Wi-Fi/hotspots deliver packets in uneven bursts.
- **Why AudioSync Buffers Slightly Ahead:** Rather than playing packets unevenly and causing clicks or echo between phones, AudioSync schedules each audio chunk **`45–250 ms` in the future** so every phone waits for the exact same microsecond together.
- **Pick One Mode:** Because unbuffered PC speakers play slightly early compared to that `45–250 ms` wireless cushion, choose **Option A** *(phones only)* or **Option B** *(PC speakers + phones locked together at `0 ms`)*.

#### Option A — Wireless Multi-Phone Speakers Only *(Fastest, Zero Extra Drivers)*
1. Listen solely through your synchronized phones/tablets.
2. Turn your physical PC speakers down with their **hardware volume knob** *(or plug in dummy headphones — never click Mute in Windows, because Windows mute silences capture too)*.

#### Option B — Synced PC Speakers + All Phones Together (`0 ms` Offset) *(Optional, Secure-Boot Safe)*
Want your PC's own speakers to play on the exact same beat alongside every phone? Route Windows apps into a silent Microsoft-signed virtual speaker first so AudioSync captures it **and** delays playback to your real PC speakers by the exact same `45–250 ms` cushion:

1. Download **`VBCABLE_Driver_Pack46.zip`** directly from **[vb-audio.com/Cable](https://vb-audio.com/Cable/)** *(free Microsoft WHQL-signed donationware — works cleanly with Windows 10 & 11 Secure Boot enabled)*.
2. Extract the zip → right-click **`VBCABLE_Setup_x64.exe` → Run as administrator** → click **Install Driver** → **reboot your PC once**.
3. Open **Windows Settings → System → Sound → Output** and choose **`CABLE Input (VB-Audio Virtual Cable)`** *(or run `powershell -ExecutionPolicy Bypass -File .\scripts\setup-pc-speaker-sync.ps1` to verify)*.
4. Click **`START AUDIO BROADCAST`** in AudioSync Hub — it detects **`CABLE Input`** automatically and plays phase-locked audio through both your PC speakers and every connected phone together.
   - **Pro Tip for Gamers (`Windows Volume Mixer`):** Leave **`CABLE Input`** as default so Chrome/Spotify fill the room across PC + phones, then open **Windows Settings → System → Sound → Volume mixer** and route competitive games or Discord straight to your wired headset with `0 ms` lag.

---

## 🛠️ Build from Source (For Developers)

<details>
<summary><strong>Click to expand developer setup, toolchain prerequisites & source build commands</strong></summary>

### Project Structure

```text
AudioSync/                  # Main workspace
├── .github/workflows/      # Automated Windows & Universal Android Release CI
├── audio_hub/              # Windows Desktop Hub (captures PC audio & hosts clock server)
├── audio_node_mobile/      # Android Mobile App (discovers Hub, syncs clock & plays audio)
├── sync_audio_engine/      # Shared audio framing, packet recovery & synchronization core
├── scripts/                # One-command dev bootstrap & PC speaker setup helper
└── assets/                 # Project branding assets
```

### Prerequisites (Windows)

1. **Git** ([git-scm.com](https://git-scm.com/))
2. **Visual Studio Build Tools 2022** with **"Desktop development with C++"**
3. **Rust Toolchain** ([rustup.rs](https://rustup.rs/))
4. **Node.js LTS (v18+)** ([nodejs.org](https://nodejs.org/))
5. **Java JDK 17** (Microsoft Build of OpenJDK 17 or Eclipse Temurin 17 — required only for building the Android APK)
6. **Android Studio SDK 35, Build-Tools & NDK `27.x`** *(only needed when compiling the Android APK locally)*

### One-Command Environment Setup

Clone the repository and run our bootstrap script to install all 4 Rust Android targets and frontend dependencies automatically:

```powershell
git clone https://github.com/Parth-Chavan-15/AudioSync.git
cd AudioSync

powershell -ExecutionPolicy Bypass -File .\scripts\bootstrap-dev.ps1
```

### Build & Test Commands

```powershell
# Run shared engine & workspace tests
cargo test --workspace

# Run Windows Hub in dev mode
cd audio_hub
npm run tauri dev

# Build standalone Windows Hub (.exe & installer)
npm run tauri build -- --bundles nsis

# Build Universal 4-ABI Android Release APK (from AudioSync root)
$env:ANDROID_HOME = "$env:LOCALAPPDATA\Android\Sdk"
$env:NDK_HOME = "$env:ANDROID_HOME\ndk\27.0.12077973"
cd audio_node_mobile
npm run tauri android build -- --apk
```

The universal release APK is written to `audio_node_mobile/src-tauri/gen/android/app/build/outputs/apk/universal/release/`.

<details>
<summary><strong>Optional: 1-PC Loopback Metronome Test (No Phone Needed)</strong></summary>

To verify clock calibration and packet recovery locally on a single PC with a synthetic 440 Hz metronome stream:

```powershell
# Terminal 1 (from AudioSync root)
cargo run --package sync_audio_engine --bin server

# Terminal 2 (from AudioSync root)
cargo run --package sync_audio_engine --bin client
```

</details>

</details>

---

## 🔐 Security & Verification

- **Open Source & Clean CI Releases:** All AudioSync source code lives transparently in this repository, and official release binaries (`AudioSync-Hub-Windows-Setup.exe`, `AudioSync-Hub-Windows-Portable.exe`, and `AudioSync-Android-Universal.apk`) are compiled directly from public source on GitHub-hosted runners alongside a `SHA256SUMS.txt` manifest.
- **No Disabled Windows Security Required:** Windows 11 with Secure Boot blocks community/open-source kernel audio `.sys` drivers unless Test-Signing mode is turned on. AudioSync never asks you to enable `testsigning` or disable Secure Boot — optional PC-speaker mirroring uses official Microsoft WHQL-signed **VB-Audio Virtual Cable** directly from the author.
- **Verify Downloads Locally:** Compare any downloaded release asset against `SHA256SUMS.txt`:
  ```powershell
  Get-FileHash .\AudioSync-Hub-Windows-Setup.exe -Algorithm SHA256
  ```
- **Why Edge / SmartScreen (`Publisher: Unknown`) Prompts Appear:** New GitHub-hosted open-source executables do not include commercial paid EV/Trusted Signing certificates or built-up Microsoft download reputation yet, so Edge warns *"isn't commonly downloaded"* and SmartScreen shows `Publisher: Unknown`. You can click **`...` → `Keep` → `Show more` → `Keep anyway`** in Edge (`More info` → `Run anyway` in Windows), check the SHA-256 above against `SHA256SUMS.txt`, or audit `.github/workflows/release.yml` directly. *(For maintainers wanting zero warnings, sign release artifacts using **Microsoft Azure Trusted Signing** or open-source **SignPath.io** in CI.)*

---

## 🔧 Troubleshooting

| What You See | Why It Happens & How to Fix It |
| :--- | :--- |
| **"Hub not found on Wi-Fi / Hotspot"** | Windows Firewall blocked incoming pings on **Public** *(Mobile Hotspot)* or **Private** network, or router **AP/Client Isolation** is enabled (common on campus/office Wi-Fi — test on a home router or phone hotspot instead). |
| **Connected & Synced, but no audio plays** | Windows volume is muted (`0%`) instead of lowered physically on PC speakers, or an unused output device is set as default in Windows Sound settings. |
| **PC speakers play slightly ahead of phones** | You are running in Multi-Phone Wireless mode while PC speakers are turned up. Turn the PC speaker hardware knob down, or complete **Step 3 → Option B** to lock PC speakers to your phones at `0 ms`. |
| **Occasional pop or crackle on 2.4 GHz** | Keep playing for ~10–15 seconds — AudioSync automatically expands its smoothing buffer and activates extra packet backups without needing any restart. |
| **One phone drops audio when screen locks** | Open Android **Settings → Apps → Audio Node → Battery** and select **Unrestricted** if your phone brand aggressively sleeps background apps despite active wake locks. |

---

## 📦 Tech Stack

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
