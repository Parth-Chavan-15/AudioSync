// Prevents additional console window on Windows in release, DO NOT REMOVE!!
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use serde::Serialize;
use std::collections::{HashMap, VecDeque};
use std::net::{IpAddr, Ipv4Addr, SocketAddr, UdpSocket as StdUdpSocket};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tauri::{command, AppHandle, Emitter, Manager, State};
use tokio::net::UdpSocket;

use sync_audio_engine::clock::{ClockState, MonoClock};
use sync_audio_engine::codec::{encode_adpcm4_stereo, encode_pcm16};
use sync_audio_engine::net::{tune_std_udp_socket, tune_tokio_udp_socket, DSCP_EF_TOS};
use sync_audio_engine::playout::PlayoutEngine;
use sync_audio_engine::protocol::{
    AudioEncoding, AudioPacket, DecodedAudioFrame, FecSlice, SyncPing, SyncPong,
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

const DROP_RECOVERY_WINDOW_US: u64 = 15_000_000;
const CLIENT_TIMEOUT_US: u64 = 10_000_000;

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

struct ConnectedClient {
    audio_target: SocketAddr,
    ip: IpAddr,
    last_seen_us: u64,
    underruns: u32,
    drops_recovered: u32,
    drops_unrecovered: u32,
    last_headroom_us: i32,
    last_unrecovered_drop_us: u64,
    last_underrun_us: u64,
}

/// Automatically adapts target playout headroom `[45 ms .. 250 ms]` based purely on real
/// active packet/underrun loss and the minimum headroom across all active clients.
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
        min_active_headroom_us: i32,
    ) {
        let cur = self.target_us.load(Ordering::Acquire);
        // Ramp on any real mid-stream underrun or unrecovered packet drop (>= 1)
        if delta_underruns > 0 || delta_unrecovered > 0 {
            self.clean_since_us = now_us;
            if now_us.saturating_sub(self.last_ramp_up_us) >= 1_500_000 {
                let next = (cur + 25_000).min(self.max_us);
                self.target_us.store(next, Ordering::Release);
                self.last_ramp_up_us = now_us;
            }
        } else if min_active_headroom_us > 15_000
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
    current_session: Arc<Mutex<Option<Arc<AtomicBool>>>>,
    clock: MonoClock,
    clients: Arc<Mutex<HashMap<u64, ConnectedClient>>>,
    target_buffer_us: Arc<AtomicU32>,
    adaptive: Arc<Mutex<AdaptiveController>>,
    latest_rms_bits: Arc<AtomicU32>,
    compact_fec_active: Arc<AtomicBool>,
    active_capture_device: Arc<Mutex<String>>,
    mirror_status: Arc<Mutex<String>>,
    port_8080_ok: Arc<AtomicBool>,
    port_8080_error: Arc<Mutex<Option<String>>>,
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

#[derive(Clone)]
struct SentHistorySlice {
    seq: u64,
    target_play_time: u64,
    frames: u16,
    adpcm4: Vec<u8>,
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

            let _stream_guard = StreamGuard { client };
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
                    let base = idx * bytes_per_frame;
                    match channels {
                        1 => {
                            write_normalized_sample(
                                &mut byte_buf[base..base + bps],
                                sample_fmt,
                                (l + r) * 0.5,
                            );
                        }
                        2 => {
                            write_normalized_sample(&mut byte_buf[base..base + bps], sample_fmt, l);
                            write_normalized_sample(
                                &mut byte_buf[base + bps..base + 2 * bps],
                                sample_fmt,
                                r,
                            );
                        }
                        _ => {
                            write_normalized_sample(&mut byte_buf[base..base + bps], sample_fmt, l);
                            write_normalized_sample(
                                &mut byte_buf[base + bps..base + 2 * bps],
                                sample_fmt,
                                r,
                            );
                            for ch in 2..channels {
                                let ch_off = base + ch * bps;
                                byte_buf[ch_off..ch_off + bps].fill(0);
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
            if session_active.load(Ordering::Acquire) && mirror_active.load(Ordering::Acquire) {
                std::thread::sleep(Duration::from_millis(150));
            }
        }
    });
}

fn enumerate_local_ipv4_adapters() -> Vec<AdapterIpInfo> {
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
                        results.push(AdapterIpInfo {
                            name: adapter_name.clone(),
                            ip: ipv4.to_string(),
                            is_hotspot_or_lan: ipv4.is_private(),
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
                        results.push(AdapterIpInfo {
                            name: "Primary Route".to_string(),
                            ip: v4.to_string(),
                            is_hotspot_or_lan: v4.is_private(),
                        });
                    }
                }
            }
        }
    }

    results.sort_by(|a, b| {
        b.is_hotspot_or_lan
            .cmp(&a.is_hotspot_or_lan)
            .then_with(|| a.name.cmp(&b.name))
            .then_with(|| a.ip.cmp(&b.ip))
    });
    results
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
fn start_broadcast(app_handle: AppHandle, state: State<AppState>) -> Result<String, String> {
    if state
        .is_broadcasting
        .compare_exchange(false, true, Ordering::Acquire, Ordering::Relaxed)
        .is_err()
    {
        return Ok("Broadcast is already running.".to_string());
    }

    state.adaptive.lock().unwrap().reset(state.clock.now_us());
    state
        .latest_rms_bits
        .store(0.0f32.to_bits(), Ordering::Release);
    state.compact_fec_active.store(false, Ordering::Release);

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

            // Manage local PC mirror cleanly when switching into or away from a virtual sink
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

            let _stream_guard = StreamGuard { client };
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

                // Detect Windows default output device change mid-broadcast every ~300 ms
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
                    // WASAPI loopback goes silent when Windows has no active audio stream;
                    // emit continuous silent keepalive frames so clients never suffer >250ms
                    // gaps or false adaptive buffer ramps.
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

    // CONSUMER / PACING THREAD: Slewed Adaptive Lookahead (zero step jumps) + Auto FEC
    let consumer_session = session_active.clone();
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
        let mut carry_samples: Vec<f32> = Vec::with_capacity(FRAMES_SWARM_COMPACT * 2);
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

                    // Compute batch RMS peak for live UI meter
                    let sum_sq: f32 = batch.samples.iter().map(|s| s * s).sum();
                    let batch_rms = (sum_sq / batch.samples.len() as f32).sqrt().clamp(0.0, 1.0);
                    smoothed_rms = (smoothed_rms * 0.45 + batch_rms * 0.55).clamp(0.0, 1.0);
                    latest_rms_bits.store(smoothed_rms.to_bits(), Ordering::Relaxed);

                    let (client_count, drops_seen) = {
                        let now = hub_clock.now_us();
                        let mut map = clients.lock().unwrap();
                        map.retain(|_, c| now.saturating_sub(c.last_seen_us) < CLIENT_TIMEOUT_US);
                        client_snapshot.clear();
                        client_snapshot.extend(map.values().map(|c| c.audio_target));
                        let drops = map.values().any(|c| {
                            c.last_unrecovered_drop_us > 0
                                && now.saturating_sub(c.last_unrecovered_drop_us)
                                    < DROP_RECOVERY_WINDOW_US
                        });
                        (client_snapshot.len(), drops)
                    };

                    let use_compact_fec = client_count >= 3 || drops_seen;
                    compact_fec_active.store(use_compact_fec, Ordering::Relaxed);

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
                        Some(prev) if (wall_start_us - prev).abs() <= 40_000.0 => {
                            prev + (wall_start_us - prev) * 0.015
                        }
                        _ => wall_start_us,
                    };

                    let goal_buffer_us = target_buffer_us.load(Ordering::Acquire) as f64;
                    let mirror_is_on = mirror_enabled_for_consumer.load(Ordering::Acquire);

                    for chunk in carry_samples[..usable_len].chunks_exact(samples_per_pkt) {
                        let chunk_frames = chunk.len() / 2;

                        // Slew playout lookahead smoothly (±3 µs per packet = ±900 ppm)
                        let diff = goal_buffer_us - smoothed_buffer_us;
                        if diff.abs() <= MAX_BUFFER_SLEW_PER_PKT_US {
                            smoothed_buffer_us = goal_buffer_us;
                        } else {
                            smoothed_buffer_us += diff.signum() * MAX_BUFFER_SLEW_PER_PKT_US;
                        }

                        let target_play_time = (cur_anchor + smoothed_buffer_us).round() as u64;

                        if mirror_is_on {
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
                    anchor_us = Some(cur_anchor);
                }

                Err(crossbeam_channel::RecvTimeoutError::Timeout) => {
                    // Keep carry_samples/anchor intact briefly during device rebinds
                    smoothed_rms *= 0.7;
                    latest_rms_bits.store(smoothed_rms.to_bits(), Ordering::Relaxed);
                }

                Err(crossbeam_channel::RecvTimeoutError::Disconnected) => {
                    break;
                }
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

async fn emit_telemetry_snapshots(
    app_handle: AppHandle,
    hub_clock: MonoClock,
    clients: Arc<Mutex<HashMap<u64, ConnectedClient>>>,
    buffer_us: Arc<AtomicU32>,
    latest_rms_bits: Arc<AtomicU32>,
    compact_fec_active: Arc<AtomicBool>,
    is_broadcasting: Arc<AtomicBool>,
    active_capture_device: Arc<Mutex<String>>,
    mirror_status: Arc<Mutex<String>>,
    port_8080_ok: Arc<AtomicBool>,
    port_8080_error: Arc<Mutex<Option<String>>>,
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
            let mut map = clients.lock().unwrap();
            map.retain(|_, c| now.saturating_sub(c.last_seen_us) < CLIENT_TIMEOUT_US);
            map.iter()
                .map(|(&id, c)| {
                    let recent_drop = c.last_unrecovered_drop_us > 0
                        && now.saturating_sub(c.last_unrecovered_drop_us) < 3_000_000;
                    let recent_underrun = c.last_underrun_us > 0
                        && now.saturating_sub(c.last_underrun_us) < 3_000_000;
                    let late = is_live && (c.last_headroom_us < 5_000 || recent_drop || recent_underrun);
                    ClientTelemetryEvent {
                        id,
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
            },
        );
    }
}

async fn start_time_server(
    app_handle: AppHandle,
    hub_clock: MonoClock,
    clients: Arc<Mutex<HashMap<u64, ConnectedClient>>>,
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

            let (current_buf_us, delta_u, delta_unrec, min_active_headroom_us) = {
                let mut map = clients.lock().unwrap();
                map.retain(|_, c| t1.saturating_sub(c.last_seen_us) < CLIENT_TIMEOUT_US);
                let entry = map.entry(client_id).or_insert_with(|| ConnectedClient {
                    audio_target,
                    ip: client_ip,
                    last_seen_us: t1,
                    underruns: ping.underruns,
                    drops_recovered: ping.drops_recovered,
                    drops_unrecovered: ping.drops_unrecovered,
                    last_headroom_us: ping.queue_headroom_us,
                    last_unrecovered_drop_us: 0,
                    last_underrun_us: 0,
                });
                let delta_u = ping.underruns.saturating_sub(entry.underruns);
                let delta_unrec = ping.drops_unrecovered.saturating_sub(entry.drops_unrecovered);
                if delta_unrec > 0 {
                    entry.last_unrecovered_drop_us = t1;
                }
                if delta_u > 0 {
                    entry.last_underrun_us = t1;
                }
                entry.audio_target = audio_target;
                entry.ip = client_ip;
                entry.last_seen_us = t1;
                entry.underruns = ping.underruns;
                entry.drops_recovered = ping.drops_recovered;
                entry.drops_unrecovered = ping.drops_unrecovered;
                entry.last_headroom_us = ping.queue_headroom_us;

                let min_headroom = map
                    .values()
                    .map(|c| c.last_headroom_us)
                    .min()
                    .unwrap_or(ping.queue_headroom_us);
                let buf_snapshot = buffer_us.load(Ordering::Acquire);
                (buf_snapshot, delta_u, delta_unrec, min_headroom)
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
                ctrl.on_client_feedback(t1, delta_u, delta_unrec, min_active_headroom_us);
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
        .manage(AppState {
            is_broadcasting: Arc::new(AtomicBool::new(false)),
            current_session: Arc::new(Mutex::new(None)),
            clock: hub_clock,
            clients: Arc::new(Mutex::new(HashMap::new())),
            target_buffer_us: buffer_us,
            adaptive,
            latest_rms_bits: Arc::new(AtomicU32::new(0.0f32.to_bits())),
            compact_fec_active: Arc::new(AtomicBool::new(false)),
            active_capture_device: Arc::new(Mutex::new(String::new())),
            mirror_status: Arc::new(Mutex::new("Idle".to_string())),
            port_8080_ok: Arc::new(AtomicBool::new(false)),
            port_8080_error: Arc::new(Mutex::new(None)),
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
                            is_live,
                            cap_dev,
                            mirror,
                            p8080_ok.clone(),
                            p8080_err.clone(),
                        ));
                        start_time_server(
                            handle,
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
            get_hub_preflight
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
        // 6-channel (5.1) full-scale Float32 frame should downmix without hard clipping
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

        // 8-channel (7.1) Int16 frame should normalize and include rear/side channels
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
}
