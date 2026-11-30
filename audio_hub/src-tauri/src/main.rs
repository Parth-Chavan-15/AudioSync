// Prevents additional console window on Windows in release, DO NOT REMOVE!!
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use serde::Serialize;
use std::collections::HashMap;
use std::net::{IpAddr, SocketAddr, UdpSocket as StdUdpSocket};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use tauri::{command, AppHandle, Emitter, Manager, State};
use tokio::net::UdpSocket;
use wasapi::{AudioClient, Direction, ShareMode};

// Shared wire-protocol types — defined once in sync_audio_engine::protocol.
use sync_audio_engine::protocol::{AudioPacket, SyncPing, SyncPong};

/// Pre-chunked stereo f32 batch captured from Windows WASAPI loopback.
struct CapturedBatch {
    capture_end_us: u64,
    sample_rate: u32,
    samples: Vec<f32>, // always interleaved 2ch stereo
}

#[derive(Clone, Serialize)]
struct ClientPingEvent {
    ip: String,
    last_seen: u64,
}

/// Process-wide monotonic clock (QueryPerformanceCounter on Windows).
/// Shared between WASAPI capture timestamps and UDP time server so both run on
/// the exact same jump-free, sub-microsecond clock domain.
#[derive(Clone, Copy)]
struct MonoClock {
    epoch: Instant,
    base_us: u64,
}

impl MonoClock {
    fn new() -> Self {
        let base_us = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("Time went backwards")
            .as_micros() as u64;
        Self {
            epoch: Instant::now(),
            base_us,
        }
    }

    #[inline]
    fn now_us(&self) -> u64 {
        self.base_us + (self.epoch.elapsed().as_nanos() as u64 / 1000)
    }
}

struct AppState {
    is_broadcasting: Arc<AtomicBool>,
    clock: MonoClock,
    /// Keyed by client IP -> (precomputed UDP :8081 audio target, last_seen_us, last_ui_emit_us)
    clients: Arc<Mutex<HashMap<IpAddr, (SocketAddr, u64, u64)>>>,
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

/// Appends raw WASAPI 32-bit float bytes as interleaved 2-channel stereo `f32` into `out`.
fn append_stereo_samples(out: &mut Vec<f32>, valid_bytes: &[u8], frames: usize, in_channels: usize) {
    if frames == 0 || in_channels == 0 {
        return;
    }

    let frame_bytes = in_channels * 4;
    out.reserve(frames * 2);

    for frame_slice in valid_bytes.chunks_exact(frame_bytes).take(frames) {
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
                let fl = read_ch(0);
                let fr = read_ch(1);
                let center = read_ch(2) * 0.7071;
                ((fl + center).clamp(-1.0, 1.0), (fr + center).clamp(-1.0, 1.0))
            }
        };

        out.push(l);
        out.push(r);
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

    let is_broadcasting = state.is_broadcasting.clone();
    let clients = state.clients.clone();
    let hub_clock = state.clock;

    let (audio_tx, audio_rx) = crossbeam_channel::bounded::<CapturedBatch>(64);
    let (init_tx, init_rx) = crossbeam_channel::bounded::<()>(1);

    // PRODUCER THREAD: Event-driven WASAPI loopback capture with consolidated wakeup batches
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

            while producer_flag.load(Ordering::Acquire) {
                let _ = h_event.wait_for_event(100);
                let mut device_failed = false;
                let mut batch_samples: Vec<f32> = Vec::with_capacity(2048);

                // Drain all queued WASAPI buffers into one contiguous wakeup batch,
                // then stamp capture_end_us ONCE so queued packets never jump backwards.
                loop {
                    match capture_client.read_from_device(bytes_per_frame, &mut byte_buffer) {
                        Ok((0, _)) => break,
                        Ok((frames, flags)) => {
                            let frames_usize = frames as usize;
                            if flags.silent {
                                batch_samples.resize(batch_samples.len() + frames_usize * 2, 0.0);
                            } else {
                                let valid_bytes = &byte_buffer[..frames_usize * bytes_per_frame];
                                append_stereo_samples(
                                    &mut batch_samples,
                                    valid_bytes,
                                    frames_usize,
                                    channels,
                                );
                            }
                        }
                        Err(e) => {
                            eprintln!("WARNING: WASAPI read failed: {e}. Rebuilding...");
                            device_failed = true;
                            break;
                        }
                    }
                }

                if !batch_samples.is_empty() {
                    let capture_end_us = hub_clock.now_us();
                    if audio_tx
                        .try_send(CapturedBatch {
                            capture_end_us,
                            sample_rate,
                            samples: batch_samples,
                        })
                        .is_err()
                    {
                        eprintln!("WARNING: Consumer backed up, batch dropped.");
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
        const PLAYOUT_BUFFER_US: f64 = 250_000.0; // 250 ms Wi-Fi + mobile DAC headroom

        let mut sequence_number: u64 = 0;
        let mut anchor_us: Option<f64> = None;
        let mut last_sample_rate: u32 = 0;
        let mut client_snapshot: Vec<SocketAddr> = Vec::with_capacity(16);

        while consumer_flag.load(Ordering::Acquire) {
            match audio_rx.recv_timeout(Duration::from_millis(250)) {
                Ok(batch) => {
                    let batch_frames = batch.samples.len() / 2;
                    if batch_frames == 0 || batch.sample_rate == 0 {
                        continue;
                    }

                    let batch_dur_us =
                        (batch_frames as f64 / batch.sample_rate as f64) * 1_000_000.0;
                    let wall_start_us = batch.capture_end_us as f64 - batch_dur_us;

                    let mut cur_anchor = match anchor_us {
                        Some(prev)
                            if last_sample_rate == batch.sample_rate
                                && (wall_start_us - prev).abs() <= 40_000.0 =>
                        {
                            // Gentle PLL pull eliminates OS scheduling jitter while preventing
                            // crystal clock drift relative to the Hub time server.
                            prev + (wall_start_us - prev) * 0.015
                        }
                        _ => wall_start_us,
                    };
                    last_sample_rate = batch.sample_rate;

                    {
                        let now = hub_clock.now_us();
                        let mut map = clients.lock().unwrap();
                        map.retain(|_, (_, last_seen, _)| {
                            now.saturating_sub(*last_seen) < 5_000_000
                        });
                        client_snapshot.clear();
                        client_snapshot.extend(map.values().map(|(addr, _, _)| *addr));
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
    hub_clock: MonoClock,
    clients: Arc<Mutex<HashMap<IpAddr, (SocketAddr, u64, u64)>>>,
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
            let t1 = hub_clock.now_us();

            // Reply immediately before locking clients or emitting UI IPC so server
            // turnaround time stays <10 µs and jitter-free.
            if let Ok(ping) = bincode::deserialize::<SyncPing>(&buf[..len]) {
                let t2 = hub_clock.now_us();
                let pong = SyncPong {
                    client_send_time: ping.client_send_time,
                    master_recv_time: t1,
                    master_send_time: t2,
                };

                if let Ok(pong_bytes) = bincode::serialize(&pong) {
                    let _ = socket.send_to(&pong_bytes, client_addr).await;
                }
            }

            let client_ip = client_addr.ip();
            let audio_target = SocketAddr::new(client_ip, 8081);

            let should_emit = {
                let mut map = clients.lock().unwrap();
                let entry = map
                    .entry(client_ip)
                    .or_insert((audio_target, t1, 0));
                entry.0 = audio_target;
                entry.1 = t1;
                if t1.saturating_sub(entry.2) >= 400_000 {
                    entry.2 = t1;
                    true
                } else {
                    false
                }
            };

            if should_emit {
                let _ = app_handle.emit(
                    "client-ping",
                    ClientPingEvent {
                        ip: client_ip.to_string(),
                        last_seen: t1,
                    },
                );
            }
        }
    }
}

fn main() {
    let hub_clock = MonoClock::new();

    tauri::Builder::default()
        .plugin(tauri_plugin_opener::init())
        .manage(AppState {
            is_broadcasting: Arc::new(AtomicBool::new(false)),
            clock: hub_clock,
            clients: Arc::new(Mutex::new(HashMap::new())),
        })
        .setup(move |app| {
            let handle = app.handle().clone();
            let state = app.state::<AppState>();
            let clients = state.clients.clone();
            let clock = state.clock;

            std::thread::spawn(move || {
                tokio::runtime::Runtime::new()
                    .expect("Failed to create Tokio runtime")
                    .block_on(start_time_server(handle, clock, clients));
            });

            Ok(())
        })
        .invoke_handler(tauri::generate_handler![start_broadcast, stop_broadcast])
        .run(tauri::generate_context!())
        .expect("error while running tauri application");
}
