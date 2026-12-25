// Prevents additional console window on Windows in release, DO NOT REMOVE!!
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use serde::Serialize;
use std::net::{IpAddr, Ipv4Addr, SocketAddr, UdpSocket as StdUdpSocket};
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tauri::{command, AppHandle, Emitter, Manager, State};
use tokio::net::UdpSocket;

use sync_audio_engine::broadcaster::{
    build_goodbye_packet, AdaptiveController, ConnectedClientTable, PacketEncoderSession,
};
use sync_audio_engine::clock::{ClockState, MonoClock};
use sync_audio_engine::fec::FecReceiver;
use sync_audio_engine::net::{
    bind_reuse_udp_socket, tune_std_udp_socket, tune_tokio_udp_socket, DSCP_EF_TOS,
};
use sync_audio_engine::playout::PlayoutEngine;
use sync_audio_engine::protocol::{
    clamp_hub_name, DecodedAudioFrame, HubRole, SyncPing, SyncPong, WirePacket, PROTOCOL_VERSION,
};
use sync_audio_engine::receiver::{
    speaker_time_for_trim, HubDirectory, HubSummary, NodeClockEstimator, PacketAccept, StreamGuard,
};
use wasapi::{
    AudioClient, Device, DeviceCollection, DeviceState, Direction, SampleType, ShareMode,
    WaveFormat,
};
use windows::core::PCWSTR;
use windows::Win32::Foundation::{ERROR_BUFFER_OVERFLOW, ERROR_SUCCESS, HANDLE};
use windows::Win32::NetworkManagement::IpHelper::{
    GetAdaptersAddresses, GAA_FLAG_SKIP_ANYCAST, IP_ADAPTER_ADDRESSES_LH,
};
use windows::Win32::Networking::WinSock::{AF_INET, SOCKADDR_IN};
use windows::Win32::System::Threading::{
    AvRevertMmThreadCharacteristics, AvSetMmThreadCharacteristicsW,
};

struct CapturedBatch {
    capture_end_us: u64,
    sample_rate: u32,
    samples: Vec<f32>,
}

#[derive(Clone, Serialize)]
struct BroadcastStateEvent {
    is_live: bool,
    status: String,
}

#[derive(Clone, Serialize)]
struct ClientTelemetryEvent {
    id: u64,
    ip: String,
    last_seen: u64,
    drops_recovered: u32,
    drops_unrecovered: u32,
    underruns: u32,
    headroom_us: i32,
    buffer_us: u32,
    buffer_ms: f64,
    late: bool,
}

#[derive(Clone, Serialize)]
struct ClientsSnapshotEvent {
    clients: Vec<ClientTelemetryEvent>,
    buffer_us: u32,
    buffer_ms: f64,
    fec_mode: String,
    rms: f32,
    is_live: bool,
    capture_device: String,
    mirror_status: String,
    port_8080_ok: bool,
    port_8080_error: Option<String>,
    trim_us: i32,
}

#[derive(Clone, Serialize)]
struct AdapterIpInfo {
    name: String,
    ip: String,
    is_hotspot_or_lan: bool,
}

#[derive(Clone, Serialize)]
struct HubPreflight {
    ipv4_addresses: Vec<AdapterIpInfo>,
    port_8080_ok: bool,
    port_8080_error: Option<String>,
    capture_device: String,
    mirror_status: String,
    is_live: bool,
}

#[derive(Clone, Serialize)]
struct DiscoveredHubEvent {
    hub_id: u64,
    hub_name: String,
    hub_role: String,
    ip: String,
    stream_epoch: u64,
    active_clients: u16,
    buffer_ms: f64,
}

#[derive(Clone, Serialize)]
struct NodeTelemetryEvent {
    is_connected: bool,
    is_connecting: bool,
    status: String,
    hub_id: Option<u64>,
    hub_name: String,
    hub_role: String,
    hub_ip: String,
    buffer_ms: f64,
    trim_us: i32,
    fec_recovered: u32,
    fec_unrecovered: u32,
    underruns: u32,
    headroom_ms: f64,
    rtt_ms: f64,
    alpha: f64,
    theta_us: f64,
    rms: f32,
    output_device: String,
}

#[derive(Clone, Serialize)]
struct NodeStateEvent {
    is_connected: bool,
    is_connecting: bool,
    status: String,
}

struct NodeRuntimeStats {
    hub_id: u64,
    hub_name: String,
    hub_role: String,
    hub_ip: String,
    buffer_us: AtomicU32,
    trim_us: AtomicI32,
    fec_recovered: AtomicU32,
    fec_unrecovered: AtomicU32,
    underruns: AtomicU32,
    headroom_us: AtomicI32,
    rtt_ms_bits: AtomicU32,
    alpha_bits: AtomicU64,
    theta_bits: AtomicU64,
    rms_bits: AtomicU32,
    output_device: Mutex<String>,
    status_text: Mutex<String>,
}

struct AppState {
    hub_id: u64,
    hub_name: String,
    stream_epoch: Arc<AtomicU64>,
    global_trim_us: Arc<AtomicI32>,
    is_broadcasting: Arc<AtomicBool>,
    current_session: Arc<Mutex<Option<Arc<AtomicBool>>>>,
    clock: MonoClock,
    clients: Arc<Mutex<ConnectedClientTable>>,
    target_buffer_us: Arc<AtomicU32>,
    adaptive: Arc<Mutex<AdaptiveController>>,
    latest_rms_bits: Arc<AtomicU32>,
    compact_fec_active: Arc<AtomicBool>,
    active_capture_device: Arc<Mutex<String>>,
    mirror_status: Arc<Mutex<String>>,
    port_8080_ok: Arc<AtomicBool>,
    port_8080_error: Arc<Mutex<Option<String>>>,
    hub_directory: Arc<Mutex<HubDirectory>>,
    node_is_connected: Arc<AtomicBool>,
    node_is_connecting: Arc<AtomicBool>,
    node_session: Arc<Mutex<Option<Arc<AtomicBool>>>>,
}

struct BroadcastGuard {
    session_active: Arc<AtomicBool>,
    global_flag: Arc<AtomicBool>,
    current_session: Arc<Mutex<Option<Arc<AtomicBool>>>>,
    app_handle: AppHandle,
    active_capture_device: Arc<Mutex<String>>,
    mirror_status: Arc<Mutex<String>>,
    latest_rms_bits: Arc<AtomicU32>,
    compact_fec_active: Arc<AtomicBool>,
    emit_on_drop: bool,
}

impl Drop for BroadcastGuard {
    fn drop(&mut self) {
        self.session_active.store(false, Ordering::Release);
        let mut cur_guard = self.current_session.lock().unwrap();
        let is_current = cur_guard
            .as_ref()
            .map(|cur| Arc::ptr_eq(cur, &self.session_active))
            .unwrap_or(false);
        if is_current {
            *cur_guard = None;
            self.global_flag.store(false, Ordering::Release);
            self.latest_rms_bits
                .store(0.0f32.to_bits(), Ordering::Release);
            self.compact_fec_active.store(false, Ordering::Release);
            *self.active_capture_device.lock().unwrap() = String::new();
            *self.mirror_status.lock().unwrap() = "Idle".to_string();
            if self.emit_on_drop {
                let _ = self.app_handle.emit(
                    "broadcast-state",
                    BroadcastStateEvent {
                        is_live: false,
                        status: "Broadcast Engine Stopped.".to_string(),
                    },
                );
            }
        }
    }
}

struct NodeGuard {
    session_active: Arc<AtomicBool>,
    connected_flag: Arc<AtomicBool>,
    connecting_flag: Arc<AtomicBool>,
    current_session: Arc<Mutex<Option<Arc<AtomicBool>>>>,
    app_handle: AppHandle,
    emit_on_drop: bool,
    exit_status: Option<Arc<NodeRuntimeStats>>,
}

impl Drop for NodeGuard {
    fn drop(&mut self) {
        self.session_active.store(false, Ordering::Release);
        let mut cur_guard = self.current_session.lock().unwrap();
        let is_current = cur_guard
            .as_ref()
            .map(|cur| Arc::ptr_eq(cur, &self.session_active))
            .unwrap_or(false);
        if is_current {
            *cur_guard = None;
            self.connected_flag.store(false, Ordering::Release);
            self.connecting_flag.store(false, Ordering::Release);
            if self.emit_on_drop {
                let raw_status = self
                    .exit_status
                    .as_ref()
                    .map(|s| s.status_text.lock().unwrap().clone())
                    .unwrap_or_default();
                let status = if raw_status.is_empty() || raw_status.starts_with("Locked to ") {
                    "Receiver Disconnected.".to_string()
                } else {
                    raw_status
                };
                let _ = self.app_handle.emit(
                    "node-state",
                    NodeStateEvent {
                        is_connected: false,
                        is_connecting: false,
                        status,
                    },
                );
            }
        }
    }
}

struct WasapiStreamGuard {
    client: AudioClient,
}

impl Drop for WasapiStreamGuard {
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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum WasapiSampleFormat {
    Float32,
    Int16,
    Int32,
}

impl WasapiSampleFormat {
    #[inline]
    fn bytes_per_sample(self) -> usize {
        match self {
            WasapiSampleFormat::Float32 => 4,
            WasapiSampleFormat::Int16 => 2,
            WasapiSampleFormat::Int32 => 4,
        }
    }
}

fn detect_wasapi_format(format: &WaveFormat) -> Option<(WasapiSampleFormat, usize)> {
    let bits = format.get_bitspersample();
    match (format.get_subformat().ok(), bits) {
        (Some(SampleType::Float), 32) => Some((WasapiSampleFormat::Float32, 4)),
        (Some(SampleType::Int), 16) => Some((WasapiSampleFormat::Int16, 2)),
        (Some(SampleType::Int), 32) => Some((WasapiSampleFormat::Int32, 4)),
        _ => None,
    }
}

#[inline]
fn read_normalized_sample(bytes: &[u8], fmt: WasapiSampleFormat) -> f32 {
    match fmt {
        WasapiSampleFormat::Float32 => {
            f32::from_ne_bytes([bytes[0], bytes[1], bytes[2], bytes[3]])
        }
        WasapiSampleFormat::Int16 => {
            (i16::from_ne_bytes([bytes[0], bytes[1]]) as f32) / 32768.0
        }
        WasapiSampleFormat::Int32 => {
            (i32::from_ne_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]) as f32) / 2_147_483_648.0
        }
    }
}

#[inline]
fn write_normalized_sample(dst: &mut [u8], fmt: WasapiSampleFormat, sample: f32) {
    let clamped = sample.clamp(-1.0, 1.0);
    match fmt {
        WasapiSampleFormat::Float32 => {
            dst[..4].copy_from_slice(&clamped.to_ne_bytes());
        }
        WasapiSampleFormat::Int16 => {
            let v = (clamped * 32767.0).round() as i16;
            dst[..2].copy_from_slice(&v.to_ne_bytes());
        }
        WasapiSampleFormat::Int32 => {
            let v = (clamped * 2_147_483_647.0).round() as i32;
            dst[..4].copy_from_slice(&v.to_ne_bytes());
        }
    }
}

fn append_stereo_samples(
    out: &mut Vec<f32>,
    valid_bytes: &[u8],
    frames: usize,
    in_channels: usize,
    fmt: WasapiSampleFormat,
) {
    if frames == 0 || in_channels == 0 {
        return;
    }

    let bps = fmt.bytes_per_sample();
    let frame_bytes = in_channels * bps;
    out.reserve(frames * 2);

    for frame_slice in valid_bytes.chunks_exact(frame_bytes).take(frames) {
        let read_ch = |ch: usize| -> f32 {
            let start = ch * bps;
            read_normalized_sample(&frame_slice[start..start + bps], fmt)
        };

        let (l, r) = match in_channels {
            1 => {
                let s = read_ch(0);
                (s, s)
            }
            2 => (read_ch(0), read_ch(1)),
            4 => {
                let fl = read_ch(0);
                let fr = read_ch(1);
                let bl = read_ch(2) * 0.7071;
                let br = read_ch(3) * 0.7071;
                (
                    ((fl + bl) * 0.7071).clamp(-1.0, 1.0),
                    ((fr + br) * 0.7071).clamp(-1.0, 1.0),
                )
            }
            _ => {
                // Full 5.0 / 5.1 / 7.1 WASAPI channel downmix with safe headroom scaling
                let fl = read_ch(0);
                let fr = read_ch(1);
                let fc = read_ch(2) * 0.7071;
                let (sl, sr) = if in_channels >= 6 {
                    (read_ch(4) * 0.7071, read_ch(5) * 0.7071)
                } else {
                    (read_ch(3) * 0.7071, read_ch(4) * 0.7071)
                };
                let (rl, rr) = if in_channels >= 8 {
                    (read_ch(6) * 0.7071, read_ch(7) * 0.7071)
                } else {
                    (0.0, 0.0)
                };
                let lfe = if in_channels >= 6 {
                    read_ch(3) * 0.25
                } else {
                    0.0
                };
                let gain = if in_channels >= 8 { 0.45 } else { 0.55 };
                (
                    ((fl + fc + sl + rl + lfe) * gain).clamp(-1.0, 1.0),
                    ((fr + fc + sr + rr + lfe) * gain).clamp(-1.0, 1.0),
                )
            }
        };

        out.push(l);
        out.push(r);
    }
}

fn is_virtual_sink_name(name: &str) -> bool {
    let lower = name.to_lowercase();
    lower.contains("cable")
        || lower.contains("virtual")
        || lower.contains("voicemeeter")
        || lower.contains("vad")
}

/// Automatically selects a physical output device for mirrored PC playout ONLY when Windows'
/// current default render endpoint is a virtual sink (so zero manual settings or echo occur).
fn detect_virtual_sink_mirror_target(capture_id: &str, capture_name: &str) -> Option<Device> {
    if !is_virtual_sink_name(capture_name) {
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
        if id == capture_id || is_virtual_sink_name(&name) {
            continue;
        }
        let n_low = name.to_lowercase();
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

fn write_stereo_frame(
    byte_buf: &mut [u8],
    idx: usize,
    channels: usize,
    bps: usize,
    bytes_per_frame: usize,
    sample_fmt: WasapiSampleFormat,
    l: f32,
    r: f32,
) {
    let base = idx * bytes_per_frame;
    match channels {
        1 => {
            write_normalized_sample(&mut byte_buf[base..base + bps], sample_fmt, (l + r) * 0.5);
        }
        2 => {
            write_normalized_sample(&mut byte_buf[base..base + bps], sample_fmt, l);
            write_normalized_sample(&mut byte_buf[base + bps..base + 2 * bps], sample_fmt, r);
        }
        _ => {
            write_normalized_sample(&mut byte_buf[base..base + bps], sample_fmt, l);
            write_normalized_sample(&mut byte_buf[base + bps..base + 2 * bps], sample_fmt, r);
            for ch in 2..channels {
                let ch_off = base + ch * bps;
                byte_buf[ch_off..ch_off + bps].fill(0);
            }
        }
    }
}

fn spawn_local_pc_render(
    session_active: Arc<AtomicBool>,
    mirror_active: Arc<AtomicBool>,
    render_device_id: String,
    hub_clock: MonoClock,
    local_rx: crossbeam_channel::Receiver<DecodedAudioFrame>,
) {
    std::thread::spawn(move || {
        let _mmcss = MmcssGuard::boost_pro_audio();
        if wasapi::initialize_mta().is_err() {
            return;
        }

        while session_active.load(Ordering::Acquire) && mirror_active.load(Ordering::Acquire) {
            let device = DeviceCollection::new(&Direction::Render)
                .ok()
                .and_then(|c| {
                    (&c).into_iter()
                        .flatten()
                        .find(|d| d.get_id().ok().as_deref() == Some(&render_device_id))
                });
            let Some(device) = device else {
                std::thread::sleep(Duration::from_millis(250));
                continue;
            };

            let Ok(mut client) = device.get_iaudioclient() else {
                std::thread::sleep(Duration::from_millis(250));
                continue;
            };
            let Ok(format) = client.get_mixformat() else {
                std::thread::sleep(Duration::from_millis(250));
                continue;
            };
            let Some((sample_fmt, bps)) = detect_wasapi_format(&format) else {
                std::thread::sleep(Duration::from_millis(500));
                continue;
            };

            let sample_rate = format.get_samplespersec();
            let channels = format.get_nchannels() as usize;
            if channels == 0 {
                std::thread::sleep(Duration::from_millis(500));
                continue;
            }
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
                std::thread::sleep(Duration::from_millis(250));
                continue;
            }

            let Ok(h_event) = client.set_get_eventhandle() else {
                std::thread::sleep(Duration::from_millis(250));
                continue;
            };
            let Ok(render_client) = client.get_audiorenderclient() else {
                std::thread::sleep(Duration::from_millis(250));
                continue;
            };
            if client.start_stream().is_err() {
                std::thread::sleep(Duration::from_millis(250));
                continue;
            }

            let _stream_guard = WasapiStreamGuard { client };
            let identity_clock = ClockState::identity(&hub_clock);
            let mut engine = PlayoutEngine::new(local_rx.clone(), sample_rate);
            let bytes_per_frame = channels * bps;
            let max_frames = _stream_guard.client.get_bufferframecount().unwrap_or(2048) as usize;
            let mut byte_buf = vec![0u8; max_frames * bytes_per_frame];

            while session_active.load(Ordering::Acquire) && mirror_active.load(Ordering::Acquire) {
                let _ = h_event.wait_for_event(100);
                if !session_active.load(Ordering::Acquire) || !mirror_active.load(Ordering::Acquire)
                {
                    break;
                }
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
                    write_stereo_frame(
                        &mut byte_buf,
                        idx,
                        channels,
                        bps,
                        bytes_per_frame,
                        sample_fmt,
                        l,
                        r,
                    );
                });

                if render_client
                    .write_to_device(avail_frames, bytes_per_frame, &byte_buf[..needed_bytes], None)
                    .is_err()
                {
                    break;
                }
            }
            if session_active.load(Ordering::Acquire) && mirror_active.load(Ordering::Acquire) {
                std::thread::sleep(Duration::from_millis(150));
            }
        }
    });
}

fn spawn_windows_node_render(
    session_active: Arc<AtomicBool>,
    mono_clock: MonoClock,
    clock_state: Arc<ClockState>,
    pkt_rx: crossbeam_channel::Receiver<DecodedAudioFrame>,
    stats: Arc<NodeRuntimeStats>,
) -> crossbeam_channel::Receiver<Result<(), String>> {
    let (init_tx, init_rx) = crossbeam_channel::bounded::<Result<(), String>>(1);

    std::thread::spawn(move || {
        let _mmcss = MmcssGuard::boost_pro_audio();
        if wasapi::initialize_mta().is_err() {
            let _ = init_tx.try_send(Err("Failed to initialize Windows COM MTA.".to_string()));
            return;
        }

        let mut first_init = true;
        let mut smoothed_rms: f32 = 0.0;

        while session_active.load(Ordering::Acquire) {
            let Ok(device) = wasapi::get_default_device(&Direction::Render) else {
                if first_init {
                    let _ = init_tx
                        .try_send(Err("No default Windows playback device found.".to_string()));
                    return;
                }
                std::thread::sleep(Duration::from_millis(250));
                continue;
            };

            let out_id = device.get_id().unwrap_or_default();
            let out_name = device
                .get_friendlyname()
                .unwrap_or_else(|_| "Default Windows Output".to_string());
            *stats.output_device.lock().unwrap() = out_name;

            let Ok(mut client) = device.get_iaudioclient() else {
                std::thread::sleep(Duration::from_millis(250));
                continue;
            };
            let Ok(format) = client.get_mixformat() else {
                std::thread::sleep(Duration::from_millis(250));
                continue;
            };
            let Some((sample_fmt, bps)) = detect_wasapi_format(&format) else {
                if first_init {
                    let _ = init_tx.try_send(Err(
                        "Unsupported Windows playback mix format (requires 16-bit Int or 32-bit Float/Int)."
                            .to_string(),
                    ));
                    return;
                }
                std::thread::sleep(Duration::from_millis(500));
                continue;
            };

            let sample_rate = format.get_samplespersec();
            let channels = format.get_nchannels() as usize;
            if sample_rate == 0 || channels == 0 {
                std::thread::sleep(Duration::from_millis(250));
                continue;
            }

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
                std::thread::sleep(Duration::from_millis(250));
                continue;
            }

            let Ok(h_event) = client.set_get_eventhandle() else {
                std::thread::sleep(Duration::from_millis(250));
                continue;
            };
            let Ok(render_client) = client.get_audiorenderclient() else {
                std::thread::sleep(Duration::from_millis(250));
                continue;
            };
            if client.start_stream().is_err() {
                std::thread::sleep(Duration::from_millis(250));
                continue;
            }

            let _stream_guard = WasapiStreamGuard { client };
            if first_init {
                let _ = init_tx.try_send(Ok(()));
                first_init = false;
            }

            let mut engine = PlayoutEngine::new(pkt_rx.clone(), sample_rate);
            let bytes_per_frame = channels * bps;
            let max_frames = _stream_guard.client.get_bufferframecount().unwrap_or(2048) as usize;
            let mut byte_buf = vec![0u8; max_frames * bytes_per_frame];
            let mut last_dev_check = Instant::now();

            while session_active.load(Ordering::Acquire) {
                let _ = h_event.wait_for_event(50);
                if !session_active.load(Ordering::Acquire) {
                    break;
                }

                // Rebind cleanly if the user switches default playback device (speakers <-> headphones)
                if last_dev_check.elapsed() >= Duration::from_millis(300) {
                    last_dev_check = Instant::now();
                    if let Ok(cur_dev) = wasapi::get_default_device(&Direction::Render) {
                        if cur_dev.get_id().ok().as_deref() != Some(out_id.as_str()) {
                            break;
                        }
                    }
                }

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
                let master_now = clock_state.master_now_us(&mono_clock);
                let trim_us = stats.trim_us.load(Ordering::Acquire);
                let speaker_now = speaker_time_for_trim(master_now, hw_latency_us, trim_us);

                let needed_bytes = avail_frames * bytes_per_frame;
                if byte_buf.len() < needed_bytes {
                    byte_buf.resize(needed_bytes, 0);
                }

                let mut sum_sq: f32 = 0.0;
                engine.render(avail_frames, true, speaker_now, |idx, l, r| {
                    sum_sq += l * l + r * r;
                    write_stereo_frame(
                        &mut byte_buf,
                        idx,
                        channels,
                        bps,
                        bytes_per_frame,
                        sample_fmt,
                        l,
                        r,
                    );
                });

                let block_rms = (sum_sq / (avail_frames * 2).max(1) as f32)
                    .sqrt()
                    .clamp(0.0, 1.0);
                smoothed_rms = (smoothed_rms * 0.45 + block_rms * 0.55).clamp(0.0, 1.0);
                stats
                    .rms_bits
                    .store(smoothed_rms.to_bits(), Ordering::Relaxed);
                stats.underruns.store(engine.underruns, Ordering::Relaxed);
                stats
                    .headroom_us
                    .store(engine.queue_headroom_us, Ordering::Relaxed);

                if render_client
                    .write_to_device(avail_frames, bytes_per_frame, &byte_buf[..needed_bytes], None)
                    .is_err()
                {
                    break;
                }
            }

            if session_active.load(Ordering::Acquire) {
                std::thread::sleep(Duration::from_millis(100));
            }
        }
    });

    init_rx
}

#[derive(Clone)]
struct RawAdapterIpv4 {
    name: String,
    ip: Ipv4Addr,
    prefix_len: u8,
}

fn compute_ipv4_broadcast(ip: Ipv4Addr, prefix_len: u8) -> Ipv4Addr {
    let mask = if prefix_len == 0 {
        0
    } else if prefix_len >= 32 {
        u32::MAX
    } else {
        !0u32 << (32 - prefix_len)
    };
    Ipv4Addr::from((u32::from(ip) & mask) | !mask)
}

fn enumerate_local_ipv4_raw() -> Vec<RawAdapterIpv4> {
    let mut results = Vec::new();

    unsafe {
        let mut buf_len: u32 = 0;
        let flags = GAA_FLAG_SKIP_ANYCAST;
        let first_res = GetAdaptersAddresses(AF_INET.0 as u32, flags, None, None, &mut buf_len);
        if (first_res == ERROR_BUFFER_OVERFLOW.0 || first_res == ERROR_SUCCESS.0) && buf_len > 0 {
            let mut aligned_buf = vec![0u64; (buf_len as usize + 7) / 8];
            let ptr = aligned_buf.as_mut_ptr() as *mut IP_ADAPTER_ADDRESSES_LH;
            let res = GetAdaptersAddresses(AF_INET.0 as u32, flags, None, Some(ptr), &mut buf_len);
            if res == ERROR_SUCCESS.0 {
                let mut cur = ptr;
                while !cur.is_null() {
                    let adapter = &*cur;
                    cur = adapter.Next;

                    // IfOperStatusUp == 1
                    if adapter.OperStatus.0 != 1 {
                        continue;
                    }

                    let adapter_name = if !adapter.FriendlyName.is_null() {
                        adapter
                            .FriendlyName
                            .to_string()
                            .unwrap_or_else(|_| "Network Adapter".to_string())
                    } else {
                        "Network Adapter".to_string()
                    };

                    let mut u_ptr = adapter.FirstUnicastAddress;
                    while !u_ptr.is_null() {
                        let ua = &*u_ptr;
                        u_ptr = ua.Next;
                        let sa = ua.Address.lpSockaddr;
                        if sa.is_null() || (*sa).sa_family != AF_INET {
                            continue;
                        }
                        let sin = &*(sa as *const SOCKADDR_IN);
                        let b = sin.sin_addr.S_un.S_un_b;
                        let ipv4 = Ipv4Addr::new(b.s_b1, b.s_b2, b.s_b3, b.s_b4);
                        if ipv4.is_loopback() || ipv4.is_link_local() {
                            continue;
                        }
                        let prefix_len = if ua.OnLinkPrefixLength <= 32 {
                            ua.OnLinkPrefixLength
                        } else {
                            24
                        };
                        results.push(RawAdapterIpv4 {
                            name: adapter_name.clone(),
                            ip: ipv4,
                            prefix_len,
                        });
                    }
                }
            }
        }
    }

    if results.is_empty() {
        if let Ok(sock) = StdUdpSocket::bind("0.0.0.0:0") {
            if sock.connect("8.8.8.8:80").is_ok() {
                if let Ok(IpAddr::V4(v4)) = sock.local_addr().map(|a| a.ip()) {
                    if !v4.is_loopback() {
                        results.push(RawAdapterIpv4 {
                            name: "Primary Route".to_string(),
                            ip: v4,
                            prefix_len: 24,
                        });
                    }
                }
            }
        }
    }

    results
}

fn enumerate_local_ipv4_adapters() -> Vec<AdapterIpInfo> {
    let mut results: Vec<AdapterIpInfo> = enumerate_local_ipv4_raw()
        .into_iter()
        .map(|a| AdapterIpInfo {
            name: a.name,
            ip: a.ip.to_string(),
            is_hotspot_or_lan: a.ip.is_private(),
        })
        .collect();

    results.sort_by(|a, b| {
        b.is_hotspot_or_lan
            .cmp(&a.is_hotspot_or_lan)
            .then_with(|| a.name.cmp(&b.name))
            .then_with(|| a.ip.cmp(&b.ip))
    });
    results
}

fn build_windows_discovery_targets() -> Vec<String> {
    let mut targets = vec!["255.255.255.255:8080".to_string()];
    for adapter in enumerate_local_ipv4_raw() {
        let bcast = compute_ipv4_broadcast(adapter.ip, adapter.prefix_len);
        let bcast_target = format!("{}:8080", bcast);
        if !targets.contains(&bcast_target) {
            targets.push(bcast_target);
        }
        if adapter.ip.is_private() {
            let [a, b, c, _] = adapter.ip.octets();
            let gw_target = format!("{a}.{b}.{c}.1:8080");
            if !targets.contains(&gw_target) {
                targets.push(gw_target);
            }
        }
    }
    targets
}

fn hub_role_label(role: HubRole) -> &'static str {
    match role {
        HubRole::DesktopHub => "DesktopHub",
        HubRole::MobilePlaybackHub => "MobilePlaybackHub",
        HubRole::MobileMicHub => "MobileMicHub",
    }
}

fn hub_summary_to_event(h: &HubSummary) -> DiscoveredHubEvent {
    DiscoveredHubEvent {
        hub_id: h.hub_id,
        hub_name: h.hub_name.clone(),
        hub_role: hub_role_label(h.hub_role).to_string(),
        ip: h.addr.ip().to_string(),
        stream_epoch: h.stream_epoch,
        active_clients: h.active_clients,
        buffer_ms: h.playout_buffer_us as f64 / 1000.0,
    }
}

fn query_idle_audio_preflight() -> (String, String) {
    std::thread::spawn(|| {
        let _ = wasapi::initialize_mta();
        match wasapi::get_default_device(&Direction::Render) {
            Ok(dev) => {
                let id = dev.get_id().unwrap_or_default();
                let name = dev
                    .get_friendlyname()
                    .unwrap_or_else(|_| "Default Output Device".to_string());
                let mirror = if let Some(target) = detect_virtual_sink_mirror_target(&id, &name) {
                    let target_name = target
                        .get_friendlyname()
                        .unwrap_or_else(|_| "Physical Speakers".to_string());
                    format!("Virtual sink detected -> ready to mirror to {}", target_name)
                } else if is_virtual_sink_name(&name) {
                    "Virtual sink active (no physical mirror device found)".to_string()
                } else {
                    "Direct output (no virtual sink)".to_string()
                };
                (name, mirror)
            }
            Err(_) => (
                "No default playback device detected".to_string(),
                "Unavailable".to_string(),
            ),
        }
    })
    .join()
    .unwrap_or_else(|_| ("Unknown".to_string(), "Unavailable".to_string()))
}

#[command]
fn get_hub_preflight(state: State<AppState>) -> HubPreflight {
    let is_live = state.is_broadcasting.load(Ordering::Acquire);
    let port_8080_ok = state.port_8080_ok.load(Ordering::Acquire);
    let port_8080_error = state.port_8080_error.lock().unwrap().clone();
    let ipv4_addresses = enumerate_local_ipv4_adapters();

    let (capture_device, mirror_status) = if is_live {
        let dev = state.active_capture_device.lock().unwrap().clone();
        let mir = state.mirror_status.lock().unwrap().clone();
        (
            if dev.is_empty() {
                "Initializing WASAPI capture...".to_string()
            } else {
                dev
            },
            mir,
        )
    } else {
        query_idle_audio_preflight()
    };

    HubPreflight {
        ipv4_addresses,
        port_8080_ok,
        port_8080_error,
        capture_device,
        mirror_status,
        is_live,
    }
}

#[command]
fn set_global_trim(state: State<AppState>, trim_us: i32) -> Result<i32, String> {
    let clamped = trim_us.clamp(-50_000, 50_000);
    state.global_trim_us.store(clamped, Ordering::Release);
    Ok(clamped)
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

    // Stop node receiver cleanly if it happened to be active
    if let Some(node_tok) = state.node_session.lock().unwrap().take() {
        node_tok.store(false, Ordering::Release);
    }
    state.node_is_connected.store(false, Ordering::Release);
    state.node_is_connecting.store(false, Ordering::Release);

    state.clients.lock().unwrap().clear();
    state.adaptive.lock().unwrap().reset(state.clock.now_us());
    state
        .latest_rms_bits
        .store(0.0f32.to_bits(), Ordering::Release);
    state.compact_fec_active.store(false, Ordering::Release);

    let epoch = state.stream_epoch.fetch_add(1, Ordering::AcqRel) + 1;
    let hub_id = state.hub_id;

    let session_active = Arc::new(AtomicBool::new(true));
    {
        let mut cur = state.current_session.lock().unwrap();
        if let Some(prev) = cur.take() {
            prev.store(false, Ordering::Release);
        }
        *cur = Some(session_active.clone());
    }

    let mut ui_guard = BroadcastGuard {
        session_active: session_active.clone(),
        global_flag: state.is_broadcasting.clone(),
        current_session: state.current_session.clone(),
        app_handle: app_handle.clone(),
        active_capture_device: state.active_capture_device.clone(),
        mirror_status: state.mirror_status.clone(),
        latest_rms_bits: state.latest_rms_bits.clone(),
        compact_fec_active: state.compact_fec_active.clone(),
        emit_on_drop: false,
    };

    let socket = match StdUdpSocket::bind("0.0.0.0:0") {
        Ok(s) => s,
        Err(e) => return Err(format!("Failed to bind UDP socket: {}", e)),
    };

    let _ = socket.set_broadcast(true);
    tune_std_udp_socket(&socket, None, Some(1_048_576), Some(DSCP_EF_TOS));

    let clients = state.clients.clone();
    let hub_clock = state.clock;
    let target_buffer_us = state.target_buffer_us.clone();
    let latest_rms_bits = state.latest_rms_bits.clone();
    let compact_fec_active = state.compact_fec_active.clone();
    let active_capture_device = state.active_capture_device.clone();
    let mirror_status = state.mirror_status.clone();

    let (audio_tx, audio_rx) = crossbeam_channel::bounded::<CapturedBatch>(64);
    let (init_tx, init_rx) = crossbeam_channel::bounded::<Result<(), String>>(1);
    let (local_tx, local_rx) = crossbeam_channel::bounded::<DecodedAudioFrame>(256);

    let mirror_enabled_for_consumer = Arc::new(AtomicBool::new(false));
    let mirror_enabled_for_producer = mirror_enabled_for_consumer.clone();

    // PRODUCER THREAD: Automatic MMCSS Pro Audio WASAPI Loopback + Device-Switch & Mirror Lifecycle
    let producer_session = session_active.clone();
    let producer_capture_name = active_capture_device.clone();
    let producer_mirror_status = mirror_status.clone();
    std::thread::spawn(move || {
        let _mmcss = MmcssGuard::boost_pro_audio();
        if wasapi::initialize_mta().is_err() {
            let _ = init_tx.try_send(Err("Failed to initialize Windows COM MTA.".to_string()));
            return;
        }

        let mut first_init = true;
        let mut active_mirror: Option<(String, Arc<AtomicBool>)> = None;

        while producer_session.load(Ordering::Acquire) {
            let Ok(device) = wasapi::get_default_device(&Direction::Render) else {
                std::thread::sleep(Duration::from_millis(300));
                continue;
            };

            let cap_id = device.get_id().unwrap_or_default();
            let cap_name = device
                .get_friendlyname()
                .unwrap_or_else(|_| "Default Playback Device".to_string());
            *producer_capture_name.lock().unwrap() = cap_name.clone();

            match detect_virtual_sink_mirror_target(&cap_id, &cap_name) {
                Some(physical) => {
                    if let Ok(phys_id) = physical.get_id() {
                        let phys_name = physical
                            .get_friendlyname()
                            .unwrap_or_else(|_| "Physical Speakers".to_string());
                        let needs_spawn = active_mirror
                            .as_ref()
                            .map(|(cur_id, tok)| {
                                cur_id != &phys_id || !tok.load(Ordering::Acquire)
                            })
                            .unwrap_or(true);
                        if needs_spawn {
                            if let Some((_, old_tok)) = active_mirror.take() {
                                old_tok.store(false, Ordering::Release);
                            }
                            while local_rx.try_recv().is_ok() {}
                            let mirror_tok = Arc::new(AtomicBool::new(true));
                            mirror_enabled_for_producer.store(true, Ordering::Release);
                            spawn_local_pc_render(
                                producer_session.clone(),
                                mirror_tok.clone(),
                                phys_id.clone(),
                                hub_clock,
                                local_rx.clone(),
                            );
                            active_mirror = Some((phys_id, mirror_tok));
                        } else {
                            mirror_enabled_for_producer.store(true, Ordering::Release);
                        }
                        *producer_mirror_status.lock().unwrap() =
                            format!("Mirroring to {}", phys_name);
                    }
                }
                None => {
                    mirror_enabled_for_producer.store(false, Ordering::Release);
                    if let Some((_, old_tok)) = active_mirror.take() {
                        old_tok.store(false, Ordering::Release);
                    }
                    while local_rx.try_recv().is_ok() {}
                    *producer_mirror_status.lock().unwrap() = if is_virtual_sink_name(&cap_name) {
                        "Virtual sink active (no physical mirror device found)".to_string()
                    } else {
                        "Direct output (no virtual sink)".to_string()
                    };
                }
            }

            let Ok(mut client) = device.get_iaudioclient() else {
                std::thread::sleep(Duration::from_millis(300));
                continue;
            };
            let Ok(format) = client.get_mixformat() else {
                std::thread::sleep(Duration::from_millis(300));
                continue;
            };
            let Some((sample_fmt, bps)) = detect_wasapi_format(&format) else {
                std::thread::sleep(Duration::from_millis(300));
                continue;
            };

            let sample_rate = format.get_samplespersec();
            let channels = format.get_nchannels() as usize;
            if sample_rate == 0 || channels == 0 {
                std::thread::sleep(Duration::from_millis(300));
                continue;
            }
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
                std::thread::sleep(Duration::from_millis(300));
                continue;
            }

            let Ok(h_event) = client.set_get_eventhandle() else {
                std::thread::sleep(Duration::from_millis(300));
                continue;
            };
            let Ok(capture_client) = client.get_audiocaptureclient() else {
                std::thread::sleep(Duration::from_millis(300));
                continue;
            };
            if client.start_stream().is_err() {
                std::thread::sleep(Duration::from_millis(300));
                continue;
            }

            let _stream_guard = WasapiStreamGuard { client };
            if first_init {
                let _ = init_tx.try_send(Ok(()));
                first_init = false;
            }

            let bytes_per_frame = channels * bps;
            let mut byte_buffer = vec![0u8; 8192 * bytes_per_frame];
            let mut last_device_check = Instant::now();
            let mut last_audio_push_us = hub_clock.now_us();

            eprintln!(
                "WASAPI CAPTURE: '{}' ({}Hz, {}ch, {:?}).",
                cap_name, sample_rate, channels, sample_fmt
            );

            while producer_session.load(Ordering::Acquire) {
                let _ = h_event.wait_for_event(50);
                if !producer_session.load(Ordering::Acquire) {
                    break;
                }

                if last_device_check.elapsed() >= Duration::from_millis(300) {
                    last_device_check = Instant::now();
                    if let Ok(cur_dev) = wasapi::get_default_device(&Direction::Render) {
                        if cur_dev.get_id().ok().as_deref() != Some(cap_id.as_str()) {
                            eprintln!("WASAPI CAPTURE: Default output device changed; rebinding.");
                            break;
                        }
                    }
                }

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
                                    sample_fmt,
                                );
                            }
                        }
                        Err(_) => {
                            device_failed = true;
                            break;
                        }
                    }
                }

                let now_us = hub_clock.now_us();
                if !batch_samples.is_empty() {
                    last_audio_push_us = now_us;
                    let _ = audio_tx.try_send(CapturedBatch {
                        capture_end_us: now_us,
                        sample_rate,
                        samples: batch_samples,
                    });
                } else if !device_failed && now_us.saturating_sub(last_audio_push_us) >= 30_000 {
                    if now_us.saturating_sub(last_audio_push_us) > 250_000 {
                        last_audio_push_us = now_us.saturating_sub(40_000);
                    }
                    let silent_dur_us = now_us.saturating_sub(last_audio_push_us).min(100_000);
                    let silent_frames =
                        ((silent_dur_us as f64 * sample_rate as f64) / 1_000_000.0).round() as usize;
                    if silent_frames > 0 {
                        let actual_dur_us =
                            ((silent_frames as f64 / sample_rate as f64) * 1_000_000.0).round()
                                as u64;
                        last_audio_push_us = last_audio_push_us.saturating_add(actual_dur_us);
                        let _ = audio_tx.try_send(CapturedBatch {
                            capture_end_us: last_audio_push_us,
                            sample_rate,
                            samples: vec![0.0; silent_frames * 2],
                        });
                    }
                }

                if device_failed {
                    break;
                }
            }

            if producer_session.load(Ordering::Acquire) {
                std::thread::sleep(Duration::from_millis(100));
            }
        }

        mirror_enabled_for_producer.store(false, Ordering::Release);
        if let Some((_, old_tok)) = active_mirror.take() {
            old_tok.store(false, Ordering::Release);
        }
    });

    match init_rx.recv_timeout(Duration::from_secs(3)) {
        Ok(Ok(())) => {}
        Ok(Err(msg)) => return Err(msg),
        Err(_) => {
            return Err(
                "Audio device initialization failed. Check Windows sound settings.".to_string(),
            )
        }
    }

    ui_guard.emit_on_drop = true;

    // CONSUMER / PACING THREAD: Protocol v2 PacketEncoderSession + Slewed Adaptive Lookahead
    let consumer_session = session_active.clone();
    std::thread::spawn(move || {
        let _mmcss = MmcssGuard::boost_pro_audio();
        let _guard = ui_guard;

        const MAX_BUFFER_SLEW_PER_PKT_US: f64 = 3.0; // ~900 µs/sec smooth slew — zero timeline gaps!

        let mut encoder = PacketEncoderSession::new(hub_id, epoch, false);
        let mut anchor_us: Option<f64> = None;
        let mut last_sample_rate: u32 = 0;
        let mut smoothed_buffer_us: f64 = target_buffer_us.load(Ordering::Acquire) as f64;
        let mut client_snapshot: Vec<SocketAddr> = Vec::with_capacity(32);
        let mut carry_samples: Vec<f32> =
            Vec::with_capacity(PacketEncoderSession::FRAMES_SWARM_COMPACT * 2);
        let mut smoothed_rms: f32 = 0.0;

        while consumer_session.load(Ordering::Acquire) {
            match audio_rx.recv_timeout(Duration::from_millis(250)) {
                Ok(batch) => {
                    if batch.samples.len() < 2 || batch.sample_rate == 0 {
                        continue;
                    }

                    if last_sample_rate != batch.sample_rate {
                        carry_samples.clear();
                        anchor_us = None;
                        last_sample_rate = batch.sample_rate;
                    }
                    carry_samples.extend_from_slice(&batch.samples);
                    let carry_frames = carry_samples.len() / 2;

                    let sum_sq: f32 = batch.samples.iter().map(|s| s * s).sum();
                    let batch_rms = (sum_sq / batch.samples.len() as f32).sqrt().clamp(0.0, 1.0);
                    smoothed_rms = (smoothed_rms * 0.45 + batch_rms * 0.55).clamp(0.0, 1.0);
                    latest_rms_bits.store(smoothed_rms.to_bits(), Ordering::Relaxed);

                    let (client_count, drops_seen) = {
                        let now = hub_clock.now_us();
                        clients
                            .lock()
                            .unwrap()
                            .prune_and_snapshot(now, &mut client_snapshot)
                    };

                    let (frames_per_pkt, use_compact_fec) =
                        encoder.framing_for(client_count, drops_seen);
                    compact_fec_active.store(use_compact_fec, Ordering::Relaxed);

                    let samples_per_pkt = frames_per_pkt * 2;
                    let usable_len = (carry_samples.len() / samples_per_pkt) * samples_per_pkt;
                    if usable_len == 0 {
                        continue;
                    }

                    let carry_dur_us =
                        (carry_frames as f64 / batch.sample_rate as f64) * 1_000_000.0;
                    let wall_start_us = batch.capture_end_us as f64 - carry_dur_us;

                    let mut cur_anchor = match anchor_us {
                        Some(prev) if (wall_start_us - prev).abs() <= 40_000.0 => {
                            prev + (wall_start_us - prev) * 0.015
                        }
                        _ => wall_start_us,
                    };

                    let goal_buffer_us = target_buffer_us.load(Ordering::Acquire) as f64;
                    let mirror_is_on = mirror_enabled_for_consumer.load(Ordering::Acquire);

                    for chunk in carry_samples[..usable_len].chunks_exact(samples_per_pkt) {
                        let chunk_frames = chunk.len() / 2;

                        let diff = goal_buffer_us - smoothed_buffer_us;
                        if diff.abs() <= MAX_BUFFER_SLEW_PER_PKT_US {
                            smoothed_buffer_us = goal_buffer_us;
                        } else {
                            smoothed_buffer_us += diff.signum() * MAX_BUFFER_SLEW_PER_PKT_US;
                        }

                        let target_play_time = (cur_anchor + smoothed_buffer_us).round() as u64;
                        let seq = encoder.sequence_number();

                        if mirror_is_on {
                            let _ = local_tx.try_send(DecodedAudioFrame {
                                sequence_number: seq,
                                target_play_time,
                                sample_rate: batch.sample_rate,
                                channels: 2,
                                samples: chunk.to_vec(),
                            });
                        }

                        let wire_pkt = encoder.encode_chunk(
                            chunk,
                            batch.sample_rate,
                            target_play_time,
                            use_compact_fec,
                        );
                        if !client_snapshot.is_empty() {
                            if let Ok(bytes) = bincode::serialize(&wire_pkt) {
                                let n = client_snapshot.len();
                                let start_idx = (seq as usize) % n;
                                for offset in 0..n {
                                    let addr = client_snapshot[(start_idx + offset) % n];
                                    let _ = socket.send_to(&bytes, addr);
                                }
                            }
                        }

                        cur_anchor +=
                            (chunk_frames as f64 / batch.sample_rate as f64) * 1_000_000.0;
                    }

                    carry_samples.drain(..usable_len);
                    anchor_us = Some(cur_anchor);
                }

                Err(crossbeam_channel::RecvTimeoutError::Timeout) => {
                    smoothed_rms *= 0.7;
                    latest_rms_bits.store(smoothed_rms.to_bits(), Ordering::Relaxed);
                }

                Err(crossbeam_channel::RecvTimeoutError::Disconnected) => {
                    break;
                }
            }
        }

        // Send Protocol v2 Goodbye burst so receivers immediately drop from HubDirectory
        let goodbye = encoder.build_goodbye_packet();
        if let Ok(bytes) = bincode::serialize(&goodbye) {
            let now = hub_clock.now_us();
            let _ = clients
                .lock()
                .unwrap()
                .prune_and_snapshot(now, &mut client_snapshot);
            for addr in &client_snapshot {
                let _ = socket.send_to(&bytes, addr);
                let _ = socket.send_to(&bytes, addr);
            }
        }
    });

    let msg = "Broadcast Engine Initialized and Verified.".to_string();
    let _ = app_handle.emit(
        "broadcast-state",
        BroadcastStateEvent {
            is_live: true,
            status: msg.clone(),
        },
    );
    Ok(msg)
}

#[command]
fn stop_broadcast(app_handle: AppHandle, state: State<AppState>) -> String {
    if let Some(tok) = state.current_session.lock().unwrap().take() {
        tok.store(false, Ordering::Release);
    }
    state.is_broadcasting.store(false, Ordering::Release);
    state
        .latest_rms_bits
        .store(0.0f32.to_bits(), Ordering::Release);
    state.compact_fec_active.store(false, Ordering::Release);
    *state.active_capture_device.lock().unwrap() = String::new();
    *state.mirror_status.lock().unwrap() = "Idle".to_string();

    // Also broadcast an immediate Goodbye packet if any clients are active
    let addrs: Vec<SocketAddr> = state
        .clients
        .lock()
        .unwrap()
        .iter()
        .map(|c| c.audio_target)
        .collect();
    if !addrs.is_empty() {
        if let Ok(sock) = StdUdpSocket::bind("0.0.0.0:0") {
            let epoch = state.stream_epoch.load(Ordering::Acquire);
            let goodbye = build_goodbye_packet(state.hub_id, epoch);
            if let Ok(bytes) = bincode::serialize(&goodbye) {
                for addr in addrs {
                    let _ = sock.send_to(&bytes, addr);
                }
            }
        }
    }

    let msg = "Broadcast Engine Stopped.".to_string();
    let _ = app_handle.emit(
        "broadcast-state",
        BroadcastStateEvent {
            is_live: false,
            status: msg.clone(),
        },
    );
    msg
}

fn drain_tokio_udp_socket(socket: &UdpSocket) {
    let mut drain = [0u8; 2048];
    while socket.try_recv_from(&mut drain).is_ok() {}
}

#[command]
async fn scan_hubs(
    app_handle: AppHandle,
    state: State<'_, AppState>,
) -> Result<Vec<DiscoveredHubEvent>, String> {
    let sock = UdpSocket::bind("0.0.0.0:0")
        .await
        .map_err(|e| format!("Failed to bind discovery socket: {}", e))?;
    sock.set_broadcast(true).map_err(|e| e.to_string())?;
    tune_tokio_udp_socket(&sock, Some(131_072), Some(131_072), Some(DSCP_EF_TOS));

    let targets = build_windows_discovery_targets();
    let clock = MonoClock::new();
    let sent_t1 = clock.now_us();
    let ping = SyncPing {
        protocol_version: PROTOCOL_VERSION,
        target_hub_id: 0,
        client_send_time: sent_t1,
        client_id: 0,
        underruns: 0,
        drops_recovered: 0,
        drops_unrecovered: 0,
        queue_headroom_us: 0,
    };
    let ping_bytes = bincode::serialize(&ping).map_err(|e| e.to_string())?;

    drain_tokio_udp_socket(&sock);
    for t in &targets {
        let _ = sock.send_to(&ping_bytes, t.as_str()).await;
    }

    let deadline = tokio::time::Instant::now() + Duration::from_millis(450);
    let mut buf = [0u8; 1024];
    loop {
        let now = tokio::time::Instant::now();
        if now >= deadline {
            break;
        }
        let rem = deadline - now;
        match tokio::time::timeout(rem, sock.recv_from(&mut buf)).await {
            Ok(Ok((len, addr))) => {
                if let Ok(pong) = bincode::deserialize::<SyncPong>(&buf[..len]) {
                    if pong.protocol_version == PROTOCOL_VERSION
                        && pong.client_send_time == sent_t1
                    {
                        let now_us = state.clock.now_us();
                        state
                            .hub_directory
                            .lock()
                            .unwrap()
                            .ingest_pong(&pong, addr, now_us);
                    }
                }
            }
            _ => break,
        }
    }

    let list: Vec<DiscoveredHubEvent> = {
        let mut dir = state.hub_directory.lock().unwrap();
        dir.prune_expired(state.clock.now_us());
        dir.list().iter().map(hub_summary_to_event).collect()
    };
    let _ = app_handle.emit("hubs-discovered", &list);
    Ok(list)
}

#[command]
async fn start_node_receiver(
    app_handle: AppHandle,
    state: State<'_, AppState>,
    hub_id: Option<u64>,
) -> Result<String, String> {
    if state
        .node_is_connecting
        .compare_exchange(false, true, Ordering::Acquire, Ordering::Relaxed)
        .is_err()
    {
        return Ok("Receiver is already connecting.".to_string());
    }
    if state.node_is_connected.load(Ordering::Acquire) {
        state.node_is_connecting.store(false, Ordering::Release);
        return Ok("Receiver is already connected.".to_string());
    }

    // Stop Hub broadcast cleanly if it was active
    if state.is_broadcasting.load(Ordering::Acquire) {
        let _ = stop_broadcast(app_handle.clone(), state.clone());
    }

    let session_active = Arc::new(AtomicBool::new(true));
    {
        let mut cur = state.node_session.lock().unwrap();
        if let Some(prev) = cur.take() {
            prev.store(false, Ordering::Release);
        }
        *cur = Some(session_active.clone());
    }

    let mut guard = NodeGuard {
        session_active: session_active.clone(),
        connected_flag: state.node_is_connected.clone(),
        connecting_flag: state.node_is_connecting.clone(),
        current_session: state.node_session.clone(),
        app_handle: app_handle.clone(),
        emit_on_drop: false,
        exit_status: None,
    };

    // Bind audio receiver socket on :8081 early so port conflicts surface cleanly
    let std_audio_sock = bind_reuse_udp_socket("0.0.0.0:8081").map_err(|e| {
        format!(
            "Failed to bind UDP port 8081 (is another AudioSync receiver running?): {}",
            e
        )
    })?;
    std_audio_sock
        .set_nonblocking(true)
        .map_err(|e| e.to_string())?;
    let audio_socket = UdpSocket::from_std(std_audio_sock).map_err(|e| e.to_string())?;
    tune_tokio_udp_socket(&audio_socket, Some(1_048_576), None, Some(DSCP_EF_TOS));

    let sync_socket = UdpSocket::bind("0.0.0.0:0")
        .await
        .map_err(|e| format!("Failed to bind sync socket: {}", e))?;
    sync_socket.set_broadcast(true).map_err(|e| e.to_string())?;
    tune_tokio_udp_socket(&sync_socket, Some(262_144), Some(262_144), Some(DSCP_EF_TOS));

    let mono_clock = MonoClock::new();
    let mut seed = mono_clock.wall_epoch_us()
        ^ (std::process::id() as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15)
        ^ (&guard as *const _ as u64);
    seed ^= seed >> 30;
    seed = seed.wrapping_mul(0xBF58_476D_1CE4_E5B9);
    seed ^= seed >> 27;
    seed = seed.wrapping_mul(0x94D0_49BB_1331_11EB);
    let client_id = (seed ^ (seed >> 31)).max(1);

    let wanted_hub_id = hub_id.unwrap_or(0);
    let mut discovery_targets = build_windows_discovery_targets();
    if wanted_hub_id != 0 {
        if let Some(summary) = state.hub_directory.lock().unwrap().get(wanted_hub_id) {
            let direct = summary.addr.to_string();
            if !discovery_targets.contains(&direct) {
                discovery_targets.insert(0, direct);
            }
        }
    }

    // 1. Discover target Hub and verify matching Protocol v2 SyncPong
    let mut locked_pong: Option<(SocketAddr, SyncPong)> = None;
    let mut rx_buf = [0u8; 1024];

    for attempt in 0..25 {
        if !session_active.load(Ordering::Acquire) {
            return Err("Connection cancelled.".to_string());
        }
        drain_tokio_udp_socket(&sync_socket);

        let sent_t1 = mono_clock.local_now_us();
        let sent_t1_u64 = sent_t1.round() as u64;
        let ping = SyncPing {
            protocol_version: PROTOCOL_VERSION,
            target_hub_id: wanted_hub_id,
            client_send_time: sent_t1_u64,
            client_id,
            underruns: 0,
            drops_recovered: 0,
            drops_unrecovered: 0,
            queue_headroom_us: 0,
        };
        if let Ok(bytes) = bincode::serialize(&ping) {
            if attempt % 3 == 0 {
                for t in &discovery_targets {
                    let _ = sync_socket.send_to(&bytes, t.as_str()).await;
                }
            } else if let Some(first) = discovery_targets.first() {
                let _ = sync_socket.send_to(&bytes, first.as_str()).await;
            }
        }

        let deadline = tokio::time::Instant::now() + Duration::from_millis(140);
        loop {
            let now = tokio::time::Instant::now();
            if now >= deadline {
                break;
            }
            match tokio::time::timeout(deadline - now, sync_socket.recv_from(&mut rx_buf)).await {
                Ok(Ok((len, src_addr))) => {
                    if let Ok(pong) = bincode::deserialize::<SyncPong>(&rx_buf[..len]) {
                        if pong.protocol_version == PROTOCOL_VERSION
                            && pong.client_send_time == sent_t1_u64
                            && (wanted_hub_id == 0 || pong.hub_id == wanted_hub_id)
                        {
                            locked_pong = Some((src_addr, pong));
                            break;
                        }
                    }
                }
                _ => break,
            }
        }

        if locked_pong.is_some() {
            break;
        }
    }

    let Some((hub_addr, first_pong)) = locked_pong else {
        return Err(
            "No Protocol v2 Hub found on LAN/Hotspot. Check firewall (UDP 8080) or start a Hub."
                .to_string(),
        );
    };

    let locked_hub_id = first_pong.hub_id;
    let locked_hub_name = clamp_hub_name(&first_pong.hub_name);
    let locked_hub_role = hub_role_label(first_pong.hub_role).to_string();
    let locked_hub_ip = hub_addr.ip().to_string();

    {
        let now_us = state.clock.now_us();
        state
            .hub_directory
            .lock()
            .unwrap()
            .ingest_pong(&first_pong, hub_addr, now_us);
    }

    // Hole-punch Windows Defender Firewall stateful UDP return path from :8081 -> hub_addr
    let punch_ping = SyncPing {
        protocol_version: PROTOCOL_VERSION,
        target_hub_id: 0,
        client_send_time: mono_clock.now_us(),
        client_id,
        underruns: 0,
        drops_recovered: 0,
        drops_unrecovered: 0,
        queue_headroom_us: 0,
    };
    if let Ok(punch_bytes) = bincode::serialize(&punch_ping) {
        let _ = audio_socket.send_to(&punch_bytes, hub_addr).await;
    }

    // 2. Fast unicast clock calibration (24 pings, draining stale packets, verifying client_send_time)
    let mut cal_samples: Vec<(f64, f64, f64)> = Vec::with_capacity(24);
    let mut latest_buf_us = first_pong.playout_buffer_us;
    let mut latest_trim_us = first_pong.trim_us;
    let mut latest_epoch = first_pong.stream_epoch;

    for _ in 0..24 {
        if !session_active.load(Ordering::Acquire) {
            return Err("Connection cancelled.".to_string());
        }
        drain_tokio_udp_socket(&sync_socket);

        let t1 = mono_clock.local_now_us();
        let t1_u64 = t1.round() as u64;
        let ping = SyncPing {
            protocol_version: PROTOCOL_VERSION,
            target_hub_id: locked_hub_id,
            client_send_time: t1_u64,
            client_id,
            underruns: 0,
            drops_recovered: 0,
            drops_unrecovered: 0,
            queue_headroom_us: 0,
        };
        if let Ok(bytes) = bincode::serialize(&ping) {
            let _ = sync_socket.send_to(&bytes, hub_addr).await;
        }

        let deadline = tokio::time::Instant::now() + Duration::from_millis(80);
        loop {
            let now = tokio::time::Instant::now();
            if now >= deadline {
                break;
            }
            match tokio::time::timeout(deadline - now, sync_socket.recv_from(&mut rx_buf)).await {
                Ok(Ok((len, _))) => {
                    let t4 = mono_clock.local_now_us();
                    if let Ok(pong) = bincode::deserialize::<SyncPong>(&rx_buf[..len]) {
                        if pong.protocol_version == PROTOCOL_VERSION
                            && pong.hub_id == locked_hub_id
                            && pong.client_send_time == t1_u64
                        {
                            let t2 = pong.master_recv_time as f64;
                            let t3 = pong.master_send_time as f64;
                            let rtt = ((t4 - t1) - (t3 - t2)).max(0.0);
                            let offset = ((t2 - t1) + (t3 - t4)) / 2.0;
                            cal_samples.push((rtt, t1, offset));
                            latest_buf_us = pong.playout_buffer_us;
                            latest_trim_us = pong.trim_us;
                            latest_epoch = pong.stream_epoch;
                            break;
                        }
                    }
                }
                _ => break,
            }
        }
        tokio::time::sleep(Duration::from_millis(15)).await;
    }

    let (best_samples, init_theta, init_latency_ms) =
        NodeClockEstimator::calibrate_initial(&cal_samples).ok_or_else(|| {
            "Clock calibration failed: Hub stopped responding during handshake.".to_string()
        })?;
    let t0 = best_samples[0].1;
    let clock_state = Arc::new(ClockState::new(t0, 1.0, init_theta));
    let mut clock_est = NodeClockEstimator::from_initial_samples(
        t0,
        &best_samples,
        init_theta,
        locked_hub_id,
        latest_epoch,
    );

    let status_msg = format!("Locked to {}", locked_hub_name);
    let node_stats = Arc::new(NodeRuntimeStats {
        hub_id: locked_hub_id,
        hub_name: locked_hub_name.clone(),
        hub_role: locked_hub_role.clone(),
        hub_ip: locked_hub_ip.clone(),
        buffer_us: AtomicU32::new(latest_buf_us),
        trim_us: AtomicI32::new(latest_trim_us),
        fec_recovered: AtomicU32::new(0),
        fec_unrecovered: AtomicU32::new(0),
        underruns: AtomicU32::new(0),
        headroom_us: AtomicI32::new(0),
        rtt_ms_bits: AtomicU32::new((init_latency_ms as f32).to_bits()),
        alpha_bits: AtomicU64::new(1.0f64.to_bits()),
        theta_bits: AtomicU64::new(init_theta.to_bits()),
        rms_bits: AtomicU32::new(0.0f32.to_bits()),
        output_device: Mutex::new("Default Windows Output (WASAPI)".to_string()),
        status_text: Mutex::new(status_msg.clone()),
    });

    // 3. Start Windows WASAPI Node Renderer (with MMCSS Pro Audio + real padding latency)
    let (pkt_tx, pkt_rx) = crossbeam_channel::bounded::<DecodedAudioFrame>(256);
    let init_rx = spawn_windows_node_render(
        session_active.clone(),
        mono_clock,
        clock_state.clone(),
        pkt_rx,
        node_stats.clone(),
    );

    match init_rx.recv_timeout(Duration::from_secs(3)) {
        Ok(Ok(())) => {}
        Ok(Err(e)) => return Err(e),
        Err(_) => {
            return Err("Timed out initializing Windows WASAPI audio playback.".to_string())
        }
    }

    state.node_is_connecting.store(false, Ordering::Release);
    state.node_is_connected.store(true, Ordering::Release);
    guard.exit_status = Some(node_stats.clone());
    guard.emit_on_drop = true;

    let _ = app_handle.emit(
        "node-state",
        NodeStateEvent {
            is_connected: true,
            is_connecting: false,
            status: status_msg.clone(),
        },
    );

    // 4. Spawn Audio RX loop (:8081)
    let rx_session = session_active.clone();
    let rx_stats = node_stats.clone();
    let rx_hub_dir = state.hub_directory.clone();
    let rx_handle = app_handle.clone();
    let rx_clock = state.clock;
    tokio::spawn(async move {
        let mut guard_stream = StreamGuard::new(locked_hub_id);
        let mut fec = FecReceiver::new();
        let mut decoded = Vec::with_capacity(8);
        let mut buf = [0u8; 4096];

        while rx_session.load(Ordering::Acquire) {
            match tokio::time::timeout(Duration::from_millis(250), audio_socket.recv_from(&mut buf))
                .await
            {
                Ok(Ok((len, _))) => {
                    if let Ok(wire) = bincode::deserialize::<WirePacket>(&buf[..len]) {
                        match wire {
                            WirePacket::Audio(pkt) => {
                                match guard_stream.validate_audio(&pkt, &mut fec) {
                                    PacketAccept::Accepted
                                    | PacketAccept::EpochAdvanced { .. } => {
                                        fec.ingest(&pkt, &mut decoded);
                                        rx_stats
                                            .fec_recovered
                                            .store(fec.drops_recovered, Ordering::Relaxed);
                                        rx_stats
                                            .fec_unrecovered
                                            .store(fec.drops_unrecovered, Ordering::Relaxed);
                                        for frame in decoded.drain(..) {
                                            let _ = pkt_tx.try_send(frame);
                                        }
                                    }
                                    PacketAccept::RejectedVersion
                                    | PacketAccept::RejectedHub
                                    | PacketAccept::RejectedStaleEpoch => {}
                                }
                            }
                            WirePacket::Goodbye {
                                protocol_version,
                                hub_id,
                                stream_epoch,
                            } => {
                                let hub_list = {
                                    let mut dir = rx_hub_dir.lock().unwrap();
                                    dir.on_goodbye(protocol_version, hub_id, stream_epoch);
                                    dir.prune_expired(rx_clock.now_us());
                                    dir.list()
                                        .iter()
                                        .map(hub_summary_to_event)
                                        .collect::<Vec<_>>()
                                };
                                let _ = rx_handle.emit("hubs-discovered", &hub_list);
                                if guard_stream.is_matching_goodbye(
                                    protocol_version,
                                    hub_id,
                                    stream_epoch,
                                ) {
                                    *rx_stats.status_text.lock().unwrap() =
                                        "Hub ended the broadcast.".to_string();
                                    rx_session.store(false, Ordering::Release);
                                    break;
                                }
                            }
                        }
                    }
                }
                Ok(Err(_)) => {
                    *rx_stats.status_text.lock().unwrap() =
                        "Audio socket closed; receiver disconnected.".to_string();
                    break;
                }
                Err(_) => {}
            }
        }
    });

    // 5. Spawn Sync & 8 Hz Node Telemetry task
    let sync_session = session_active.clone();
    let sync_stats = node_stats.clone();
    let sync_handle = app_handle.clone();
    let sync_hub_dir = state.hub_directory.clone();
    let sync_sys_clock = state.clock;
    let sync_connected_flag = state.node_is_connected.clone();
    tokio::spawn(async move {
        let _guard = guard;
        let mut buf = [0u8; 1024];
        let mut last_ping = Instant::now() - Duration::from_secs(1);
        let mut ticker = tokio::time::interval(Duration::from_millis(125)); // 8 Hz UI telemetry

        while sync_session.load(Ordering::Acquire) {
            ticker.tick().await;
            if !sync_session.load(Ordering::Acquire) {
                break;
            }

            let ping_interval = if clock_est.burst_remaining() > 0 {
                Duration::from_millis(25)
            } else {
                Duration::from_millis(350)
            };

            if last_ping.elapsed() >= ping_interval {
                last_ping = Instant::now();
                drain_tokio_udp_socket(&sync_socket);

                let t1 = mono_clock.local_now_us();
                let t1_u64 = t1.round() as u64;
                let ping = SyncPing {
                    protocol_version: PROTOCOL_VERSION,
                    target_hub_id: locked_hub_id,
                    client_send_time: t1_u64,
                    client_id,
                    underruns: sync_stats.underruns.load(Ordering::Relaxed),
                    drops_recovered: sync_stats.fec_recovered.load(Ordering::Relaxed),
                    drops_unrecovered: sync_stats.fec_unrecovered.load(Ordering::Relaxed),
                    queue_headroom_us: sync_stats.headroom_us.load(Ordering::Relaxed),
                };
                if let Ok(bytes) = bincode::serialize(&ping) {
                    let _ = sync_socket.send_to(&bytes, hub_addr).await;
                }

                let deadline = tokio::time::Instant::now() + Duration::from_millis(90);
                loop {
                    let now = tokio::time::Instant::now();
                    if now >= deadline {
                        break;
                    }
                    match tokio::time::timeout(deadline - now, sync_socket.recv_from(&mut buf))
                        .await
                    {
                        Ok(Ok((len, src_addr))) => {
                            let t4 = mono_clock.local_now_us();
                            if let Ok(pong) = bincode::deserialize::<SyncPong>(&buf[..len]) {
                                if pong.protocol_version == PROTOCOL_VERSION
                                    && pong.hub_id == locked_hub_id
                                    && pong.client_send_time == t1_u64
                                {
                                    sync_stats
                                        .buffer_us
                                        .store(pong.playout_buffer_us, Ordering::Release);
                                    sync_stats.trim_us.store(pong.trim_us, Ordering::Release);
                                    {
                                        let now_us = sync_sys_clock.now_us();
                                        sync_hub_dir.lock().unwrap().ingest_pong(
                                            &pong,
                                            src_addr,
                                            now_us,
                                        );
                                    }
                                    if let Some(upd) =
                                        clock_est.ingest_pong(t1, t4, &pong, false, &clock_state)
                                    {
                                        sync_stats
                                            .rtt_ms_bits
                                            .store((upd.latency_ms as f32).to_bits(), Ordering::Relaxed);
                                        sync_stats
                                            .alpha_bits
                                            .store(upd.alpha.to_bits(), Ordering::Relaxed);
                                        sync_stats
                                            .theta_bits
                                            .store(upd.theta.to_bits(), Ordering::Relaxed);
                                        if clock_est.burst_remaining() > 0 {
                                            clock_est.decrement_burst();
                                        }
                                    }
                                    break;
                                }
                            }
                        }
                        _ => break,
                    }
                }
            }

            let out_dev = sync_stats.output_device.lock().unwrap().clone();
            let status_txt = sync_stats.status_text.lock().unwrap().clone();
            let _ = sync_handle.emit(
                "node-telemetry",
                NodeTelemetryEvent {
                    is_connected: sync_connected_flag.load(Ordering::Acquire),
                    is_connecting: false,
                    status: status_txt,
                    hub_id: Some(sync_stats.hub_id),
                    hub_name: sync_stats.hub_name.clone(),
                    hub_role: sync_stats.hub_role.clone(),
                    hub_ip: sync_stats.hub_ip.clone(),
                    buffer_ms: sync_stats.buffer_us.load(Ordering::Relaxed) as f64 / 1000.0,
                    trim_us: sync_stats.trim_us.load(Ordering::Relaxed),
                    fec_recovered: sync_stats.fec_recovered.load(Ordering::Relaxed),
                    fec_unrecovered: sync_stats.fec_unrecovered.load(Ordering::Relaxed),
                    underruns: sync_stats.underruns.load(Ordering::Relaxed),
                    headroom_ms: sync_stats.headroom_us.load(Ordering::Relaxed) as f64 / 1000.0,
                    rtt_ms: f32::from_bits(sync_stats.rtt_ms_bits.load(Ordering::Relaxed)) as f64,
                    alpha: f64::from_bits(sync_stats.alpha_bits.load(Ordering::Relaxed)),
                    theta_us: f64::from_bits(sync_stats.theta_bits.load(Ordering::Relaxed)),
                    rms: f32::from_bits(sync_stats.rms_bits.load(Ordering::Relaxed)),
                    output_device: out_dev,
                },
            );
        }
    });

    Ok(status_msg)
}

#[command]
fn stop_node_receiver(app_handle: AppHandle, state: State<AppState>) -> String {
    if let Some(tok) = state.node_session.lock().unwrap().take() {
        tok.store(false, Ordering::Release);
    }
    state.node_is_connected.store(false, Ordering::Release);
    state.node_is_connecting.store(false, Ordering::Release);
    let msg = "Receiver Disconnected.".to_string();
    let _ = app_handle.emit(
        "node-state",
        NodeStateEvent {
            is_connected: false,
            is_connecting: false,
            status: msg.clone(),
        },
    );
    msg
}

async fn emit_telemetry_snapshots(
    app_handle: AppHandle,
    hub_clock: MonoClock,
    clients: Arc<Mutex<ConnectedClientTable>>,
    buffer_us: Arc<AtomicU32>,
    latest_rms_bits: Arc<AtomicU32>,
    compact_fec_active: Arc<AtomicBool>,
    is_broadcasting: Arc<AtomicBool>,
    active_capture_device: Arc<Mutex<String>>,
    mirror_status: Arc<Mutex<String>>,
    port_8080_ok: Arc<AtomicBool>,
    port_8080_error: Arc<Mutex<Option<String>>>,
    global_trim_us: Arc<AtomicI32>,
) {
    let mut ticker = tokio::time::interval(Duration::from_millis(125)); // 8 Hz
    let mut last_had_activity = true;

    loop {
        ticker.tick().await;

        let now = hub_clock.now_us();
        let is_live = is_broadcasting.load(Ordering::Acquire);
        let buf_us = buffer_us.load(Ordering::Acquire);
        let buf_ms = buf_us as f64 / 1000.0;
        let rms = if is_live {
            f32::from_bits(latest_rms_bits.load(Ordering::Relaxed))
        } else {
            0.0
        };

        let mut snapshot_clients = {
            let mut table = clients.lock().unwrap();
            table.prune_stale(now);
            table
                .iter()
                .map(|c| {
                    let late = is_live && table.is_client_late(c, now);
                    ClientTelemetryEvent {
                        id: c.id,
                        ip: c.ip.to_string(),
                        last_seen: c.last_seen_us,
                        drops_recovered: c.drops_recovered,
                        drops_unrecovered: c.drops_unrecovered,
                        underruns: c.underruns,
                        headroom_us: c.last_headroom_us,
                        buffer_us: buf_us,
                        buffer_ms: buf_ms,
                        late,
                    }
                })
                .collect::<Vec<_>>()
        };
        snapshot_clients.sort_by(|a, b| a.ip.cmp(&b.ip).then_with(|| a.id.cmp(&b.id)));

        let has_activity = is_live || !snapshot_clients.is_empty();
        if !has_activity && !last_had_activity {
            continue;
        }
        last_had_activity = has_activity;

        let fec_mode = if compact_fec_active.load(Ordering::Relaxed) {
            "Auto 3x-FEC Compact".to_string()
        } else {
            "Auto HiFi PCM16 + FEC".to_string()
        };

        let capture_device = active_capture_device.lock().unwrap().clone();
        let mirror = mirror_status.lock().unwrap().clone();
        let bind_ok = port_8080_ok.load(Ordering::Acquire);
        let bind_err = port_8080_error.lock().unwrap().clone();
        let trim_us = global_trim_us.load(Ordering::Acquire);

        let _ = app_handle.emit(
            "clients-snapshot",
            ClientsSnapshotEvent {
                clients: snapshot_clients,
                buffer_us: buf_us,
                buffer_ms: buf_ms,
                fec_mode,
                rms,
                is_live,
                capture_device,
                mirror_status: mirror,
                port_8080_ok: bind_ok,
                port_8080_error: bind_err,
                trim_us,
            },
        );
    }
}

async fn start_time_server(
    app_handle: AppHandle,
    hub_id: u64,
    hub_name: String,
    stream_epoch: Arc<AtomicU64>,
    global_trim_us: Arc<AtomicI32>,
    is_broadcasting: Arc<AtomicBool>,
    hub_clock: MonoClock,
    clients: Arc<Mutex<ConnectedClientTable>>,
    buffer_us: Arc<AtomicU32>,
    adaptive: Arc<Mutex<AdaptiveController>>,
    port_8080_ok: Arc<AtomicBool>,
    port_8080_error: Arc<Mutex<Option<String>>>,
) {
    let socket = match UdpSocket::bind("0.0.0.0:8080").await {
        Ok(s) => {
            port_8080_ok.store(true, Ordering::Release);
            *port_8080_error.lock().unwrap() = None;
            s
        }
        Err(e) => {
            let err_msg = format!(
                "Failed to bind UDP port 8080 (another instance or service may be using it): {}",
                e
            );
            eprintln!("CRITICAL ERROR: {}", err_msg);
            port_8080_ok.store(false, Ordering::Release);
            *port_8080_error.lock().unwrap() = Some(err_msg.clone());
            let _ = app_handle.emit("hub-preflight-error", err_msg);
            return;
        }
    };
    tune_tokio_udp_socket(&socket, Some(524_288), Some(524_288), Some(DSCP_EF_TOS));

    let mut buf = [0u8; 1024];

    loop {
        if let Ok((len, client_addr)) = socket.recv_from(&mut buf).await {
            if !is_broadcasting.load(Ordering::Acquire) {
                continue;
            }
            let t1 = hub_clock.now_us();

            let Ok(ping) = bincode::deserialize::<SyncPing>(&buf[..len]) else {
                continue;
            };
            if ping.protocol_version != PROTOCOL_VERSION {
                continue;
            }
            if ping.target_hub_id != 0 && ping.target_hub_id != hub_id {
                continue;
            }

            let (current_buf_us, active_clients) = if ping.target_hub_id == 0 {
                // Discovery scan: advertise this active Hub without registering the scanner
                let mut table = clients.lock().unwrap();
                table.prune_stale(t1);
                let active = table.active_count().min(u16::MAX as usize) as u16;
                (buffer_us.load(Ordering::Acquire), active)
            } else {
                let outcome = {
                    let mut table = clients.lock().unwrap();
                    table.prune_stale(t1);
                    table.ingest_ping(&ping, client_addr, t1, 8081)
                };
                {
                    let mut ctrl = adaptive.lock().unwrap();
                    ctrl.on_client_feedback(
                        t1,
                        outcome.delta_underruns,
                        outcome.delta_unrecovered,
                        outcome.min_active_headroom_us,
                    );
                }
                (buffer_us.load(Ordering::Acquire), outcome.active_clients)
            };

            let t2 = hub_clock.now_us();
            let pong = SyncPong {
                protocol_version: PROTOCOL_VERSION,
                hub_id,
                hub_name: hub_name.clone(),
                hub_role: HubRole::DesktopHub,
                stream_epoch: stream_epoch.load(Ordering::Acquire),
                client_send_time: ping.client_send_time,
                master_recv_time: t1,
                master_send_time: t2,
                playout_buffer_us: current_buf_us,
                trim_us: global_trim_us.load(Ordering::Acquire),
                active_clients,
            };
            if let Ok(pong_bytes) = bincode::serialize(&pong) {
                let _ = socket.send_to(&pong_bytes, client_addr).await;
            }
        }
    }
}

fn generate_hub_id(clock: &MonoClock) -> u64 {
    let mut seed = clock.wall_epoch_us()
        ^ (std::process::id() as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15)
        ^ (clock as *const _ as u64);
    seed ^= seed >> 30;
    seed = seed.wrapping_mul(0xBF58_476D_1CE4_E5B9);
    seed ^= seed >> 27;
    seed = seed.wrapping_mul(0x94D0_49BB_1331_11EB);
    (seed ^ (seed >> 31)).max(1)
}

fn main() {
    let hub_clock = MonoClock::new();
    let hub_id = generate_hub_id(&hub_clock);
    let pc_name = std::env::var("COMPUTERNAME").unwrap_or_else(|_| "AudioSync Hub".to_string());
    let hub_name = clamp_hub_name(&pc_name);
    let stream_epoch = Arc::new(AtomicU64::new(0));
    let global_trim_us = Arc::new(AtomicI32::new(0));
    let buffer_us = Arc::new(AtomicU32::new(100_000));
    let adaptive = Arc::new(Mutex::new(AdaptiveController::new(
        buffer_us.clone(),
        hub_clock.now_us(),
    )));

    tauri::Builder::default()
        .manage(AppState {
            hub_id,
            hub_name: hub_name.clone(),
            stream_epoch: stream_epoch.clone(),
            global_trim_us: global_trim_us.clone(),
            is_broadcasting: Arc::new(AtomicBool::new(false)),
            current_session: Arc::new(Mutex::new(None)),
            clock: hub_clock,
            clients: Arc::new(Mutex::new(ConnectedClientTable::new())),
            target_buffer_us: buffer_us,
            adaptive,
            latest_rms_bits: Arc::new(AtomicU32::new(0.0f32.to_bits())),
            compact_fec_active: Arc::new(AtomicBool::new(false)),
            active_capture_device: Arc::new(Mutex::new(String::new())),
            mirror_status: Arc::new(Mutex::new("Idle".to_string())),
            port_8080_ok: Arc::new(AtomicBool::new(false)),
            port_8080_error: Arc::new(Mutex::new(None)),
            hub_directory: Arc::new(Mutex::new(HubDirectory::default())),
            node_is_connected: Arc::new(AtomicBool::new(false)),
            node_is_connecting: Arc::new(AtomicBool::new(false)),
            node_session: Arc::new(Mutex::new(None)),
        })
        .setup(move |app| {
            let handle = app.handle().clone();
            let state = app.state::<AppState>();
            let clients = state.clients.clone();
            let clock = state.clock;
            let buf = state.target_buffer_us.clone();
            let adap = state.adaptive.clone();
            let rms_bits = state.latest_rms_bits.clone();
            let compact_fec = state.compact_fec_active.clone();
            let is_live = state.is_broadcasting.clone();
            let cap_dev = state.active_capture_device.clone();
            let mirror = state.mirror_status.clone();
            let p8080_ok = state.port_8080_ok.clone();
            let p8080_err = state.port_8080_error.clone();
            let trim = state.global_trim_us.clone();
            let epoch = state.stream_epoch.clone();
            let h_id = state.hub_id;
            let h_name = state.hub_name.clone();

            std::thread::spawn(move || {
                tokio::runtime::Runtime::new()
                    .expect("Failed to create Tokio runtime")
                    .block_on(async move {
                        tokio::spawn(emit_telemetry_snapshots(
                            handle.clone(),
                            clock,
                            clients.clone(),
                            buf.clone(),
                            rms_bits,
                            compact_fec,
                            is_live.clone(),
                            cap_dev,
                            mirror,
                            p8080_ok.clone(),
                            p8080_err.clone(),
                            trim.clone(),
                        ));
                        start_time_server(
                            handle,
                            h_id,
                            h_name,
                            epoch,
                            trim,
                            is_live,
                            clock,
                            clients,
                            buf,
                            adap,
                            p8080_ok,
                            p8080_err,
                        )
                        .await;
                    });
            });

            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            start_broadcast,
            stop_broadcast,
            get_hub_preflight,
            set_global_trim,
            scan_hubs,
            start_node_receiver,
            stop_node_receiver,
        ])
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

        // Idle phone (q = 0, delta_underruns = 0) must NOT trigger ramp-up or decay
        ctrl.on_client_feedback(5_000_000, 0, 0, 0);
        assert_eq!(buf.load(Ordering::Acquire), 100_000);

        // Real active underrun ramps target cleanly
        ctrl.on_client_feedback(6_000_000, 1, 0, 10_000);
        assert_eq!(buf.load(Ordering::Acquire), 125_000);

        // Single unrecovered drop (>= 1) also triggers ramp after cooldown
        ctrl.on_client_feedback(8_000_000, 0, 1, 20_000);
        assert_eq!(buf.load(Ordering::Acquire), 150_000);

        // If min headroom across active clients is <= 15 ms, buffer must NOT decay
        for sec in 24..=30 {
            ctrl.on_client_feedback(sec * 1_000_000, 0, 0, 12_000);
        }
        assert_eq!(buf.load(Ordering::Acquire), 150_000);

        // 15s+ clean healthy playout with min headroom > 15 ms decays smoothly toward 45 ms floor
        for sec in 24..=40 {
            ctrl.on_client_feedback(sec * 1_000_000, 0, 0, 30_000);
        }
        assert!(buf.load(Ordering::Acquire) < 150_000);
        assert!(buf.load(Ordering::Acquire) >= 45_000);
    }

    #[test]
    fn surround_downmix_scales_5_1_and_7_1_safely_for_float32_and_int16() {
        let mut frame_51 = Vec::new();
        for ch in 0..6 {
            let s: f32 = if ch == 3 { 0.8 } else { 0.9 };
            frame_51.extend_from_slice(&s.to_ne_bytes());
        }
        let mut out_51 = Vec::new();
        append_stereo_samples(&mut out_51, &frame_51, 1, 6, WasapiSampleFormat::Float32);
        assert_eq!(out_51.len(), 2);
        assert!(out_51[0] > 0.5 && out_51[0] <= 1.0);
        assert!(out_51[1] > 0.5 && out_51[1] <= 1.0);

        let mut frame_71 = Vec::new();
        for ch in 0..8 {
            let s: i16 = if ch >= 6 { 16384 } else { 0 };
            frame_71.extend_from_slice(&s.to_ne_bytes());
        }
        let mut out_71 = Vec::new();
        append_stereo_samples(&mut out_71, &frame_71, 1, 8, WasapiSampleFormat::Int16);
        assert_eq!(out_71.len(), 2);
        assert!(out_71[0] > 0.1 && out_71[1] > 0.1);
    }

    #[test]
    fn wasapi_sample_roundtrip_write_and_read() {
        let mut buf16 = [0u8; 2];
        write_normalized_sample(&mut buf16, WasapiSampleFormat::Int16, 0.5);
        let r16 = read_normalized_sample(&buf16, WasapiSampleFormat::Int16);
        assert!((r16 - 0.5).abs() < 0.001);

        let mut buf32 = [0u8; 4];
        write_normalized_sample(&mut buf32, WasapiSampleFormat::Float32, -0.75);
        let r32 = read_normalized_sample(&buf32, WasapiSampleFormat::Float32);
        assert!((r32 + 0.75).abs() < 1e-6);
    }

    #[test]
    fn ipv4_broadcast_supports_non_24_prefixes() {
        assert_eq!(
            compute_ipv4_broadcast(Ipv4Addr::new(192, 168, 43, 129), 24),
            Ipv4Addr::new(192, 168, 43, 255)
        );
        assert_eq!(
            compute_ipv4_broadcast(Ipv4Addr::new(172, 16, 5, 4), 16),
            Ipv4Addr::new(172, 16, 255, 255)
        );
        assert_eq!(
            compute_ipv4_broadcast(Ipv4Addr::new(10, 0, 1, 20), 22),
            Ipv4Addr::new(10, 0, 3, 255)
        );
        assert_eq!(
            compute_ipv4_broadcast(Ipv4Addr::new(192, 168, 1, 130), 25),
            Ipv4Addr::new(192, 168, 1, 255)
        );
    }
}
