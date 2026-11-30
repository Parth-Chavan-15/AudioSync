// audio_node_mobile/src-tauri/src/lib.rs
// NOTE: `windows_subsystem` is intentionally NOT set here — this crate targets Android.

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::SampleFormat;
use crossbeam_channel::{bounded, Receiver};
use serde::Serialize;
use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use tauri::{command, AppHandle, Emitter, State};
use tokio::net::UdpSocket;
use tokio::time::timeout;

// Shared wire-protocol types — defined once in sync_audio_engine::protocol.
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

/// Unified monotonic clock domain shared across sync calibration and RT audio callback.
#[derive(Clone, Copy)]
struct MonoClock {
    mono_epoch: Instant,
    wall_epoch_us: u64,
}

impl MonoClock {
    fn new() -> Self {
        Self {
            mono_epoch: Instant::now(),
            wall_epoch_us: now_micros(),
        }
    }

    #[inline]
    fn local_now_us(&self) -> f64 {
        self.wall_epoch_us as f64 + (self.mono_epoch.elapsed().as_nanos() as f64) * 1e-3
    }
}

/// Lock-free seqlock storing calibrated linear clock mapping (`t0` fixed at connection epoch).
struct ClockState {
    t0: f64,
    seq: AtomicU64,
    alpha: AtomicU64,
    theta: AtomicU64,
}

impl ClockState {
    fn new(t0: f64, alpha: f64, theta: f64) -> Self {
        Self {
            t0,
            seq: AtomicU64::new(0),
            alpha: AtomicU64::new(alpha.to_bits()),
            theta: AtomicU64::new(theta.to_bits()),
        }
    }

    #[inline]
    fn get(&self) -> (f64, f64, f64) {
        loop {
            let s1 = self.seq.load(Ordering::Acquire);
            if s1 & 1 != 0 {
                std::hint::spin_loop();
                continue;
            }
            let alpha = f64::from_bits(self.alpha.load(Ordering::Relaxed));
            let theta = f64::from_bits(self.theta.load(Ordering::Relaxed));
            std::sync::atomic::fence(Ordering::Acquire);
            let s2 = self.seq.load(Ordering::Relaxed);
            if s1 == s2 {
                return (self.t0, alpha, theta);
            }
        }
    }

    fn set(&self, alpha: f64, theta: f64) {
        let s = self.seq.load(Ordering::Relaxed);
        self.seq.store(s.wrapping_add(1), Ordering::Release);
        self.alpha.store(alpha.to_bits(), Ordering::Relaxed);
        self.theta.store(theta.to_bits(), Ordering::Relaxed);
        self.seq.store(s.wrapping_add(2), Ordering::Release);
    }

    #[inline]
    fn master_now_us(&self, mono: &MonoClock) -> f64 {
        let local_now = mono.local_now_us();
        let (t0, alpha, theta) = self.get();
        (local_now + theta + (alpha - 1.0) * (local_now - t0)).max(0.0)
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

/// Sample-accurate audio playout engine with ordered jitter queue, adaptive PI rate
/// control (linear interpolation), and click-free fade transitions.
struct PlayoutEngine {
    pkt_rx: Receiver<AudioPacket>,
    queue: VecDeque<AudioPacket>,
    out_rate: f64,
    started: bool,
    src_pos: f64,
    filtered_err_us: f64,
    err_integral: f64,
    fade_gain: f32,
    last_l: f32,
    last_r: f32,
}

impl PlayoutEngine {
    fn new(pkt_rx: Receiver<AudioPacket>, out_rate: u32) -> Self {
        Self {
            pkt_rx,
            queue: VecDeque::with_capacity(256),
            out_rate: out_rate.max(1) as f64,
            started: false,
            src_pos: 0.0,
            filtered_err_us: 0.0,
            err_integral: 0.0,
            fade_gain: 0.0,
            last_l: 0.0,
            last_r: 0.0,
        }
    }

    #[inline]
    fn packet_frames(pkt: &AudioPacket) -> usize {
        let ch = pkt.channels.max(1) as usize;
        pkt.samples.len() / ch
    }

    #[inline]
    fn packet_duration_us(pkt: &AudioPacket) -> f64 {
        let frames = Self::packet_frames(pkt) as f64;
        let rate = pkt.sample_rate.max(1) as f64;
        (frames / rate) * 1_000_000.0
    }

    #[inline]
    fn read_stereo(pkt: &AudioPacket, frame_idx: usize) -> (f32, f32) {
        let ch = pkt.channels.max(1) as usize;
        let base = frame_idx * ch;
        let l = pkt.samples[base];
        let r = if ch >= 2 { pkt.samples[base + 1] } else { l };
        (l, r)
    }

    fn drain_packets(&mut self) {
        while let Ok(pkt) = self.pkt_rx.try_recv() {
            if Self::packet_frames(&pkt) == 0 || pkt.sample_rate == 0 {
                continue;
            }

            // Fast path: packets usually arrive in ascending timestamp order
            let insert_sorted = match self.queue.back() {
                None => true,
                Some(back) if pkt.target_play_time > back.target_play_time => true,
                Some(back) if pkt.target_play_time == back.target_play_time => continue,
                _ => false,
            };

            if insert_sorted {
                self.queue.push_back(pkt);
            } else if let Some(pos) = self
                .queue
                .iter()
                .position(|p| p.target_play_time >= pkt.target_play_time)
            {
                if self.queue[pos].target_play_time != pkt.target_play_time {
                    self.queue.insert(pos, pkt);
                }
            }

            while self.queue.len() > 200 {
                self.queue.pop_front();
                if self.queue.len() == 200 {
                    // Front packet was evicted; reset cursor cleanly on next check
                    self.started = false;
                }
            }
        }
    }

    fn fade_to_zero<F>(&mut self, start_idx: usize, out_frames: usize, write_stereo: &mut F)
    where
        F: FnMut(usize, f32, f32),
    {
        for i in start_idx..out_frames {
            if self.last_l.abs() > 1e-5 || self.last_r.abs() > 1e-5 {
                self.last_l *= 0.85;
                self.last_r *= 0.85;
            } else {
                self.last_l = 0.0;
                self.last_r = 0.0;
            }
            write_stereo(i, self.last_l, self.last_r);
        }
        self.started = false;
        self.fade_gain = 0.0;
    }

    fn render<F>(&mut self, out_frames: usize, connected: bool, master_now_us: f64, mut write_stereo: F)
    where
        F: FnMut(usize, f32, f32),
    {
        self.drain_packets();

        if !connected || out_frames == 0 {
            self.fade_to_zero(0, out_frames, &mut write_stereo);
            return;
        }

        let out_buf_dur_us = (out_frames as f64 / self.out_rate) * 1_000_000.0;
        let mut out_idx = 0usize;

        // Initial phase lock: align playback start to exact fractional sample offset
        if !self.started {
            while let Some(front) = self.queue.front() {
                if (front.target_play_time as f64) + Self::packet_duration_us(front) <= master_now_us
                {
                    self.queue.pop_front();
                } else {
                    break;
                }
            }

            let Some(front) = self.queue.front() else {
                self.fade_to_zero(0, out_frames, &mut write_stereo);
                return;
            };

            let start_us = front.target_play_time as f64;
            if start_us > master_now_us + out_buf_dur_us {
                self.fade_to_zero(0, out_frames, &mut write_stereo);
                return;
            }

            if start_us > master_now_us {
                let lead_silence = (((start_us - master_now_us) * self.out_rate) / 1_000_000.0)
                    .round() as usize;
                let lead_silence = lead_silence.min(out_frames);
                for i in 0..lead_silence {
                    write_stereo(i, 0.0, 0.0);
                }
                out_idx = lead_silence;
                self.src_pos = 0.0;
            } else {
                self.src_pos =
                    ((master_now_us - start_us) * front.sample_rate as f64) / 1_000_000.0;
            }

            self.started = true;
            self.fade_gain = 0.0;
            self.filtered_err_us = 0.0;
            self.err_integral = 0.0;
        }

        if out_idx >= out_frames {
            return;
        }

        let Some(front) = self.queue.front() else {
            self.fade_to_zero(out_idx, out_frames, &mut write_stereo);
            return;
        };

        let out_master_time = master_now_us + (out_idx as f64 / self.out_rate) * 1_000_000.0;
        let stream_time = front.target_play_time as f64
            + (self.src_pos / front.sample_rate as f64) * 1_000_000.0;
        let error_us = stream_time - out_master_time;

        // Large sync deviation (>25 ms): fade smoothly and re-lock to exact sample on next frame
        if error_us.abs() > 25_000.0 {
            self.fade_to_zero(out_idx, out_frames, &mut write_stereo);
            return;
        }

        // Smooth PI phase-locked rate adjustment (±1.2% max, ±150 µs quiet deadband)
        self.filtered_err_us = self.filtered_err_us * 0.90 + error_us * 0.10;
        if self.filtered_err_us.abs() > 150.0 {
            self.err_integral =
                (self.err_integral + self.filtered_err_us * 0.01).clamp(-50_000.0, 50_000.0);
        }
        let p_term = if self.filtered_err_us.abs() <= 150.0 {
            0.0
        } else {
            self.filtered_err_us * 4e-6
        };
        let rate_adj = -(p_term + self.err_integral * 2e-7).clamp(-0.012, 0.012);

        while out_idx < out_frames {
            let (front_frames, src_rate) = match self.queue.front() {
                Some(p) => (Self::packet_frames(p), p.sample_rate.max(1) as f64),
                None => {
                    self.fade_to_zero(out_idx, out_frames, &mut write_stereo);
                    return;
                }
            };

            // Advance across packet boundaries cleanly
            if self.src_pos >= front_frames as f64 {
                let overshoot = self.src_pos - front_frames as f64;
                let expected_next_start = self
                    .queue
                    .front()
                    .map(|p| {
                        p.target_play_time as f64 + (front_frames as f64 / src_rate) * 1_000_000.0
                    })
                    .unwrap_or(0.0);

                self.queue.pop_front();

                match self.queue.front() {
                    Some(next) => {
                        let gap_us = next.target_play_time as f64 - expected_next_start;
                        if gap_us > 2_000.0 {
                            // Packet drop gap: fade cleanly and re-lock on arrival time
                            self.fade_to_zero(out_idx, out_frames, &mut write_stereo);
                            return;
                        } else if gap_us < -2_000.0 {
                            self.src_pos = ((-gap_us * next.sample_rate as f64) / 1_000_000.0
                                + overshoot)
                                .max(0.0);
                        } else {
                            self.src_pos = overshoot;
                        }
                    }
                    None => {
                        self.fade_to_zero(out_idx, out_frames, &mut write_stereo);
                        return;
                    }
                }
                continue;
            }

            let front = self.queue.front().unwrap();
            let i0 = self.src_pos.floor() as usize;
            let frac = (self.src_pos - i0 as f64) as f32;
            let (l0, r0) = Self::read_stereo(front, i0);

            let (l1, r1) = if i0 + 1 < front_frames {
                Self::read_stereo(front, i0 + 1)
            } else if let Some(next) = self.queue.get(1) {
                let expected_end =
                    front.target_play_time as f64 + (front_frames as f64 / src_rate) * 1_000_000.0;
                if (next.target_play_time as f64 - expected_end).abs() <= 2_000.0
                    && Self::packet_frames(next) > 0
                {
                    Self::read_stereo(next, 0)
                } else {
                    (l0, r0)
                }
            } else {
                (l0, r0)
            };

            self.fade_gain = (self.fade_gain + (1.0 / 64.0)).min(1.0);
            let l = (l0 + (l1 - l0) * frac) * self.fade_gain;
            let r = (r0 + (r1 - r0) * frac) * self.fade_gain;
            self.last_l = l;
            self.last_r = r;

            write_stereo(out_idx, l, r);

            let step = (src_rate / self.out_rate) * (1.0 + rate_adj);
            self.src_pos += step;
            out_idx += 1;
        }
    }
}

#[inline]
fn write_output_frame_f32(data: &mut [f32], out_ch: usize, frame_idx: usize, l: f32, r: f32) {
    let base = frame_idx * out_ch;
    match out_ch {
        1 => data[base] = (l + r) * 0.5,
        2 => {
            data[base] = l;
            data[base + 1] = r;
        }
        _ => {
            data[base] = l;
            data[base + 1] = r;
            for ch in 2..out_ch {
                data[base + ch] = 0.0;
            }
        }
    }
}

#[inline]
fn write_output_frame_i16(data: &mut [i16], out_ch: usize, frame_idx: usize, l: f32, r: f32) {
    let to_i16 = |s: f32| (s.clamp(-1.0, 1.0) * 32767.0) as i16;
    let base = frame_idx * out_ch;
    match out_ch {
        1 => data[base] = to_i16((l + r) * 0.5),
        2 => {
            data[base] = to_i16(l);
            data[base + 1] = to_i16(r);
        }
        _ => {
            data[base] = to_i16(l);
            data[base + 1] = to_i16(r);
            for ch in 2..out_ch {
                data[base + ch] = 0;
            }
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

    let mono_clock = MonoClock::new();

    // 1. DISCOVERY & INITIAL NTP-STYLE CALIBRATION
    let sync_socket = UdpSocket::bind("0.0.0.0:0")
        .await
        .map_err(|e| e.to_string())?;
    sync_socket
        .set_broadcast(true)
        .map_err(|e| e.to_string())?;

    // Store (rtt_us, t1_local_us, offset_us)
    let mut initial_samples: Vec<(u64, f64, f64)> = Vec::with_capacity(40);
    let mut server_ip = String::new();

    let _ = app_handle.emit(
        "sync-update",
        SyncTelemetry {
            status: "Calibrating Initial Clock Sync (0/40)...".to_string(),
            alpha: 1.0,
            theta: 0.0,
            latency: 0.0,
        },
    );

    for i in 0..40 {
        let t1 = mono_clock.local_now_us();
        let ping = SyncPing {
            client_send_time: t1.round() as u64,
        };
        let bytes = bincode::serialize(&ping).unwrap();

        let _ = sync_socket.send_to(&bytes, "255.255.255.255:8080").await;

        let mut buf = [0u8; 1024];
        if let Ok(Ok((len, src))) =
            timeout(Duration::from_millis(250), sync_socket.recv_from(&mut buf)).await
        {
            if server_ip.is_empty() {
                server_ip = src.ip().to_string();
            }

            let t4 = mono_clock.local_now_us();
            if let Ok(pong) = bincode::deserialize::<SyncPong>(&buf[..len]) {
                let t2 = pong.master_recv_time as f64;
                let t3 = pong.master_send_time as f64;
                let rtt = ((t4 - t1) - (t3 - t2)).max(0.0);
                let offset = ((t2 - t1) + (t3 - t4)) / 2.0;

                initial_samples.push((rtt.round() as u64, t1, offset));
            }
        }

        tokio::time::sleep(Duration::from_millis(15)).await;

        if i % 10 == 0 {
            let _ = app_handle.emit(
                "sync-update",
                SyncTelemetry {
                    status: format!("Calibrating Initial Sync ({}/40)...", i),
                    alpha: 1.0,
                    theta: 0.0,
                    latency: 0.0,
                },
            );
        }
    }

    if initial_samples.len() < 8 {
        return Err("Failed to find Master Hub on local network. Check firewall.".to_string());
    }

    // Filter to lowest-RTT 30% (minimum 4) to eliminate Wi-Fi spike asymmetry on initial lock
    initial_samples.sort_by_key(|s| s.0);
    let keep = ((initial_samples.len() as f64 * 0.3).ceil() as usize).max(4);
    let best_samples: Vec<(u64, f64, f64)> = initial_samples.into_iter().take(keep).collect();

    let best_count = best_samples.len() as f64;
    let init_theta: f64 = best_samples.iter().map(|s| s.2).sum::<f64>() / best_count;
    let init_latency_ms: f64 =
        best_samples.iter().map(|s| (s.0 as f64 / 2.0) / 1000.0).sum::<f64>() / best_count;

    let t0 = mono_clock.wall_epoch_us as f64;
    let clock_state = Arc::new(ClockState::new(t0, 1.0, init_theta));

    let _ = app_handle.emit(
        "sync-update",
        SyncTelemetry {
            status: format!("LOCKED TO HUB: {}", server_ip),
            alpha: 1.0,
            theta: init_theta,
            latency: init_latency_ms,
        },
    );

    // 2. AUDIO ENGINE: Thread 1 (cpal RT PlayoutEngine) + Thread 2 (UDP Listener)
    let (pkt_tx, pkt_rx) = bounded::<AudioPacket>(256);
    let (init_tx, init_rx) = tokio::sync::oneshot::channel::<bool>();

    let play_flag = state.is_connected.clone();
    let keepalive_flag = state.is_connected.clone();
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
        let out_ch = stream_config.channels.max(1) as usize;
        let out_rate = stream_config.sample_rate.0;

        eprintln!(
            "AUDIO INIT: format={:?}, channels={}, rate={}",
            sample_format, out_ch, out_rate
        );

        let mut engine = PlayoutEngine::new(pkt_rx, out_rate);

        let stream_result = match sample_format {
            SampleFormat::F32 => device.build_output_stream(
                &stream_config,
                move |data: &mut [f32], _: &cpal::OutputCallbackInfo| {
                    let connected = play_flag.load(Ordering::Acquire);
                    let master_now = clock_state_rt.master_now_us(&mono_clock);
                    let out_frames = data.len() / out_ch;
                    engine.render(out_frames, connected, master_now, |idx, l, r| {
                        write_output_frame_f32(data, out_ch, idx, l, r);
                    });
                },
                |err| eprintln!("AUDIO RUNTIME ERROR (f32): {err}"),
                None,
            ),

            SampleFormat::I16 => device.build_output_stream(
                &stream_config,
                move |data: &mut [i16], _: &cpal::OutputCallbackInfo| {
                    let connected = play_flag.load(Ordering::Acquire);
                    let master_now = clock_state_rt.master_now_us(&mono_clock);
                    let out_frames = data.len() / out_ch;
                    engine.render(out_frames, connected, master_now, |idx, l, r| {
                        write_output_frame_i16(data, out_ch, idx, l, r);
                    });
                },
                |err| eprintln!("AUDIO RUNTIME ERROR (i16): {err}"),
                None,
            ),

            other => {
                eprintln!("AUDIO INIT: Unsupported sample format: {:?}", other);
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

        while keepalive_flag.load(Ordering::Acquire) {
            std::thread::sleep(Duration::from_millis(100));
        }
    });

    // Wait for audio stream initialization
    let init_success = matches!(
        timeout(Duration::from_secs(5), init_rx).await,
        Ok(Ok(true))
    );

    if !init_success {
        return Err("Failed to initialize mobile audio device.".to_string());
    }

    // THREAD 2: Direct UDP Audio Listener -> RT Channel
    let listen_flag = state.is_connected.clone();
    std::thread::spawn(move || {
        let audio_socket = match std::net::UdpSocket::bind("0.0.0.0:8081") {
            Ok(s) => s,
            Err(e) => {
                eprintln!("AUDIO NET: bind :8081 failed: {e}");
                return;
            }
        };

        let _ = audio_socket.set_read_timeout(Some(Duration::from_millis(50)));

        let mut buf = [0u8; 8192];
        while listen_flag.load(Ordering::Acquire) {
            if let Ok((len, _)) = audio_socket.recv_from(&mut buf) {
                if let Ok(packet) = bincode::deserialize::<AudioPacket>(&buf[..len]) {
                    let _ = pkt_tx.try_send(packet);
                }
            }
        }
    });

    // BACKGROUND SYNC TASK: Unicast OLS Linear Regression with dynamic RTT filtering
    let sync_flag = state.is_connected.clone();
    let app_handle_bg = app_handle.clone();
    let hub_addr = format!("{}:8080", server_ip);

    tokio::spawn(async move {
        let ka_socket = match UdpSocket::bind("0.0.0.0:0").await {
            Ok(s) => s,
            Err(e) => {
                eprintln!("SYNC TASK: bind failed: {e}");
                return;
            }
        };

        let mut buf = [0u8; 1024];
        let mut history: VecDeque<(f64, f64)> = best_samples
            .iter()
            .map(|&(_, t1, offset)| (t1 - t0, offset))
            .collect();
        let mut min_rtt_us = best_samples.iter().map(|s| s.0 as f64).fold(f64::MAX, f64::min);
        let mut smoothed_theta = init_theta;

        while sync_flag.load(Ordering::Acquire) {
            let t1 = mono_clock.local_now_us();
            let ping = SyncPing {
                client_send_time: t1.round() as u64,
            };

            if let Ok(bytes) = bincode::serialize(&ping) {
                let _ = ka_socket.send_to(&bytes, &hub_addr).await;
            }

            if let Ok(Ok((len, _))) =
                timeout(Duration::from_millis(350), ka_socket.recv_from(&mut buf)).await
            {
                let t4 = mono_clock.local_now_us();
                if let Ok(pong) = bincode::deserialize::<SyncPong>(&buf[..len]) {
                    let t2 = pong.master_recv_time as f64;
                    let t3 = pong.master_send_time as f64;
                    let rtt = ((t4 - t1) - (t3 - t2)).max(0.0);

                    if rtt < min_rtt_us {
                        min_rtt_us = rtt;
                    } else {
                        // Gentle baseline decay so permanent Wi-Fi shifts don't stall acceptance
                        min_rtt_us += 150.0;
                    }

                    let rtt_limit = (min_rtt_us * 2.0 + 6_000.0).max(25_000.0);
                    if rtt <= rtt_limit {
                        let offset = ((t2 - t1) + (t3 - t4)) / 2.0;
                        let latency_ms = (rtt / 2.0) / 1000.0;

                        if history.len() >= 75 {
                            history.pop_front();
                        }
                        history.push_back((t1 - t0, offset));

                        if history.len() >= 6 {
                            let n = history.len() as f64;
                            let mean_x = history.iter().map(|p| p.0).sum::<f64>() / n;
                            let mean_y = history.iter().map(|p| p.1).sum::<f64>() / n;

                            let mut sum_xx = 0.0_f64;
                            let mut sum_xy = 0.0_f64;
                            for &(x, y) in &history {
                                let cx = x - mean_x;
                                let cy = y - mean_y;
                                sum_xx += cx * cx;
                                sum_xy += cx * cy;
                            }

                            if sum_xx > 1e-3 {
                                let m = (sum_xy / sum_xx).clamp(-0.0005, 0.0005);
                                let new_alpha = 1.0 + m;
                                let target_theta = mean_y - m * mean_x;
                                smoothed_theta += (target_theta - smoothed_theta) * 0.25;

                                clock_state.set(new_alpha, smoothed_theta);

                                let _ = app_handle_bg.emit(
                                    "sync-update",
                                    SyncTelemetry {
                                        status: "ACTIVE SYNC".to_string(),
                                        alpha: new_alpha,
                                        theta: smoothed_theta,
                                        latency: latency_ms,
                                    },
                                );
                            }
                        }
                    }
                }
            }

            tokio::time::sleep(Duration::from_millis(400)).await;
        }
    });

    guard.defused = true;
    Ok("Connected and Synced.".to_string())
}

#[command]
fn disconnect(state: State<AppState>) -> String {
    state.is_connected.store(false, Ordering::Release);
    "Disconnected.".to_string()
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    tauri::Builder::default()
        .plugin(tauri_plugin_opener::init())
        .manage(AppState {
            is_connected: Arc::new(AtomicBool::new(false)),
        })
        .invoke_handler(tauri::generate_handler![connect_to_hub, disconnect])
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

// NOTE: `ndk_context::initialize_android_context` is already called by `tao`
// (via `Rust.onCreate`) using a GlobalRef before `run()` starts. Calling it
// again inside `JNI_OnLoad` causes `ndk_context`'s `assert!(previous.is_none())`
// to panic and abort (`SIGABRT`) on app launch.
