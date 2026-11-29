# AudioSync

A **low‑latency, synchronized multi‑room audio system** built with **Rust + Tauri**. It captures system audio on Windows, streams it over UDP, and plays it back on Android devices with sub‑millisecond sync.

---

## 📐 Architecture

```mermaid
flowchart LR
    subgraph Hub["audio_hub (Windows desktop)"]
        A[WASAPI Loopback Capture]
        B[NTP Time Server :8080]
        C[UDP Audio Broadcast :8081]
    end
    subgraph Node["audio_node_mobile (Android)"]
        D[UDP Audio Receiver]
        E[cpal Output]
        F[NTP Client :8080]
    end
    A -->|audio frames| C
    C -->|unicast UDP| D
    D -->|playback| E
    B -->|sync ping/pong| F
    F -->|offset estimate| D
```

| Component | Purpose |
|-----------|---------|
| `audio_hub/` | Windows Tauri desktop app – captures system audio via WASAPI loopback and broadcasts it. |
| `audio_node_mobile/` | Android Tauri app – receives audio over UDP and plays it in perfect sync. |
| `sync_audio_engine/` | Shared Rust library – defines the wire‑protocol (`AudioPacket`, `SyncPing`, `SyncPong`) and includes handy CLI test tools. |

---

## ⚙️ How it works

1. **Hub** launches a WASAPI loopback capture on the Windows PC that is playing music.
2. **Node(s)** continuously ping the Hub's NTP‑style time server on port **8080**.
3. Clock offset is estimated using **Ordinary Least Squares (OLS)** over the first 50 samples, then refined with a **60‑point rolling window** every **500 ms**.
4. The Hub packages audio into **128‑frame UDP packets** (≈ 1 KB) with a **microsecond‑precise `target_play_time`** timestamp.
5. The Node's real‑time callback reads the atomic clock state and emits each packet **exactly when** its `target_play_time` arrives, guaranteeing sub‑millisecond synchronization.

---

## 📂 Repository layout (Cargo workspace)

```text
AudioSync/
├─ Cargo.toml                # Workspace definition
├─ audio_hub/
│   ├─ src/                 # React/TS UI
│   └─ src-tauri/           # Rust backend (WASAPI + UDP sender)
├─ audio_node_mobile/
│   ├─ src/                 # React/TS UI
│   └─ src-tauri/           # Rust backend (cpal + UDP receiver)
└─ sync_audio_engine/
    └─ src/
        ├─ lib.rs           # Re‑exports protocol module
        ├─ protocol.rs      # Shared structs (AudioPacket, SyncPing, SyncPong)
        └─ bin/             # Stand‑alone server & client CLIs
```

---

## 🚀 Running the projects

### Hub (Windows)
```bash
cd audio_hub
npm install          # install UI deps
npm run tauri dev     # launch the Tauri desktop app (debug mode)
```

### Node (Android)
```bash
cd audio_node_mobile
npm install          # install UI deps
npm run tauri android dev   # builds and runs on a connected Android device/emulator
```

### Stand‑alone test CLI (optional)
```bash
cd sync_audio_engine
cargo run --bin server   # terminal 1 – starts test server
cargo run --bin client   # terminal 2 – starts test client (sends synthetic audio)
```

---

## 📋 Prerequisites

- **Hub**: Windows 10/11, Rust stable, Node.js ≥ 18.
- **Node**: Android API 24+, Android SDK + NDK, Rust Android targets (`aarch64-linux-android`).
- **Both**: `cargo` ≥ 1.70, `npm` ≥ 9.

---

## 📦 CI / Testing

```bash
# Run all Rust checks (workspace)
cargo check
# Run UI lint (optional, requires Node)
npm run lint   # from each front‑end folder
```

---

## 🤝 Contributing

1. Fork the repo.
2. Create a feature branch (`git checkout -b feat/your‑feature`).
3. Ensure the workspace builds: `cargo check`.
4. Open a PR – we love well‑documented code and clear commit messages!

---

## 📜 License

MIT – see `LICENSE` file.

---

*Enjoy building synchronized audio experiences!*