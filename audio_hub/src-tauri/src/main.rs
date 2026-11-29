// Prevents additional console window on Windows in release, DO NOT REMOVE!!
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use std::collections::HashMap;
use std::net::UdpSocket as StdUdpSocket;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use serde::Serialize;
use tauri::{command, AppHandle, Emitter, Manager, State};
use tokio::net::UdpSocket;
use wasapi::{AudioClient, Direction, ShareMode};

// Shared wire-protocol types — defined once in sync_audio_engine::protocol.
// Both Hub and Node import from the same crate so the binary format never drifts.
use sync_audio_engine::protocol::{AudioPacket, SyncPing, SyncPong};

#[derive(Clone, Serialize)]
struct ClientPingEvent {
    ip: String,
    last_seen: u64,
}

fn now_micros() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("Time went backwards")
        .as_micros() as u64
}

struct AppState {
    is_broadcasting: Arc<AtomicBool>,
    clients: Arc<Mutex<HashMap<String, u64>>>,
}

struct BroadcastGuard {
    flag: Arc<AtomicBool>,
}

impl Drop for BroadcastGuard {
    fn drop(&mut self) {
        self.flag.store(false, Ordering::Release);
    }
}

struct StreamGuard {
    client: AudioClient,
}

impl Drop for StreamGuard {
    fn drop(&mut self) {
        let _ = self.client.stop_stream();
    }
}

#[command]
fn start_broadcast(state: State<AppState>) -> Result<String, String> {
    if state
        .is_broadcasting
        .compare_exchange(false, true, Ordering::Acquire, Ordering::Relaxed)
        .is_err()
    {
        return Ok("Broadcast is already running.".to_string());
    }

    let ui_guard = BroadcastGuard {
        flag: state.is_broadcasting.clone(),
    };

    let socket = match StdUdpSocket::bind("0.0.0.0:0") {
        Ok(s) => s,
        Err(e) => return Err(format!("Failed to bind UDP socket: {}", e)),
    };

    if let Err(e) = socket.set_broadcast(true) {
        return Err(format!("Failed to enable UDP broadcast: {}", e));
    }

    // NOTE: socket stays BLOCKING — send_to is in its own dedicated thread;
    // a brief block on the kernel send buffer is correct here. Non-blocking
    // would silently drop frames on WouldBlock without any warning.

    let is_broadcasting = state.is_broadcasting.clone();
    let clients = state.clients.clone();

    let (audio_tx, audio_rx) = crossbeam_channel::bounded::<Vec<f32>>(64);
    let (meta_tx, meta_rx) = crossbeam_channel::bounded::<(u64, u64)>(1);

    // THE PRODUCER THREAD: Captures audio from WASAPI loopback with Auto-Recovery
    let producer_flag = is_broadcasting.clone();

    std::thread::spawn(move || {
        if wasapi::initialize_mta().is_err() {
            eprintln!("CRITICAL ERROR: Failed to initialize COM MTA.");
            return;
        }

        let mut first_init = true;

        // OUTER LOOP: Auto-Recovery — rebuilds WASAPI on song change / device swap
        while producer_flag.load(Ordering::Acquire) {
            let device = match wasapi::get_default_device(&Direction::Render) {
                Ok(d) => d,
                Err(_) => {
                    eprintln!("WARNING: Failed to get render device. Retrying...");
                    std::thread::sleep(Duration::from_millis(500));
                    continue;
                }
            };

            let mut client = match device.get_iaudioclient() {
                Ok(c) => c,
                Err(_) => {
                    eprintln!("WARNING: Failed to get IAudioClient. Retrying...");
                    std::thread::sleep(Duration::from_millis(500));
                    continue;
                }
            };

            let format = match client.get_mixformat() {
                Ok(f) => f,
                Err(_) => {
                    eprintln!("WARNING: Failed to get mix format. Retrying...");
                    std::thread::sleep(Duration::from_millis(500));
                    continue;
                }
            };

            if format.get_bitspersample() != 32
                || !matches!(format.get_subformat(), Ok(wasapi::SampleType::Float))
            {
                eprintln!("WARNING: Audio format is not 32-bit Float. Retrying...");
                std::thread::sleep(Duration::from_millis(500));
                continue;
            }

            let sample_rate = format.get_samplespersec() as u64;
            let channels = format.get_nchannels() as u64;

            if first_init {
                if meta_tx.try_send((sample_rate, channels)).is_err() {
                    return;
                }
                first_init = false;
            }

            if client
                .initialize_client(
                    &format,
                    2000000,
                    &Direction::Capture,
                    &ShareMode::Shared,
                    true,
                )
                .is_err()
            {
                eprintln!("WARNING: Failed to initialize WASAPI loopback. Retrying...");
                std::thread::sleep(Duration::from_millis(500));
                continue;
            }

            let h_event = match client.set_get_eventhandle() {
                Ok(h) => h,
                Err(_) => {
                    eprintln!("WARNING: Failed to get event handle. Retrying...");
                    std::thread::sleep(Duration::from_millis(500));
                    continue;
                }
            };

            let capture_client = match client.get_audiocaptureclient() {
                Ok(c) => c,
                Err(_) => {
                    eprintln!("WARNING: Failed to get capture client. Retrying...");
                    std::thread::sleep(Duration::from_millis(500));
                    continue;
                }
            };

            if client.start_stream().is_err() {
                eprintln!("WARNING: Failed to start WASAPI stream. Retrying...");
                std::thread::sleep(Duration::from_millis(500));
                continue;
            }

            let _stream_guard = StreamGuard { client };

            let bytes_per_frame = (channels * 4) as usize;
            let mut byte_buffer = vec![0u8; 8192 * bytes_per_frame];

            eprintln!("WASAPI: Stream started ({}Hz, {}ch).", sample_rate, channels);

            // INNER LOOP: Real-time capture
            while producer_flag.load(Ordering::Acquire) {
                match h_event.wait_for_event(100) {
                    Ok(()) => {
                        match capture_client.read_from_device(bytes_per_frame, &mut byte_buffer) {
                            Ok((0, _)) => continue,

                            Ok((frames, flags)) => {
                                let frames_usize = frames as usize;
                                let sample_count = frames_usize * channels as usize;

                                // FIX: Pre-allocate exact size — eliminates per-sample push()
                                // overhead (capacity checks + length increments × 19,200/batch).
                                // Compiler vectorizes the copy loop to SIMD. No unsafe, no UB.
                                let mut samples = vec![0.0f32; sample_count];

                                // `BufferFlags.silent` is the proper wasapi-rs 0.14 API field,
                                // set when AUDCLNT_BUFFERFLAGS_SILENT is raised. Direct field
                                // access is stable across crate updates — no debug-string parsing.
                                if !flags.silent {
                                    let valid_bytes =
                                        &byte_buffer[..frames_usize * bytes_per_frame];

                                    for (dst, src) in
                                        samples.iter_mut().zip(valid_bytes.chunks_exact(4))
                                    {
                                        *dst = f32::from_ne_bytes([
                                            src[0], src[1], src[2], src[3],
                                        ]);
                                    }
                                }

                                // If SILENT: samples stays as all zeros — correct

                                if audio_tx.try_send(samples).is_err() {
                                    eprintln!("WARNING: Consumer backed up, frame dropped.");
                                }
                            }

                            Err(e) => {
                                eprintln!("WARNING: WASAPI read failed: {e}. Rebuilding...");
                                break;
                            }
                        }
                    }

                    Err(_) => {
                        eprintln!("WARNING: WASAPI event timeout (song change?). Rebuilding...");
                        break;
                    }
                }
            }

            std::thread::sleep(Duration::from_millis(200));
        }
    });

    let (sample_rate, channels) = match meta_rx.recv_timeout(Duration::from_secs(3)) {
        Ok(data) => data,
        Err(_) => {
            return Err(
                "Audio device initialization failed. Check Windows sound settings.".to_string(),
            );
        }
    };

    // THE CONSUMER / PACING THREAD
    let consumer_flag = is_broadcasting.clone();

    std::thread::spawn(move || {
        let _guard = ui_guard;

        let mut sequence_number: u64 = 0;
        let mut total_frames: u64 = 0;
        let mut base_micros = now_micros();

        let mut in_recovery = false;
        let mut timeout_count: u32 = 0;

        // FIX: 128 frames × 2 ch × 4 bytes = 1024 bytes + ~24 bytes bincode = ~1048 bytes.
        // Previously 256 frames = ~2072 bytes which EXCEEDED the 1472-byte UDP payload
        // limit, causing every packet to be fragmented. If either fragment was lost on
        // Wi-Fi the entire packet died silently. This was the primary cause of crackling.
        const MAX_FRAMES_PER_PACKET: usize = 128;

        let samples_per_packet = MAX_FRAMES_PER_PACKET * channels as usize;

        while consumer_flag.load(Ordering::Acquire) {
            match audio_rx.recv_timeout(Duration::from_millis(500)) {
                Ok(samples) => {
                    timeout_count = 0;

                    let total_samples = samples.len();

                    if total_samples == 0 {
                        continue;
                    }

                    if in_recovery {
                        base_micros = now_micros();
                        total_frames = 0;
                        in_recovery = false;

                        eprintln!("PACING: Recovered from stall. Clocks resynced to present.");
                    }

                    let client_snapshot: Vec<String> = {
                        let now = now_micros();

                        let mut map = clients.lock().unwrap();

                        map.retain(|_, last_seen| {
                            now.saturating_sub(*last_seen) < 5_000_000
                        });

                        map.keys().cloned().collect()
                    };

                    // Even when no client is connected we still advance total_frames +
                    // sequence_number so the timeline stays consistent.  The inner
                    // `for ip in &client_snapshot` loop simply doesn't execute when
                    // the snapshot is empty — no extra branch needed.
                    for chunk in samples.chunks(samples_per_packet) {
                        let chunk_frames = chunk.len() as u64 / channels;

                        if chunk_frames == 0 {
                            continue;
                        }

                        let target_play_time = base_micros
                            + ((total_frames as f64 / sample_rate as f64) * 1_000_000.0) as u64
                            + 200_000;

                        let packet = AudioPacket {
                            sequence_number,
                            target_play_time,
                            samples: chunk.to_vec(),
                        };

                        sequence_number += 1;
                        total_frames += chunk_frames;

                        if let Ok(bytes) = bincode::serialize(&packet) {
                            for ip in &client_snapshot {
                                let _ = socket.send_to(&bytes, format!("{}:8081", ip));
                            }
                        }
                    }
                }

                Err(crossbeam_channel::RecvTimeoutError::Timeout) => {
                    timeout_count += 1;

                    if timeout_count >= 3 {
                        in_recovery = true;

                        eprintln!(
                            "PACING: {} consecutive timeouts. Marking for recovery.",
                            timeout_count
                        );
                    }

                    continue;
                }

                Err(crossbeam_channel::RecvTimeoutError::Disconnected) => {
                    break;
                }
            }
        }
    });

    Ok("Broadcast Engine Initialized and Verified.".to_string())
}

#[command]
fn stop_broadcast(state: State<AppState>) -> String {
    state
        .is_broadcasting
        .store(false, Ordering::Release);

    "Broadcast Engine Stopped.".to_string()
}

async fn start_time_server(
    app_handle: AppHandle,
    clients: Arc<Mutex<HashMap<String, u64>>>,
) {
    let socket = match UdpSocket::bind("0.0.0.0:8080").await {
        Ok(s) => s,
        Err(e) => {
            eprintln!("CRITICAL ERROR: Time server failed to bind port 8080: {}", e);
            return;
        }
    };

    let mut buf = [0u8; 1024];

    loop {
        if let Ok((len, client_addr)) = socket.recv_from(&mut buf).await {
            let t1 = now_micros();

            let ip = client_addr.ip().to_string();

            {
                let mut map = clients.lock().unwrap();
                map.insert(ip.clone(), t1);
            }

            let _ = app_handle.emit(
                "client-ping",
                ClientPingEvent {
                    ip,
                    last_seen: t1,
                },
            );

            if let Ok(ping) = bincode::deserialize::<SyncPing>(&buf[..len]) {
                let t2 = now_micros();

                let pong = SyncPong {
                    client_send_time: ping.client_send_time,
                    master_recv_time: t1,
                    master_send_time: t2,
                };

                if let Ok(pong_bytes) = bincode::serialize(&pong) {
                    let _ = socket.send_to(&pong_bytes, client_addr).await;
                }
            }
        }
    }
}

fn main() {
    tauri::Builder::default()
        .plugin(tauri_plugin_opener::init())
        .manage(AppState {
            is_broadcasting: Arc::new(AtomicBool::new(false)),
            clients: Arc::new(Mutex::new(HashMap::new())),
        })
        .setup(|app| {
            let handle = app.handle().clone();
            let clients = app.state::<AppState>().clients.clone();

            std::thread::spawn(move || {
                tokio::runtime::Runtime::new()
                    .expect("Failed to create Tokio runtime")
                    .block_on(start_time_server(handle, clients));
            });

            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            start_broadcast,
            stop_broadcast
        ])
        .run(tauri::generate_context!())
        .expect("error while running tauri application");
}