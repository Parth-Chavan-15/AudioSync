<div align="center">

<h1><img src="./assets/audiosync-logo.svg" width="46" height="46" align="absmiddle" alt="AudioSync Brand Mark" />&nbsp; AudioSync</h1>

<p><strong>Turn your Windows PC and any number of Android phones into one synchronized wireless speaker system.</strong><br/>
Stream live desktop audio over home Wi-Fi, a Mobile Hotspot, or USB tethering with no cables, no manual tuning, and no Bluetooth lag.</p>

[![Download Latest Release](https://img.shields.io/badge/Download-Latest%20Release-16A34A?style=for-the-badge&logo=github&logoColor=white&labelColor=0F172A)](https://github.com/Parth-Chavan-15/AudioSync/releases/latest)
![Windows](https://img.shields.io/badge/Windows-10%20%7C%2011-4338CA?style=for-the-badge&logo=windows&logoColor=white&labelColor=0F172A)
![Android](https://img.shields.io/badge/Android-7.0%2B%20Universal-059669?style=for-the-badge&logo=android&logoColor=white&labelColor=0F172A)
![Rust](https://img.shields.io/badge/Rust-Engine-C2410C?style=for-the-badge&logo=rust&logoColor=white&labelColor=0F172A)
![Tauri](https://img.shields.io/badge/Tauri-2-0284C7?style=for-the-badge&logo=tauri&logoColor=white&labelColor=0F172A)

[Overview](#-overview) · [Why AudioSync](#-why-audiosync) · [Architecture](#-architecture) · [How It Works](#-interactive-flowcharts) · [The Math](#-under-the-hood) · [Quick Setup](#-quick-setup) · [Security](#-security--verification) · [Troubleshooting](#-troubleshooting)

</div>

---

## ✨ Overview

**AudioSync** turns a Windows PC into a wireless audio hub that captures whatever is playing on your computer — Spotify, YouTube, movies, or games — and streams it in tight phase lock to **1, 2, 5, or 15+ Android phones or tablets at the same time**.

Unlike ordinary wireless speakers or Bluetooth, connected phones do not blindly play audio packets the moment they arrive. Instead, each device continuously synchronizes its clock against the PC, measures its own speaker hardware delay, and micro-adjusts playback speed automatically in real time — so **every device stays locked on the exact same beat**.

---

## ⚡ Why AudioSync

| Unique Capability | What It Means for You |
| :--- | :--- |
| **Unlimited Multi-Device Array (`1 → Many`)** | Connect a single phone at your desk, or link an entire room of Android phones and tablets at the same time with no device limits. |
| **Live System-Wide Capture (No File Copying)** | Streams *anything* playing on Windows — Spotify, YouTube, Netflix, VLC, browsers, or games — without transferring files or running a media server. |
| **Zero Sliders, Zero Manual Tuning** | Click one button on Windows and one button on each phone. Device discovery, buffer sizing, packet recovery, and clock calibration all run automatically. |
| **True Speaker-Cone Alignment** | Measures each phone's real audio chip delay (~12 ms to 150+ ms) and tracks crystal clock drift over a rolling window so budget phones and flagships hit every beat together. |
| **Built for 2.4 GHz Wi-Fi & Mobile Hotspots** | Keeps every network packet compact to prevent fragmentation, and embeds backup audio slices (scaling up automatically to double backups when 3+ devices join or wireless drops occur). |
| **Automatic Multi-Network Discovery** | Finds your PC automatically over home Wi-Fi, a PC or phone Mobile Hotspot, or USB tethering — no IP entry required — while keeping Android Wi-Fi radios and media playback active even if the screen dims. |
| **Optional `0 ms` PC Speaker Lockstep + Game Routing** | Want your PC speakers to play alongside your phones? Pair AudioSync with free Microsoft-signed **VB-Audio Virtual Cable** (supported safely on Windows 10 and Windows 11 with Secure Boot enabled) so PC speakers and phones play together, while letting gamers route live games or voice chat straight to a wired headset via Windows Volume Mixer. |
| **Self-Healing Playback & Capture** | Bridges silent pauses without drifting, auto-recovers if Android interrupts audio playback, and reattaches seamlessly if you plug in headphones or switch Windows audio outputs mid-song. |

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

- **Zero Packet Splitting:** Every packet stays compact (under 1,280 bytes, automatically scaling chunk size when 2, 3, or 8+ devices connect) so restrictive mobile hotspots, VPNs, and 2.4 GHz routers never fragment frames.
- **Automatic Drop Healing:** Every audio packet quietly carries compressed backups of preceding audio slices (upgrading automatically to double-backup mode when 3+ devices connect or packet loss appears), healing lost wireless packets before your ears hear a click.
- **Smooth Self-Adjusting Buffer:** Based on live feedback from connected phones, the Hub smoothly glides lookahead headroom between **45 ms** (for clean 5 GHz Wi-Fi or USB links) and **250 ms** (for busy 2.4 GHz hotspots) a few microseconds at a time so pitch never warbles.

</details>

<details>
<summary><strong>📱 Universal Android Support & Hardware Delay Compensation</strong></summary>

- **True Speaker Cone Timing:** Different phones have different internal audio chip delays (~12 ms to 150+ ms). AudioSync measures each phone's live hardware latency at startup, smooths out interrupt jitter, and compensates automatically so budget phones and flagships play in tight sync.
- **Foreground Service & Radio Protection:** While connected, each phone runs a dedicated media playback service alongside a low-latency Wi-Fi lock, a multicast lock, and a CPU wake lock so routers and battery savers do not stall audio packets when the screen turns off — and restarts audio output automatically if Android interrupts playback.
- **Multi-Network Discovery:** Automatically scans Wi-Fi, Mobile Hotspot bridges, and USB tethering adapters without requiring manual IP addresses.

</details>

---

## 🚀 Quick Setup

> [!TIP]
> **Ready in 2 minutes with no coding tools.** Download the Windows app and the Android APK, join the same network, and press play. Supports **1, 2, 5, or 15+ Android phones and tablets at the same time** (Android 7.0 or newer).

| What You Need | Where It Runs | Download |
| :--- | :--- | :--- |
| **AudioSync Hub** | Your Windows 10 or Windows 11 PC | `AudioSync-Hub-Windows-Setup.exe` *(installer)* **or** `AudioSync-Hub-Windows-Portable.exe` *(no install)* from **[Releases](https://github.com/Parth-Chavan-15/AudioSync/releases/latest)** |
| **AudioSync Node** | Every Android phone or tablet you want as a speaker | `AudioSync-Android-arm64-v8a.apk` *(recommended slim 64-bit APK)* **or** `AudioSync-Android-Universal.apk` *(works on every Android CPU)* from **[Releases](https://github.com/Parth-Chavan-15/AudioSync/releases/latest)** |

---

### Step 1 — Set Up the Windows PC Hub

1. Open **[AudioSync Releases](https://github.com/Parth-Chavan-15/AudioSync/releases/latest)** on your Windows PC and download **either** `AudioSync-Hub-Windows-Setup.exe` *(installs to Start Menu)* **or** `AudioSync-Hub-Windows-Portable.exe` *(single portable file)*.
2. **Bypass the unsigned open-source browser warning (first download only):**
   - If Microsoft Edge says *"isn't commonly downloaded"*: hover over the download → click **`...`** *(More actions)* → **`Keep`** → **`Show more`** → **`Keep anyway`**.
   - When opening the file, if Windows SmartScreen says **"Windows protected your PC"**: click **`More info`** → **`Run anyway`**.
   *(Want to double-check the download first? See [Security & Verification](#-security--verification) below.)*
3. Play any audio on your PC (Spotify, YouTube, VLC, or a browser tab).
4. Open **AudioSync Hub** (`Broadcast (Hub)` mode), and click **`Start Audio Broadcast`**. Wait for the status **`Broadcast Engine Initialized and Verified.`**.
   - *(Tip: On `protocol-v2`, **AudioSync Hub** also includes a **`Receive (Node)`** tab so any Windows PC can act as a synchronized speaker receiving from another PC or an Android phone, plus a **Global Sync Trim** slider (`-50..+50 ms`) in Hub mode.)*
5. **Allow Windows Defender Firewall when prompted:** check **BOTH `Private` AND `Public` networks**, then click **Allow**.
   - *(Why both? Windows labels Mobile Hotspots as **Public** networks by default. If you already closed the popup, open **Windows Defender Firewall → Allow an app through firewall**, find AudioSync Hub, and enable both `Private` and `Public`, or allow inbound UDP ports `8080` and `8081`.)*

---

### Step 2 — Install & Connect Your Android Phones

1. Connect your Windows PC and **all Android phones or tablets** to the **same network** — home Wi-Fi, a PC or phone Mobile Hotspot, **or** USB tethering.
   - *(Tip: Avoid university or office Wi-Fi networks with Access Point / Client Isolation, which blocks devices on the same Wi-Fi from talking to each other.)*
2. On **each phone or tablet**, open **[AudioSync Releases](https://github.com/Parth-Chavan-15/AudioSync/releases/latest)** in Chrome and download **`AudioSync-Android-arm64-v8a.apk`** *(recommended slim build for modern 64-bit phones)* or **`AudioSync-Android-Universal.apk`** *(universal fallback)*.
   - Open the downloaded `.apk` → if Android asks permission to install unknown apps, tap **Settings → Allow from this source** → tap **Install**.
3. Open **AudioSync Node** (`audio_node_mobile`) on each phone and tap **`CONNECT & SYNC`**.
4. Within ~1 second the status switches to **`ACTIVE SYNC`**, and each phone's IP address appears as **`SYNCED`** inside your Windows Hub. Let audio play for ~25–30 seconds so long-window crystal drift locks in completely.

---

### Step 3 — Choose How You Want to Hear Your Speakers

> [!IMPORTANT]
> **Why is there a small `45–250 ms` gap between unbuffered PC speakers and wireless phones?**
> Wired PC speakers play audio the instant Windows outputs it, whereas Wi-Fi and hotspots deliver packets in uneven bursts. To prevent pops and keep every phone locked together, AudioSync schedules playback **`45–250 ms` ahead** *(automatically adapting to network quality)* so all phones wait for the exact same millisecond. Because standard PC speakers play immediately while phones wait inside that safety cushion, choose **either Option A or Option B** below so you do not hear an echo.

#### Option A — Wireless Phones Only *(Easiest, No Extra Software)*
1. Listen solely through your synchronized Android phones or tablets.
2. Turn your PC speakers down using their **physical volume knob** (or plug in an unused pair of headphones).
3. **Do NOT click Mute in Windows** — Windows software mute silences desktop audio capture too, which makes connected phones silent.

#### Option B — Synced PC Speakers + All Phones Together (`0 ms` Offset) *(Optional, Secure-Boot Safe)*
Want your PC's own speakers to play on the exact same beat alongside every phone? Route Windows apps into a silent Microsoft-signed virtual speaker first so AudioSync captures your audio **and** intentionally delays playback to your physical PC speakers by that exact same `45–250 ms` cushion:

1. Download **`VBCABLE_Driver_Pack46.zip`** directly from **[vb-audio.com/Cable](https://vb-audio.com/Cable/)** *(free donationware signed by Microsoft Windows Hardware Compatibility Publisher — works safely on both Windows 10 and Windows 11 with Secure Boot enabled)*.
2. Extract the zip file → right-click **`VBCABLE_Setup_x64.exe` → Run as administrator** → click **Install Driver** → **reboot your PC once**.
3. Open **Windows Settings → System → Sound → Output**, and choose **`CABLE Input (VB-Audio Virtual Cable)`** as your default output device *(do not mute Windows volume)*.
4. In AudioSync Hub, click **`START AUDIO BROADCAST`** *(restart broadcast if it was already running)*. AudioSync detects **`CABLE Input`** automatically and plays phase-locked audio out of both your physical PC speakers and every connected Android phone together.
   - **Pro Tip for Gamers & Voice Calls:** Leave **`CABLE Input`** as your default output so Spotify, YouTube, and browsers fill the room across PC speakers and phones. Then open **Windows Settings → System → Sound → Volume mixer** and route competitive games and voice apps (such as Discord) straight to your wired headset for `0 ms` instant sound.

---

### 🔁 Bidirectional Mode: Phone-as-Hub & PC-as-Node *(Protocol v2)*

On the **`protocol-v2`** branch, AudioSync supports full two-way wireless audio between Android phones and Windows PCs:

- **Phone → Phones / Windows PCs (`Share Audio (Hub)`):**
  1. Open **AudioSync Node** on your source Android phone and switch to the **`Share Audio (Hub)`** tab.
  2. Enter an optional **Hub Display Name** and choose **`Internal Audio`** *(Android 10+ media capture via `MediaProjection`)* or **`Microphone`** *(Android 7.0+, works with any app)*.
  3. Tap **`START SHARE AUDIO`** and approve the Android capture prompt. Other Android phones (`Listen (Node)`) and Windows PCs (`Receive (Node)`) can then lock onto your phone and adjust fine alignment via **Global Sync Trim (`-50..+50 ms`)**.
  4. *(Note: Apps that mark playback as DRM/capture-restricted — such as Spotify or Netflix — output silence under Android's `AudioPlaybackCapture`; AudioSync detects this after 3 seconds and shows a **`DRM / App Capture Block Detected`** banner suggesting an allowed player or **`Microphone`** mode.)*
- **Windows PC as a Synchronized Speaker (`Receive (Node)`):**
  - Switch **AudioSync Hub** to **`Receive (Node)`**, click **`Scan Hubs`** to pick a specific Hub (or leave Auto-Select), and connect using native Windows WASAPI low-latency playback.
- **Multi-Hub Picker (`Available Hubs`):**
  - When multiple PC or phone Hubs are active on the same LAN/Hotspot, tap **`Scan LAN`** in **`Listen (Node)`** to pick a specific Hub by name, role, and client count — or keep **`Auto-Select Nearest Hub`**.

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
├── sync_audio_engine/      # Shared audio framing, recovery, sync core & stress tests
├── scripts/                # Developer environment bootstrap & PC speaker setup helper
└── assets/                 # Brand logo assets
```

### Prerequisites (Windows)

1. **Git** ([git-scm.com](https://git-scm.com/))
2. **Visual Studio Build Tools 2022** with **"Desktop development with C++"**
3. **Rust Toolchain** ([rustup.rs](https://rustup.rs/))
4. **Node.js LTS (v18 or newer)** ([nodejs.org](https://nodejs.org/))
5. **Java JDK 17** (Microsoft Build of OpenJDK 17 or Eclipse Temurin 17 — needed only to compile the Android APK)
6. **Android Studio** with **Android SDK Platform 35**, **Build-Tools**, and **NDK `27.x`** *(needed only to compile the Android APK locally)*

### One-Command Environment Setup

```powershell
git clone https://github.com/Parth-Chavan-15/AudioSync.git
cd AudioSync

powershell -ExecutionPolicy Bypass -File .\scripts\bootstrap-dev.ps1
```

### Build & Test Commands

Run from the `AudioSync` repository root unless noted:

```powershell
# 1. Run shared engine, Hub, Node & 16-device UDP stress tests
cargo test --workspace
cargo test -p sync_audio_engine --features harness

# 2. Run Windows Hub in dev mode, or build standalone audio_hub.exe
cd audio_hub
npm run tauri dev
# Or build release installer & standalone exe:
npm run tauri build -- --bundles nsis
cd ..

# 3. Build Split (arm64-v8a / armeabi-v7a) & Universal Android Release APKs
$env:ANDROID_HOME = "$env:LOCALAPPDATA\Android\Sdk"
$env:NDK_HOME = "$env:ANDROID_HOME\ndk\27.0.12077973"
cd audio_node_mobile
npm run tauri android build -- --apk
cd ..
```

The generated split and universal APKs are written under `audio_node_mobile/src-tauri/gen/android/app/build/outputs/apk/`.

<details>
<summary><strong>Optional: 1-PC Loopback Metronome Test (No Phone Needed)</strong></summary>

Verify clock calibration and packet recovery locally on a single PC using a synthetic 440 Hz metronome stream:

```powershell
# Terminal 1 (from AudioSync root)
cargo run --package sync_audio_engine --features harness --bin server

# Terminal 2 (from AudioSync root)
cargo run --package sync_audio_engine --features harness --bin client
```

</details>

</details>

---

## 🔐 Security & Verification

- **Open Source & Reproducible CI Releases:** Every line of AudioSync is open source in this repository, and official release downloads (`AudioSync-Hub-Windows-Setup.exe`, `AudioSync-Hub-Windows-Portable.exe`, `AudioSync-Android-arm64-v8a.apk`, and `AudioSync-Android-Universal.apk`) are built cleanly from public source by GitHub Actions alongside a `SHA256SUMS.txt` checksum manifest.
- **No Disabled Windows Security Required:** AudioSync never asks you to disable Secure Boot or enable Test-Signing mode. Optional PC-speaker lockstep uses official Microsoft WHQL-signed **VB-Audio Virtual Cable** downloaded directly from the author.
- **Verify Downloaded Files Locally:** Compare any release download against `SHA256SUMS.txt`:
  ```powershell
  Get-FileHash .\AudioSync-Hub-Windows-Setup.exe -Algorithm SHA256
  ```
- **Why Edge and SmartScreen Warn (`Publisher: Unknown`):** New community open-source Windows executables do not carry commercial paid EV/Trusted Signing certificates or built-up Microsoft download reputation yet, so Edge warns *"isn't commonly downloaded"* and SmartScreen displays `Publisher: Unknown`. You can keep the file safely in Edge (**`...` → `Keep` → `Show more` → `Keep anyway`**) and Windows (**`More info` → `Run anyway`**), verify its hash against `SHA256SUMS.txt`, or build directly from source.

---

## 🔧 Troubleshooting

| What You See | Why It Happens & How to Fix It |
| :--- | :--- |
| **"Hub not found on Wi-Fi / Hotspot"** | Windows Firewall blocked incoming pings on a **Public** (Mobile Hotspot) or **Private** network, or your router enables **AP / Client Isolation** (common on campus or office Wi-Fi — test on a home router or phone hotspot instead). |
| **Connected & Synced, but no audio plays** | Windows volume is muted (`0%`) instead of lowered physically on PC speakers, or an unused output device is set as default in Windows Sound settings. |
| **PC speakers play slightly ahead of phones** | You are running in Wireless-Only mode while PC speakers are turned up. Turn your PC speaker knob down, or complete **Step 3 → Option B** to sync PC speakers at `0 ms`. |
| **Occasional pop or crackle on 2.4 GHz** | Keep playing for ~10–15 seconds — AudioSync expands its smoothing buffer and increases packet backups automatically with no restart needed. |
| **One phone pauses or goes silent later** | Open Android **Settings → Apps → Audio Node → Battery** and select **Unrestricted** if your phone brand aggressively kills background network tasks despite AudioSync's active playback service. |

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
