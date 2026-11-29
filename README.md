<div align="center">

<h1>🔊 AudioSync</h1>

<p><strong>Low-Latency, Synchronized Multi-Room Audio Streaming over LAN</strong><br/>
Capture system audio on Windows and stream it in tight sync to Android devices over Wi-Fi — no cables, no Bluetooth lag.</p>

![Rust](https://img.shields.io/badge/Rust-2021-CE422B?style=for-the-badge&logo=rust&logoColor=white)
![Tauri](https://img.shields.io/badge/Tauri_2-24C8D8?style=for-the-badge&logo=tauri&logoColor=white)
![React](https://img.shields.io/badge/React_19-20232A?style=for-the-badge&logo=react&logoColor=61DAFB)
![TypeScript](https://img.shields.io/badge/TypeScript-3178C6?style=for-the-badge&logo=typescript&logoColor=white)
![Windows](https://img.shields.io/badge/Windows-WASAPI-0078D6?style=for-the-badge&logo=windows&logoColor=white)
![Android](https://img.shields.io/badge/Android-cpal-3DDC84?style=for-the-badge&logo=android&logoColor=white)

[Overview](#-overview) · [Architecture](#-architecture) · [Expandable Flowcharts](#-interactive-system-flowcharts) · [Deep Dive](#-engineering-deep-dive) · [Workspace Layout](#-workspace-layout) · [Quick Start](#-quick-start)

</div>

---

## ✨ Overview

**AudioSync** turns a Windows PC into a master **Audio Hub** that captures live desktop audio via **WASAPI Loopback** and broadcasts microsecond-timestamped PCM frames over UDP to **Audio Node** mobile receivers on the same local network.

Instead of relying on naive buffering or Bluetooth, every node continuously synchronizes its clock against the Hub using an **NTP-style handshake + Ordinary Least Squares (OLS) linear regression**, compensating for both **network latency** and **hardware clock skew** in real time.

### Why AudioSync?

| Feature | How It Works |
| :--- | :--- |
| **Zero-Wire System Capture** | Captures any Windows audio (Spotify, browser, games, DAW) via `wasapi` shared-mode loopback |
| **Sub-MTU Wi-Fi Packets** | Packs **128 frames** per UDP datagram (~1,048 bytes) — stays below the 1,472-byte MTU to avoid Wi-Fi fragmentation & crackling |
| **Clock Skew & Drift Compensation** | 60-point rolling **OLS linear regression** tracks both offset ($\theta$) and drift ($\alpha$) every 500 ms |
| **Lock-Free Real-Time Playback** | Audio callback uses monotonic `Instant` + `AtomicU64` clock reads — zero mutexes or `SystemTime` syscalls in the RT audio thread |
| **Auto-Recovering Capture** | Double-loop WASAPI engine automatically rebuilds streams on device switches, song transitions, or audio stalls |
| **Shared Wire Protocol** | Single `sync_audio_engine` crate guarantees identical `bincode` packet layouts across Hub, Node, and CLI tools |

---

## 🏗️ Architecture

```mermaid
flowchart LR
    subgraph HUB["🖥️ Audio Hub (Windows Desktop)"]
        direction TB
        WASAPI["WASAPI Loopback<br/>32-bit Float Capture"]
        PACER["Pacing & Chunker<br/>128 frames · +200 ms target_play_time"]
        TS["Time Server<br/>Tokio UDP :8080"]
        SENDER["Unicast UDP Sender<br/>Active Nodes :8081"]
        WASAPI --> PACER --> SENDER
    end

    subgraph ENGINE["📦 sync_audio_engine"]
        PROTO["protocol.rs<br/>AudioPacket · SyncPing · SyncPong"]
    end

    subgraph NODE["📱 Audio Node (Android Mobile)"]
        direction TB
        NTPC["NTP Client & OLS Sync<br/>Broadcast Discovery → Unicast Keepalive"]
        NET["Network Listener<br/>UDP :8081"]
        BM["Buffer Manager<br/>BTreeMap sorted by target_play_time"]
        RT["RT Audio Callback (cpal)<br/>F32 / I16 · Lock-free Atomic Clock"]
        SPK["🔊 Speaker Output"]
        NET --> BM --> RT --> SPK
    end

    SENDER -- "AudioPacket (bincode / UDP)" --> NET
    TS <-- "SyncPing / SyncPong (UDP)" --> NTPC
    NTPC -. "AtomicU64 (t0, α, θ)" .-> RT
    ENGINE -. "workspace dependency" .-> HUB
    ENGINE -. "workspace dependency" .-> NODE
```

---

## 📊 Interactive System Flowcharts

Click any section below to expand the detailed flowchart.

<details>
<summary><strong>1. End-to-End Audio Capture, Pacing & Playback Pipeline</strong></summary>

```mermaid
flowchart LR
    SYS["🎵 Windows System Audio"] --> PROD

    subgraph HUB_THREADS["Hub Backend Threads"]
        PROD["Producer Thread<br/>WASAPI Event-Driven Loopback<br/>Silent-flag zeroing & Auto-Recovery"]
        CONS["Consumer / Pacing Thread<br/>Tracks frame timeline & 5 s client TTL<br/>Chunks into 128-frame AudioPackets"]
        PROD -- "crossbeam bounded(64)" --> CONS
    end

    CONS -- "bincode UDP unicast<br/>to known clients :8081" --> T2

    subgraph NODE_THREADS["Node Backend Threads"]
        T2["Thread 2: Network Listener<br/>std::net::UdpSocket :8081<br/>100 ms read timeout"]
        T3["Thread 3: Buffer Manager<br/>BTreeMap keyed by target_play_time<br/>Drops >40 ms stale · cap 150 packets"]
        T1["Thread 1: RT Audio Callback (cpal)<br/>VecDeque(100) · Monotonic Instant clock<br/>Outputs silence if >10 ms early"]
        T2 -- "raw_tx bounded(100)" --> T3
        T3 -- "ready_tx bounded(100)<br/>when play_time ≤ master_now + 50 ms" --> T1
    end

    T1 --> DAC["🔊 Android Hardware DAC"]
```

</details>

<details>
<summary><strong>2. Clock Discovery, OLS Regression & Keepalive Sequence</strong></summary>

```mermaid
sequenceDiagram
    autonumber
    participant UI as 📱 Node UI (React)
    participant N as 📱 Node Backend
    participant H as 🖥️ Hub (:8080)
    participant HUI as 🖥️ Hub UI (React)

    UI->>N: User taps "CONNECT & SYNC"
    Note over N,H: Phase 1 — LAN Discovery & Initial Calibration (50 pings @ 20 ms)
    loop 50 iterations
        N->>H: Broadcast SyncPing { client_send_time: t1 } → 255.255.255.255:8080
        H->>HUI: emit "client-ping" { ip, last_seen }
        H-->>N: Unicast SyncPong { t1, master_recv_time: t2, master_send_time: t3 }
        Note right of N: Record server_ip from first response<br/>RTT = (t4 − t1) − (t3 − t2)<br/>offset = ((t2 − t1) + (t3 − t4)) / 2
    end

    Note over N: Require ≥ 10 responses<br/>Initial lock: α = 1.0, θ = mean(offset)
    N->>UI: emit "sync-update" (LOCKED TO HUB: server_ip)

    Note over N,H: Phase 2 — Continuous Unicast Refinement (every 500 ms)
    loop While connected
        N->>H: Unicast SyncPing → server_ip:8080
        H-->>N: SyncPong
        alt RTT < 150 ms (spike rejection)
            Note right of N: Push to 60-point rolling window (~30 s)<br/>Fit OLS regression: m = slope, b = intercept<br/>α = 1.0 + m, θ = b<br/>Atomic store → ClockState (t0, α, θ)
            N->>UI: emit "sync-update" (ACTIVE SYNC, α, θ, latency)
        else RTT ≥ 150 ms
            Note right of N: Discard outlier to keep regression stable
        end
    end
```

</details>

<details>
<summary><strong>3. Hub WASAPI Capture & Auto-Recovery State Machine</strong></summary>

```mermaid
flowchart TD
    START(["START AUDIO BROADCAST"]) --> CAS{"Compare-Exchange<br/>is_broadcasting: false → true"}
    CAS -- "Already running" --> RET["Return status message"]
    CAS -- "Acquired" --> OUTER["Outer Recovery Loop<br/>Get default Render Device & IAudioClient"]

    OUTER --> CHECK{"32-bit Float<br/>Mix Format?"}
    CHECK -- "No / Device Error" --> WAIT1["Sleep 500 ms & Retry"] --> OUTER
    CHECK -- "Yes" --> INIT["Initialize WASAPI Loopback<br/>Event handle + Start Stream"]

    INIT -- "Error" --> WAIT1
    INIT -- "Started" --> INNER["Inner Capture Loop<br/>h_event.wait_for_event(100 ms)"]

    INNER --> READ{"read_from_device()"}
    READ -- "0 frames" --> INNER
    READ -- "Err / Timeout" --> DROP["StreamGuard Drop → stop_stream()<br/>Sleep 200 ms"] --> OUTER
    READ -- "Frames > 0" --> SILENT{"flags.silent == true?"}

    SILENT -- "Yes" --> ZEROS["Send pre-allocated zero vec<br/>(keeps stream alive during silence)"]
    SILENT -- "No" --> PCM["Convert bytes → f32 samples<br/>Send via audio_tx.try_send()"]

    ZEROS --> INNER
    PCM --> INNER
```

</details>

<details>
<summary><strong>4. Node Real-Time Audio Callback Decision Tree</strong></summary>

```mermaid
flowchart TD
    CB(["cpal Audio Callback Invoked"]) --> CONN{"is_connected == true?"}
    CONN -- "No" --> MUTE1["Fill output buffer with silence (0)"] --> END(["Return to DAC"])
    CONN -- "Yes" --> DRAIN["Drain ready_rx → VecDeque (max 100)"]

    DRAIN --> TIME["Read monotonic Instant + atomic ClockState<br/>master_now = local + θ + (α − 1)(local − t0)"]
    TIME --> STALE{"Front packet<br/>target_play_time < master_now − 40 ms?"}

    STALE -- "Yes" --> POP["Discard stale packet"] --> STALE
    STALE -- "No" --> EMPTY{"Queue empty or<br/>master_now < target_play_time − 10 ms?"}

    EMPTY -- "Yes (Wait)" --> MUTE2["Fill output buffer with silence (0)"] --> END
    EMPTY -- "No (On Time)" --> COPY["Copy samples to DAC buffer<br/>(F32 direct copy or I16 clamped scale)"] --> END
```

</details>

---

## 🔬 Engineering Deep Dive

<details>
<summary><strong>⏱️ Time Synchronization Math (NTP + OLS Regression)</strong></summary>

AudioSync maps each Node's local clock to the Hub's master microsecond clock using four timestamps per ping–pong exchange (`t1` node send, `t2` hub recv, `t3` hub send, `t4` node recv):

$$\text{RTT} = (t_4 - t_1) - (t_3 - t_2)$$

$$\text{offset} = \frac{(t_2 - t_1) + (t_3 - t_4)}{2}$$

Over a **60-sample rolling window** (with RTT spikes $\ge 150\text{ ms}$ rejected and $x$ shifted by $t_{0,\text{reg}}$ to preserve `f64` precision), the Node fits an **Ordinary Least Squares** line:

$$\text{master\_time} = \text{local\_time} + \theta + (\alpha - 1) \cdot (\text{local\_time} - t_0)$$

- **$\alpha$ (Clock Skew):** Rate ratio between Node and Hub oscillators ($\approx 1.0000000$).
- **$\theta$ (Base Offset):** Microsecond offset between epochs.
- **Lock-Free Handoff:** `ClockState` stores `t0`, `alpha`, and `theta` as `AtomicU64` bitfields (`Acquire`/`Release`) so the real-time audio callback never contends on a lock.

</details>

<details>
<summary><strong>📦 Wire Protocol & Sub-MTU Packet Sizing</strong></summary>

All binaries share the exact same serialization types defined in `sync_audio_engine/src/protocol.rs`:

```rust
pub struct SyncPing {
    pub client_send_time: u64,
}

pub struct SyncPong {
    pub client_send_time: u64,
    pub master_recv_time: u64,
    pub master_send_time: u64,
}

pub struct AudioPacket {
    pub sequence_number: u64,
    pub target_play_time: u64,
    pub samples: Vec<f32>,
}
```

- **128 frames per packet** (`MAX_FRAMES_PER_PACKET = 128`) $\times$ 2 channels $\times$ 4 bytes = **1,024 bytes** PCM payload (+ ~24 bytes `bincode` metadata $\approx$ **1,048 bytes**).
- Keeps every UDP datagram well under the **1,472-byte** Ethernet/Wi-Fi payload limit so packets never fragment across the LAN.
- Each packet schedules playback **`+200 ms`** ahead of capture time, giving the Node's buffer manager and jitter queue headroom without perceptible lag.

</details>

<details>
<summary><strong>📱 Android Integration Notes</strong></summary>

- **`JNI_OnLoad` + `ndk-context`:** Initializes the Android `Application` context at library load so `cpal`'s AAudio/Oboe backend can query hardware output streams cleanly.
- **NDK Linkage Guards:** Provides `__cxa_pure_virtual` and `__gxx_personality_v0` symbols on `target_os = "android"` for safe native audio linking.
- **Unicast Keepalive:** Discovery uses LAN broadcast (`255.255.255.255:8080`), then immediately pins `hub_addr` to `{server_ip}:8080` for all 500 ms keepalive pings.

</details>

---

## 📂 Workspace Layout

```text
AudioSync/                             # Cargo workspace root (resolver = "2")
├── Cargo.toml                         # Shared workspace manifest
│
├── sync_audio_engine/                 # Shared Rust protocol & CLI test tools
│   ├── Cargo.toml
│   └── src/
│       ├── lib.rs                     # Exports protocol module
│       ├── protocol.rs                # AudioPacket, SyncPing, SyncPong
│       └── bin/
│           ├── server.rs              # Standalone 440 Hz metronome test broadcaster
│           └── client.rs              # Standalone localhost test receiver
│
├── audio_hub/                         # Windows Tauri 2 desktop transmitter
│   ├── package.json                   # React 19 + TypeScript + Vite 7 + Tauri 2
│   ├── src/App.tsx                    # Hub UI (broadcast toggle & active nodes list)
│   └── src-tauri/
│       ├── Cargo.toml                 # wasapi 0.14, tokio, bincode, crossbeam-channel
│       ├── tauri.conf.json
│       └── src/main.rs                # WASAPI loopback capture, pacing, UDP :8080/:8081
│
└── audio_node_mobile/                 # Android Tauri 2 mobile receiver
    ├── package.json                   # React 19 + TypeScript + Vite 7 + Tauri 2
    ├── src/App.tsx                    # Node UI (connect toggle & α / θ / RTT telemetry)
    └── src-tauri/
        ├── Cargo.toml                 # cpal 0.15.3, tokio, bincode, jni, ndk-context
        ├── capabilities/default.json  # Enables core:event:default for live telemetry
        ├── gen/android/               # Tauri-generated Android Gradle project
        └── src/lib.rs                 # Clock sync, jitter buffer, cpal output, JNI_OnLoad
```

---

## 🚀 Quick Start

### Prerequisites

| Tool / SDK | Hub (Windows) | Node (Android) | CLI Tools |
| :--- | :---: | :---: | :---: |
| **Rust Toolchain** (`rustup`, stable) | ✅ | ✅ | ✅ |
| **Node.js** ($\ge 18$) & `npm` | ✅ | ✅ | — |
| **Windows 10 / 11** (WASAPI loopback) | ✅ | — | — |
| **Android SDK + NDK** (`ANDROID_HOME`, `NDK_HOME`) | — | ✅ | — |
| **Rust Android Target** (`aarch64-linux-android`) | — | ✅ | — |

```bash
# Install Android target if building audio_node_mobile
rustup target add aarch64-linux-android
```

### 1️⃣ Start the Hub (Windows)

```bash
cd audio_hub
npm install
npm run tauri dev
```

1. Start playing any audio on your Windows PC (32-bit float default mix format).
2. Click **`START AUDIO BROADCAST`** in the **Master Audio Hub** window.
3. The Hub binds **UDP `:8080`** (time sync) and sends unicast audio to connected nodes on **UDP `:8081`**.

> [!TIP]
> If Windows Firewall prompts when launching `audio_hub`, allow access on **Private networks** so Android devices on your Wi-Fi can reach UDP ports `8080` and `8081`.

### 2️⃣ Start the Node (Android)

Connect an Android phone via USB (with USB debugging enabled) on the **same Wi-Fi network** as your PC:

```bash
cd audio_node_mobile
npm install
npm run tauri android dev
```

1. Tap **`CONNECT & SYNC`** in the **Audio Node** app.
2. Wait ~1 second while initial calibration runs (`Calibrating Initial Sync (0/50)...`).
3. Once telemetry switches to **`LOCKED TO HUB: <IP>`** → **`ACTIVE SYNC`**, audio begins playing in sync and the Node's IP appears as **`● SYNCED`** on the Hub dashboard.

### 3️⃣ Standalone Protocol Test CLI (No Mobile Device Required)

Test the sync math and UDP audio pipeline locally on a single machine using the synthetic 440 Hz metronome server (`255.255.255.255:8081`) and localhost client (`127.0.0.1:8080`):

```bash
# Terminal 1 — Master Clock & 440 Hz Metronome Server
cargo run --package sync_audio_engine --bin server

# Terminal 2 — Sync Client & Local Audio Output
cargo run --package sync_audio_engine --bin client
```

---

## 🛠️ Tech Stack

| Layer | Hub (`audio_hub`) | Node (`audio_node_mobile`) | Shared (`sync_audio_engine`) |
| :--- | :--- | :--- | :--- |
| **Frontend** | React 19 · TypeScript · Vite 7 | React 19 · TypeScript · Vite 7 | — |
| **App Framework** | Tauri 2 (Desktop) | Tauri 2 (Android Mobile) | — |
| **Audio Engine** | `wasapi 0.14` (Loopback) | `cpal 0.15.3` (AAudio / Oboe via JNI) | `cpal 0.15.3` (CLI only) |
| **Networking** | `tokio` Async UDP + `std::net` | `tokio` Async UDP + `std::net` | `tokio` + `std::net` |
| **Serialization** | `bincode 1.3` + `serde` | `bincode 1.3` + `serde` | `bincode 1.3` + `serde` |
| **Concurrency** | `crossbeam-channel` + `std::sync` | `crossbeam-channel` + `AtomicU64` | `std::sync::Mutex` |

---

<div align="center">
<sub>Built with 🦀 Rust · Tauri 2 · WASAPI · cpal · Tokio</sub>
</div>
