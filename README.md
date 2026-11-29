<div align="center">

<h1>🔊 AudioSync</h1>

<p><strong>Sub-Millisecond Synchronized Multi-Room Audio Streaming over LAN</strong><br/>
Turn any Windows PC into a wireless audio hub and stream live desktop sound in tight sync to Android devices over Wi-Fi — no cables, no Bluetooth lag.</p>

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

**AudioSync** is a real-time multi-device audio distribution system built with **Rust** and **Tauri 2**. A **Windows Audio Hub** captures all live system sound (music, movies, games, or browser audio) via shared-mode loopback and streams microsecond-timed audio frames over UDP to one or more **Android Audio Nodes** on the same Wi-Fi network.

Unlike simple audio-streaming tools or Bluetooth, every mobile receiver continuously aligns its local clock to the Hub using an **NTP-style handshake paired with Ordinary Least Squares (OLS) linear regression**. This compensates for both **wireless latency** and **hardware clock skew** in real time so every speaker stays locked together.

### Key Highlights

| Capability | How AudioSync Delivers It |
| :--- | :--- |
| **System-Wide Audio Capture** | Captures all desktop playback cleanly using Windows shared-mode loopback |
| **Crack-Free Wi-Fi Framing** | Splits audio into compact **128-frame packets** (~1,048 bytes) beneath the 1,472-byte UDP MTU limit |
| **Continuous Drift Correction** | Tracks both clock offset and clock rate skew every **500 ms** over a rolling 60-sample window |
| **Lock-Free Audio Playback** | Real-time playback reads monotonic timers and atomic clock state with zero lock contention |
| **Self-Healing Capture Engine** | Automatically recovers from device switches, track changes, and temporary playback pauses |
| **Unified Wire Protocol** | Desktop hub, mobile receiver, and CLI tools share one strongly typed serialization engine |

---

## 🏗️ Architecture

```mermaid
flowchart TB
    subgraph HUB["🖥️ Windows Audio Hub"]
        direction LR
        CAP["System Loopback<br/>32-Bit Float Capture"]
        PACK["Packet Pacer<br/>128 Frames · +200 ms"]
        SEND["Unicast Sender<br/>UDP Port 8081"]
        TSRV["Precision Time Server<br/>UDP Port 8080"]
        CAP --> PACK --> SEND
    end

    subgraph ENGINE["📦 Shared Protocol Engine"]
        WIRE["Common Wire Format<br/>Timed Audio Frames & Sync Pings"]
    end

    subgraph NODE["📱 Android Audio Node"]
        direction LR
        RECV["Packet Receiver<br/>UDP Port 8081"]
        BUF["Reorder Buffer<br/>Sorted by Play Time"]
        OUT["🔊 Real-Time Output<br/>Lock-Free Speakers"]
        SYNC["Clock Sync & OLS<br/>Broadcast → Unicast"]
        RECV --> BUF --> OUT
    end

    SEND -- "Timed Audio (UDP :8081)" --> RECV
    TSRV <-- "Clock Handshake (UDP :8080)" --> SYNC
    SYNC -. "Atomic Clock Calibration" .-> OUT
    ENGINE -. "Shared Protocol Crate" .-> HUB
    ENGINE -. "Shared Protocol Crate" .-> NODE

    style HUB fill:#EFF6FF,stroke:#1E40AF,stroke-width:2px,color:#1E3A8A
    style ENGINE fill:#FFFBEB,stroke:#B45309,stroke-width:2px,color:#78350F
    style NODE fill:#ECFDF5,stroke:#047857,stroke-width:2px,color:#065F46

    style CAP fill:#1E40AF,stroke:#1E3A8A,stroke-width:2px,color:#FFFFFF
    style PACK fill:#1D4ED8,stroke:#1E40AF,stroke-width:2px,color:#FFFFFF
    style SEND fill:#0369A1,stroke:#075985,stroke-width:2px,color:#FFFFFF
    style TSRV fill:#0F766E,stroke:#115E59,stroke-width:2px,color:#FFFFFF
    style WIRE fill:#92400E,stroke:#78350F,stroke-width:2px,color:#FFFFFF
    style RECV fill:#047857,stroke:#065F46,stroke-width:2px,color:#FFFFFF
    style BUF fill:#065F46,stroke:#064E3B,stroke-width:2px,color:#FFFFFF
    style OUT fill:#166534,stroke:#14532D,stroke-width:2px,color:#FFFFFF
    style SYNC fill:#5B21B6,stroke:#4C1D95,stroke-width:2px,color:#FFFFFF
```

---

## 📊 Interactive Flowcharts

Click any section below to expand the step-by-step system flow.

<details>
<summary><strong>1. End-to-End Audio Streaming Pipeline (Hub → Mobile Speakers)</strong></summary>

```mermaid
flowchart TB
    SRC["🎵 Desktop Playback<br/>Windows Audio Mix"] --> PROD

    subgraph HUB_PIPE["Hub Processing Stages"]
        direction LR
        PROD["Capture Thread<br/>Event-Driven Loopback"]
        CONS["Pacing Thread<br/>128-Frame Datagrams"]
        PROD -- "Queue (64)" --> CONS
    end

    CONS -- "Unicast UDP (~1 KB on Port 8081)" --> NET

    subgraph NODE_PIPE["Mobile Processing Stages"]
        direction LR
        NET["Network Listener<br/>UDP Port 8081"]
        MGR["Buffer Manager<br/>Time-Ordered (Max 150)"]
        DAC["Output Callback<br/>Monotonic Sync Clock"]
        NET -- "Inbound (100)" --> MGR -- "Ready (100)" --> DAC
    end

    DAC --> HW["🔊 Mobile Speakers<br/>Hardware Audio DAC"]

    style HUB_PIPE fill:#FFF1F2,stroke:#BE123C,stroke-width:2px,color:#881337
    style NODE_PIPE fill:#F0FDFA,stroke:#0F766E,stroke-width:2px,color:#134E4A

    style SRC fill:#FEF3C7,stroke:#D97706,stroke-width:2px,color:#0F172A
    style PROD fill:#FFE4E6,stroke:#E11D48,stroke-width:2px,color:#0F172A
    style CONS fill:#FFEDD5,stroke:#EA580C,stroke-width:2px,color:#0F172A
    style NET fill:#E0E7FF,stroke:#4F46E5,stroke-width:2px,color:#0F172A
    style MGR fill:#E0F2FE,stroke:#0284C7,stroke-width:2px,color:#0F172A
    style DAC fill:#CCFBF1,stroke:#0D9488,stroke-width:2px,color:#0F172A
    style HW fill:#DCFCE7,stroke:#16A34A,stroke-width:2px,color:#0F172A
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
        Note over MBE,HBE: Phase 1 — LAN Broadcast Discovery (50 Pings @ 20 ms)
        loop Up to 50 Exchanges
            MBE->>HBE: Broadcast Ping (Client Send Time)
            HBE->>HUI: Update Active Client List
            HBE-->>MBE: Unicast Pong (Hub Receive & Send Times)
            Note right of MBE: Save Hub IP on first reply<br/>Measure round-trip time & offset
        end
        Note over MBE: Require ≥ 10 valid replies<br/>Lock initial offset mean
        MBE->>MUI: Status → "LOCKED TO HUB"
    end

    rect rgba(16, 185, 129, 0.12)
        Note over MBE,HBE: Phase 2 — Unicast Drift Refinement (Every 500 ms)
        loop While Connected
            MBE->>HBE: Unicast Ping → Discovered Hub IP
            HBE-->>MBE: Unicast Pong
            alt Round-Trip Time under 150 ms
                Note right of MBE: Update 60-sample rolling window<br/>Solve OLS fit → publish skew & offset
                MBE->>MUI: Status → "ACTIVE SYNC" + Telemetry
            else Latency Spike (150 ms or higher)
                Note right of MBE: Discard outlier sample
            end
        end
    end
```

</details>

<details>
<summary><strong>3. Hub Audio Capture & Self-Healing Recovery Lifecycle</strong></summary>

```mermaid
flowchart TD
    START(["Click START AUDIO BROADCAST"]) --> CHECK{"Already<br/>Broadcasting?"}
    CHECK -- "Yes" --> KEEP["Keep Existing Stream<br/>Return Running Status"]
    CHECK -- "No" --> OUTER["Device Recovery Loop<br/>Open Playback Device"]

    OUTER --> FMT{"32-Bit Float<br/>Format Ready?"}
    FMT -- "No / Busy" --> WAIT["Sleep 500 ms<br/>Retry Device"] --> OUTER
    FMT -- "Yes" --> INIT["Start Loopback Stream<br/>Attach Event Handle"]

    INIT -- "Failed" --> WAIT
    INIT -- "Active" --> INNER["Capture Loop<br/>Wait 100 ms Event"]

    INNER --> READ{"Read Audio<br/>Frames"}
    READ -- "0 Frames" --> INNER
    READ -- "Timeout / Swap" --> RESET["Stop Stream Cleanly<br/>Pause 200 ms"] --> OUTER
    READ -- "Frames > 0" --> SILENT{"Audio Output<br/>Silent?"}

    SILENT -- "Yes" --> ZERO["Send Zeroed Frame<br/>Keep Timeline Alive"]
    SILENT -- "No" --> PCM["Decode Live Samples<br/>Send to Pacer"]

    ZERO --> INNER
    PCM --> INNER

    style START fill:#1E40AF,stroke:#1E3A8A,stroke-width:2px,color:#FFFFFF
    style CHECK fill:#5B21B6,stroke:#4C1D95,stroke-width:2px,color:#FFFFFF
    style KEEP fill:#334155,stroke:#1E293B,stroke-width:2px,color:#FFFFFF
    style OUTER fill:#0369A1,stroke:#075985,stroke-width:2px,color:#FFFFFF
    style FMT fill:#92400E,stroke:#78350F,stroke-width:2px,color:#FFFFFF
    style WAIT fill:#991B1B,stroke:#7F1D1D,stroke-width:2px,color:#FFFFFF
    style INIT fill:#0F766E,stroke:#115E59,stroke-width:2px,color:#FFFFFF
    style INNER fill:#065F46,stroke:#064E3B,stroke-width:2px,color:#FFFFFF
    style READ fill:#3730A3,stroke:#312E81,stroke-width:2px,color:#FFFFFF
    style RESET fill:#9A3412,stroke:#7C2D12,stroke-width:2px,color:#FFFFFF
    style SILENT fill:#6B21A8,stroke:#581C87,stroke-width:2px,color:#FFFFFF
    style ZERO fill:#475569,stroke:#334155,stroke-width:2px,color:#FFFFFF
    style PCM fill:#166534,stroke:#14532D,stroke-width:2px,color:#FFFFFF
```

</details>

<details>
<summary><strong>4. Mobile Real-Time Playback Decision Tree</strong></summary>

```mermaid
flowchart TD
    WAKE(["Audio Callback Triggered"]) --> CONN{"Connected<br/>to Hub?"}
    CONN -- "No" --> MUTE_A["Output Silence<br/>Idle State"] --> DONE(["Return to Audio DAC"])
    CONN -- "Yes" --> DRAIN["Drain Ready Queue<br/>Cap at 100 Packets"]

    DRAIN --> CLOCK["Compute Master Clock<br/>Monotonic + Calibration"]
    CLOCK --> LATE{"Packet Over<br/>40 ms Late?"}

    LATE -- "Yes" --> DROP["Discard Stale Packet<br/>Prevent Lag"] --> LATE
    LATE -- "No" --> EARLY{"Empty or Over<br/>10 ms Early?"}

    EARLY -- "Yes" --> MUTE_B["Output Silence<br/>Hold Exact Timing"] --> DONE
    EARLY -- "No" --> PLAY["Feed Hardware DAC<br/>32-Bit Float / 16-Bit PCM"] --> DONE

    style WAKE fill:#F3E8FF,stroke:#7E22CE,stroke-width:2px,color:#0F172A
    style CONN fill:#E0E7FF,stroke:#4338CA,stroke-width:2px,color:#0F172A
    style MUTE_A fill:#F1F5F9,stroke:#64748B,stroke-width:2px,color:#0F172A
    style DRAIN fill:#E0F2FE,stroke:#0284C7,stroke-width:2px,color:#0F172A
    style CLOCK fill:#CCFBF1,stroke:#0F766E,stroke-width:2px,color:#0F172A
    style LATE fill:#FEF3C7,stroke:#D97706,stroke-width:2px,color:#0F172A
    style DROP fill:#FEE2E2,stroke:#DC2626,stroke-width:2px,color:#0F172A
    style EARLY fill:#FCE7F3,stroke:#DB2777,stroke-width:2px,color:#0F172A
    style MUTE_B fill:#FFEDD5,stroke:#EA580C,stroke-width:2px,color:#0F172A
    style PLAY fill:#DCFCE7,stroke:#16A34A,stroke-width:2px,color:#0F172A
    style DONE fill:#E2E8F0,stroke:#475569,stroke-width:2px,color:#0F172A
```

</details>

---

## 🔬 Engineering Deep Dive

<details>
<summary><strong>⏱️ Time Synchronization Math (NTP + OLS Linear Regression)</strong></summary>

Each ping–pong exchange measures four microsecond timestamps — mobile send ($t_1$), hub receive ($t_2$), hub send ($t_3$), and mobile receive ($t_4$) — to isolate true round-trip delay and clock offset:

$$\text{RTT} = (t_4 - t_1) - (t_3 - t_2)$$

$$\text{Offset} = \frac{(t_2 - t_1) + (t_3 - t_4)}{2}$$

During ongoing playback, the mobile node maintains a **60-sample rolling window** (~30 seconds of history), rejects Wi-Fi latency spikes ($\text{RTT} \ge 150\text{ ms}$), and solves an **Ordinary Least Squares** linear fit:

$$\text{Master Time} = \text{Local Time} + \theta + (\alpha - 1) \cdot (\text{Local Time} - t_0)$$

- **Clock Skew ($\alpha$):** Compensates for crystal oscillator speed differences between PC and phone hardware ($\approx 1.0000000$).
- **Base Offset ($\theta$):** Aligns the microsecond baseline between both devices.
- **Lock-Free Updates:** Computed calibration parameters are published atomically so the real-time audio callback never stalls waiting on a mutex.

</details>

<details>
<summary><strong>📦 Zero-Fragmentation Packet Design</strong></summary>

Every audio datagram is sized carefully for wireless reliability:

- **128 stereo frames per packet** at 32-bit float = **1,024 bytes** of raw audio data (+ ~24 bytes of binary header overhead = **~1,048 bytes total**).
- Staying cleanly beneath the **1,472-byte** standard Ethernet/Wi-Fi UDP payload limit guarantees **zero IP fragmentation** — eliminating silent packet drops and audio crackling caused by lost fragments.
- Each packet schedules playback **200 ms ahead** of capture time, giving receivers enough headroom to reorder packets, absorb wireless jitter, and play simultaneously across devices.

</details>

<details>
<summary><strong>📱 Mobile Audio Driver & Network Efficiency</strong></summary>

- **Native Android Context Initialization:** On startup, the mobile backend attaches to the Android runtime and initializes the application context required for low-latency native audio streams (`AAudio` / `Oboe`), plus NDK linkage safeguards for Android builds.
- **Broadcast-Once Discovery, Unicast Keepalive:** The phone only broadcasts on `255.255.255.255` during initial Hub discovery; once the Hub responds, all 500 ms sync pings switch strictly to **unicast** to avoid flooding the Wi-Fi network.
- **Hardware Format Flexibility:** Automatically adapts to either **32-bit float** or **16-bit integer** hardware output streams depending on the Android device's audio driver.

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
