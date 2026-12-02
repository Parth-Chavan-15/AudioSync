// Prevents additional console window on Windows in release, DO NOT REMOVE!!
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use serde::{Deserialize, Serialize};
use std::collections::{HashMap, VecDeque};
use std::net::{IpAddr, SocketAddr, UdpSocket as StdUdpSocket};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tauri::{command, AppHandle, Emitter, Manager, State};
use tokio::net::UdpSocket;

use sync_audio_engine::clock::{ClockState, MonoClock};
use sync_audio_engine::codec::{encode_adpcm4_stereo, encode_pcm16};
use sync_audio_engine::net::{tune_std_udp_socket, tune_tokio_udp_socket, DSCP_EF_TOS};
use sync_audio_engine::playout::PlayoutEngine;
use sync_audio_engine::protocol::{
    AudioEncoding, AudioPacket, DecodedAudioFrame, FecSlice, SyncPing, SyncPong,
};
use wasapi::{AudioClient, Device, DeviceCollection, DeviceState, Direction, ShareMode};
use windows::core::PCWSTR;
use windows::Win32::Foundation::HANDLE;
use windows::Win32::System::Threading::{
    AvRevertMmThreadCharacteristics, AvSetMmThreadCharacteristicsW,
};

struct CapturedBatch {
    capture_end_us: u64,
    sample_rate: u32,
    samples: Vec<f32>,
}

#[derive(Clone, Serialize)]
struct ClientTelemetryEvent {
    id: u64,
    ip: String,
    last_seen: u64,
    drops_recovered: u32,
    drops_unrecovered: u32,
    buffer_ms: f64,
}

#[derive(Clone, Serialize, Deserialize)]
struct HubStatsEvent {
    buffer_ms: f64,
    fec_mode: String,
}

struct ConnectedClient {
    audio_target: SocketAddr,
    ip: IpAddr,
    last_seen_us: u64,
    last_ui_emit_us: u64,
    underruns: u32,
    drops_recovered: u32,
    drops_unrecovered: u32,
}

/// Automatically adapts target playout headroom `[45 ms .. 250 ms]` based purely on real
/// active packet/underrun loss — never triggering false ramps during silence or warmup.
struct AdaptiveController {
    floor_us: u32,
    max_us: u32,
    target_us: Arc<AtomicU32>,
    last_ramp_up_us: u64,
    last_decay_us: u64,
    clean_since_us: u64,
}

impl AdaptiveController {
    fn new(buffer_atomic: Arc<AtomicU32>, now_us: u64) -> Self {
        let init_us = 100_000u32;
        buffer_atomic.store(init_us, Ordering::Release);
        Self {
            floor_us: 45_000,
            max_us: 250_000,
            target_us: buffer_atomic,
            last_ramp_up_us: now_us,
            last_decay_us: now_us,
            clean_since_us: now_us,
        }
    }

    fn reset(&mut self, now_us: u64) {
        self.target_us.store(100_000, Ordering::Release);
        self.clean_since_us = now_us;
        self.last_ramp_up_us = now_us;
        self.last_decay_us = now_us;
    }

    fn on_client_feedback(
        &mut self,
        now_us: u64,
        delta_underruns: u32,
        delta_unrecovered: u32,
        headroom_us: i32,
    ) {
        let cur = self.target_us.load(Ordering::Acquire);
        // Only ramp when real mid-stream underruns or unrecovered packet drops occur
        if delta_underruns > 0 || delta_unrecovered > 1 {
            self.clean_since_us = now_us;
            if now_us.saturating_sub(self.last_ramp_up_us) >= 1_500_000 {
                let next = (cur + 25_000).min(self.max_us);
                self.target_us.store(next, Ordering::Release);
                self.last_ramp_up_us = now_us;
            }
        } else if headroom_us > 15_000
            && now_us.saturating_sub(self.clean_since_us) >= 15_000_000
            && now_us.saturating_sub(self.last_decay_us) >= 1_000_000
        {
            let next = cur.saturating_sub(1_000).max(self.floor_us);
            self.target_us.store(next, Ordering::Release);
            self.last_decay_us = now_us;
        }
    }
}

struct AppState {
    is_broadcasting: Arc<AtomicBool>,
    clock: MonoClock,
    clients: Arc<Mutex<HashMap<u64, ConnectedClient>>>,
    target_buffer_us: Arc<AtomicU32>,
    adaptive: Arc<Mutex<AdaptiveController>>,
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

struct MmcssGuard {
    handle: Option<HANDLE>,
}

impl MmcssGuard {
    fn boost_pro_audio() -> Self {
        let wide: Vec<u16> = "Pro Audio\0".encode_utf16().collect();
        let mut task_idx = 0u32;
        let handle = unsafe { AvSetMmThreadCharacteristicsW(PCWSTR(wide.as_ptr()), &mut task_idx) };
        Self {
            handle: handle.ok(),
        }
    }
}

impl Drop for MmcssGuard {
    fn drop(&mut self) {
        if let Some(h) = self.handle {
            unsafe {
                let _ = AvRevertMmThreadCharacteristics(h);
            }
        }
    }
}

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

/// Automatically selects a physical output device for mirrored PC playout ONLY when Windows'
/// current default render endpoint is a virtual sink (so zero manual settings or echo occur).
fn detect_virtual_sink_mirror_target(capture_id: &str, capture_name: &str) -> Option<Device> {
    let lower = capture_name.to_lowercase();
    let is_virtual = lower.contains("cable")
        || lower.contains("virtual")
        || lower.contains("voicemeeter")
        || lower.contains("vad");
    if !is_virtual {
        return None;
    }
    let collection = DeviceCollection::new(&Direction::Render).ok()?;
    let mut fallback: Option<Device> = None;
    for dev in (&collection).into_iter().flatten() {
        if !matches!(dev.get_state(), Ok(DeviceState::Active)) {
            continue;
        }
        let Ok(id) = dev.get_id() else { continue };
        let Ok(name) = dev.get_friendlyname() else { continue };
        let n_low = name.to_lowercase();
        if id == capture_id
            || n_low.contains("cable")
            || n_low.contains("virtual")
            || n_low.contains("voicemeeter")
            || n_low.contains("vad")
        {
            continue;
        }
        // Prefer analog/USB speakers or headphones over secondary HDMI/DisplayPort audio sinks
        if n_low.contains("speaker")
            || n_low.contains("headphone")
            || n_low.contains("realtek")
            || n_low.contains("usb")
        {
            return Some(dev);
        }
        if fallback.is_none() {
            fallback = Some(dev);
        }
    }
    fallback
}

#[derive(Clone)]
struct SentHistorySlice {
    seq: u64,
    target_play_time: u64,
    frames: u16,
    adpcm4: Vec<u8>,
}

fn spawn_local_pc_render(
    is_broadcasting: Arc<AtomicBool>,
    render_device_id: String,
    hub_clock: MonoClock,
    local_rx: crossbeam_channel::Receiver<DecodedAudioFrame>,
) {
    std::thread::spawn(move || {
        let _mmcss = MmcssGuard::boost_pro_audio();
        if wasapi::initialize_mta().is_err() {
            return;
        }

        while is_broadcasting.load(Ordering::Acquire) {
            let device = DeviceCollection::new(&Direction::Render)
                .ok()
                .and_then(|c| {
                    (&c).into_iter()
                        .flatten()
                        .find(|d| d.get_id().ok().as_deref() == Some(&render_device_id))
                });
            let Some(device) = device else {
                std::thread::sleep(Duration::from_millis(500));
                continue;
            };

            let Ok(mut client) = device.get_iaudioclient() else {
                std::thread::sleep(Duration::from_millis(500));
                continue;
            };
            let Ok(format) = client.get_mixformat() else {
                std::thread::sleep(Duration::from_millis(500));
                continue;
            };

            let sample_rate = format.get_samplespersec();
            let channels = format.get_nchannels() as usize;
            let (def_period, _) = client.get_periods().unwrap_or((100_000, 100_000));
            let period_us = (def_period as f64) * 0.1;

            if client
                .initialize_client(
                    &format,
                    def_period.max(100_000),
                    &Direction::Render,
                    &ShareMode::Shared,
                    true,
                )
                .is_err()
            {
                std::thread::sleep(Duration::from_millis(500));
                continue;
            }

            let Ok(h_event) = client.set_get_eventhandle() else {
                std::thread::sleep(Duration::from_millis(500));
                continue;
            };
            let Ok(render_client) = client.get_audiorenderclient() else {
                std::thread::sleep(Duration::from_millis(500));
                continue;
            };
            if client.start_stream().is_err() {
                std::thread::sleep(Duration::from_millis(500));
                continue;
            }

            let _stream_guard = StreamGuard { client };
            let identity_clock = ClockState::identity(&hub_clock);
            let mut engine = PlayoutEngine::new(local_rx.clone(), sample_rate);
            let bytes_per_frame = channels * 4;
            let max_frames = _stream_guard.client.get_bufferframecount().unwrap_or(2048) as usize;
            let mut byte_buf = vec![0u8; max_frames * bytes_per_frame];

            while is_broadcasting.load(Ordering::Acquire) {
                let _ = h_event.wait_for_event(100);
                let Ok(avail) = _stream_guard.client.get_available_space_in_frames() else {
                    break;
                };
                let avail_frames = avail as usize;
                if avail_frames == 0 {
                    continue;
                }

                let padding = _stream_guard.client.get_current_padding().unwrap_or(0) as f64;
                let hw_latency_us =
                    (padding / sample_rate.max(1) as f64) * 1_000_000.0 + period_us * 0.5;
                let speaker_now = identity_clock.master_now_us(&hub_clock) + hw_latency_us;

                let needed_bytes = avail_frames * bytes_per_frame;
                if byte_buf.len() < needed_bytes {
                    byte_buf.resize(needed_bytes, 0);
                }

                engine.render(avail_frames, true, speaker_now, |idx, l, r| {
                    let base = idx * bytes_per_frame;
                    match channels {
                        1 => {
                            let mono = ((l + r) * 0.5).to_ne_bytes();
                            byte_buf[base..base + 4].copy_from_slice(&mono);
                        }
                        2 => {
                            byte_buf[base..base + 4].copy_from_slice(&l.to_ne_bytes());
                            byte_buf[base + 4..base + 8].copy_from_slice(&r.to_ne_bytes());
                        }
                        _ => {
                            byte_buf[base..base + 4].copy_from_slice(&l.to_ne_bytes());
                            byte_buf[base + 4..base + 8].copy_from_slice(&r.to_ne_bytes());
                            for ch in 2..channels {
                                byte_buf[base + ch * 4..base + ch * 4 + 4].fill(0);
                            }
                        }
                    }
                });

                if render_client
                    .write_to_device(avail_frames, bytes_per_frame, &byte_buf[..needed_bytes], None)
                    .is_err()
                {
                    break;
                }
            }
            std::thread::sleep(Duration::from_millis(200));
        }
    });
}

#[command]
fn start_broadcast(app_handle: AppHandle, state: State<AppState>) -> Result<String, String> {
    if state
        .is_broadcasting
        .compare_exchange(false, true, Ordering::Acquire, Ordering::Relaxed)
        .is_err()
    {
        return Ok("Broadcast is already running.".to_string());
    }

    state.adaptive.lock().unwrap().reset(state.clock.now_us());

    let ui_guard = BroadcastGuard {
        flag: state.is_broadcasting.clone(),
    };

    let socket = match StdUdpSocket::bind("0.0.0.0:0") {
        Ok(s) => s,
        Err(e) => return Err(format!("Failed to bind UDP socket: {}", e)),
    };

    let _ = socket.set_broadcast(true);
    tune_std_udp_socket(&socket, None, Some(1_048_576), Some(DSCP_EF_TOS));

    let is_broadcasting = state.is_broadcasting.clone();
    let clients = state.clients.clone();
    let hub_clock = state.clock;
    let target_buffer_us = state.target_buffer_us.clone();

    let (audio_tx, audio_rx) = crossbeam_channel::bounded::<CapturedBatch>(64);
    let (init_tx, init_rx) = crossbeam_channel::bounded::<()>(1);
    let (local_tx, local_rx) = crossbeam_channel::bounded::<DecodedAudioFrame>(256);
    let local_tx_opt = Some(local_tx);

    // PRODUCER THREAD: Automatic MMCSS Pro Audio WASAPI Loopback
    let producer_flag = is_broadcasting.clone();
    let mirror_flag = is_broadcasting.clone();
    let mirror_clock = hub_clock;
    let mirror_rx = local_rx;
    std::thread::spawn(move || {
        let _mmcss = MmcssGuard::boost_pro_audio();
        if wasapi::initialize_mta().is_err() {
            eprintln!("CRITICAL ERROR: Failed to initialize COM MTA.");
            return;
        }

        let mut first_init = true;
        let mut mirror_started = false;

        while producer_flag.load(Ordering::Acquire) {
            let Ok(device) = wasapi::get_default_device(&Direction::Render) else {
                std::thread::sleep(Duration::from_millis(500));
                continue;
            };

            let cap_id = device.get_id().unwrap_or_default();
            let cap_name = device.get_friendlyname().unwrap_or_default();
            if !mirror_started {
                if let Some(physical) = detect_virtual_sink_mirror_target(&cap_id, &cap_name) {
                    if let Ok(phys_id) = physical.get_id() {
                        spawn_local_pc_render(
                            mirror_flag.clone(),
                            phys_id,
                            mirror_clock,
                            mirror_rx.clone(),
                        );
                        mirror_started = true;
                    }
                }
            }

            let Ok(mut client) = device.get_iaudioclient() else {
                std::thread::sleep(Duration::from_millis(500));
                continue;
            };
            let Ok(format) = client.get_mixformat() else {
                std::thread::sleep(Duration::from_millis(500));
                continue;
            };

            if format.get_bitspersample() != 32
                || !matches!(format.get_subformat(), Ok(wasapi::SampleType::Float))
            {
                std::thread::sleep(Duration::from_millis(500));
                continue;
            }

            let sample_rate = format.get_samplespersec();
            let channels = format.get_nchannels() as usize;
            let (def_period, _) = client.get_periods().unwrap_or((100_000, 100_000));

            if client
                .initialize_client(
                    &format,
                    def_period.max(100_000),
                    &Direction::Capture,
                    &ShareMode::Shared,
                    true,
                )
                .is_err()
            {
                std::thread::sleep(Duration::from_millis(500));
                continue;
            }

            let Ok(h_event) = client.set_get_eventhandle() else {
                std::thread::sleep(Duration::from_millis(500));
                continue;
            };
            let Ok(capture_client) = client.get_audiocaptureclient() else {
                std::thread::sleep(Duration::from_millis(500));
                continue;
            };
            if client.start_stream().is_err() {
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

            eprintln!("WASAPI CAPTURE: '{}' ({}Hz, {}ch).", cap_name, sample_rate, channels);

            while producer_flag.load(Ordering::Acquire) {
                let _ = h_event.wait_for_event(100);
                let mut device_failed = false;
                let mut batch_samples: Vec<f32> = Vec::with_capacity(2048);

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
                        Err(_) => {
                            device_failed = true;
                            break;
                        }
                    }
                }

                if !batch_samples.is_empty() {
                    let capture_end_us = hub_clock.now_us();
                    let _ = audio_tx.try_send(CapturedBatch {
                        capture_end_us,
                        sample_rate,
                        samples: batch_samples,
                    });
                }

                if device_failed {
                    break;
                }
            }

            std::thread::sleep(Duration::from_millis(200));
        }
    });

    if init_rx.recv_timeout(Duration::from_secs(3)).is_err() {
        return Err("Audio device initialization failed. Check Windows sound settings.".to_string());
    }

    // CONSUMER / PACING THREAD: Slewed Adaptive Lookahead (zero step jumps) + Auto FEC
    let consumer_flag = is_broadcasting.clone();
    std::thread::spawn(move || {
        let _mmcss = MmcssGuard::boost_pro_audio();
        let _guard = ui_guard;

        const FRAMES_SINGLE_HIFI: usize = 160;
        const FRAMES_MULTI_HIFI: usize = 240; // 200 pps: lossless PCM16 + 1x FEC fits < 1280B MTU
        const FRAMES_COMPACT_FEC: usize = 320; // 150 pps: ADPCM4 + 2x FEC fits < 1280B MTU
        const FRAMES_SWARM_COMPACT: usize = 360; // 133 pps for 8+ clients: 3x ADPCM4 fits < 1280B MTU
        const MAX_BUFFER_SLEW_PER_PKT_US: f64 = 3.0; // ~900 µs/sec smooth slew — zero timeline gaps!

        let mut sequence_number: u64 = 0;
        let mut anchor_us: Option<f64> = None;
        let mut last_sample_rate: u32 = 0;
        let mut smoothed_buffer_us: f64 = target_buffer_us.load(Ordering::Acquire) as f64;
        let mut client_snapshot: Vec<SocketAddr> = Vec::with_capacity(32);
        let mut fec_ring: VecDeque<SentHistorySlice> = VecDeque::with_capacity(4);
        let mut last_stats_emit_us: u64 = 0;
        let mut carry_samples: Vec<f32> = Vec::with_capacity(FRAMES_SWARM_COMPACT * 2);

        while consumer_flag.load(Ordering::Acquire) {
            match audio_rx.recv_timeout(Duration::from_millis(250)) {
                Ok(batch) => {
                    if batch.samples.len() < 2 || batch.sample_rate == 0 {
                        continue;
                    }

                    if last_sample_rate != batch.sample_rate {
                        carry_samples.clear();
                    }
                    carry_samples.extend_from_slice(&batch.samples);
                    let carry_frames = carry_samples.len() / 2;

                    let (client_count, drops_seen, now) = {
                        let now = hub_clock.now_us();
                        let mut map = clients.lock().unwrap();
                        map.retain(|_, c| now.saturating_sub(c.last_seen_us) < 20_000_000);
                        client_snapshot.clear();
                        client_snapshot.extend(map.values().map(|c| c.audio_target));
                        let drops = map.values().any(|c| c.drops_unrecovered > 2);
                        (client_snapshot.len(), drops, now)
                    };

                    let use_compact_fec = client_count >= 3 || drops_seen;
                    let frames_per_pkt = if client_count >= 8 {
                        FRAMES_SWARM_COMPACT
                    } else if use_compact_fec {
                        FRAMES_COMPACT_FEC
                    } else if client_count >= 2 {
                        FRAMES_MULTI_HIFI
                    } else {
                        FRAMES_SINGLE_HIFI
                    };
                    let samples_per_pkt = frames_per_pkt * 2;
                    let usable_len = (carry_samples.len() / samples_per_pkt) * samples_per_pkt;
                    if usable_len == 0 {
                        continue;
                    }

                    let carry_dur_us =
                        (carry_frames as f64 / batch.sample_rate as f64) * 1_000_000.0;
                    let wall_start_us = batch.capture_end_us as f64 - carry_dur_us;

                    let mut cur_anchor = match anchor_us {
                        Some(prev)
                            if last_sample_rate == batch.sample_rate
                                && (wall_start_us - prev).abs() <= 40_000.0 =>
                        {
                            prev + (wall_start_us - prev) * 0.015
                        }
                        _ => wall_start_us,
                    };
                    last_sample_rate = batch.sample_rate;

                    let goal_buffer_us = target_buffer_us.load(Ordering::Acquire) as f64;

                    for chunk in carry_samples[..usable_len].chunks_exact(samples_per_pkt) {
                        let chunk_frames = chunk.len() / 2;

                        // Slew playout lookahead smoothly (±3 µs per 3.33 ms packet = ±900 ppm)
                        let diff = goal_buffer_us - smoothed_buffer_us;
                        if diff.abs() <= MAX_BUFFER_SLEW_PER_PKT_US {
                            smoothed_buffer_us = goal_buffer_us;
                        } else {
                            smoothed_buffer_us += diff.signum() * MAX_BUFFER_SLEW_PER_PKT_US;
                        }

                        let target_play_time = (cur_anchor + smoothed_buffer_us).round() as u64;

                        if let Some(ref local_tx) = local_tx_opt {
                            let _ = local_tx.try_send(DecodedAudioFrame {
                                sequence_number,
                                target_play_time,
                                sample_rate: batch.sample_rate,
                                channels: 2,
                                samples: chunk.to_vec(),
                            });
                        }

                        let adpcm_cur = encode_adpcm4_stereo(chunk);
                        if !client_snapshot.is_empty() {
                            let (primary_encoding, primary_data, fec_depth) = if use_compact_fec {
                                (AudioEncoding::Adpcm4, adpcm_cur.clone(), 2usize)
                            } else {
                                (AudioEncoding::Pcm16, encode_pcm16(chunk), 1usize)
                            };

                            let mut fec_slices = Vec::with_capacity(fec_depth);
                            for back in fec_ring.iter().rev().take(fec_depth) {
                                let seq_diff = sequence_number.saturating_sub(back.seq);
                                if (1..=3).contains(&seq_diff) {
                                    fec_slices.push(FecSlice {
                                        seq_offset: seq_diff as u8,
                                        target_offset_us: target_play_time
                                            .saturating_sub(back.target_play_time)
                                            .min(u32::MAX as u64)
                                            as u32,
                                        frames: back.frames,
                                        encoding: AudioEncoding::Adpcm4,
                                        data: back.adpcm4.clone(),
                                    });
                                }
                            }

                            let packet = AudioPacket {
                                sequence_number,
                                target_play_time,
                                sample_rate: batch.sample_rate,
                                channels: 2,
                                primary_frames: chunk_frames as u16,
                                primary_encoding,
                                primary_data,
                                fec_slices,
                            };

                            if let Ok(bytes) = bincode::serialize(&packet) {
                                let n = client_snapshot.len();
                                let start_idx = (sequence_number as usize) % n;
                                for offset in 0..n {
                                    let addr = client_snapshot[(start_idx + offset) % n];
                                    let _ = socket.send_to(&bytes, addr);
                                    // Smooth TX ring pressure when blasting 6+ phones concurrently
                                    if n >= 6 && (offset & 3) == 3 {
                                        std::thread::yield_now();
                                    }
                                }
                            }
                        }

                        if fec_ring.len() >= 3 {
                            fec_ring.pop_front();
                        }
                        fec_ring.push_back(SentHistorySlice {
                            seq: sequence_number,
                            target_play_time,
                            frames: chunk_frames as u16,
                            adpcm4: adpcm_cur,
                        });

                        sequence_number += 1;
                        cur_anchor +=
                            (chunk_frames as f64 / batch.sample_rate as f64) * 1_000_000.0;
                    }

                    carry_samples.drain(..usable_len);

                    if now.saturating_sub(last_stats_emit_us) >= 1_000_000 {
                        last_stats_emit_us = now;
                        let _ = app_handle.emit(
                            "hub-stats",
                            HubStatsEvent {
                                buffer_ms: smoothed_buffer_us / 1000.0,
                                fec_mode: if use_compact_fec {
                                    "Auto 3x-FEC Compact".to_string()
                                } else {
                                    "Auto HiFi PCM16 + FEC".to_string()
                                },
                            },
                        );
                    }

                    anchor_us = Some(cur_anchor);
                }

                Err(crossbeam_channel::RecvTimeoutError::Timeout) => {
                    carry_samples.clear();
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
    clients: Arc<Mutex<HashMap<u64, ConnectedClient>>>,
    buffer_us: Arc<AtomicU32>,
    adaptive: Arc<Mutex<AdaptiveController>>,
) {
    let socket = match UdpSocket::bind("0.0.0.0:8080").await {
        Ok(s) => s,
        Err(e) => {
            eprintln!("CRITICAL ERROR: Time server failed to bind port 8080: {}", e);
            return;
        }
    };
    tune_tokio_udp_socket(&socket, Some(524_288), Some(524_288), Some(DSCP_EF_TOS));

    let mut buf = [0u8; 1024];

    loop {
        if let Ok((len, client_addr)) = socket.recv_from(&mut buf).await {
            let t1 = hub_clock.now_us();

            let Ok(ping) = bincode::deserialize::<SyncPing>(&buf[..len]) else {
                continue;
            };

            let client_id = if ping.client_id != 0 {
                ping.client_id
            } else {
                match client_addr.ip() {
                    IpAddr::V4(v4) => u32::from(v4) as u64,
                    IpAddr::V6(_) => 1,
                }
            };

            let client_ip = client_addr.ip();
            let audio_target = SocketAddr::new(client_ip, 8081);

            let (current_buf_us, delta_u, delta_unrec, emit_payload) = {
                let mut map = clients.lock().unwrap();
                let entry = map.entry(client_id).or_insert_with(|| ConnectedClient {
                    audio_target,
                    ip: client_ip,
                    last_seen_us: t1,
                    last_ui_emit_us: 0,
                    underruns: ping.underruns,
                    drops_recovered: ping.drops_recovered,
                    drops_unrecovered: ping.drops_unrecovered,
                });
                let delta_u = ping.underruns.saturating_sub(entry.underruns);
                let delta_unrec = ping.drops_unrecovered.saturating_sub(entry.drops_unrecovered);
                entry.audio_target = audio_target;
                entry.ip = client_ip;
                entry.last_seen_us = t1;
                entry.underruns = ping.underruns;
                entry.drops_recovered = ping.drops_recovered;
                entry.drops_unrecovered = ping.drops_unrecovered;
                let buf_snapshot = buffer_us.load(Ordering::Acquire);
                let emit_payload = if t1.saturating_sub(entry.last_ui_emit_us) >= 400_000 {
                    entry.last_ui_emit_us = t1;
                    Some(ClientTelemetryEvent {
                        id: client_id,
                        ip: client_ip.to_string(),
                        last_seen: t1,
                        drops_recovered: entry.drops_recovered,
                        drops_unrecovered: entry.drops_unrecovered,
                        buffer_ms: buf_snapshot as f64 / 1000.0,
                    })
                } else {
                    None
                };
                (buf_snapshot, delta_u, delta_unrec, emit_payload)
            };

            let t2 = hub_clock.now_us();
            let pong = SyncPong {
                client_send_time: ping.client_send_time,
                master_recv_time: t1,
                master_send_time: t2,
                playout_buffer_us: current_buf_us,
                trim_us: 0,
            };
            if let Ok(pong_bytes) = bincode::serialize(&pong) {
                let _ = socket.send_to(&pong_bytes, client_addr).await;
            }

            {
                let mut ctrl = adaptive.lock().unwrap();
                ctrl.on_client_feedback(t1, delta_u, delta_unrec, ping.queue_headroom_us);
            }

            if let Some(payload) = emit_payload {
                let _ = app_handle.emit("client-ping", payload);
            }
        }
    }
}

fn main() {
    let hub_clock = MonoClock::new();
    let buffer_us = Arc::new(AtomicU32::new(100_000));
    let adaptive = Arc::new(Mutex::new(AdaptiveController::new(
        buffer_us.clone(),
        hub_clock.now_us(),
    )));

    tauri::Builder::default()
        .plugin(tauri_plugin_opener::init())
        .manage(AppState {
            is_broadcasting: Arc::new(AtomicBool::new(false)),
            clock: hub_clock,
            clients: Arc::new(Mutex::new(HashMap::new())),
            target_buffer_us: buffer_us,
            adaptive,
        })
        .setup(move |app| {
            let handle = app.handle().clone();
            let state = app.state::<AppState>();
            let clients = state.clients.clone();
            let clock = state.clock;
            let buf = state.target_buffer_us.clone();
            let adap = state.adaptive.clone();

            std::thread::spawn(move || {
                tokio::runtime::Runtime::new()
                    .expect("Failed to create Tokio runtime")
                    .block_on(start_time_server(handle, clock, clients, buf, adap));
            });

            Ok(())
        })
        .invoke_handler(tauri::generate_handler![start_broadcast, stop_broadcast])
        .run(tauri::generate_context!())
        .expect("error while running tauri application");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn adaptive_controller_ignores_idle_zero_headroom_and_ramps_only_on_real_loss() {
        let buf = Arc::new(AtomicU32::new(0));
        let mut ctrl = AdaptiveController::new(buf.clone(), 0);
        assert_eq!(buf.load(Ordering::Acquire), 100_000);

        // Idle phone (q = 0, delta_underruns = 0) must NOT trigger ramp-up
        ctrl.on_client_feedback(5_000_000, 0, 0, 0);
        assert_eq!(buf.load(Ordering::Acquire), 100_000);

        // Real active underrun ramps target cleanly
        ctrl.on_client_feedback(6_000_000, 1, 0, 10_000);
        assert_eq!(buf.load(Ordering::Acquire), 125_000);

        // 15s+ clean healthy playout decays smoothly toward 45 ms floor
        for sec in 22..=35 {
            ctrl.on_client_feedback(sec * 1_000_000, 0, 0, 30_000);
        }
        assert!(buf.load(Ordering::Acquire) < 125_000);
        assert!(buf.load(Ordering::Acquire) >= 45_000);
    }
}
