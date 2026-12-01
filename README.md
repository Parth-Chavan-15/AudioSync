<div align="center">

<h1><img src="./assets/audiosync-logo.svg" width="44" height="44" align="absmiddle" alt="AudioSync Logo" />&nbsp; AudioSync</h1>

<p><strong>Sub-Millisecond Synchronized Multi-Room Audio Streaming over LAN</strong><br/>
Turn any Windows PC into a wireless audio hub and stream live desktop sound in tight sync to Android devices over Wi-Fi — zero cables, zero Bluetooth lag.</p>

![Rust](https://img.shields.io/badge/Rust-2021-C2410C?style=for-the-badge&logo=rust&logoColor=white&labelColor=0F172A)
![Tauri](https://img.shields.io/badge/Tauri-2-0284C7?style=for-the-badge&logo=tauri&logoColor=white&labelColor=0F172A)
![React](https://img.shields.io/badge/React-19-0F766E?style=for-the-badge&logo=react&logoColor=61DAFB&labelColor=0F172A)
![TypeScript](https://img.shields.io/badge/TS-5.8-1D4ED8?style=for-the-badge&logo=typescript&logoColor=white&labelColor=0F172A)
![Windows](https://img.shields.io/badge/Windows-WASAPI-4338CA?style=for-the-badge&logo=windows&logoColor=white&labelColor=0F172A)
![Android](https://img.shields.io/badge/Android-AAudio-059669?style=for-the-badge&logo=android&logoColor=white&labelColor=0F172A)

[Overview](#-overview) · [Architecture](#-architecture) · [Flowcharts](#-interactive-flowcharts) · [Deep Dive](#-engineering-deep-dive) · [Project Structure](#-project-structure) · [Quick Start](#-quick-start)

</div>

---

## ✨ Overview

**AudioSync** is a real-time multi-device audio distribution system built with **Rust** and **Tauri 2**. A **Windows Audio Hub** captures all live system sound (music, movies, games, or browser audio) via shared-mode loopback and streams microsecond-timed audio frames over UDP to one or more **Android Audio Nodes** on the same Wi-Fi network.

Unlike simple audio-streaming tools or Bluetooth, every mobile receiver continuously aligns its local clock to the Hub using an **NTP-style handshake paired with Ordinary Least Squares (OLS) linear regression**. This compensates for both **wireless latency** and **hardware clock skew** in real time so every speaker stays locked together.

### Key Highlights

| Capability | How AudioSync Delivers It |
| :--- | :--- |
| **System-Wide & PC Speaker Sync** | Captures Windows mix via `MMCSS Pro Audio` WASAPI loopback; supports synced local PC speaker render via Virtual Sink + per-app routing |
| **Adaptive FEC Wire Protocol** | Automatically adapts **160-frame** packets between `PCM16 + ADPCM4` (`<1,050 B`) and `3x-FEC Compact` (`<600 B`) beneath 1,280 B / 1,472 B MTU |
| **Zero-Config Adaptive Buffer** | Closed-loop controller slews lookahead smoothly between **45 ms** and **250 ms** with zero user tuning or timeline step jumps |
| **Sample-Accurate Phase Sync** | Shared `PlayoutEngine` locks playback within **±0.15 ms** using trimmed-mean Oboe DAC warmup + inverse-RTT² weighted centered OLS |
| **2.4 GHz & Hotspot Resilience** | Acquires runtime Android `WIFI_MODE_FULL_LOW_LATENCY`, `PARTIAL_WAKE_LOCK`, DSCP `EF` QoS, and automatic multi-interface Wi-Fi/Hotspot/USB discovery |
| **Unified Shared Engine** | Desktop hub, mobile nodes, and protocol tools share `PlayoutEngine`, `ClockState`, `FecReceiver`, and `codec` in `sync_audio_engine` |

---

## 🏗️ Architecture

AudioSync splits responsibilities cleanly into three modules: a **Windows Hub** that captures audio and serves master time, an **Android Node** that synchronizes its clock and schedules playback, and a **Shared Protocol Engine** that keeps packet framing identical across both.

```mermaid
flowchart LR
    subgraph HUB["🖥️ Windows Audio Hub"]
        direction TB
        CAP["Audio Loopback<br/>32-Bit → Stereo"]
        SEND["Pacer & Sender<br/>160 Frames · +250 ms"]
        TSRV["Time Server<br/>UDP Port :8080"]
        CAP --> SEND
    end

    ENGINE["📦 Shared Engine<br/>Common Wire Format"]

    subgraph NODE["📱 Android Audio Node"]
        direction TB
        BUF["Network & Buffer<br/>Port :8081 · Sorted"]
        OUT["🔊 Audio Output<br/>Lock-Free Speakers"]
        SYNC["Clock Sync & OLS<br/>Discovery → Unicast"]
        BUF --> OUT
        SYNC -. "Calibration" .-> OUT
    end

    SEND -- "Audio :8081" --> BUF
    TSRV <-- "Sync :8080" --> SYNC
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

Click any section below to expand its detailed system flow.

<details>
<summary><strong>1. End-to-End Audio Streaming Pipeline (Hub → Mobile Speakers)</strong></summary>

```mermaid
flowchart LR
    subgraph HUB_PIPE["🖥️ Hub Processing Stages"]
        direction TB
        SRC["🎵 Desktop Audio<br/>Windows Mix"]
        PROD["Capture Thread<br/>Event Loopback"]
        CONS["Pacing Thread<br/>160-Frame Packets"]
        SRC --> PROD --> CONS
    end

    subgraph NODE_PIPE["📱 Mobile Processing Stages"]
        direction TB
        NET["UDP Listener<br/>Port :8081"]
        MGR["Buffer Manager<br/>Time-Ordered Queue"]
        DAC["🔊 Output Callback<br/>Monotonic Clock"]
        NET --> MGR --> DAC
    end

    HUB_PIPE -- "Unicast UDP<br/>~1 KB on :8081" --> NODE_PIPE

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
<summary><strong>2. Clock Discovery, OLS Regression & Keepalive Sequence</strong></summary>

```mermaid
sequenceDiagram
    participant M as 📱 Mobile Node
    participant H as 🖥️ Windows Hub
    participant UI as 📊 Dashboards

    rect rgba(59, 130, 246, 0.12)
        Note over M,UI: Phase 1 — Discovery → Unicast Calibration (45 Pings @ 12 ms)
        M->>H: Broadcast Ping → Discover Hub IP
        H->>UI: Show Node IP Active
        H-->>M: Unicast Pongs (switch remaining pings to unicast)
        M->>UI: ≥ 8 Replies (Best 30% RTT) → "LOCKED TO HUB"
    end

    rect rgba(16, 185, 129, 0.12)
        Note over M,UI: Phase 2 — Unicast Drift Sync (Every 350 ms)
        loop While Connected
            M->>H: Unicast Ping → Hub IP
            H-->>M: Unicast Pong (reject Wi-Fi RTT spikes)
            M->>UI: 80-Pt Lowest-50% OLS → "ACTIVE SYNC"
        end
    end
```

</details>

<details>
<summary><strong>3. Hub Audio Capture & Self-Healing Recovery Lifecycle</strong></summary>

```mermaid
flowchart LR
    subgraph SETUP["🔧 Setup & Recovery"]
        direction TB
        START(["Start Broadcast"])
        OUTER["Open Playback Device<br/>Verify 32-Bit Float"]
        WAIT["Sleep 500 ms<br/>Retry Device"]
        START --> OUTER
        OUTER -- "Busy" --> WAIT --> OUTER
    end

    subgraph CAPTURE["🎙️ Capture Loop"]
        direction TB
        INNER["Event Capture Loop<br/>100 ms Timeout"]
        PCM["Forward Live PCM<br/>Send to Pacer"]
        ZERO["Send Zero Buffer<br/>Keep Timeline"]
        INNER -- "Live Audio" --> PCM
        INNER -- "Silent" --> ZERO
    end

    SETUP -- "Stream Ready" --> CAPTURE
    CAPTURE -- "Device Error / Swap<br/>200 ms Reset" --> SETUP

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
<summary><strong>4. Mobile Real-Time Playback Decision Tree</strong></summary>

```mermaid
flowchart LR
    subgraph GATE["🔒 Connection & Clock Gate"]
        direction TB
        WAKE(["Audio Callback<br/>Triggered"])
        CONN{"Connected<br/>to Hub?"}
        MUTE_A["Output Silence<br/>Idle Mode"]
        WAKE --> CONN
        CONN -- "No" --> MUTE_A
    end

    subgraph PLAYBACK["🎚️ Speaker-Synced Resampler"]
        direction TB
        CHK["Compare Speaker Clock<br/>(+ HW DAC Latency)"]
        DROP["Fade & Re-Lock<br/>Offset Over 35 ms"]
        MUTE_B["Inline Gap Silence<br/>Preserve Timeline"]
        PLAY["🔊 Resample & Feed DAC<br/>±150 µs Phase Lock"]
        CHK -- "Large Offset" --> DROP
        CHK -- "Drop Gap" --> MUTE_B
        CHK -- "Locked" --> PLAY
    end

    GATE -- "Yes · Drain<br/>Ready Queue" --> PLAYBACK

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

## 🔬 Engineering Deep Dive

<details>
<summary><strong>⏱️ Time Synchronization Math (NTP + OLS Linear Regression)</strong></summary>

Each ping–pong exchange measures four microsecond timestamps — mobile send ($t_1$), hub receive ($t_2$), hub send ($t_3$), and mobile receive ($t_4$) — to isolate true round-trip delay and clock offset:

$$\text{RTT} = (t_4 - t_1) - (t_3 - t_2)$$

$$\text{Offset} = \frac{(t_2 - t_1) + (t_3 - t_4)}{2}$$

During ongoing playback, the mobile node maintains an **80-sample rolling window** (~28 seconds of unicast history), rejects Wi-Fi latency spikes dynamically against the rolling minimum RTT, and solves an **Ordinary Least Squares** linear fit over the **lowest-RTT 50%** of samples:

$$\text{Master Time} = \text{Local Time} + \theta + (\alpha - 1) \cdot (\text{Local Time} - t_0)$$

- **Clock Skew ($\alpha$):** Compensates for crystal oscillator speed differences between PC and phone hardware (held at $1.0$ until the clean window spans $\ge 25\text{ s}$ and $\ge 20$ samples to prevent early slope spikes, then clamped to $\pm 300\text{ ppm}$).
- **Base Offset ($\theta$):** Damped microsecond baseline alignment between both devices (`0.08` smoothing factor).
- **Lock-Free Updates:** Computed calibration parameters are published atomically via seqlock so the real-time audio callback never stalls waiting on a mutex.

</details>

<details>
<summary><strong>📦 Adaptive Dual-Mode FEC & Sub-MTU Packet Design</strong></summary>

Every audio datagram is sized carefully for 2.4 GHz Wi-Fi and mobile hotspot reliability:

- **HiFi Mode (1–2 Nodes):** **160 stereo frames (`3.33 ms`)** in 16-bit PCM (`640 B`) plus an embedded **stateless 4-bit IMA-ADPCM backup of slice `seq - 1` (`165 B`)** = **`< 1,050 bytes`** total, surviving single-packet drops cleanly under even `1,280 B` hotspot/tunnel MTUs.
- **2.4 GHz / Hotspot Compact 3x-FEC (`≥ 3` Nodes or Loss Detected):** Encodes primary + two previous slices `[N, N-1, N-2]` in `ADPCM4` inside **`< 600 bytes`** per packet, recovering **two consecutive dropped UDP packets** with zero audible click while halving Wi-Fi airtime load.
- **Closed-Loop Slewed Lookahead:** Nodes report live underruns, FEC recoveries, and buffer headroom in `SyncPing`; the Hub slews lookahead smoothly at `±3 µs` per packet (`45–250 ms`) without timeline step discontinuities.

</details>

<details>
<summary><strong>📱 Mobile Audio Driver, WifiLock & Universal Discovery</strong></summary>

- **Trimmed-Mean Oboe DAC Calibration (`AAudio` / `OpenSL ES`):** Opens streams via `low-latency-f32` → `low-latency-i16` → `compat-i16` (`PerformanceMode::None`), collects 16 warmup `calculate_latency_millis()` samples to strip AAudio MMAP `~1.9 ms` DMA sawtooth bias before locking phase, and falls back to buffer-based HAL estimates on OpenSL ES.
- **Android Radio & Wake Hardening:** Acquires `WifiManager.WifiLock` (`WIFI_MODE_FULL_LOW_LATENCY` on API 29+, `WIFI_MODE_FULL_HIGH_PERF` on API 24–28), `MulticastLock`, and `PARTIAL_WAKE_LOCK` directly via Android `Context` JNI, paired with `1 MB` `SO_RCVBUF` and DSCP `EF` (`0xB8`) QoS.
- **Automatic Hotspot, USB Tether & Multi-Interface Discovery:** Enumerates all non-cellular Android IPv4 interfaces (`wlan`, `ap`, `swlan`, `rndis`, `eth`) to probe subnet broadcasts and `.1` hotspot gateways alongside `255.255.255.255:8080` automatically.

</details>

---

## 📂 Project Structure

```text
AudioSync/                        # Unified Cargo workspace root
├── audio_hub/                    # Windows Desktop Hub (Tauri 2 + React + WASAPI)
│   ├── src/                      # Zero-config Hub UI (broadcast toggle & live node list)
│   └── src-tauri/                # MMCSS WASAPI capture/local render, FEC pacer & time server
│
├── audio_node_mobile/            # Android Mobile Node (Tauri 2 + React + Oboe)
│   ├── src/                      # Mobile UI (connect toggle & live sync telemetry)
│   └── src-tauri/                # Context JNI WifiLock/discovery, RTT² OLS, FEC & Oboe output
│
├── sync_audio_engine/            # Shared sync core crate & CLI protocol test binaries
│   └── src/                      # protocol.rs, clock.rs, codec.rs, fec.rs, playout.rs, net.rs
│
└── scripts/                      # Helper setup scripts
    └── setup-pc-speaker-sync.ps1 # Fetches open-source MIT Virtual Audio Driver for PC speaker sync
```

---

## 🚀 Complete Setup & Quick Start

Everything below assumes a **fresh Windows 10/11 PC** and **any Android phone (Android 7.0 / API 24 or newer)**.

### Prerequisites

| Requirement | Windows Hub | Android Node | Quick Verify Command |
| :--- | :---: | :---: | :--- |
| **Rust Toolchain** (`rustup`, stable, MSVC toolchain on Windows) | ✅ | ✅ | `rustc --version` |
| **Visual Studio Build Tools 2022** ("Desktop development with C++") | ✅ | ✅ | Required by Rust MSVC linker |
| **WebView2 Runtime** (pre-installed on Windows 11 / Edge on Win 10) | ✅ | — | Included on Windows 11 |
| **Node.js (≥ 18) & `npm`** | ✅ | ✅ | `node -v && npm -v` |
| **Java JDK 17** | — | ✅ | `java -version` |
| **Android Studio / SDK (API 35) + NDK (`27.x`) + Platform-Tools** | — | ✅ | `adb version` |
| **Android Rust Targets** (all 4 ABIs for universal APK) | — | ✅ | `rustup target list --installed` |

#### One-Time Rust & Cargo Setup

```powershell
# Clone the repository and enter the workspace root
git clone https://github.com/Parth-Chavan-15/AudioSync.git
cd AudioSync

# Install all 4 Android compilation targets so the APK works on every phone/tablet/emulator
rustup target add aarch64-linux-android armv7-linux-androideabi i686-linux-android x86_64-linux-android
```

---

### 1️⃣ Choose Your Audio Mode on Windows

> [!IMPORTANT]
> Windows WASAPI loopback captures audio playing out of Windows' **default playback device** at capture time (`t ≈ 0`), while mobile speakers buffer `45–250 ms` ahead (`t + buffer`) to stay immune to Wi-Fi burst jitter.
> Choose **Option A** (fastest zero-extra-setup for mobile speakers) or **Option B** (exact `0 ms` lockstep across both **PC speakers + all phones**).

#### Option A — Phones-Only Wireless Speaker Array (Zero Extra Drivers)
1. Plug dummy headphones into your PC or turn the **physical volume knob on your PC speakers down**.
2. **Do NOT use Windows software Mute (`0%` speaker icon):** muting in Windows silences WASAPI loopback capture too.
3. Play any music, YouTube, or audio app normally.

#### Option B — Synced PC Speakers + Phones Together (`0 ms` PC Offset)
To let your PC speakers play silently until the exact scheduled microsecond that phones emit sound:
1. From the `AudioSync/` repo root, run the included open-source helper script:
   ```powershell
   .\scripts\setup-pc-speaker-sync.ps1
   ```
   - This fetches the latest **MIT-licensed, SignPath-signed** release of [VirtualDrivers/Virtual-Audio-Driver](https://github.com/VirtualDrivers/Virtual-Audio-Driver) into `%LOCALAPPDATA%\AudioSync\VirtualAudioDriver`, opens the folder, and launches the Windows **Add Hardware Wizard** (`hdwwiz.exe`).
   - Follow the wizard: **Next** → **Install hardware manually (Advanced)** → **Sound, video and game controllers** → **Have Disk...** → select `VirtualAudioDriver.inf` → finish install.
   *(Alternative: you may also use *VB-Audio Virtual Cable*; Hub automatically recognizes endpoints containing `Virtual`, `Cable`, `Voicemeeter`, or `VAD`.)*
2. Set the newly installed **Virtual Audio Speaker** as your **Windows Default Output Device** (*Settings → System → Sound*).
3. **Zero-Lag Tip for Games & Calls:** Leave the Virtual Speaker as Windows Default so Chrome/Spotify/media sync across **PC + all phones**, and in **Windows Settings → System → Sound → Volume mixer**, explicitly pin competitive games or Discord/Zoom to your real physical Speakers/Headset so interactive audio stays at `~10 ms` local latency.
4. When you start broadcasting, `audio_hub` automatically detects that Windows default output is virtual and mirrors delayed, phase-locked audio out to your physical PC speakers at `0 ms` offset alongside every phone!

---

### 2️⃣ Build & Launch the Windows Hub

#### Option 1 — Run in Development Mode
```powershell
cd audio_hub
npm install
npm run tauri dev
```

#### Option 2 — Build Standalone Windows Binary (`audio_hub.exe`)
```powershell
cd audio_hub
npm install
npm run tauri build -- --no-bundle
```
Run the compiled standalone executable at `target\release\audio_hub.exe`.

1. Ensure music or desktop audio is playing.
2. Click **`START AUDIO BROADCAST`**. Status updates to **`Broadcast Engine Initialized and Verified.`** (listening on **UDP `:8080`** for time sync and streaming audio on **UDP `:8081`**).

> [!WARNING]
> **Windows Firewall & Network Rules (Critical for New Setups):**
> 1. Ensure PC and phone(s) are on the **same Wi-Fi router, 5 GHz Mobile Hotspot, or USB-RNDIS tether** with **AP/Client Isolation disabled**.
> 2. When prompted by Windows Firewall, allow `audio_hub` / `node` on **BOTH Private and Public networks** (Windows automatically marks Mobile Hotspots and some routers as **Public** networks!). If you skipped the prompt, allow inbound UDP ports `8080` and `8081` for all profiles in **Windows Defender Firewall**.

---

### 3️⃣ Build & Install on Any Android Device (API 24+)

1. Enable **Developer Options → USB Debugging** on your Android phone (or skip USB debugging and copy the built `.apk` file onto any phone directly).
2. In PowerShell, point `ANDROID_HOME` and `NDK_HOME` to your Android SDK and NDK `27.x` paths (omit if already set in System Environment Variables):

```powershell
$env:ANDROID_HOME = "$env:LOCALAPPDATA\Android\Sdk"
# Replace <ndk-version> with your installed NDK folder, e.g. 27.0.12077973
$env:NDK_HOME = "$env:ANDROID_HOME\ndk\27.0.12077973"
$env:PATH = "$env:ANDROID_HOME\platform-tools;$env:PATH"

cd audio_node_mobile
npm install

# Builds a universal 4-ABI APK (arm64-v8a, armeabi-v7a, x86, x86_64) for any Android device:
npm run tauri android build -- --apk --debug

# Install over USB onto any connected phone (repeat for phone #2, #3, etc. — or copy the APK file directly):
adb install -r "src-tauri\gen\android\app\build\outputs\apk\universal\debug\app-universal-debug.apk"
adb shell am start -n com.parth.audionode/.MainActivity
```

> [!NOTE]
> Building with `tauri android build -- --apk --debug` bundles the web assets right inside the APK so phones run completely untethered over Wi-Fi/Hotspots with no `localhost:1420` dev-server conflicts. For single-phone dev iteration, pass `--target aarch64` for faster builds.

3. Open **Audio Node** on every phone on the network and tap **`CONNECT & SYNC`**.
4. Wait ~1–2 seconds for `Auto-Discovering Hub...` → `LOCKED TO HUB: <IP>` → **`ACTIVE SYNC`** (and let playback run ~25–30 seconds so long-window crystal skew calibration settles completely).
5. Place multiple phones side-by-side: they lock together automatically, adapting buffer depth (`45–250 ms`) and `Auto 3x-FEC Compact` (`≥ 3` nodes or loss) without manual sliders.

---

### 4️⃣ Troubleshooting

| Symptom | Cause & Instant Fix |
| :--- | :--- |
| **`Hub not found on Wi-Fi / Hotspot`** | Allow `audio_hub.exe` UDP ports `8080` & `8081` on **both Private & Public** Windows Firewall profiles; ensure phones are not on Guest Wi-Fi / AP Client Isolation. |
| **Connected & Synced, but zero sound** | Check Windows output is not muted at 0% / software-muted (use hardware speaker volume down for Phones-Only mode, or Option B Virtual Sink for synced PC speakers). |
| **PC speakers play slightly ahead of phones** | Enable **Option B** (`.\scripts\setup-pc-speaker-sync.ps1`) and set the Virtual Speaker as Windows Default Output so `audio_hub` delays PC speakers identically to phones. |
| **Occasional crackle on 2.4 GHz or 3+ phones** | Wait ~15 s for `AdaptiveController` + `Auto 3x-FEC Compact` to settle (`Auto Buffer` slews cleanly up toward stability without drops), or switch PC to a 5 GHz Mobile Hotspot. |

<details>
<summary><strong>🧪 Optional: Standalone Local Protocol Test (For Developers)</strong></summary>

Test clock synchronization and UDP packet streaming locally on one machine without Windows loopback or an Android phone (broadcasts a synthetic 440 Hz metronome beep on LAN port `8081` while the local test client connects to `127.0.0.1:8080`):

```bash
# Terminal 1 — Synthetic 440 Hz metronome server (from AudioSync/ root)
cargo run --package sync_audio_engine --bin server

# Terminal 2 — Localhost sync client & audio output
cargo run --package sync_audio_engine --bin client
```

</details>

---

## 🛠️ Tech Stack

| Layer | Windows Hub | Android Node | Shared Engine |
| :--- | :--- | :--- | :--- |
| **User Interface** | React 19 · TypeScript · Vite 7 | React 19 · TypeScript · Vite 7 | — |
| **App Shell** | Tauri 2 (Windows Desktop) | Tauri 2 (Android Mobile) | — |
| **Audio Subsystem** | Windows WASAPI Loopback | Native Low-Latency Audio (`Oboe` · AAudio / OpenSL ES) | Cross-Platform Audio (CLI) |
| **Networking** | Async & Blocking UDP | Async & Blocking UDP | Async & Blocking UDP |
| **Binary Encoding** | Binary Serialization (`bincode`) | Binary Serialization (`bincode`) | Binary Serialization (`bincode`) |
| **Concurrency** | Bounded Channels & Atomics | Lock-Free Seqlock & Channels | Mutex-Synchronized Buffer |

---

<div align="center">
<sub>Built with 🦀 Rust · Tauri 2 · WASAPI · Oboe · Tokio</sub>
</div>
