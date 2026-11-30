// Prevents additional console window on Windows in release, DO NOT REMOVE!!
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use serde::Serialize;
use std::collections::HashMap;
use std::net::{IpAddr, SocketAddr, UdpSocket as StdUdpSocket};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tauri::{command, AppHandle, Emitter, Manager, State};
use tokio::net::UdpSocket;
use wasapi::{AudioClient, Direction, ShareMode};

// Shared wire-protocol types — defined once in sync_audio_engine::protocol.
use sync_audio_engine::protocol::{AudioPacket, SyncPing, SyncPong};

/// Pre-chunked stereo f32 batch captured from Windows WASAPI loopback.
struct CapturedBatch {
    capture_time_us: u64,
    sample_rate: u32,
    samples: Vec<f32>, // always interleaved 2ch stereo
}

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
    /// Keyed by client IP -> (precomputed UDP :8081 audio target, last_seen_us)
    clients: Arc<Mutex<HashMap<IpAddr, (SocketAddr, u64)>>>,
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

/// Converts raw WASAPI 32-bit float bytes into interleaved 2-channel stereo `f32`.
fn decode_to_stereo(valid_bytes: &[u8], frames: usize, in_channels: usize) -> Vec<f32> {
    let mut stereo = vec![0.0f32; frames * 2];
    if frames == 0 || in_channels == 0 {
        return stereo;
    }

    let frame_bytes = in_channels * 4;
    for (frame_idx, frame_slice) in valid_bytes.chunks_exact(frame_bytes).take(frames).enumerate() {
        let read_ch = |ch: usize| -> f32 {
            let b = &frame_slice[ch * 4..ch * 4 + 4];
            f32::from_ne_bytes([b[0], b[1], b[2], b[3]])
        };

        let (l, r) = match in_channels {
            1 => {
                let s = read_ch(0);
                (s, s)
            }
            2 => (read_ch(0), read_ch(1)),
            _ => {
                // Downmix multi-channel (e.g. 5.1/7.1) safely to stereo
                let fl = read_ch(0);
                let fr = read_ch(1);
                let center = read_ch(2) * 0.7071;
                ((fl + center).clamp(-1.0, 1.0), (fr + center).clamp(-1.0, 1.0))
            }
        };

        stereo[frame_idx * 2] = l;
        stereo[frame_idx * 2 + 1] = r;
    }

    stereo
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

    let is_broadcasting = state.is_broadcasting.clone();
    let clients = state.clients.clone();

    let (audio_tx, audio_rx) = crossbeam_channel::bounded::<CapturedBatch>(64);
    let (init_tx, init_rx) = crossbeam_channel::bounded::<()>(1);

    // PRODUCER THREAD: Event-driven WASAPI loopback capture with device-swap recovery
    let producer_flag = is_broadcasting.clone();
    std::thread::spawn(move || {
        if wasapi::initialize_mta().is_err() {
            eprintln!("CRITICAL ERROR: Failed to initialize COM MTA.");
            return;
        }

        let mut first_init = true;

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

            let sample_rate = format.get_samplespersec();
            let channels = format.get_nchannels() as usize;

            if client
                .initialize_client(
                    &format,
                    2_000_000,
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

            if first_init {
                let _ = init_tx.try_send(());
                first_init = false;
            }

            let bytes_per_frame = channels * 4;
            let mut byte_buffer = vec![0u8; 8192 * bytes_per_frame];

            eprintln!("WASAPI: Stream started ({}Hz, {}ch).", sample_rate, channels);

            // INNER LOOP: Keep stream open even across silent/idle periods;
            // only rebuild if WASAPI actually reports a device/read failure.
            while producer_flag.load(Ordering::Acquire) {
                let _ = h_event.wait_for_event(100);
                let mut device_failed = false;

                // Drain all queued WASAPI packets cleanly before waiting again
                loop {
                    match capture_client.read_from_device(bytes_per_frame, &mut byte_buffer) {
                        Ok((0, _)) => break,
                        Ok((frames, flags)) => {
                            let capture_time_us = now_micros();
                            let frames_usize = frames as usize;
                            let samples = if flags.silent {
                                vec![0.0f32; frames_usize * 2]
                            } else {
                                let valid_bytes = &byte_buffer[..frames_usize * bytes_per_frame];
                                decode_to_stereo(valid_bytes, frames_usize, channels)
                            };

                            if audio_tx
                                .try_send(CapturedBatch {
                                    capture_time_us,
                                    sample_rate,
                                    samples,
                                })
                                .is_err()
                            {
                                eprintln!("WARNING: Consumer backed up, batch dropped.");
                            }
                        }
                        Err(e) => {
                            eprintln!("WARNING: WASAPI read failed: {e}. Rebuilding...");
                            device_failed = true;
                            break;
                        }
                    }
                }

                if device_failed {
                    break;
                }
            }

            std::thread::sleep(Duration::from_millis(200));
        }
    });

    if init_rx.recv_timeout(Duration::from_secs(3)).is_err() {
        return Err(
            "Audio device initialization failed. Check Windows sound settings.".to_string(),
        );
    }

    // CONSUMER / PACING THREAD: Smooth PLL-anchored microsecond timestamps + sub-MTU UDP send
    let consumer_flag = is_broadcasting.clone();
    std::thread::spawn(move || {
        let _guard = ui_guard;

        // 160 stereo frames × 2ch × 4 bytes = 1,280 bytes + ~30 bytes header = ~1,310 bytes
        // Fits cleanly below 1,472-byte UDP MTU (zero fragmentation) while reducing packet rate 20%.
        const MAX_FRAMES_PER_PACKET: usize = 160;
        const SAMPLES_PER_PACKET: usize = MAX_FRAMES_PER_PACKET * 2;
        const PLAYOUT_BUFFER_US: f64 = 250_000.0; // 250 ms Wi-Fi jitter headroom

        let mut sequence_number: u64 = 0;
        let mut anchor_us: Option<f64> = None;
        let mut last_sample_rate: u32 = 0;
        let mut client_snapshot: Vec<SocketAddr> = Vec::with_capacity(16);

        while consumer_flag.load(Ordering::Acquire) {
            match audio_rx.recv_timeout(Duration::from_millis(200)) {
                Ok(batch) => {
                    let batch_frames = batch.samples.len() / 2;
                    if batch_frames == 0 || batch.sample_rate == 0 {
                        continue;
                    }

                    let batch_dur_us =
                        (batch_frames as f64 / batch.sample_rate as f64) * 1_000_000.0;
                    let wall_start_us = batch.capture_time_us as f64 - batch_dur_us;

                    let mut cur_anchor = match anchor_us {
                        Some(prev)
                            if last_sample_rate == batch.sample_rate
                                && (wall_start_us - prev).abs() <= 25_000.0 =>
                        {
                            // Gentle PLL pull eliminates WASAPI callback jitter while preventing
                            // long-term crystal clock drift against Hub wall time.
                            prev + (wall_start_us - prev) * 0.03
                        }
                        _ => wall_start_us,
                    };
                    last_sample_rate = batch.sample_rate;

                    {
                        let now = now_micros();
                        let mut map = clients.lock().unwrap();
                        map.retain(|_, (_, last_seen)| now.saturating_sub(*last_seen) < 5_000_000);
                        client_snapshot.clear();
                        client_snapshot.extend(map.values().map(|(addr, _)| *addr));
                    }

                    for chunk in batch.samples.chunks(SAMPLES_PER_PACKET) {
                        let chunk_frames = chunk.len() / 2;
                        if chunk_frames == 0 {
                            continue;
                        }

                        let target_play_time = (cur_anchor + PLAYOUT_BUFFER_US).round() as u64;
                        let packet = AudioPacket {
                            sequence_number,
                            target_play_time,
                            sample_rate: batch.sample_rate,
                            channels: 2,
                            samples: chunk.to_vec(),
                        };

                        sequence_number += 1;
                        cur_anchor +=
                            (chunk_frames as f64 / batch.sample_rate as f64) * 1_000_000.0;

                        if !client_snapshot.is_empty() {
                            if let Ok(bytes) = bincode::serialize(&packet) {
                                for addr in &client_snapshot {
                                    let _ = socket.send_to(&bytes, *addr);
                                }
                            }
                        }
                    }

                    anchor_us = Some(cur_anchor);
                }

                Err(crossbeam_channel::RecvTimeoutError::Timeout) => {
                    // Stream is idle/silent; reset anchor when new audio arrives.
                    anchor_us = None;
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
    state.is_broadcasting.store(false, Ordering::Release);
    "Broadcast Engine Stopped.".to_string()
}

async fn start_time_server(
    app_handle: AppHandle,
    clients: Arc<Mutex<HashMap<IpAddr, (SocketAddr, u64)>>>,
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
            let client_ip = client_addr.ip();
            let audio_target = SocketAddr::new(client_ip, 8081);

            {
                let mut map = clients.lock().unwrap();
                map.insert(client_ip, (audio_target, t1));
            }

            let _ = app_handle.emit(
                "client-ping",
                ClientPingEvent {
                    ip: client_ip.to_string(),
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
        .invoke_handler(tauri::generate_handler![start_broadcast, stop_broadcast])
        .run(tauri::generate_context!())
        .expect("error while running tauri application");
}
