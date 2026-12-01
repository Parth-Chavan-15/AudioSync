// audio_node_mobile/src-tauri/src/lib.rs
// NOTE: `windows_subsystem` is intentionally NOT set here — this crate targets Android.

#[cfg(not(target_os = "android"))]
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
#[cfg(not(target_os = "android"))]
use cpal::SampleFormat;
use crossbeam_channel::{bounded, Receiver};
#[cfg(target_os = "android")]
use oboe::{
    AudioOutputCallback, AudioOutputStreamSafe, AudioStream, AudioStreamBase, AudioStreamBuilder,
    AudioStreamSafe, ContentType, DataCallbackResult, Error as OboeError, PerformanceMode,
    SampleRateConversionQuality, SharingMode, Stereo, Usage,
};
use serde::Serialize;
use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU32, Ordering};
use std::sync::Arc;
use std::time::Duration;
use tauri::{command, AppHandle, Emitter, State};
use tokio::net::UdpSocket;
use tokio::time::timeout;

use sync_audio_engine::clock::{ClockState, MonoClock};
use sync_audio_engine::fec::FecReceiver;
use sync_audio_engine::net::{tune_std_udp_socket, tune_tokio_udp_socket, DSCP_EF_TOS};
use sync_audio_engine::playout::PlayoutEngine;
use sync_audio_engine::protocol::{AudioPacket, DecodedAudioFrame, SyncPing, SyncPong};

#[derive(Clone, Serialize)]
struct SyncTelemetry {
    status: String,
    alpha: f64,
    theta: f64,
    latency: f64,
    buffer_ms: f64,
    drops_recovered: u32,
    drops_unrecovered: u32,
    underruns: u32,
}

struct AppState {
    is_connected: Arc<AtomicBool>,
    local_trim_us: Arc<AtomicI32>,
}

struct NodeStats {
    client_id: u64,
    underruns: AtomicU32,
    drops_recovered: AtomicU32,
    drops_unrecovered: AtomicU32,
    queue_headroom_us: AtomicI32,
    hub_trim_us: AtomicI32,
    local_trim_us: Arc<AtomicI32>,
    playout_buffer_us: AtomicU32,
}

impl NodeStats {
    fn total_trim_us(&self) -> f64 {
        let local = self.local_trim_us.load(Ordering::Relaxed);
        let hub = self.hub_trim_us.load(Ordering::Relaxed);
        (local.saturating_add(hub)).clamp(-50_000, 50_000) as f64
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
            release_android_sync_locks();
        }
    }
}

/// Smooth hardware DAC latency estimator that eliminates Oboe AAudio MMAP DMA timestamp sawtooth
/// (~1.9 ms quantization swings) before locking initial playback phase.
#[cfg(any(target_os = "android", test))]
struct HwLatencyFilter {
    warmup_samples_us: Vec<f64>,
    warmup_callbacks: u32,
    settled: bool,
    estimate_us: f64,
}

#[cfg(any(target_os = "android", test))]
impl HwLatencyFilter {
    fn new(default_us: f64) -> Self {
        Self {
            warmup_samples_us: Vec::with_capacity(16),
            warmup_callbacks: 0,
            settled: false,
            estimate_us: default_us,
        }
    }

    fn update(&mut self, measured_ms: Option<f64>, fallback_buf_frames: i32, rate: i32) -> Option<f64> {
        if let Some(ms) = measured_ms.filter(|ms| ms.is_finite() && (0.0..=500.0).contains(ms)) {
            let measured_us = ms * 1000.0;
            if !self.settled {
                self.warmup_samples_us.push(measured_us);
                if self.warmup_samples_us.len() >= 16 {
                    self.warmup_samples_us
                        .sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
                    // Trimmed mean over middle 12 samples strips out peak DMA sawtooth spikes
                    let mid = &self.warmup_samples_us[2..14];
                    self.estimate_us = mid.iter().sum::<f64>() / mid.len() as f64;
                    self.settled = true;
                    return Some(self.estimate_us);
                }
                return None;
            }
            self.estimate_us = self.estimate_us * 0.992 + measured_us * 0.008;
            return Some(self.estimate_us);
        }

        self.warmup_callbacks += 1;
        if self.settled {
            Some(self.estimate_us)
        } else if self.warmup_callbacks >= 36 {
            let r = rate.max(8000) as f64;
            let buf = fallback_buf_frames.max(256) as f64;
            self.estimate_us = ((buf / r) * 1_000_000.0 + 15_000.0).clamp(12_000.0, 200_000.0);
            self.settled = true;
            Some(self.estimate_us)
        } else {
            None
        }
    }
}

#[cfg(target_os = "android")]
mod android_bridge {
    use jni::objects::{JObject, JObjectArray, JString};
    use jni::JavaVM;

    pub fn acquire_sync_locks() {
        let ctx = ndk_context::android_context();
        if ctx.vm().is_null() || ctx.context().is_null() {
            return;
        }
        let Ok(vm) = (unsafe { JavaVM::from_raw(ctx.vm().cast()) }) else {
            return;
        };
        let Ok(mut env) = vm.attach_current_thread() else {
            return;
        };
        let activity = unsafe { JObject::from_raw(ctx.context().cast()) };
        if env.call_method(&activity, "acquireSyncLocks", "()V", &[]).is_err() {
            let _ = env.exception_clear();
        }
        std::mem::forget(activity);
    }

    pub fn release_sync_locks() {
        let ctx = ndk_context::android_context();
        if ctx.vm().is_null() || ctx.context().is_null() {
            return;
        }
        let Ok(vm) = (unsafe { JavaVM::from_raw(ctx.vm().cast()) }) else {
            return;
        };
        let Ok(mut env) = vm.attach_current_thread() else {
            return;
        };
        let activity = unsafe { JObject::from_raw(ctx.context().cast()) };
        if env.call_method(&activity, "releaseSyncLocks", "()V", &[]).is_err() {
            let _ = env.exception_clear();
        }
        std::mem::forget(activity);
    }

    pub fn get_lan_broadcast_targets() -> Vec<String> {
        let mut out = Vec::new();
        let ctx = ndk_context::android_context();
        if ctx.vm().is_null() || ctx.context().is_null() {
            return out;
        }
        let Ok(vm) = (unsafe { JavaVM::from_raw(ctx.vm().cast()) }) else {
            return out;
        };
        let Ok(mut env) = vm.attach_current_thread() else {
            return out;
        };
        let activity = unsafe { JObject::from_raw(ctx.context().cast()) };
        let res = env.call_method(&activity, "getLanBroadcastTargets", "()[Ljava/lang/String;", &[]);
        std::mem::forget(activity);

        let Ok(val) = res else {
            let _ = env.exception_clear();
            return out;
        };
        let Ok(arr_obj) = val.l() else {
            return out;
        };
        if arr_obj.is_null() {
            return out;
        }
        let arr: JObjectArray = arr_obj.into();
        let Ok(len) = env.get_array_length(&arr) else {
            let _ = env.exception_clear();
            return out;
        };
        for i in 0..len {
            if let Ok(elem) = env.get_object_array_element(&arr, i) {
                let jstr: JString = elem.into();
                let s: Option<String> = env.get_string(&jstr).ok().map(Into::into);
                if let Some(target) = s {
                    out.push(target);
                }
            }
        }
        out
    }
}

fn acquire_android_sync_locks() {
    #[cfg(target_os = "android")]
    android_bridge::acquire_sync_locks();
}

fn release_android_sync_locks() {
    #[cfg(target_os = "android")]
    android_bridge::release_sync_locks();
}

#[cfg(target_os = "android")]
struct OboeCallbackState {
    engine: PlayoutEngine,
    play_flag: Arc<AtomicBool>,
    clock_state: Arc<ClockState>,
    mono_clock: MonoClock,
    hw_filter: HwLatencyFilter,
    stats: Arc<NodeStats>,
    callback_count: u64,
}

#[cfg(target_os = "android")]
impl OboeCallbackState {
    fn next_speaker_now_us(&mut self, stream: &mut dyn AudioOutputStreamSafe) -> Option<f64> {
        let rate = stream.get_sample_rate();
        if rate > 0 {
            self.engine.out_rate = rate as f64;
        }
        let measured_ms = stream.calculate_latency_millis().ok();
        let hw_latency_us = self.hw_filter.update(
            measured_ms,
            stream.get_buffer_size_in_frames(),
            rate,
        )?;
        let trim_us = self.stats.total_trim_us();
        Some(self.clock_state.master_now_us(&self.mono_clock) + hw_latency_us - trim_us)
    }

    fn publish_stats(&mut self, stream: &dyn AudioOutputStreamSafe) {
        self.stats
            .underruns
            .store(self.engine.underruns, Ordering::Relaxed);
        self.stats
            .queue_headroom_us
            .store(self.engine.queue_headroom_us, Ordering::Relaxed);

        if self.callback_count % 500 == 0 {
            let xruns = stream.get_xrun_count().unwrap_or(-1);
            eprintln!(
                "OBOE SYNC: rate={}Hz mode={:?} hw_lat={:.2}ms err={:.0}us adj={:.1}ppm q={} under={} xruns={}",
                stream.get_sample_rate(),
                stream.get_performance_mode(),
                self.hw_filter.estimate_us / 1000.0,
                self.engine.last_err_us,
                self.engine.last_rate_adj * 1_000_000.0,
                self.engine.queue.len(),
                self.engine.underruns,
                xruns
            );
        }
    }
}

#[cfg(target_os = "android")]
struct OboeF32Callback(OboeCallbackState);

#[cfg(target_os = "android")]
impl AudioOutputCallback for OboeF32Callback {
    type FrameType = (f32, Stereo);

    fn on_error_before_close(
        &mut self,
        _audio_stream: &mut dyn AudioOutputStreamSafe,
        error: OboeError,
    ) {
        eprintln!("OBOE ERROR (f32): {:?}", error);
    }

    fn on_audio_ready(
        &mut self,
        audio_stream: &mut dyn AudioOutputStreamSafe,
        audio_data: &mut [(f32, f32)],
    ) -> DataCallbackResult {
        self.0.callback_count += 1;
        let connected = self.0.play_flag.load(Ordering::Acquire);

        let Some(speaker_master_now) = self.0.next_speaker_now_us(audio_stream) else {
            audio_data.fill((0.0, 0.0));
            return DataCallbackResult::Continue;
        };

        let out_frames = audio_data.len();
        self.0
            .engine
            .render(out_frames, connected, speaker_master_now, |idx, l, r| {
                audio_data[idx] = (l, r);
            });

        self.0.publish_stats(audio_stream);
        DataCallbackResult::Continue
    }
}

#[cfg(target_os = "android")]
struct OboeI16Callback(OboeCallbackState);

#[cfg(target_os = "android")]
impl AudioOutputCallback for OboeI16Callback {
    type FrameType = (i16, Stereo);

    fn on_error_before_close(
        &mut self,
        _audio_stream: &mut dyn AudioOutputStreamSafe,
        error: OboeError,
    ) {
        eprintln!("OBOE ERROR (i16): {:?}", error);
    }

    fn on_audio_ready(
        &mut self,
        audio_stream: &mut dyn AudioOutputStreamSafe,
        audio_data: &mut [(i16, i16)],
    ) -> DataCallbackResult {
        self.0.callback_count += 1;
        let connected = self.0.play_flag.load(Ordering::Acquire);

        let Some(speaker_master_now) = self.0.next_speaker_now_us(audio_stream) else {
            audio_data.fill((0, 0));
            return DataCallbackResult::Continue;
        };

        let out_frames = audio_data.len();
        let to_i16 = |s: f32| (s.clamp(-1.0, 1.0) * 32767.0) as i16;

        self.0
            .engine
            .render(out_frames, connected, speaker_master_now, |idx, l, r| {
                audio_data[idx] = (to_i16(l), to_i16(r));
            });

        self.0.publish_stats(audio_stream);
        DataCallbackResult::Continue
    }
}

#[cfg(target_os = "android")]
fn run_oboe_stream<F>(
    stream: &mut oboe::AudioStreamAsync<oboe::Output, F>,
    keepalive_flag: &AtomicBool,
    init_tx: tokio::sync::oneshot::Sender<bool>,
    label: &str,
) where
    F: AudioOutputCallback + Send,
{
    let burst = stream.get_frames_per_burst().max(64);
    let _ = stream.set_buffer_size_in_frames(burst * 4);
    eprintln!(
        "OBOE INIT ({}): api={:?} rate={}Hz burst={} buf={} mode={:?} sharing={:?}",
        label,
        stream.get_audio_api(),
        stream.get_sample_rate(),
        burst,
        stream.get_buffer_size_in_frames(),
        stream.get_performance_mode(),
        stream.get_sharing_mode()
    );

    if stream.request_start().is_err() {
        eprintln!("OBOE INIT: request_start failed ({})", label);
        let _ = init_tx.send(false);
        return;
    }

    let _ = init_tx.send(true);
    while keepalive_flag.load(Ordering::Acquire) {
        std::thread::sleep(Duration::from_millis(100));
    }
    let _ = stream.request_stop();
}

#[cfg(target_os = "android")]
fn spawn_audio_thread(
    play_flag: Arc<AtomicBool>,
    keepalive_flag: Arc<AtomicBool>,
    clock_state: Arc<ClockState>,
    mono_clock: MonoClock,
    pkt_rx: Receiver<DecodedAudioFrame>,
    stats: Arc<NodeStats>,
    init_tx: tokio::sync::oneshot::Sender<bool>,
) {
    std::thread::spawn(move || {
        let make_state = |rx: Receiver<DecodedAudioFrame>| OboeCallbackState {
            engine: PlayoutEngine::new(rx, 48_000),
            play_flag: play_flag.clone(),
            clock_state: clock_state.clone(),
            mono_clock,
            hw_filter: HwLatencyFilter::new(12_000.0),
            stats: stats.clone(),
            callback_count: 0,
        };

        let builder_f32 = AudioStreamBuilder::default()
            .set_output()
            .set_performance_mode(PerformanceMode::LowLatency)
            .set_sharing_mode(SharingMode::Shared)
            .set_usage(Usage::Media)
            .set_content_type(ContentType::Music)
            .set_channel_conversion_allowed(true)
            .set_format_conversion_allowed(true)
            .set_sample_rate_conversion_quality(SampleRateConversionQuality::Fastest)
            .set_stereo()
            .set_f32()
            .set_callback(OboeF32Callback(make_state(pkt_rx.clone())));

        if let Ok(mut stream) = builder_f32.open_stream() {
            run_oboe_stream(&mut stream, &keepalive_flag, init_tx, "low-latency-f32");
            return;
        }

        eprintln!("OBOE INIT: low-latency f32 failed; trying low-latency i16");
        let builder_i16 = AudioStreamBuilder::default()
            .set_output()
            .set_performance_mode(PerformanceMode::LowLatency)
            .set_sharing_mode(SharingMode::Shared)
            .set_usage(Usage::Media)
            .set_content_type(ContentType::Music)
            .set_channel_conversion_allowed(true)
            .set_format_conversion_allowed(true)
            .set_sample_rate_conversion_quality(SampleRateConversionQuality::Fastest)
            .set_stereo()
            .set_i16()
            .set_callback(OboeI16Callback(make_state(pkt_rx.clone())));

        if let Ok(mut stream) = builder_i16.open_stream() {
            run_oboe_stream(&mut stream, &keepalive_flag, init_tx, "low-latency-i16");
            return;
        }

        eprintln!("OBOE INIT: low-latency i16 failed; trying standard i16 fallback");
        let builder_compat = AudioStreamBuilder::default()
            .set_output()
            .set_performance_mode(PerformanceMode::None)
            .set_sharing_mode(SharingMode::Shared)
            .set_usage(Usage::Media)
            .set_content_type(ContentType::Music)
            .set_channel_conversion_allowed(true)
            .set_format_conversion_allowed(true)
            .set_stereo()
            .set_i16()
            .set_callback(OboeI16Callback(make_state(pkt_rx)));

        match builder_compat.open_stream() {
            Ok(mut stream) => run_oboe_stream(&mut stream, &keepalive_flag, init_tx, "compat-i16"),
            Err(e) => {
                eprintln!("OBOE INIT: all open_stream attempts failed: {:?}", e);
                let _ = init_tx.send(false);
            }
        }
    });
}

#[cfg(not(target_os = "android"))]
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

#[cfg(not(target_os = "android"))]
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

#[cfg(not(target_os = "android"))]
fn spawn_audio_thread(
    play_flag: Arc<AtomicBool>,
    keepalive_flag: Arc<AtomicBool>,
    clock_state: Arc<ClockState>,
    mono_clock: MonoClock,
    pkt_rx: Receiver<DecodedAudioFrame>,
    stats: Arc<NodeStats>,
    init_tx: tokio::sync::oneshot::Sender<bool>,
) {
    std::thread::spawn(move || {
        let host = cpal::default_host();
        let Some(device) = host.default_output_device() else {
            let _ = init_tx.send(false);
            return;
        };
        let Ok(supported_config) = device.default_output_config() else {
            let _ = init_tx.send(false);
            return;
        };

        let sample_format = supported_config.sample_format();
        let stream_config: cpal::StreamConfig = supported_config.into();
        let out_ch = stream_config.channels.max(1) as usize;
        let out_rate = stream_config.sample_rate.0;
        let mut engine = PlayoutEngine::new(pkt_rx, out_rate);

        let stream_result = match sample_format {
            SampleFormat::F32 => device.build_output_stream(
                &stream_config,
                move |data: &mut [f32], _| {
                    let connected = play_flag.load(Ordering::Acquire);
                    let master_now =
                        clock_state.master_now_us(&mono_clock) - stats.total_trim_us();
                    engine.render(data.len() / out_ch, connected, master_now, |idx, l, r| {
                        write_output_frame_f32(data, out_ch, idx, l, r);
                    });
                    stats.underruns.store(engine.underruns, Ordering::Relaxed);
                    stats
                        .queue_headroom_us
                        .store(engine.queue_headroom_us, Ordering::Relaxed);
                },
                |err| eprintln!("AUDIO RUNTIME ERROR (f32): {err}"),
                None,
            ),
            SampleFormat::I16 => device.build_output_stream(
                &stream_config,
                move |data: &mut [i16], _| {
                    let connected = play_flag.load(Ordering::Acquire);
                    let master_now =
                        clock_state.master_now_us(&mono_clock) - stats.total_trim_us();
                    engine.render(data.len() / out_ch, connected, master_now, |idx, l, r| {
                        write_output_frame_i16(data, out_ch, idx, l, r);
                    });
                    stats.underruns.store(engine.underruns, Ordering::Relaxed);
                    stats
                        .queue_headroom_us
                        .store(engine.queue_headroom_us, Ordering::Relaxed);
                },
                |err| eprintln!("AUDIO RUNTIME ERROR (i16): {err}"),
                None,
            ),
            _ => {
                let _ = init_tx.send(false);
                return;
            }
        };

        let Ok(stream) = stream_result else {
            let _ = init_tx.send(false);
            return;
        };
        if stream.play().is_err() {
            let _ = init_tx.send(false);
            return;
        }
        let _ = init_tx.send(true);
        while keepalive_flag.load(Ordering::Acquire) {
            std::thread::sleep(Duration::from_millis(100));
        }
    });
}

fn fallback_subnet_broadcast() -> Option<String> {
    let sock = std::net::UdpSocket::bind("0.0.0.0:0").ok()?;
    sock.connect("8.8.8.8:80").ok()?;
    if let std::net::IpAddr::V4(ip) = sock.local_addr().ok()?.ip() {
        let [a, b, c, _] = ip.octets();
        return Some(format!("{a}.{b}.{c}.255:8080"));
    }
    None
}

fn build_discovery_targets(hub_ip: Option<&str>) -> Vec<String> {
    if let Some(manual) = hub_ip.map(str::trim).filter(|s| !s.is_empty()) {
        let target = if manual.contains(':') {
            manual.to_string()
        } else {
            format!("{manual}:8080")
        };
        return vec![target];
    }

    let mut targets = vec!["255.255.255.255:8080".to_string()];
    #[cfg(target_os = "android")]
    {
        for t in android_bridge::get_lan_broadcast_targets() {
            if !targets.contains(&t) {
                targets.push(t);
            }
        }
    }
    if let Some(sub) = fallback_subnet_broadcast() {
        if !targets.contains(&sub) {
            targets.push(sub);
        }
    }
    targets
}

#[command]
fn set_local_trim(trim_ms: f32, state: State<AppState>) {
    let clamped = (trim_ms.clamp(-50.0, 50.0) * 1000.0).round() as i32;
    state.local_trim_us.store(clamped, Ordering::Release);
}

#[command]
async fn connect_to_hub(
    app_handle: AppHandle,
    state: State<'_, AppState>,
    hub_ip: Option<String>,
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

    acquire_android_sync_locks();
    let mono_clock = MonoClock::new();
    let client_id = mono_clock.wall_epoch_us() ^ 0x4155_4449_4F53_594E;

    let stats = Arc::new(NodeStats {
        client_id,
        underruns: AtomicU32::new(0),
        drops_recovered: AtomicU32::new(0),
        drops_unrecovered: AtomicU32::new(0),
        queue_headroom_us: AtomicI32::new(0),
        hub_trim_us: AtomicI32::new(0),
        local_trim_us: state.local_trim_us.clone(),
        playout_buffer_us: AtomicU32::new(95_000),
    });

    // 1. MULTI-INTERFACE DISCOVERY + UNICAST INITIAL NTP CALIBRATION
    let sync_socket = UdpSocket::bind("0.0.0.0:0")
        .await
        .map_err(|e| e.to_string())?;
    sync_socket
        .set_broadcast(true)
        .map_err(|e| e.to_string())?;
    tune_tokio_udp_socket(&sync_socket, Some(262_144), Some(262_144), Some(DSCP_EF_TOS));

    let discovery_targets = build_discovery_targets(hub_ip.as_deref());
    let mut initial_samples: Vec<(u64, f64, f64)> = Vec::with_capacity(45);
    let mut server_ip = String::new();
    let mut unicast_target = String::new();
    let mut initial_buf_ms = 95.0;

    let _ = app_handle.emit(
        "sync-update",
        SyncTelemetry {
            status: "Discovering Hub on LAN / Hotspot...".to_string(),
            alpha: 1.0,
            theta: 0.0,
            latency: 0.0,
            buffer_ms: initial_buf_ms,
            drops_recovered: 0,
            drops_unrecovered: 0,
            underruns: 0,
        },
    );

    for i in 0..45 {
        let t1 = mono_clock.local_now_us();
        let ping = SyncPing {
            client_send_time: t1.round() as u64,
            client_id,
            underruns: 0,
            drops_recovered: 0,
            drops_unrecovered: 0,
            queue_headroom_us: 0,
        };
        let bytes = bincode::serialize(&ping).unwrap();

        if unicast_target.is_empty() {
            for dest in &discovery_targets {
                let _ = sync_socket.send_to(&bytes, dest).await;
            }
        } else {
            let _ = sync_socket.send_to(&bytes, &unicast_target).await;
        }

        let mut buf = [0u8; 1024];
        if let Ok(Ok((len, src))) =
            timeout(Duration::from_millis(200), sync_socket.recv_from(&mut buf)).await
        {
            let was_discovery = unicast_target.is_empty();
            if was_discovery {
                server_ip = src.ip().to_string();
                unicast_target = format!("{}:8080", server_ip);
            }

            let t4 = mono_clock.local_now_us();
            if let Ok(pong) = bincode::deserialize::<SyncPong>(&buf[..len]) {
                initial_buf_ms = pong.playout_buffer_us as f64 / 1000.0;
                stats
                    .playout_buffer_us
                    .store(pong.playout_buffer_us, Ordering::Relaxed);
                stats.hub_trim_us.store(pong.trim_us, Ordering::Relaxed);

                if !was_discovery {
                    let t2 = pong.master_recv_time as f64;
                    let t3 = pong.master_send_time as f64;
                    let rtt = ((t4 - t1) - (t3 - t2)).max(0.0);
                    let offset = ((t2 - t1) + (t3 - t4)) / 2.0;
                    initial_samples.push((rtt.round() as u64, t1, offset));
                }
            }
        }

        tokio::time::sleep(Duration::from_millis(12)).await;

        if i % 10 == 0 {
            let _ = app_handle.emit(
                "sync-update",
                SyncTelemetry {
                    status: format!("Calibrating Unicast Sync ({}/45)...", i),
                    alpha: 1.0,
                    theta: 0.0,
                    latency: 0.0,
                    buffer_ms: initial_buf_ms,
                    drops_recovered: 0,
                    drops_unrecovered: 0,
                    underruns: 0,
                },
            );
        }
    }

    if initial_samples.len() < 8 {
        return Err(
            "Failed to find Master Hub on Wi-Fi / Hotspot. Ensure same network or enter Hub IP directly."
                .to_string(),
        );
    }

    initial_samples.sort_by_key(|s| s.0);
    let keep = ((initial_samples.len() as f64 * 0.3).ceil() as usize).max(4);
    let best_samples: Vec<(u64, f64, f64)> = initial_samples.into_iter().take(keep).collect();

    let best_count = best_samples.len() as f64;
    let init_theta: f64 = best_samples.iter().map(|s| s.2).sum::<f64>() / best_count;
    let init_latency_ms: f64 =
        best_samples.iter().map(|s| (s.0 as f64 / 2.0) / 1000.0).sum::<f64>() / best_count;

    let t0 = mono_clock.wall_epoch_us() as f64;
    let clock_state = Arc::new(ClockState::new(t0, 1.0, init_theta));

    let _ = app_handle.emit(
        "sync-update",
        SyncTelemetry {
            status: format!("LOCKED TO HUB: {}", server_ip),
            alpha: 1.0,
            theta: init_theta,
            latency: init_latency_ms,
            buffer_ms: initial_buf_ms,
            drops_recovered: 0,
            drops_unrecovered: 0,
            underruns: 0,
        },
    );

    // 2. AUDIO ENGINE (Oboe 3-Tier LowLatency + Trimmed HW Latency Filter)
    let (pkt_tx, pkt_rx) = bounded::<DecodedAudioFrame>(256);
    let (init_tx, init_rx) = tokio::sync::oneshot::channel::<bool>();

    spawn_audio_thread(
        state.is_connected.clone(),
        state.is_connected.clone(),
        clock_state.clone(),
        mono_clock,
        pkt_rx,
        stats.clone(),
        init_tx,
    );

    let init_success = matches!(
        timeout(Duration::from_secs(5), init_rx).await,
        Ok(Ok(true))
    );

    if !init_success {
        return Err("Failed to initialize mobile audio device.".to_string());
    }

    // THREAD 2: Large-SO_RCVBUF UDP Audio Listener + FEC Reconstructor -> RT Channel
    let listen_flag = state.is_connected.clone();
    let recv_stats = stats.clone();
    std::thread::spawn(move || {
        let audio_socket = match std::net::UdpSocket::bind("0.0.0.0:8081") {
            Ok(s) => s,
            Err(e) => {
                eprintln!("AUDIO NET: bind :8081 failed: {e}");
                return;
            }
        };

        tune_std_udp_socket(&audio_socket, Some(1_048_576), None, Some(DSCP_EF_TOS));
        let _ = audio_socket.set_read_timeout(Some(Duration::from_millis(50)));

        let mut fec = FecReceiver::new();
        let mut decoded_batch = Vec::with_capacity(4);
        let mut buf = [0u8; 8192];

        while listen_flag.load(Ordering::Acquire) {
            if let Ok((len, _)) = audio_socket.recv_from(&mut buf) {
                if let Ok(packet) = bincode::deserialize::<AudioPacket>(&buf[..len]) {
                    fec.ingest(&packet, &mut decoded_batch);
                    recv_stats
                        .drops_recovered
                        .store(fec.drops_recovered, Ordering::Relaxed);
                    recv_stats
                        .drops_unrecovered
                        .store(fec.drops_unrecovered, Ordering::Relaxed);
                    for frame in decoded_batch.drain(..) {
                        let _ = pkt_tx.try_send(frame);
                    }
                }
            }
        }
    });

    // BACKGROUND SYNC TASK: Closed-loop telemetry + Centered OLS Linear Regression
    let sync_flag = state.is_connected.clone();
    let app_handle_bg = app_handle.clone();
    let hub_addr = unicast_target;

    tokio::spawn(async move {
        let ka_socket = match UdpSocket::bind("0.0.0.0:0").await {
            Ok(s) => s,
            Err(e) => {
                eprintln!("SYNC TASK: bind failed: {e}");
                return;
            }
        };
        tune_tokio_udp_socket(&ka_socket, Some(262_144), Some(262_144), Some(DSCP_EF_TOS));

        let mut buf = [0u8; 1024];
        let mut history: VecDeque<(f64, f64, f64)> = best_samples
            .iter()
            .map(|&(rtt, t1, offset)| (rtt as f64, t1 - t0, offset))
            .collect();
        let mut min_rtt_us = best_samples.iter().map(|s| s.0 as f64).fold(f64::MAX, f64::min);
        let mut smoothed_theta = init_theta;

        while sync_flag.load(Ordering::Acquire) {
            let t1 = mono_clock.local_now_us();
            let ping = SyncPing {
                client_send_time: t1.round() as u64,
                client_id: stats.client_id,
                underruns: stats.underruns.load(Ordering::Relaxed),
                drops_recovered: stats.drops_recovered.load(Ordering::Relaxed),
                drops_unrecovered: stats.drops_unrecovered.load(Ordering::Relaxed),
                queue_headroom_us: stats.queue_headroom_us.load(Ordering::Relaxed),
            };

            if let Ok(bytes) = bincode::serialize(&ping) {
                let _ = ka_socket.send_to(&bytes, &hub_addr).await;
            }

            if let Ok(Ok((len, _))) =
                timeout(Duration::from_millis(300), ka_socket.recv_from(&mut buf)).await
            {
                let t4 = mono_clock.local_now_us();
                if let Ok(pong) = bincode::deserialize::<SyncPong>(&buf[..len]) {
                    stats
                        .playout_buffer_us
                        .store(pong.playout_buffer_us, Ordering::Relaxed);
                    stats.hub_trim_us.store(pong.trim_us, Ordering::Relaxed);

                    let t2 = pong.master_recv_time as f64;
                    let t3 = pong.master_send_time as f64;
                    let rtt = ((t4 - t1) - (t3 - t2)).max(0.0);

                    if rtt < min_rtt_us {
                        min_rtt_us = rtt;
                    } else {
                        min_rtt_us += 120.0;
                    }

                    let rtt_limit = (min_rtt_us * 1.6 + 4_000.0).max(20_000.0);
                    if rtt <= rtt_limit {
                        let offset = ((t2 - t1) + (t3 - t4)) / 2.0;
                        let latency_ms = (rtt / 2.0) / 1000.0;

                        if history.len() >= 80 {
                            history.pop_front();
                        }
                        history.push_back((rtt, t1 - t0, offset));

                        if history.len() >= 10 {
                            let mut sorted: Vec<(f64, f64, f64)> = history.iter().copied().collect();
                            sorted.sort_by(|a, b| a.0.partial_cmp(&b.0).unwrap());
                            let half = (sorted.len() / 2).max(6);
                            let clean = &sorted[..half];

                            let n = clean.len() as f64;
                            let mut x_min = f64::MAX;
                            let mut x_max = f64::MIN;
                            for &(_, x, _) in clean {
                                x_min = x_min.min(x);
                                x_max = x_max.max(x);
                            }
                            let x_span = x_max - x_min;
                            let mean_x = clean.iter().map(|p| p.1).sum::<f64>() / n;
                            let mean_y = clean.iter().map(|p| p.2).sum::<f64>() / n;

                            let m = if clean.len() >= 20 && x_span >= 25_000_000.0 {
                                let mut sum_xx = 0.0_f64;
                                let mut sum_xy = 0.0_f64;
                                for &(_, x, y) in clean {
                                    let cx = x - mean_x;
                                    let cy = y - mean_y;
                                    sum_xx += cx * cx;
                                    sum_xy += cx * cy;
                                }
                                if sum_xx > 1e-3 {
                                    (sum_xy / sum_xx).clamp(-0.0003, 0.0003)
                                } else {
                                    0.0
                                }
                            } else {
                                0.0
                            };

                            let new_alpha = 1.0 + m;
                            // Publish theta centered at `t_ref = t0 + mean_x` (zero long-run lever arm)
                            smoothed_theta += (mean_y - smoothed_theta) * 0.08;
                            let t_ref = t0 + mean_x;

                            clock_state.set(t_ref, new_alpha, smoothed_theta);

                            let _ = app_handle_bg.emit(
                                "sync-update",
                                SyncTelemetry {
                                    status: "ACTIVE SYNC".to_string(),
                                    alpha: new_alpha,
                                    theta: smoothed_theta,
                                    latency: latency_ms,
                                    buffer_ms: pong.playout_buffer_us as f64 / 1000.0,
                                    drops_recovered: stats.drops_recovered.load(Ordering::Relaxed),
                                    drops_unrecovered: stats
                                        .drops_unrecovered
                                        .load(Ordering::Relaxed),
                                    underruns: stats.underruns.load(Ordering::Relaxed),
                                },
                            );
                        }
                    }
                }
            }

            tokio::time::sleep(Duration::from_millis(350)).await;
        }
    });

    guard.defused = true;
    Ok("Connected and Synced.".to_string())
}

#[command]
fn disconnect(state: State<AppState>) -> String {
    state.is_connected.store(false, Ordering::Release);
    release_android_sync_locks();
    "Disconnected.".to_string()
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    tauri::Builder::default()
        .plugin(tauri_plugin_opener::init())
        .manage(AppState {
            is_connected: Arc::new(AtomicBool::new(false)),
            local_trim_us: Arc::new(AtomicI32::new(0)),
        })
        .invoke_handler(tauri::generate_handler![
            connect_to_hub,
            disconnect,
            set_local_trim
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hw_latency_filter_rejects_dma_sawtooth_at_startup_and_locks_center() {
        let mut filter = HwLatencyFilter::new(12_000.0);
        // True DAC center latency = 13.35 ms, corrupted by a ±0.95 ms DMA interrupt sawtooth
        let true_center_ms = 13.35;
        let sawtooth = [
            12.40, 14.30, 12.45, 14.25, 12.50, 14.20, 12.55, 14.15, 12.40, 14.32, 12.48, 14.22,
            12.42, 14.28, 12.52, 14.18,
        ];

        for (idx, &sample_ms) in sawtooth.iter().enumerate() {
            let res = filter.update(Some(sample_ms), 192, 48_000);
            if idx < 15 {
                assert!(res.is_none());
            } else {
                let est_ms = res.unwrap() / 1000.0;
                assert!(
                    (est_ms - true_center_ms).abs() < 0.08,
                    "Trimmed mean deviated too far from center: {est_ms}"
                );
            }
        }
    }

    #[test]
    fn hw_latency_filter_falls_back_cleanly_for_opensl_legacy_devices() {
        let mut filter = HwLatencyFilter::new(12_000.0);
        for _ in 0..35 {
            assert!(filter.update(None, 512, 44_100).is_none());
        }
        let fallback_us = filter.update(None, 512, 44_100).unwrap();
        assert!((12_000.0..=200_000.0).contains(&fallback_us));
    }
}
