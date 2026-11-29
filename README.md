<div align="center">

<h1>🔊 AudioSync</h1>

<p><strong>Sub-Millisecond Synchronized Multi-Room Audio Streaming over LAN</strong><br/>
Capture live system audio on Windows and stream it in tight sync to Android devices over Wi-Fi — zero cables, zero Bluetooth lag.</p>

![Rust](https://img.shields.io/badge/Rust-2021-CE422B?style=for-the-badge&logo=rust&logoColor=white)
![Tauri](https://img.shields.io/badge/Tauri_2-24C8D8?style=for-the-badge&logo=tauri&logoColor=white)
![React](https://img.shields.io/badge/React_19-20232A?style=for-the-badge&logo=react&logoColor=61DAFB)
![TypeScript](https://img.shields.io/badge/TypeScript-3178C6?style=for-the-badge&logo=typescript&logoColor=white)
![Windows](https://img.shields.io/badge/Windows-WASAPI-0078D6?style=for-the-badge&logo=windows&logoColor=white)
![Android](https://img.shields.io/badge/Android-AAudio%20%2F%20Oboe-3DDC84?style=for-the-badge&logo=android&logoColor=white)

[Overview](#-overview) · [Architecture](#-architecture) · [Flowcharts](#-interactive-flowcharts) · [Deep Dive](#-engineering-deep-dive) · [Project Structure](#-project-structure) · [Quick Start](#-quick-start)

</div>

---

## ✨ Overview

**AudioSync** turns a Windows PC into a central **Audio Hub** that captures whatever is playing on your desktop — music, movies, games, or browser audio — and broadcasts microsecond-timed audio frames over UDP to one or more **Android Audio Nodes** on the same Wi-Fi network.

Rather than relying on basic buffering that drifts out of phase, each mobile receiver continuously aligns its local clock to the Hub using an **NTP-style handshake paired with Ordinary Least Squares (OLS) linear regression**, compensating for both **network latency** and **hardware clock skew** in real time.

### Highlights

| Capability | How AudioSync Delivers It |
| :--- | :--- |
| **System-Wide Audio Capture** | Captures any desktop audio output cleanly via Windows shared-mode loopback |
| **Crack-Free Wi-Fi Framing** | Splits audio into compact **128-frame packets** (~1,048 bytes) that fit beneath the 1,472-byte UDP MTU limit |
| **Continuous Drift Correction** | Tracks both clock offset and clock rate skew every **500 ms** over a rolling 60-sample window |
| **Lock-Free Audio Playback** | Real-time playback reads monotonic timers and atomic clock state with zero lock contention |
| **Self-Healing Capture Engine** | Automatically recovers from audio device switches, track changes, and temporary playback pauses |
| **Unified Wire Protocol** | Desktop hub, mobile receiver, and standalone CLI tools share one strongly typed protocol crate |

---

## 🏗️ Architecture

```mermaid
flowchart LR
    subgraph HUB["🖥️ Windows Audio Hub"]
        direction TB
        CAP["System Audio Loopback<br/>32-bit Float Capture"]
        PACK["Pacer & Packetizer<br/>128 Frames · +200 ms Schedule"]
        TSRV["Precision Time Server<br/>UDP Port 8080"]
        SEND["Unicast Audio Sender<br/>UDP Port 8081"]
        CAP --> PACK --> SEND
    end

    subgraph ENGINE["📦 Shared Protocol Engine"]
        WIRE["Common Wire Format<br/>Audio Frames · Sync Handshakes"]
    end

    subgraph NODE["📱 Android Audio Node"]
        direction TB
        SYNC["Clock Sync & Regression<br/>LAN Discovery → Unicast Keepalive"]
        RECV["Audio Packet Receiver<br/>UDP Port 8081"]
        BUF["Timed Reorder Buffer<br/>Sorted by Playback Time"]
        OUT["Real-Time Audio Output<br/>Lock-Free Hardware Playback"]
        SPK["🔊 Device Speakers"]
        RECV --> BUF --> OUT --> SPK
    end

    SEND -- "Timed PCM Packets (UDP)" --> RECV
    TSRV <-- "Clock Ping / Pong (UDP)" --> SYNC
    SYNC -. "Atomic Clock Calibration" .-> OUT
    ENGINE -. "Shared Crate" .-> HUB
    ENGINE -. "Shared Crate" .-> NODE

    style HUB fill:#EFF6FF,stroke:#2563EB,stroke-width:2px,color:#1E3A8A
    style ENGINE fill:#FFFBEB,stroke:#D97706,stroke-width:2px,color:#92400E
    style NODE fill:#ECFDF5,stroke:#059669,stroke-width:2px,color:#065F46

    style CAP fill:#1D4ED8,stroke:#1E40AF,color:#FFFFFF
    style PACK fill:#2563EB,stroke:#1D4ED8,color:#FFFFFF
    style TSRV fill:#0284C7,stroke:#0369A1,color:#FFFFFF
    style SEND fill:#0EA5E9,stroke:#0284C7,color:#FFFFFF
    style WIRE fill:#D97706,stroke:#B45309,color:#FFFFFF
    style SYNC fill:#7C3AED,stroke:#6D28D9,color:#FFFFFF
    style RECV fill:#0D9488,stroke:#0F766E,color:#FFFFFF
    style BUF fill:#059669,stroke:#047857,color:#FFFFFF
    style OUT fill:#10B981,stroke:#059669,color:#FFFFFF
    style SPK fill:#047857,stroke:#065F46,color:#FFFFFF
```

---

## 📊 Interactive Flowcharts

Expand any diagram below to inspect how data, timing, and recovery flow through the system.

<details>
<summary><strong>1. End-to-End Audio Streaming Pipeline (Hub → Mobile Speakers)</strong></summary>

```mermaid
flowchart LR
    SRC["🎵 Desktop Audio Playback"] --> PROD

    subgraph HUB_PIPE["Hub Processing Stages"]
        direction TB
        PROD["Capture Thread<br/>Event-Driven Windows Loopback<br/>Auto-Recovery & Silence Detection"]
        CONS["Pacing Thread<br/>Tracks Timeline & 5 s Client Timeout<br/>Packs 128-Frame Datagrams"]
        PROD -- "Bounded Queue (64)" --> CONS
    end

    CONS -- "Unicast UDP Datagrams<br/>~1 KB on Port 8081" --> NET

    subgraph NODE_PIPE["Mobile Processing Stages"]
        direction TB
        NET["Network Listener Thread<br/>Receives UDP Audio (100 ms Timeout)"]
        MGR["Buffer Manager Thread<br/>Time-Ordered Staging (Max 150)<br/>Drops Packets Over 40 ms Late"]
        DAC["Real-Time Output Callback<br/>100-Packet Queue · Monotonic Clock<br/>Waits Silently if Over 10 ms Early"]
        NET -- "Inbound Queue (100)" --> MGR
        MGR -- "Ready Queue (100)<br/>Within 50 ms Lead Window" --> DAC
    end

    DAC --> HW["🔊 Android Audio Hardware"]

    style HUB_PIPE fill:#FFF1F2,stroke:#E11D48,stroke-width:2px,color:#881337
    style NODE_PIPE fill:#F0FDFA,stroke:#0D9488,stroke-width:2px,color:#134E4A

    style SRC fill:#F59E0B,stroke:#D97706,color:#FFFFFF
    style PROD fill:#E11D48,stroke:#BE123C,color:#FFFFFF
    style CONS fill:#F97316,stroke:#EA580C,color:#FFFFFF
    style NET fill:#6366F1,stroke:#4F46E5,color:#FFFFFF
    style MGR fill:#0891B2,stroke:#0E7490,color:#FFFFFF
    style DAC fill:#0D9488,stroke:#0F766E,color:#FFFFFF
    style HW fill:#16A34A,stroke:#15803D,color:#FFFFFF
```

</details>

<details>
<summary><strong>2. Clock Discovery, OLS Regression & Keepalive Sequence</strong></summary>

```mermaid
sequenceDiagram
    autonumber
    participant MUI as 📱 Mobile UI
    participant MBE as 📱 Mobile Engine
    participant HBE as 🖥️ Hub Time Server
    participant HUI as 🖥️ Hub Dashboard

    MUI->>MBE: Tap "CONNECT & SYNC"

    rect rgba(59, 130, 246, 0.12)
        Note over MBE,HBE: Phase 1 — LAN Broadcast Discovery & Initial Calibration (50 Pings @ 20 ms)
        loop Up to 50 Exchanges
            MBE->>HBE: LAN Broadcast Sync Ping (Client Send Time)
            HBE->>HUI: Notify Dashboard (Client IP Active)
            HBE-->>MBE: Unicast Sync Pong (Hub Receive & Send Times)
            Note right of MBE: Capture Hub IP from first reply<br/>Compute round-trip time & clock offset
        end
        Note over MBE: Require at least 10 valid replies<br/>Set initial clock offset mean (Skew = 1.0)
        MBE->>MUI: Status → "LOCKED TO HUB"
    end

    rect rgba(16, 185, 129, 0.12)
        Note over MBE,HBE: Phase 2 — Continuous Unicast Drift Tracking (Every 500 ms)
        loop While Connected
            MBE->>HBE: Unicast Sync Ping → Discovered Hub IP
            HBE-->>MBE: Unicast Sync Pong
            alt Round-Trip Time under 150 ms
                Note right of MBE: Append to 60-point rolling window (~30 s)<br/>Fit OLS line → updated skew & offset<br/>Publish lock-free to audio thread
                MBE->>MUI: Telemetry → "ACTIVE SYNC" + Skew / Offset / Latency
            else Network Spike (150 ms or higher)
                Note right of MBE: Reject outlier to protect clock stability
            end
        end
    end
```

</details>

<details>
<summary><strong>3. Hub Audio Capture & Self-Healing Recovery Lifecycle</strong></summary>

```mermaid
flowchart TD
    START(["User Clicks START AUDIO BROADCAST"]) --> CHECK_ACTIVE{"Broadcast Already<br/>Active?"}
    CHECK_ACTIVE -- "Yes" --> ALREADY["Keep Existing Stream Running"]
    CHECK_ACTIVE -- "No" --> OUTER["Enter Device Recovery Loop<br/>Open Default Windows Playback Device"]

    OUTER --> FMT{"32-Bit Float<br/>Audio Format?"}
    FMT -- "No / Unavailable" --> RETRY["Wait 500 ms & Retry"] --> OUTER
    FMT -- "Yes" --> INIT["Initialize Event-Driven Loopback<br/>Start Audio Stream"]

    INIT -- "Init Failed" --> RETRY
    INIT -- "Stream Live" --> INNER["Enter Real-Time Capture Loop<br/>Wait Up to 100 ms per Audio Event"]

    INNER --> READ{"Read Captured<br/>Audio Frames"}
    READ -- "Zero Frames" --> INNER
    READ -- "Timeout or Device Change" --> CLEANUP["Stop Stream Safely<br/>Pause 200 ms"] --> OUTER
    READ -- "Audio Ready" --> SILENCE{"System Output<br/>Silent?"}

    SILENCE -- "Yes" --> ZERO_BUF["Forward Zeroed Buffer<br/>(Keeps Timeline Continuous)"]
    SILENCE -- "No" --> LIVE_PCM["Decode Live Float Samples<br/>Forward to Pacing Thread"]

    ZERO_BUF --> INNER
    LIVE_PCM --> INNER

    style START fill:#2563EB,stroke:#1D4ED8,color:#FFFFFF
    style CHECK_ACTIVE fill:#7C3AED,stroke:#6D28D9,color:#FFFFFF
    style ALREADY fill:#64748B,stroke:#475569,color:#FFFFFF
    style OUTER fill:#0EA5E9,stroke:#0284C7,color:#FFFFFF
    style FMT fill:#D97706,stroke:#B45309,color:#FFFFFF
    style RETRY fill:#DC2626,stroke:#B91C1C,color:#FFFFFF
    style INIT fill:#0D9488,stroke:#0F766E,color:#FFFFFF
    style INNER fill:#059669,stroke:#047857,color:#FFFFFF
    style READ fill:#4F46E5,stroke:#4338CA,color:#FFFFFF
    style CLEANUP fill:#EA580C,stroke:#C2410C,color:#FFFFFF
    style SILENCE fill:#9333EA,stroke:#7E22CE,color:#FFFFFF
    style ZERO_BUF fill:#475569,stroke:#334155,color:#FFFFFF
    style LIVE_PCM fill:#16A34A,stroke:#15803D,color:#FFFFFF
```

</details>

<details>
<summary><strong>4. Mobile Real-Time Playback Decision Tree</strong></summary>

```mermaid
flowchart TD
    WAKE(["Hardware Audio Callback Fired"]) --> CONN{"Connected to<br/>Audio Hub?"}
    CONN -- "No" --> MUTE_OFF["Output Silence"] --> DONE(["Return Buffer to DAC"])
    CONN -- "Yes" --> PULL["Pull Ready Packets into Queue (Max 100)"]

    PULL --> CLOCK["Compute Synchronized Master Clock<br/>Using Monotonic Timer + Atomic Calibration"]
    CLOCK --> LATE{"Oldest Packet Over<br/>40 ms Behind?"}

    LATE -- "Yes" --> DROP["Discard Late Packet"] --> LATE
    LATE -- "No" --> READY{"Queue Empty or Packet<br/>Over 10 ms Early?"}

    READY -- "Yes (Hold Timing)" --> MUTE_WAIT["Output Silence Until Window Opens"] --> DONE
    READY -- "No (Play Now)" --> PLAY["Write Samples to Hardware Buffer<br/>(32-Bit Float or Clamped 16-Bit PCM)"] --> DONE

    style WAKE fill:#7C3AED,stroke:#6D28D9,color:#FFFFFF
    style CONN fill:#4F46E5,stroke:#4338CA,color:#FFFFFF
    style MUTE_OFF fill:#64748B,stroke:#475569,color:#FFFFFF
    style PULL fill:#0284C7,stroke:#0369A1,color:#FFFFFF
    style CLOCK fill:#0D9488,stroke:#0F766E,color:#FFFFFF
    style LATE fill:#D97706,stroke:#B45309,color:#FFFFFF
    style DROP fill:#DC2626,stroke:#B91C1C,color:#FFFFFF
    style READY fill:#EC4899,stroke:#DB2777,color:#FFFFFF
    style MUTE_WAIT fill:#F59E0B,stroke:#D97706,color:#FFFFFF
    style PLAY fill:#16A34A,stroke:#15803D,color:#FFFFFF
    style DONE fill:#1E293B,stroke:#0F172A,color:#FFFFFF
```

</details>

---

## 🔬 Engineering Deep Dive

<details>
<summary><strong>⏱️ Time Synchronization Math (NTP + OLS Linear Regression)</strong></summary>

Each ping–pong exchange measures four microsecond timestamps — mobile send ($t_1$), hub receive ($t_2$), hub send ($t_3$), and mobile receive ($t_4$) — to isolate true round-trip delay and clock offset:

$$\text{RTT} = (t_4 - t_1) - (t_3 - t_2)$$

$$\text{Offset} = \frac{(t_2 - t_1) + (t_3 - t_4)}{2}$$

During ongoing playback, the mobile node keeps a **60-sample rolling window** (~30 seconds of history), rejects Wi-Fi latency spikes ($\text{RTT} \ge 150\text{ ms}$), and solves an **Ordinary Least Squares** linear fit:

$$\text{Master Time} = \text{Local Time} + \theta + (\alpha - 1) \cdot (\text{Local Time} - t_0)$$

- **Clock Skew ($\alpha$):** Compensates for crystal oscillator speed differences between PC and phone hardware ($\approx 1.0000000$).
- **Base Offset ($\theta$):** Aligns the microsecond baseline between both devices.
- **Lock-Free Calibration Updates:** Computed parameters are written atomically so the real-time audio callback never stalls waiting on a mutex.

</details>

<details>
<summary><strong>📦 Zero-Fragmentation Packet Design</strong></summary>

Every audio datagram is sized carefully for wireless reliability:

- **128 stereo frames per packet** at 32-bit float = **1,024 bytes** of raw audio data (+ ~24 bytes of binary header overhead = **~1,048 bytes total**).
- Staying cleanly beneath the **1,472-byte** standard Ethernet/Wi-Fi UDP payload limit guarantees **zero IP fragmentation** — eliminating silent packet drops and audio crackling caused by lost fragments.
- Each packet schedules playback **200 ms ahead** of capture time, giving the receiver enough headroom to reorder packets, absorb wireless jitter, and play simultaneously across multiple devices.

</details>

<details>
<summary><strong>📱 Mobile Audio Driver & Network Efficiency</strong></summary>

- **Native Android Context Initialization:** On startup, the mobile backend attaches to the Android runtime and initializes the application context required for low-latency native audio streams (`AAudio` / `Oboe`), plus NDK linkage safeguards for Android builds.
- **Broadcast-Once Discovery, Unicast Keepalive:** The phone only broadcasts on `255.255.255.255` during initial Hub discovery; once the Hub responds, all 500 ms sync pings switch strictly to **unicast** to avoid flooding the Wi-Fi network.
- **Format Flexibility:** Automatically adapts to either **32-bit float** or **16-bit integer** hardware output streams depending on the Android device's audio driver.

</details>

---

## 📂 Project Structure

```text
AudioSync/                        # Unified Cargo workspace root
├── audio_hub/                    # Windows Desktop Hub (Tauri 2 + React + WASAPI)
│   ├── src/                      # Hub dashboard UI (broadcast controls & active node list)
│   └── src-tauri/                # Windows loopback capture, pacing & UDP time server
│
├── audio_node_mobile/            # Android Mobile Node (Tauri 2 + React + cpal)
│   ├── src/                      # Mobile UI (connection toggle & live sync telemetry)
│   └── src-tauri/                # Clock calibration, jitter buffer, Android audio & JNI bridge
│
└── sync_audio_engine/            # Shared protocol crate & standalone CLI test tools
    └── src/                      # Common wire packet definitions + test broadcaster/receiver
```

---

## 🚀 Quick Start

### Prerequisites

| Requirement | Windows Hub | Android Node | Standalone CLI |
| :--- | :---: | :---: | :---: |
| **Rust Toolchain** (`rustup`, stable) | ✅ | ✅ | ✅ |
| **Node.js** (≥ 18) & `npm` | ✅ | ✅ | — |
| **Windows 10 / 11** | ✅ | — | — |
| **Android SDK & NDK** (`ANDROID_HOME`, `NDK_HOME`) | — | ✅ | — |
| **Android Rust Target** (`aarch64-linux-android`) | — | ✅ | — |

```bash
# Add Android compilation target (required for mobile builds)
rustup target add aarch64-linux-android
```

### 1️⃣ Launch the Windows Hub

```bash
cd audio_hub
npm install
npm run tauri dev
```

1. Start playing audio on your Windows PC.
2. Click **`START AUDIO BROADCAST`** in the **Master Audio Hub** window.
3. The Hub begins listening for time sync on **UDP `:8080`** and streaming audio on **UDP `:8081`**.

> [!TIP]
> When Windows Firewall prompts on first launch, allow network access on **Private networks** so Android devices on the same Wi-Fi can communicate over UDP ports `8080` and `8081`.

### 2️⃣ Launch the Android Node

Connect your Android phone via USB (with USB Debugging enabled) on the **same Wi-Fi network** as your Windows PC:

```bash
cd audio_node_mobile
npm install
npm run tauri android dev
```

1. Tap **`CONNECT & SYNC`** in the **Audio Node** app.
2. Initial calibration runs for ~1 second (`Calibrating Initial Sync`).
3. Once status transitions to **`LOCKED TO HUB`** → **`ACTIVE SYNC`**, synchronized audio begins playing and your device's IP appears as **`● SYNCED`** on the Hub dashboard.

### 3️⃣ Standalone CLI Test (Optional)

Verify clock synchronization and UDP streaming locally without Windows loopback or an Android phone (broadcasts a synthetic 440 Hz metronome beep to a local test receiver):

```bash
# Terminal 1 — Master clock & synthetic 440 Hz metronome broadcaster
cargo run --package sync_audio_engine --bin server

# Terminal 2 — Localhost sync client & audio playback
cargo run --package sync_audio_engine --bin client
```

---

## 🛠️ Tech Stack

| Layer | Windows Hub | Android Node | Shared Engine |
| :--- | :--- | :--- | :--- |
| **User Interface** | React 19 · TypeScript · Vite 7 | React 19 · TypeScript · Vite 7 | — |
| **App Shell** | Tauri 2 (Windows Desktop) | Tauri 2 (Android Mobile) | — |
| **Audio Subsystem** | Windows WASAPI Loopback | Cross-Platform Audio (`cpal` + Android JNI) | Cross-Platform Audio (CLI) |
| **Networking** | Async & Blocking UDP | Async & Blocking UDP | Async & Blocking UDP |
| **Binary Encoding** | Binary Serialization (`bincode`) | Binary Serialization (`bincode`) | Binary Serialization (`bincode`) |
| **Concurrency** | Bounded Channels & Atomics | Bounded Channels & Lock-Free Atomics | Mutex-Synchronized Buffer |

---

<div align="center">
<sub>Built with 🦀 Rust · Tauri 2 · WASAPI · cpal · Tokio</sub>
</div>
