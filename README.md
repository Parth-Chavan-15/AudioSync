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

AudioSync splits responsibilities cleanly into three modules: a **Windows Hub** that captures audio and serves master time, an **Android Node** that synchronizes its clock and schedules playback, and a **Shared Protocol Engine** that keeps packet framing identical across both.

```mermaid
flowchart LR
    subgraph HUB["🖥️ Windows Audio Hub"]
        direction TB
        CAP["Audio Loopback<br/>32-Bit Capture"]
        SEND["Pacer & Sender<br/>128 Frames · :8081"]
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
flowchart TB
    subgraph HUB_PIPE["Hub Processing Stages"]
        direction LR
        SRC["🎵 Desktop Audio<br/>Windows Mix"]
        PROD["Capture Thread<br/>Event Loopback"]
        CONS["Pacing Thread<br/>128-Frame Packets"]
        SRC --> PROD --> CONS
    end

    subgraph NODE_PIPE["Mobile Processing Stages"]
        direction LR
        NET["UDP Listener<br/>Port :8081"]
        MGR["Buffer Manager<br/>Time-Ordered Queue"]
        DAC["Output Callback<br/>Monotonic Clock"]
        NET --> MGR --> DAC
    end

    SPK(["🔊 Synchronized Mobile Speakers"])

    HUB_PIPE -- "Unicast UDP (~1 KB on :8081)" --> NODE_PIPE --> SPK

    style HUB_PIPE fill:#F43F5E,fill-opacity:0.12,stroke:#F43F5E,stroke-width:2px
    style NODE_PIPE fill:#14B8A6,fill-opacity:0.12,stroke:#14B8A6,stroke-width:2px

    style SRC fill:#B45309,stroke:#FBBF24,stroke-width:2px,color:#FFFFFF
    style PROD fill:#BE123C,stroke:#FB7185,stroke-width:2px,color:#FFFFFF
    style CONS fill:#C2410C,stroke:#FB923C,stroke-width:2px,color:#FFFFFF
    style NET fill:#4338CA,stroke:#818CF8,stroke-width:2px,color:#FFFFFF
    style MGR fill:#0E7490,stroke:#22D3EE,stroke-width:2px,color:#FFFFFF
    style DAC fill:#047857,stroke:#34D399,stroke-width:2px,color:#FFFFFF
    style SPK fill:#166534,stroke:#4ADE80,stroke-width:2px,color:#FFFFFF
```

</details>

<details>
<summary><strong>2. Clock Discovery, OLS Regression & Keepalive Sequence</strong></summary>

```mermaid
sequenceDiagram
    autonumber
    participant M as 📱 Mobile Node
    participant H as 🖥️ Windows Hub
    participant UI as 📊 Live Dashboards

    rect rgba(59, 130, 246, 0.12)
        Note over M,H: Phase 1 — LAN Discovery (50 Pings @ 20 ms)
        M->>H: Broadcast Sync Pings
        H->>UI: Show Node IP Active
        H-->>M: Unicast Pongs (t2, t3)
        M->>UI: ≥ 10 Replies → "LOCKED TO HUB"
    end

    rect rgba(16, 185, 129, 0.12)
        Note over M,H: Phase 2 — Unicast Drift Sync (Every 500 ms)
        loop While Connected
            M->>H: Unicast Ping → Hub IP
            H-->>M: Unicast Pong
            alt Latency under 150 ms
                M->>UI: OLS Fit → "ACTIVE SYNC" (Skew, Offset, RTT)
            else Spike ≥ 150 ms
                Note right of M: Discard outlier sample
            end
        end
    end
```

</details>

<details>
<summary><strong>3. Hub Audio Capture & Self-Healing Recovery Lifecycle</strong></summary>

```mermaid
flowchart TD
    START(["Start Broadcast"]) --> OUTER["Open Playback Device<br/>Verify 32-Bit Float"]
    OUTER -- "Unavailable" --> WAIT["Sleep 500 ms<br/>Retry Device"] --> OUTER
    OUTER -- "Ready" --> INNER["Event Capture Loop<br/>100 ms Timeout"]

    INNER -- "Timeout / Swap" --> RESET["Reset Stream<br/>Pause 200 ms"] --> OUTER
    INNER -- "Audio Ready" --> SIL{"System<br/>Silent?"}

    SIL -- "No" --> PCM["Forward Samples<br/>Live Audio"]
    SIL -- "Yes" --> ZERO["Send Zero Buffer<br/>Keep Timeline"]

    PCM --> NEXT(["Send to Pacer & Loop"])
    ZERO --> NEXT

    style START fill:#1E40AF,stroke:#60A5FA,stroke-width:2px,color:#FFFFFF
    style OUTER fill:#0369A1,stroke:#38BDF8,stroke-width:2px,color:#FFFFFF
    style WAIT fill:#991B1B,stroke:#F87171,stroke-width:2px,color:#FFFFFF
    style INNER fill:#0F766E,stroke:#2DD4BF,stroke-width:2px,color:#FFFFFF
    style RESET fill:#9A3412,stroke:#FB923C,stroke-width:2px,color:#FFFFFF
    style SIL fill:#5B21B6,stroke:#A78BFA,stroke-width:2px,color:#FFFFFF
    style PCM fill:#166534,stroke:#4ADE80,stroke-width:2px,color:#FFFFFF
    style ZERO fill:#334155,stroke:#94A3B8,stroke-width:2px,color:#FFFFFF
    style NEXT fill:#1D4ED8,stroke:#60A5FA,stroke-width:2px,color:#FFFFFF
```

</details>

<details>
<summary><strong>4. Mobile Real-Time Playback Decision Tree</strong></summary>

```mermaid
flowchart TD
    WAKE(["Audio Callback"]) --> CONN{"Connected?"}
    CONN -- "No" --> MUTE_A["Output Silence<br/>Idle Mode"] --> DONE(["Return Buffer to DAC"])
    CONN -- "Yes" --> SYNC["Read Sync Clock<br/>& Ready Queue"]

    SYNC --> CHK{"Packet<br/>Timing?"}
    CHK -- "Over 40 ms Late" --> DROP["Discard Packet<br/>Avoid Lag"] --> CHK
    CHK -- "On Time" --> PLAY["Feed Audio Samples<br/>32-Bit / 16-Bit"] --> DONE
    CHK -- "Over 10 ms Early" --> MUTE_B["Output Silence<br/>Hold Window"] --> DONE

    style WAKE fill:#6B21A8,stroke:#C084FC,stroke-width:2px,color:#FFFFFF
    style CONN fill:#3730A3,stroke:#818CF8,stroke-width:2px,color:#FFFFFF
    style MUTE_A fill:#334155,stroke:#94A3B8,stroke-width:2px,color:#FFFFFF
    style SYNC fill:#0E7490,stroke:#22D3EE,stroke-width:2px,color:#FFFFFF
    style CHK fill:#B45309,stroke:#FBBF24,stroke-width:2px,color:#FFFFFF
    style DROP fill:#BE123C,stroke:#FB7185,stroke-width:2px,color:#FFFFFF
    style PLAY fill:#059669,stroke:#34D399,stroke-width:2px,color:#FFFFFF
    style MUTE_B fill:#C2410C,stroke:#FB923C,stroke-width:2px,color:#FFFFFF
    style DONE fill:#1E293B,stroke:#64748B,stroke-width:2px,color:#FFFFFF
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
