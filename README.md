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
| **Optional `0 ms` PC Speaker Lockstep + Per-App Game Routing** | Want your PC's own speakers to play in perfect time alongside your phones? Our 1-click signed driver helper (Windows 11) or free virtual cable support (Windows 10) lets AudioSync delay your PC speakers to match the exact phone beat — while Windows Volume Mixer lets gamers keep live games and voice chat instant on a wired headset at the same time. |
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

## 🚀 Quick Setup

> [!TIP]
> **No compilers or developer tools required.** Just download the pre-built **Windows Hub** and **Universal Android APK**, connect to the same network, and play. Works with **1, 2, 5, or as many Android phones and tablets** as you want.

### Step 1 — Start AudioSync Hub on Windows (10 / 11)

1. Open **[AudioSync GitHub Releases](https://github.com/Parth-Chavan-15/AudioSync/releases/latest)** and download either:
   - **`AudioSync-Hub-Windows-Setup.exe`** *(standard Windows installer)*, or
   - **`AudioSync-Hub-Windows-Portable.exe`** *(single portable executable — double-click and run with zero installation)*.
2. Play any music, video, or audio app on your PC.
3. Launch AudioSync Hub and click **`START AUDIO BROADCAST`**. Status turns green: **`Broadcast Engine Initialized and Verified.`**.

> [!WARNING]
> **Important First-Time Firewall Check:**
> - Make sure your PC and Android phone(s) are on the **same Wi-Fi network, Mobile Hotspot, or USB Tethering link**.
> - When **Windows Defender Firewall** pops up on first launch, check **BOTH Private networks AND Public networks** *(Windows labels Mobile Hotspots as **Public** networks by default!)*.
> - If you closed that prompt earlier, open **Windows Defender Firewall → Allow an app through firewall**, find AudioSync Hub, and enable both **Private** and **Public** boxes (or allow inbound UDP ports `8080` and `8081`).

---

### Step 2 — Install on Every Android Phone / Tablet (`7.0+`)

1. On **each** Android phone or tablet you want to turn into a speaker, open **[AudioSync GitHub Releases](https://github.com/Parth-Chavan-15/AudioSync/releases/latest)** and download **`AudioSync-Android-Universal.apk`**.
   - *One Universal APK runs on every Android phone & tablet processor (32-bit & 64-bit).*
   - If Android asks *"For your security, your phone currently isn't allowed to install unknown apps from this source"*, tap **Settings → Allow from this source** and install.
2. Open **Audio Node** on each phone and tap **`CONNECT & SYNC`**.
3. Wait ~1 second for **`ACTIVE SYNC`** *(and let audio play ~25–30 seconds so long-window crystal drift locks in completely)*. Each phone's IP appears live as **`● SYNCED`** on your Windows Hub!

---

### Step 3 — Choose Your Speaker Layout

#### Why There Is a Tiny `45–250 ms` Difference Between PC and Phones *(And Why It Exists)*

- **Wired vs. Wireless Physics:** Physical PC speakers play sound almost the instant Windows outputs it. Over Wi-Fi or a mobile hotspot, however, packets arrive in uneven bursts caused by wireless traffic and signal noise.
- **Why Phones Buffer Slightly Ahead:** If phones played each audio packet the moment it reached the Wi-Fi chip, every wireless micro-stutter would create clicks and push phones out of sync with each other. Instead, AudioSync schedules audio chunks **`45–250 ms` into the future** *(45 ms on fast Wi-Fi/USB, automatically stretching up to 250 ms only when 2.4 GHz interference rises)*. Every phone collects packets inside that safety cushion and plays on the exact same scheduled millisecond.
- **What That Means for Your PC Speakers:** Because phones wait inside that `45–250 ms` cushion while standard PC speakers play right away, leaving normal PC speakers turned up creates a slight echo ahead of your phones. Pick **Option A** to listen strictly on your phones, or **Option B** to hold your PC speakers back by that exact same amount so **PC + every phone hit the beat together**.

#### Option A — Wireless Multi-Phone Speaker Array *(Fastest, Zero Extra Drivers)*
1. Listen strictly through your synchronized phones and tablets.
2. Turn your physical PC speakers down using their **hardware volume knob** (or plug in dummy headphones).
3. **Do NOT click Mute in Windows** — Windows software mute silences desktop audio capture too, leaving connected phones silent.

#### Option B — Synced PC Speakers + All Phones Together (`0 ms` Offset) *(Optional, 1-Click Install)*
Route Windows audio into a silent virtual speaker first so AudioSync Hub can send timed packets to your phones **and** play matched, intentionally delayed audio back out of your real PC speakers at the exact same moment:

- **On Windows 11 (Build 22000 or newer):**
  1. Download **`AudioSync-PC-Speaker-Sync-Kit.zip`** from **[GitHub Releases](https://github.com/Parth-Chavan-15/AudioSync/releases/latest)** and extract it *(or open your cloned `AudioSync` repo folder)*.
  2. Right-click inside that folder → **Open in Terminal** (or PowerShell) and run:
     ```powershell
     powershell -ExecutionPolicy Bypass -File .\setup-pc-speaker-sync.ps1
     ```
  3. Approve the single Administrator (UAC) prompt. The script automatically verifies exact **SHA-256 checksums** and the **SignPath Foundation** signature on the pre-bundled MIT-licensed driver, installs **`Virtual Audio Driver by MTT`** with zero manual wizard clicks, and opens **Windows Sound Settings**.
  4. Under **Output**, select **`Virtual Audio Driver by MTT`** as your **Default Output Device**.
  - *(To remove it cleanly anytime, run `powershell -ExecutionPolicy Bypass -File .\setup-pc-speaker-sync.ps1 -Uninstall`.)*

- **On Windows 10:**
  1. Install any free virtual loopback speaker such as **VB-Audio Virtual Cable** (`CABLE Input`) and set it as your **Windows Default Output Device** under **Windows Settings → System → Sound**.

- **Start Synced Playback (Windows 10 & 11):**
  - Click **`START AUDIO BROADCAST`** in AudioSync Hub — it detects **`Virtual Audio Driver by MTT`** (or `CABLE Input`) automatically and plays phase-locked audio through both your real PC speakers and every connected Android phone together.
  - **Pro Tip for Gamers & Voice Calls (`Windows Volume Mixer`):** A tiny `45–250 ms` buffer is completely unnoticeable for music, YouTube, or movies across a room, but live competitive games or Discord voice chat feel best with instant zero-delay feedback. Leave **`Virtual Audio Driver by MTT`** as your Windows Default so browsers and Spotify fill the room across PC + phones, then open **Windows Settings → System → Sound → Volume mixer** and route just your game or voice app straight to your physical headset.

---

## 🛠️ Build from Source (For Developers)

<details>
<summary><strong>Click to expand developer setup, toolchain prerequisites & source build commands</strong></summary>

### Project Structure

```text
AudioSync/                        # Main workspace
├── .github/workflows/            # Automated Windows & Universal Android Release CI
├── audio_hub/                    # Windows Desktop Hub (captures PC audio & hosts clock server)
├── audio_node_mobile/            # Android Mobile App (discovers Hub, syncs clock & plays audio)
├── sync_audio_engine/            # Shared audio framing, packet recovery & synchronization core
├── drivers/virtual-audio-driver/ # Pre-bundled SignPath-signed MIT Windows 11 virtual audio driver
├── scripts/                      # One-command dev bootstrap & automated driver setup helper
└── assets/                       # Project branding assets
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

- **Open Source & Clean CI Releases:** All source code lives transparently in this repository, and official release binaries (`AudioSync-Hub-Windows-Setup.exe`, `AudioSync-Hub-Windows-Portable.exe`, `AudioSync-Android-Universal.apk`, and `AudioSync-PC-Speaker-Sync-Kit.zip`) are compiled directly from public source on GitHub-hosted runners alongside a `SHA256SUMS.txt` manifest.
- **Verified, Signed, Reversible PC Speaker Driver:** The optional PC speaker driver comes unmodified from open-source **`VirtualDrivers/Virtual-Audio-Driver` (`v25.7.14`, MIT + Microsoft MS-PL notice)**, carries valid **SignPath Foundation** Authenticode production signatures (requiring **zero** Windows Test-Signing or weakened security settings), is strictly checked for matching **SHA-256 hashes and signature validity** by `setup-pc-speaker-sync.ps1` before installation, and can be completely uninstalled anytime via `-Uninstall`.
- **Verify Downloads Locally:** Compare any downloaded release asset against `SHA256SUMS.txt`:
  ```powershell
  Get-FileHash .\AudioSync-Hub-Windows-Setup.exe -Algorithm SHA256
  ```
- **Why SmartScreen / Android Prompts Appear:** Because AudioSync is a free, community open-source project without commercial paid EV code-signing certificates, Windows SmartScreen or Android *"Install unknown apps"* may ask once before launching. You can always verify SHA-256 hashes or audit the GitHub Actions workflow directly.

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
