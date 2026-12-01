// Prevents additional console window on Windows in release, DO NOT REMOVE!!
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use serde::{Deserialize, Serialize};
use std::collections::{HashMap, VecDeque};
use std::net::{IpAddr, Ipv4Addr, SocketAddr, UdpSocket as StdUdpSocket};
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU32, Ordering};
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
use windows::Win32::NetworkManagement::IpHelper::{GetIpAddrTable, MIB_IPADDRTABLE};
use windows::Win32::System::Threading::{
    AvRevertMmThreadCharacteristics, AvSetMmThreadCharacteristicsW,
};

/// Pre-chunked stereo f32 batch captured from Windows WASAPI loopback.
struct CapturedBatch {
    capture_end_us: u64,
    sample_rate: u32,
    samples: Vec<f32>, // always interleaved 2ch stereo
}

#[derive(Clone, Serialize)]
struct ClientTelemetryEvent {
    id: u64,
    ip: String,
    last_seen: u64,
    underruns: u32,
    drops_recovered: u32,
    drops_unrecovered: u32,
    headroom_ms: f64,
    trim_ms: f32,
    buffer_ms: f64,
}

#[derive(Clone, Serialize)]
struct HubStatsEvent {
    buffer_ms: f64,
    fec_mode: String,
    packet_bytes: usize,
}

#[derive(Clone, Serialize)]
struct AudioDeviceInfo {
    id: String,
    name: String,
    is_default: bool,
}

#[derive(Clone, Copy, Deserialize, Debug, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
enum LatencyProfile {
    UltraLow,
    Balanced,
    Party,
}

impl LatencyProfile {
    fn bounds_us(self) -> (u32, u32, u32) {
        match self {
            // (floor_us, initial_us, max_us)
            Self::UltraLow => (35_000, 45_000, 250_000),
            Self::Balanced => (75_000, 95_000, 250_000),
            Self::Party => (180_000, 220_000, 280_000),
        }
    }
}

struct ConnectedClient {
    audio_target: SocketAddr,
    ip: IpAddr,
    last_seen_us: u64,
    last_ui_emit_us: u64,
    underruns: u32,
    drops_recovered: u32,
    drops_unrecovered: u32,
    headroom_us: i32,
    trim_us: i32,
}

struct AdaptiveController {
    floor_us: u32,
    max_us: u32,
    current_us: Arc<AtomicU32>,
    last_ramp_up_us: u64,
    last_decay_us: u64,
    clean_since_us: u64,
    force_compact_fec: bool,
}

impl AdaptiveController {
    fn new(profile: LatencyProfile, buffer_atomic: Arc<AtomicU32>, now_us: u64) -> Self {
        let (floor_us, init_us, max_us) = profile.bounds_us();
        buffer_atomic.store(init_us, Ordering::Release);
        Self {
            floor_us,
            max_us,
            current_us: buffer_atomic,
            last_ramp_up_us: now_us,
            last_decay_us: now_us,
            clean_since_us: now_us,
            force_compact_fec: profile == LatencyProfile::Party,
        }
    }

    fn configure(&mut self, profile: LatencyProfile, now_us: u64) {
        let (floor_us, init_us, max_us) = profile.bounds_us();
        self.floor_us = floor_us;
        self.max_us = max_us;
        self.force_compact_fec = profile == LatencyProfile::Party;
        self.current_us.store(init_us, Ordering::Release);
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
        let cur = self.current_us.load(Ordering::Acquire);
        if delta_underruns > 0 || delta_unrecovered > 2 || headroom_us < 8_000 {
            self.clean_since_us = now_us;
            if now_us.saturating_sub(self.last_ramp_up_us) >= 750_000 {
                let next = (cur + 25_000).min(self.max_us);
                self.current_us.store(next, Ordering::Release);
                self.last_ramp_up_us = now_us;
            }
        } else if now_us.saturating_sub(self.clean_since_us) >= 12_000_000
            && now_us.saturating_sub(self.last_decay_us) >= 1_000_000
            && headroom_us > 18_000
        {
            let next = cur.saturating_sub(1_500).max(self.floor_us);
            self.current_us.store(next, Ordering::Release);
            self.last_decay_us = now_us;
        }
    }
}

struct AppState {
    is_broadcasting: Arc<AtomicBool>,
    clock: MonoClock,
    clients: Arc<Mutex<HashMap<u64, ConnectedClient>>>,
    buffer_us: Arc<AtomicU32>,
    adaptive: Arc<Mutex<AdaptiveController>>,
    local_trim_us: Arc<AtomicI32>,
    compact_fec_override: Arc<AtomicBool>,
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

/// Promotes the calling Windows audio thread into MMCSS `"Pro Audio"` real-time priority.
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

fn find_render_device(device_id: Option<&str>) -> Option<Device> {
    let want_id = match device_id {
        Some(id) if !id.is_empty() && id != "default" => id,
        _ => return wasapi::get_default_device(&Direction::Render).ok(),
    };

    let collection = DeviceCollection::new(&Direction::Render).ok()?;
    for dev in (&collection).into_iter().flatten() {
        if let Ok(id) = dev.get_id() {
            if id == want_id {
                return Some(dev);
            }
        }
    }
    None
}

#[command]
fn list_audio_devices() -> Result<Vec<AudioDeviceInfo>, String> {
    let _ = wasapi::initialize_mta();
    let default_id = wasapi::get_default_device(&Direction::Render)
        .ok()
        .and_then(|d| d.get_id().ok())
        .unwrap_or_default();

    let collection = DeviceCollection::new(&Direction::Render)
        .map_err(|e| format!("Failed to enumerate audio endpoints: {e}"))?;

    let mut out = Vec::new();
    for dev in (&collection).into_iter().flatten() {
        if !matches!(dev.get_state(), Ok(DeviceState::Active)) {
            continue;
        }
        if let (Ok(id), Ok(name)) = (dev.get_id(), dev.get_friendlyname()) {
            out.push(AudioDeviceInfo {
                is_default: id == default_id,
                id,
                name,
            });
        }
    }
    Ok(out)
}

#[command]
fn list_hub_ips() -> Vec<String> {
    let mut size = 0u32;
    unsafe {
        let _ = GetIpAddrTable(None, &mut size, false);
    }
    if size == 0 {
        return Vec::new();
    }
    let mut buf = vec![0u8; size as usize];
    let table_ptr = buf.as_mut_ptr() as *mut MIB_IPADDRTABLE;
    if unsafe { GetIpAddrTable(Some(table_ptr), &mut size, false) } != 0 {
        return Vec::new();
    }

    let mut ips = Vec::new();
    unsafe {
        let count = (*table_ptr).dwNumEntries as usize;
        let first = (*table_ptr).table.as_ptr();
        for idx in 0..count {
            let row = *first.add(idx);
            let ip = Ipv4Addr::from(u32::from_be(row.dwAddr));
            let oct = ip.octets();
            if ip.is_loopback() || ip.is_unspecified() || (oct[0] == 169 && oct[1] == 254) {
                continue;
            }
            ips.push(ip.to_string());
        }
    }
    ips
}

#[command]
fn set_latency_profile(profile: LatencyProfile, state: State<AppState>) -> u32 {
    let now = state.clock.now_us();
    let mut ctrl = state.adaptive.lock().unwrap();
    ctrl.configure(profile, now);
    ctrl.current_us.load(Ordering::Acquire)
}

#[command]
fn set_node_trim(client_id: u64, trim_ms: f32, state: State<AppState>) {
    let clamped_us = (trim_ms.clamp(-50.0, 50.0) * 1000.0).round() as i32;
    if client_id == 0 {
        state.local_trim_us.store(clamped_us, Ordering::Release);
    } else if let Some(entry) = state.clients.lock().unwrap().get_mut(&client_id) {
        entry.trim_us = clamped_us;
    }
}

#[command]
fn set_compact_fec(enabled: bool, state: State<AppState>) {
    state.compact_fec_override.store(enabled, Ordering::Release);
}

#[derive(Clone)]
struct SentHistorySlice {
    seq: u64,
    target_play_time: u64,
    frames: u16,
    adpcm4: Vec<u8>,
}

/// Spawns Hub's local Windows PC Speaker WASAPI render thread sharing `PlayoutEngine` on `MonoClock`.
fn spawn_local_pc_render(
    is_broadcasting: Arc<AtomicBool>,
    render_device_id: String,
    hub_clock: MonoClock,
    local_rx: crossbeam_channel::Receiver<DecodedAudioFrame>,
    local_trim_us: Arc<AtomicI32>,
) {
    std::thread::spawn(move || {
        let _mmcss = MmcssGuard::boost_pro_audio();
        if wasapi::initialize_mta().is_err() {
            eprintln!("PC RENDER: COM MTA init failed.");
            return;
        }

        while is_broadcasting.load(Ordering::Acquire) {
            let Some(device) = find_render_device(Some(&render_device_id)) else {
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

            eprintln!(
                "PC LOCAL RENDER: Synced on device '{}' ({}Hz, {}ch).",
                device.get_friendlyname().unwrap_or_default(),
                sample_rate,
                channels
            );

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
                let trim = local_trim_us.load(Ordering::Relaxed) as f64;
                let speaker_now =
                    identity_clock.master_now_us(&hub_clock) + hw_latency_us - trim;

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
                    .write_to_device(
                        avail_frames,
                        bytes_per_frame,
                        &byte_buf[..needed_bytes],
                        None,
                    )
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
fn start_broadcast(
    app_handle: AppHandle,
    state: State<AppState>,
    capture_device_id: Option<String>,
    local_render_device_id: Option<String>,
    latency_profile: Option<LatencyProfile>,
) -> Result<String, String> {
    if let Some(profile) = latency_profile {
        let now = state.clock.now_us();
        state.adaptive.lock().unwrap().configure(profile, now);
    }

    if let Some(ref render_id) = local_render_device_id {
        if !render_id.is_empty() && render_id != "none" {
            let cap_dev = find_render_device(capture_device_id.as_deref())
                .and_then(|d| d.get_id().ok())
                .unwrap_or_default();
            let ren_dev = find_render_device(Some(render_id))
                .and_then(|d| d.get_id().ok())
                .unwrap_or_default();
            if !cap_dev.is_empty() && cap_dev == ren_dev {
                return Err(
                    "Capture Source and Local PC Output cannot be the same device (would cause echo feedback). Route apps into a Virtual Sink (e.g. VB-Cable) for PC Speaker Sync."
                        .to_string(),
                );
            }
        }
    }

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

    let _ = socket.set_broadcast(true);
    tune_std_udp_socket(&socket, None, Some(1_048_576), Some(DSCP_EF_TOS));

    let is_broadcasting = state.is_broadcasting.clone();
    let clients = state.clients.clone();
    let hub_clock = state.clock;
    let buffer_us_atomic = state.buffer_us.clone();
    let compact_override = state.compact_fec_override.clone();

    let (audio_tx, audio_rx) = crossbeam_channel::bounded::<CapturedBatch>(64);
    let (init_tx, init_rx) = crossbeam_channel::bounded::<()>(1);

    let use_local_render = local_render_device_id
        .as_deref()
        .is_some_and(|s| !s.is_empty() && s != "none");
    let local_tx_opt = if use_local_render {
        let (tx, rx) = crossbeam_channel::bounded::<DecodedAudioFrame>(256);
        spawn_local_pc_render(
            is_broadcasting.clone(),
            local_render_device_id.unwrap(),
            hub_clock,
            rx,
            state.local_trim_us.clone(),
        );
        Some(tx)
    } else {
        None
    };

    // PRODUCER THREAD: MMCSS Pro Audio WASAPI loopback capture
    let producer_flag = is_broadcasting.clone();
    std::thread::spawn(move || {
        let _mmcss = MmcssGuard::boost_pro_audio();
        if wasapi::initialize_mta().is_err() {
            eprintln!("CRITICAL ERROR: Failed to initialize COM MTA.");
            return;
        }

        let mut first_init = true;

        while producer_flag.load(Ordering::Acquire) {
            let Some(device) = find_render_device(capture_device_id.as_deref()) else {
                eprintln!("WARNING: Capture device unavailable. Retrying...");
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

            if format.get_bitspersample() != 32
                || !matches!(format.get_subformat(), Ok(wasapi::SampleType::Float))
            {
                eprintln!("WARNING: Capture mix format is not 32-bit Float. Retrying...");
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
                eprintln!("WARNING: Failed to initialize WASAPI loopback. Retrying...");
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

            eprintln!(
                "WASAPI CAPTURE: Started on '{}' ({}Hz, {}ch, period={}ms).",
                device.get_friendlyname().unwrap_or_default(),
                sample_rate,
                channels,
                def_period / 10_000
            );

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
        return Err("Audio device initialization failed. Check Windows sound settings.".to_string());
    }

    // CONSUMER / PACING THREAD: Hybrid FEC framing + Adaptive Playout Timestamping + Local Mirror
    let consumer_flag = is_broadcasting.clone();
    std::thread::spawn(move || {
        let _mmcss = MmcssGuard::boost_pro_audio();
        let _guard = ui_guard;

        const MAX_FRAMES_PER_PACKET: usize = 160; // 3.33ms @ 48kHz — sub-MTU even with FEC!
        const SAMPLES_PER_PACKET: usize = MAX_FRAMES_PER_PACKET * 2;

        let mut sequence_number: u64 = 0;
        let mut anchor_us: Option<f64> = None;
        let mut last_sample_rate: u32 = 0;
        let mut client_snapshot: Vec<SocketAddr> = Vec::with_capacity(16);
        let mut fec_ring: VecDeque<SentHistorySlice> = VecDeque::with_capacity(4);
        let mut last_stats_emit_us: u64 = 0;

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
                            prev + (wall_start_us - prev) * 0.015
                        }
                        _ => wall_start_us,
                    };
                    last_sample_rate = batch.sample_rate;

                    let (client_count, high_drop_seen, now) = {
                        let now = hub_clock.now_us();
                        let mut map = clients.lock().unwrap();
                        map.retain(|_, c| now.saturating_sub(c.last_seen_us) < 5_000_000);
                        client_snapshot.clear();
                        client_snapshot.extend(map.values().map(|c| c.audio_target));
                        let drops = map.values().any(|c| c.drops_unrecovered > 3);
                        (client_snapshot.len(), drops, now)
                    };

                    // Automatically select 3x-FEC Compact ADPCM (<600B) when >= 3 devices share
                    // Wi-Fi/Hotspot airtime, Compact override is set, or loss rises.
                    let use_compact_fec =
                        client_count >= 3 || compact_override.load(Ordering::Relaxed) || high_drop_seen;
                    let buffer_us = buffer_us_atomic.load(Ordering::Acquire) as f64;
                    let mut last_pkt_len = 0usize;

                    for chunk in batch.samples.chunks(SAMPLES_PER_PACKET) {
                        let chunk_frames = chunk.len() / 2;
                        if chunk_frames == 0 {
                            continue;
                        }

                        let target_play_time = (cur_anchor + buffer_us).round() as u64;

                        // Always maintain local PC speaker playout at full uncompressed stereo f32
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
                                last_pkt_len = bytes.len();
                                for addr in &client_snapshot {
                                    let _ = socket.send_to(&bytes, *addr);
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

                    if now.saturating_sub(last_stats_emit_us) >= 1_000_000 {
                        last_stats_emit_us = now;
                        let _ = app_handle.emit(
                            "hub-stats",
                            HubStatsEvent {
                                buffer_ms: buffer_us / 1000.0,
                                fec_mode: if use_compact_fec {
                                    "Compact 3x-FEC (2.4 GHz / Hotspot)".to_string()
                                } else {
                                    "HiFi PCM16 + 2x-FEC".to_string()
                                },
                                packet_bytes: last_pkt_len,
                            },
                        );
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

            let (trim_us, current_buf_us, delta_u, delta_unrec) = {
                let mut map = clients.lock().unwrap();
                let entry = map.entry(client_id).or_insert_with(|| ConnectedClient {
                    audio_target,
                    ip: client_ip,
                    last_seen_us: t1,
                    last_ui_emit_us: 0,
                    underruns: ping.underruns,
                    drops_recovered: ping.drops_recovered,
                    drops_unrecovered: ping.drops_unrecovered,
                    headroom_us: ping.queue_headroom_us,
                    trim_us: 0,
                });
                let delta_u = ping.underruns.saturating_sub(entry.underruns);
                let delta_unrec = ping.drops_unrecovered.saturating_sub(entry.drops_unrecovered);
                entry.audio_target = audio_target;
                entry.ip = client_ip;
                entry.last_seen_us = t1;
                entry.underruns = ping.underruns;
                entry.drops_recovered = ping.drops_recovered;
                entry.drops_unrecovered = ping.drops_unrecovered;
                entry.headroom_us = ping.queue_headroom_us;
                (
                    entry.trim_us,
                    buffer_us.load(Ordering::Acquire),
                    delta_u,
                    delta_unrec,
                )
            };

            // Send SyncPong immediately after lightweight state update (non-blocking)
            let t2 = hub_clock.now_us();
            let pong = SyncPong {
                client_send_time: ping.client_send_time,
                master_recv_time: t1,
                master_send_time: t2,
                playout_buffer_us: current_buf_us,
                trim_us,
            };
            if let Ok(pong_bytes) = bincode::serialize(&pong) {
                let _ = socket.send_to(&pong_bytes, client_addr).await;
            }

            {
                let mut ctrl = adaptive.lock().unwrap();
                ctrl.on_client_feedback(t1, delta_u, delta_unrec, ping.queue_headroom_us);
            }

            let emit_payload = {
                let mut map = clients.lock().unwrap();
                if let Some(entry) = map.get_mut(&client_id) {
                    if t1.saturating_sub(entry.last_ui_emit_us) >= 400_000 {
                        entry.last_ui_emit_us = t1;
                        Some(ClientTelemetryEvent {
                            id: client_id,
                            ip: client_ip.to_string(),
                            last_seen: t1,
                            underruns: entry.underruns,
                            drops_recovered: entry.drops_recovered,
                            drops_unrecovered: entry.drops_unrecovered,
                            headroom_ms: entry.headroom_us as f64 / 1000.0,
                            trim_ms: entry.trim_us as f32 / 1000.0,
                            buffer_ms: current_buf_us as f64 / 1000.0,
                        })
                    } else {
                        None
                    }
                } else {
                    None
                }
            };

            if let Some(payload) = emit_payload {
                let _ = app_handle.emit("client-ping", payload);
            }
        }
    }
}

fn main() {
    let hub_clock = MonoClock::new();
    let buffer_us = Arc::new(AtomicU32::new(95_000));
    let adaptive = Arc::new(Mutex::new(AdaptiveController::new(
        LatencyProfile::Balanced,
        buffer_us.clone(),
        hub_clock.now_us(),
    )));

    tauri::Builder::default()
        .plugin(tauri_plugin_opener::init())
        .manage(AppState {
            is_broadcasting: Arc::new(AtomicBool::new(false)),
            clock: hub_clock,
            clients: Arc::new(Mutex::new(HashMap::new())),
            buffer_us,
            adaptive,
            local_trim_us: Arc::new(AtomicI32::new(0)),
            compact_fec_override: Arc::new(AtomicBool::new(false)),
        })
        .setup(move |app| {
            let handle = app.handle().clone();
            let state = app.state::<AppState>();
            let clients = state.clients.clone();
            let clock = state.clock;
            let buf = state.buffer_us.clone();
            let adap = state.adaptive.clone();

            std::thread::spawn(move || {
                tokio::runtime::Runtime::new()
                    .expect("Failed to create Tokio runtime")
                    .block_on(start_time_server(handle, clock, clients, buf, adap));
            });

            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            start_broadcast,
            stop_broadcast,
            list_audio_devices,
            list_hub_ips,
            set_latency_profile,
            set_node_trim,
            set_compact_fec,
        ])
        .run(tauri::generate_context!())
        .expect("error while running tauri application");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn adaptive_controller_ramps_up_fast_and_decays_smoothly() {
        let buf = Arc::new(AtomicU32::new(0));
        let mut ctrl = AdaptiveController::new(LatencyProfile::UltraLow, buf.clone(), 0);
        assert_eq!(buf.load(Ordering::Acquire), 45_000);

        // Underrun ramps +25 ms immediately
        ctrl.on_client_feedback(1_000_000, 1, 0, 0);
        assert_eq!(buf.load(Ordering::Acquire), 70_000);

        // Clean headroom for 12s + 1s begins smooth decay toward 35 ms floor
        ctrl.on_client_feedback(13_100_000, 0, 0, 30_000);
        assert!(buf.load(Ordering::Acquire) < 70_000);

        // Never decays below profile floor (35 ms)
        for sec in 14..=60 {
            ctrl.on_client_feedback(sec * 1_000_000, 0, 0, 30_000);
        }
        assert_eq!(buf.load(Ordering::Acquire), 35_000);
    }
}

