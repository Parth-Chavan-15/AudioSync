# AudioSync

A low-latency, synchronized multi-room audio system built with **Rust + Tauri**.

## Architecture

```
audio_hub (Windows desktop)      audio_node_mobile (Android)
  ├─ WASAPI loopback capture  ──────UDP audio :8081──▶  cpal output
  ├─ NTP time server :8080  ◀──sync ping──▶  NTP client :8080
  └─ Unicast UDP to known nodes        └─ OLS clock regression
```

| Component | Purpose |
|-----------|---------|
| `audio_hub/` | Windows Tauri desktop app — captures system audio via WASAPI loopback and broadcasts it |
| `audio_node_mobile/` | Android Tauri app — receives audio over UDP and plays it in sync |
| `sync_audio_engine/` | Shared Rust library — wire-protocol types (`AudioPacket`, `SyncPing`, `SyncPong`) + standalone CLI test tools |

## How it works

1. **Hub** starts WASAPI loopback capture on the Windows PC playing music.
2. **Node(s)** send NTP-style ping/pong to the Hub's time server on port 8080.
3. Clock offset is estimated via Ordinary Least Squares regression over 50 initial samples, then continuously refined with a 60-point rolling window every 500 ms.
4. Hub encodes audio into 128-frame UDP packets with a microsecond-precise `target_play_time` timestamp.
5. Node's RT audio callback reads `master_time` from an atomic clock state and plays each packet exactly when its `target_play_time` arrives.

## Repo layout (Cargo workspace)

```
AudioSync/
├── Cargo.toml               ← Workspace root
├── audio_hub/
│   ├── src/                 ← React/TypeScript UI
│   └── src-tauri/           ← Rust backend (WASAPI + UDP sender)
├── audio_node_mobile/
│   ├── src/                 ← React/TypeScript UI
│   └── src-tauri/           ← Rust backend (cpal + UDP receiver)
└── sync_audio_engine/
    └── src/
        ├── lib.rs           ← re-exports protocol module
        ├── protocol.rs      ← shared structs (AudioPacket, SyncPing, SyncPong)
        └── bin/
            ├── server.rs    ← standalone test server
            └── client.rs    ← standalone test client
```

## Running

### Hub (Windows)
```bash
cd audio_hub
npm install
npm run tauri dev
```

### Node (Android)
```bash
cd audio_node_mobile
npm install
npm run tauri android dev
```

### Standalone test CLI
```bash
cd sync_audio_engine
cargo run --bin server   # terminal 1
cargo run --bin client   # terminal 2
```

## Requirements

- **Hub:** Windows 10/11, Rust stable, Node.js ≥ 18
- **Node:** Android API 24+, Android SDK + NDK, Rust Android targets (`aarch64-linux-android`)
