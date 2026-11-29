// audio_node_mobile/src-tauri/src/lib.rs
// NOTE: `windows_subsystem` is intentionally NOT set here — this crate
// targets Android. That attribute is a Windows-only linker hint and is
// meaningless (though harmless) on Android; keeping it was misleading.

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::SampleFormat;
use crossbeam_channel::bounded;
use serde::Serialize;
use std::collections::{BTreeMap, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use tauri::{command, AppHandle, Emitter, State};
use tokio::net::UdpSocket;
use tokio::time::timeout;

// Shared wire-protocol types — defined once in sync_audio_engine::protocol.
// Both Hub and Node import from the same crate so the binary format never drifts.
use sync_audio_engine::protocol::{AudioPacket, SyncPing, SyncPong};

#[derive(Clone, Serialize)]
struct SyncTelemetry {
    status: String,
    alpha: f64,
    theta: f64,
    latency: f64,
}

fn now_micros() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_micros() as u64
}

struct AppState {
    is_connected: Arc<AtomicBool>,
}

// Lock-free atomic clock state.
// Each field is individually atomic (arm64 guarantees lock-free AtomicU64).
// A torn read across all three fields is possible but impact is bounded to
// one callback's worth of sub-microsecond timing error — inaudible.
struct ClockState {
    t0: AtomicU64,
    alpha: AtomicU64,
    theta: AtomicU64,
}

impl ClockState {
    fn new(t0: f64, alpha: f64, theta: f64) -> Self {
        Self {
            t0: AtomicU64::new(t0.to_bits()),
            alpha: AtomicU64::new(alpha.to_bits()),
            theta: AtomicU64::new(theta.to_bits()),
        }
    }

    fn get(&self) -> (f64, f64, f64) {
        (
            f64::from_bits(self.t0.load(Ordering::Acquire)),
            f64::from_bits(self.alpha.load(Ordering::Acquire)),
            f64::from_bits(self.theta.load(Ordering::Acquire)),
        )
    }

    fn set(&self, t0: f64, alpha: f64, theta: f64) {
        self.t0.store(t0.to_bits(), Ordering::Release);
        self.alpha.store(alpha.to_bits(), Ordering::Release);
        self.theta.store(theta.to_bits(), Ordering::Release);
    }
}

struct ConnectGuard {
    flag: Arc<AtomicBool>,
    defused: bool,
}

impl Drop for ConnectGuard {
    fn drop(&mut self) {
        if !self.defused {
            self.flag.store(false, Ordering::Release);
        }
    }
}

#[command]
async fn connect_to_hub(
    app_handle: AppHandle,
    state: State<'_, AppState>,
) -> Result<String, String> {
    if state
        .is_connected
        .compare_exchange(false, true, Ordering::Acquire, Ordering::Relaxed)
        .is_err()
    {
        return Ok("Already connected.".to_string());
    }

    let mut guard = ConnectGuard {
        flag: state.is_connected.clone(),
        defused: false,
    };

    // 1. DISCOVERY & INITIAL SYNC PHASE
    let sync_socket = UdpSocket::bind("0.0.0.0:0")
        .await
        .map_err(|e| e.to_string())?;

    sync_socket
        .set_broadcast(true)
        .map_err(|e| e.to_string())?;

    let mut points: Vec<(f64, f64)> = Vec::new();
    let mut server_ip = String::new();
    let mut avg_latency = 0.0;

    let _ = app_handle.emit(
        "sync-update",
        SyncTelemetry {
            status: "Calibrating Initial Clock Sync (0/50)...".to_string(),
            alpha: 1.0,
            theta: 0.0,
            latency: 0.0,
        },
    );

    for i in 0..50 {
        let t1 = now_micros();

        let ping = SyncPing {
            client_send_time: t1,
        };

        let bytes = bincode::serialize(&ping).unwrap();

        let _ = sync_socket
            .send_to(&bytes, "255.255.255.255:8080")
            .await;

        let mut buf = [0u8; 1024];

        if let Ok(Ok((len, src))) =
            timeout(Duration::from_millis(500), sync_socket.recv_from(&mut buf)).await
        {
            if server_ip.is_empty() {
                server_ip = src.ip().to_string();
            }

            let t4 = now_micros();

            if let Ok(pong) = bincode::deserialize::<SyncPong>(&buf[..len]) {
                let t2 = pong.master_recv_time;
                let t3 = pong.master_send_time;

                let rtt = (t4 - t1) - (t3 - t2);

                let offset = ((t2 as i64 - t1 as i64)
                    + (t3 as i64 - t4 as i64)) as f64
                    / 2.0;

                points.push((t1 as f64, offset));

                avg_latency += (rtt as f64 / 2.0) / 1000.0;
            }
        }

        tokio::time::sleep(Duration::from_millis(20)).await;

        if i % 10 == 0 {
            let _ = app_handle.emit(
                "sync-update",
                SyncTelemetry {
                    status: format!("Calibrating Initial Sync ({}/50)...", i),
                    alpha: 1.0,
                    theta: 0.0,
                    latency: 0.0,
                },
            );
        }
    }

    if points.len() < 10 {
        return Err(
            "Failed to find Master Hub on local network. Check firewall.".to_string(),
        );
    }

    let t0 = points[0].0;
    let n = points.len() as f64;

    let sum_y: f64 = points.iter().map(|p| p.1).sum();

    let alpha = 1.0;
    let theta = sum_y / n;

    avg_latency /= n;

    let clock_state = Arc::new(ClockState::new(t0, alpha, theta));

    let _ = app_handle.emit(
        "sync-update",
        SyncTelemetry {
            status: format!("LOCKED TO HUB: {}", server_ip),
            alpha,
            theta,
            latency: avg_latency,
        },
    );

    // 2. AUDIO ARCHITECTURE
    let (raw_tx, raw_rx) = bounded::<AudioPacket>(100);
    let (ready_tx, ready_rx) = bounded::<AudioPacket>(100);

    let ready_rx = Arc::new(ready_rx);

    let (init_tx, init_rx) = tokio::sync::oneshot::channel::<bool>();

    // ── RT-safe monotonic time base ───────────────────────────────────────────
    // Calibrated once at connection time. The RT audio callback uses
    // Instant::elapsed() (monotonic, RT-safe) instead of SystemTime::now()
    // (which is not guaranteed RT-safe on all platforms).
    // ─────────────────────────────────────────────────────────────────────────

    let rt_epoch_instant = Instant::now(); // Instant is Copy
    let rt_epoch_micros = now_micros(); // u64 is Copy

    // THREAD 1: RT Audio Playback — Sliding Window, Atomic Clock, Monotonic Timer

    let play_flag = state.is_connected.clone();
    let clock_state_rt = clock_state.clone();

    std::thread::spawn(move || {
        let host = cpal::default_host();

        let device = match host.default_output_device() {
            Some(d) => d,
            None => {
                eprintln!("AUDIO INIT: No default output device found.");
                let _ = init_tx.send(false);
                return;
            }
        };

        let supported_config = match device.default_output_config() {
            Ok(c) => c,
            Err(e) => {
                eprintln!("AUDIO INIT: default_output_config() failed: {e}");
                let _ = init_tx.send(false);
                return;
            }
        };

        let sample_format = supported_config.sample_format();
        let stream_config: cpal::StreamConfig = supported_config.into();

        eprintln!(
            "AUDIO INIT: format={:?}, channels={}, rate={}",
            sample_format,
            stream_config.channels,
            stream_config.sample_rate.0
        );

        // Pre-clone all state for each potential format arm.
        // Only one arm runs.

        let pf_f32 = play_flag.clone();
        let cs_f32 = clock_state_rt.clone();
        let rx_f32 = ready_rx.clone();

        let rt_ei_f32 = rt_epoch_instant; // Copy
        let rt_em_f32 = rt_epoch_micros; // Copy

        let mut lq_f32: VecDeque<AudioPacket> = VecDeque::with_capacity(100);
        let mut offset_f32: usize = 0;

        let pf_i16 = play_flag.clone();
        let cs_i16 = clock_state_rt.clone();
        let rx_i16 = ready_rx.clone();

        let rt_ei_i16 = rt_epoch_instant; // Copy
        let rt_em_i16 = rt_epoch_micros; // Copy

        let mut lq_i16: VecDeque<AudioPacket> = VecDeque::with_capacity(100);
        let mut offset_i16: usize = 0;

        let stream_result = match sample_format {
            SampleFormat::F32 => device.build_output_stream(
                &stream_config,
                move |data: &mut [f32], _: &cpal::OutputCallbackInfo| {
                    if !pf_f32.load(Ordering::Acquire) {
                        data.fill(0.0);
                        return;
                    }

                    while let Ok(packet) = rx_f32.try_recv() {
                        if lq_f32.len() >= 100 {
                            lq_f32.pop_back();
                        }

                        lq_f32.push_back(packet);
                    }

                    // Monotonic clock: RT-safe, avoids SystemTime::now() in callback

                    let local_now =
                        (rt_em_f32 + rt_ei_f32.elapsed().as_micros() as u64) as f64;

                    let (cs_t0, cs_alpha, cs_theta) = cs_f32.get();

                    let master_now = (local_now
                        + cs_theta
                        + (cs_alpha - 1.0) * (local_now - cs_t0))
                        as u64;

                    while let Some(packet) = lq_f32.front() {
                        if offset_f32 == 0
                            && packet.target_play_time
                                < master_now.saturating_sub(40_000)
                        {
                            lq_f32.pop_front();
                        } else {
                            break;
                        }
                    }

                    if let Some(packet) = lq_f32.front() {
                        if offset_f32 == 0
                            && master_now
                                < packet.target_play_time.saturating_sub(10_000)
                        {
                            data.fill(0.0);
                            return;
                        }
                    } else {
                        data.fill(0.0);
                        return;
                    }

                    let mut data_idx = 0;

                    while data_idx < data.len() {
                        if let Some(packet) = lq_f32.front() {
                            let available = packet.samples.len() - offset_f32;

                            let to_copy =
                                available.min(data.len() - data_idx);

                            data[data_idx..data_idx + to_copy]
                                .copy_from_slice(
                                    &packet.samples
                                        [offset_f32..offset_f32 + to_copy],
                                );

                            offset_f32 += to_copy;
                            data_idx += to_copy;

                            if offset_f32 >= packet.samples.len() {
                                lq_f32.pop_front();
                                offset_f32 = 0;
                            }
                        } else {
                            data[data_idx..].fill(0.0);
                            break;
                        }
                    }
                },
                |err| eprintln!("AUDIO RUNTIME ERROR (f32): {err}"),
                None,
            ),

            SampleFormat::I16 => device.build_output_stream(
                &stream_config,
                move |data: &mut [i16], _: &cpal::OutputCallbackInfo| {
                    if !pf_i16.load(Ordering::Acquire) {
                        data.fill(0);
                        return;
                    }

                    while let Ok(packet) = rx_i16.try_recv() {
                        if lq_i16.len() >= 100 {
                            lq_i16.pop_back();
                        }

                        lq_i16.push_back(packet);
                    }

                    // Monotonic clock: RT-safe, avoids SystemTime::now() in callback

                    let local_now =
                        (rt_em_i16 + rt_ei_i16.elapsed().as_micros() as u64)
                            as f64;

                    let (cs_t0, cs_alpha, cs_theta) = cs_i16.get();

                    let master_now = (local_now
                        + cs_theta
                        + (cs_alpha - 1.0) * (local_now - cs_t0))
                        as u64;

                    while let Some(packet) = lq_i16.front() {
                        if offset_i16 == 0
                            && packet.target_play_time
                                < master_now.saturating_sub(40_000)
                        {
                            lq_i16.pop_front();
                        } else {
                            break;
                        }
                    }

                    if let Some(packet) = lq_i16.front() {
                        if offset_i16 == 0
                            && master_now
                                < packet.target_play_time.saturating_sub(10_000)
                        {
                            data.fill(0);
                            return;
                        }
                    } else {
                        data.fill(0);
                        return;
                    }

                    let mut data_idx = 0;

                    while data_idx < data.len() {
                        if let Some(packet) = lq_i16.front() {
                            let available = packet.samples.len() - offset_i16;

                            let to_copy =
                                available.min(data.len() - data_idx);

                            let src = &packet.samples
                                [offset_i16..offset_i16 + to_copy];

                            for (d, &s) in data
                                [data_idx..data_idx + to_copy]
                                .iter_mut()
                                .zip(src.iter())
                            {
                                *d = (s.clamp(-1.0, 1.0) * 32767.0) as i16;
                            }

                            offset_i16 += to_copy;
                            data_idx += to_copy;

                            if offset_i16 >= packet.samples.len() {
                                lq_i16.pop_front();
                                offset_i16 = 0;
                            }
                        } else {
                            data[data_idx..].fill(0);
                            break;
                        }
                    }
                },
                |err| eprintln!("AUDIO RUNTIME ERROR (i16): {err}"),
                None,
            ),

            other => {
                eprintln!(
                    "AUDIO INIT: Unsupported sample format: {:?}",
                    other
                );

                let _ = init_tx.send(false);
                return;
            }
        };

        let stream = match stream_result {
            Ok(s) => s,
            Err(e) => {
                eprintln!("AUDIO INIT: build_output_stream failed: {e}");
                let _ = init_tx.send(false);
                return;
            }
        };

        if stream.play().is_err() {
            eprintln!("AUDIO INIT: stream.play() failed");
            let _ = init_tx.send(false);
            return;
        }

        eprintln!("AUDIO INIT: stream started successfully.");

        let _ = init_tx.send(true);

        while play_flag.load(Ordering::Acquire) {
            std::thread::sleep(Duration::from_millis(100));
        }
    });

    let init_success = matches!(
        timeout(Duration::from_secs(5), init_rx).await,
        Ok(Ok(true))
    );

    if !init_success {
        return Err("Failed to initialize mobile audio device.".to_string());
    }

    // THREAD 2: Network Listener

    let listen_flag = state.is_connected.clone();

    std::thread::spawn(move || {
        let audio_socket =
            std::net::UdpSocket::bind("0.0.0.0:8081").unwrap();

        audio_socket
            .set_read_timeout(Some(Duration::from_millis(100)))
            .unwrap();

        let mut buf = [0u8; 8192];
        let mut pkt_count = 0u64;

        while listen_flag.load(Ordering::Acquire) {
            if let Ok((len, _)) = audio_socket.recv_from(&mut buf) {
                pkt_count += 1;

                if pkt_count % 100 == 0 {
                    eprintln!("AUDIO NET: {} packets received", pkt_count);
                }

                if let Ok(packet) =
                    bincode::deserialize::<AudioPacket>(&buf[..len])
                {
                    let _ = raw_tx.try_send(packet);
                }
            }
        }
    });

    // THREAD 3: Buffer Manager
    // Key: target_play_time — sort order and stale check are consistent.

    let manager_flag = state.is_connected.clone();
    let cs_manager = clock_state.clone();

    std::thread::spawn(move || {
        let mut staging: BTreeMap<u64, AudioPacket> = BTreeMap::new();

        while manager_flag.load(Ordering::Acquire) {
            if let Ok(p) = raw_rx.recv_timeout(Duration::from_millis(2)) {
                staging.insert(p.target_play_time, p);

                while let Ok(p) = raw_rx.try_recv() {
                    staging.insert(p.target_play_time, p);
                }
            }

            let (cs_t0, cs_alpha, cs_theta) = cs_manager.get();

            let local_now = now_micros() as f64;
            // Thread 3 is not RT — SystemTime ok here

            let master_now = (local_now
                + cs_theta
                + (cs_alpha - 1.0) * (local_now - cs_t0))
                as u64;

            while let Some(entry) = staging.first_entry() {
                if *entry.key() < master_now.saturating_sub(40_000) {
                    entry.remove_entry();
                } else {
                    break;
                }
            }

            while staging.len() > 150 {
                staging.pop_last();
            }

            while let Some(entry) = staging.first_entry() {
                if *entry.key() <= master_now + 50_000 {
                    let (_, p) = entry.remove_entry();
                    let _ = ready_tx.try_send(p);
                } else {
                    break;
                }
            }
        }
    });

    // BACKGROUND SYNC TASK: Continuous OLS Linear Regression
    // Pings hub every 500ms, 60-point rolling window, recomputes alpha + theta.
    // Updates RT thread lock-free via AtomicU64.
    //
    // After initial discovery we have server_ip — subsequent keepalives use
    // UNICAST to that IP instead of flooding the LAN with 255.255.255.255.

    let sync_flag = state.is_connected.clone();
    let app_handle_bg = app_handle.clone();
    // server_ip is moved into the async block; it was set during discovery.
    let hub_addr = format!("{}:8080", server_ip);

    tokio::spawn(async move {
        let ka_socket = match UdpSocket::bind("0.0.0.0:0").await {
            Ok(s) => s,
            Err(e) => {
                eprintln!("SYNC TASK: bind failed: {e}");
                return;
            }
        };

        // No broadcast needed — we have the hub's IP directly.
        // ka_socket.set_broadcast(true) intentionally omitted.

        let mut buf = [0u8; 1024];

        // Seed with initial 50 discovery points —
        // regression has data immediately

        let mut history: VecDeque<(f64, f64)> =
            points.into_iter().collect();

        while sync_flag.load(Ordering::Acquire) {
            let t1 = now_micros();

            let ping = SyncPing {
                client_send_time: t1,
            };

            if let Ok(bytes) = bincode::serialize(&ping) {
                let _ = ka_socket
                    .send_to(&bytes, &hub_addr)  // unicast — no LAN flood
                    .await;
            }

            if let Ok(Ok((len, _))) = timeout(
                Duration::from_millis(500),
                ka_socket.recv_from(&mut buf),
            )
            .await
            {
                let t4 = now_micros();

                if let Ok(pong) =
                    bincode::deserialize::<SyncPong>(&buf[..len])
                {
                    let t2 = pong.master_recv_time;
                    let t3 = pong.master_send_time;

                    let rtt = (t4 - t1) - (t3 - t2);

                    // Reject spike samples —
                    // noisy outliers corrupt regression

                    if rtt < 150_000 {
                        let offset = ((t2 as i64 - t1 as i64)
                            + (t3 as i64 - t4 as i64))
                            as f64
                            / 2.0;

                        let latency_ms = (rtt as f64 / 2.0) / 1000.0;

                        // Rolling 60-point window
                        // (~30 seconds at 500ms interval)

                        if history.len() >= 60 {
                            history.pop_front();
                        }

                        history.push_back((t1 as f64, offset));

                        // Ordinary Least Squares linear regression
                        // Shift x by t0_reg to prevent float precision loss

                        let n = history.len() as f64;
                        let t0_reg = history[0].0;

                        let mut sum_x = 0.0_f64;
                        let mut sum_y = 0.0_f64;
                        let mut sum_xx = 0.0_f64;
                        let mut sum_xy = 0.0_f64;

                        for &(x, y) in &history {
                            let dx = x - t0_reg;

                            sum_x += dx;
                            sum_y += y;
                            sum_xx += dx * dx;
                            sum_xy += dx * y;
                        }

                        let denominator =
                            n * sum_xx - sum_x * sum_x;

                        if denominator.abs() > 1e-6 {
                            let m = (n * sum_xy - sum_x * sum_y)
                                / denominator;

                            let b = (sum_y - m * sum_x) / n;

                            let new_alpha = 1.0 + m;
                            let new_theta = b;

                            // Atomically push updated clock params
                            // to RT thread

                            clock_state.set(
                                t0_reg,
                                new_alpha,
                                new_theta,
                            );

                            let _ = app_handle_bg.emit(
                                "sync-update",
                                SyncTelemetry {
                                    status: "ACTIVE SYNC".to_string(),
                                    alpha: new_alpha,
                                    theta: new_theta,
                                    latency: latency_ms,
                                },
                            );
                        }
                    }
                }
            }

            // 500ms: fast enough for hub keepalive + UI stability,
            // light on battery

            tokio::time::sleep(Duration::from_millis(500)).await;
        }
    });

    guard.defused = true;

    Ok("Connected and Synced.".to_string())
}

#[command]
fn disconnect(state: State<AppState>) -> String {
    state
        .is_connected
        .store(false, Ordering::Release);

    "Disconnected.".to_string()
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    tauri::Builder::default()
        .plugin(tauri_plugin_opener::init())
        .manage(AppState {
            is_connected: Arc::new(AtomicBool::new(false)),
        })
        .invoke_handler(tauri::generate_handler![
            connect_to_hub,
            disconnect
        ])
        .run(tauri::generate_context!())
        .expect("error while running tauri application");
}

// --- ANDROID NDK LINKAGE SAFETY ---

#[cfg(target_os = "android")]
#[no_mangle]
pub extern "C" fn __cxa_pure_virtual() {
    eprintln!("CRITICAL: __cxa_pure_virtual called!");
}

#[cfg(target_os = "android")]
#[no_mangle]
pub extern "C" fn __gxx_personality_v0() -> i32 {
    eprintln!("CRITICAL: __gxx_personality_v0 called!");
    0
}

// --- ANDROID CONTEXT INIT FOR CPAL ---

#[cfg(target_os = "android")]
#[no_mangle]
pub unsafe extern "C" fn JNI_OnLoad(
    vm: *mut jni::sys::JavaVM,
    _reserved: *mut std::ffi::c_void,
) -> jni::sys::jint {
    let vm = match jni::JavaVM::from_raw(vm) {
        Ok(v) => v,
        Err(e) => {
            eprintln!("JNI_OnLoad: from_raw failed: {e}");
            return jni::sys::JNI_ERR;
        }
    };

    let mut env = match vm.attach_current_thread() {
        Ok(e) => e,
        Err(e) => {
            eprintln!(
                "JNI_OnLoad: attach_current_thread failed: {e}"
            );
            return jni::sys::JNI_ERR;
        }
    };

    let activity_thread = match env.call_static_method(
        "android/app/ActivityThread",
        "currentActivityThread",
        "()Landroid/app/ActivityThread;",
        &[],
    ) {
        Ok(v) => v.l().unwrap(),
        Err(e) => {
            eprintln!(
                "JNI_OnLoad: currentActivityThread failed: {e}"
            );
            return jni::sys::JNI_ERR;
        }
    };

    let context = match env.call_method(
        &activity_thread,
        "getApplication",
        "()Landroid/app/Application;",
        &[],
    ) {
        Ok(v) => v.l().unwrap(),
        Err(e) => {
            eprintln!("JNI_OnLoad: getApplication failed: {e}");
            return jni::sys::JNI_ERR;
        }
    };

    ndk_context::initialize_android_context(
        vm.get_java_vm_pointer() as *mut std::ffi::c_void,
        context.as_raw() as *mut std::ffi::c_void,
    );

    eprintln!("JNI_OnLoad: ndk-context initialized for cpal.");

    jni::sys::JNI_VERSION_1_6
}