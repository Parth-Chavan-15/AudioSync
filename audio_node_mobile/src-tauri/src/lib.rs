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
/// control (linear interpolation), inline gap smoothing, and click-free fades.
struct PlayoutEngine {
    pkt_rx: Receiver<AudioPacket>,
    queue: VecDeque<AudioPacket>,
    out_rate: f64,
    started: bool,
    src_pos: f64,
    gap_frames_remaining: usize,
    filtered_err_us: f64,
    err_integral: f64,
    fade_gain: f32,
    last_l: f32,
    last_r: f32,
    last_err_us: f64,
    last_rate_adj: f64,
}

impl PlayoutEngine {
    fn new(pkt_rx: Receiver<AudioPacket>, out_rate: u32) -> Self {
        Self {
            pkt_rx,
            queue: VecDeque::with_capacity(256),
            out_rate: out_rate.max(1) as f64,
            started: false,
            src_pos: 0.0,
            gap_frames_remaining: 0,
            filtered_err_us: 0.0,
            err_integral: 0.0,
            fade_gain: 0.0,
            last_l: 0.0,
            last_r: 0.0,
            last_err_us: 0.0,
            last_rate_adj: 0.0,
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

            while self.queue.len() > 240 {
                self.queue.pop_front();
                if self.queue.len() == 240 {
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
        self.gap_frames_remaining = 0;
        self.fade_gain = 0.0;
    }

    /// Renders `out_frames` synchronized to the **physical speaker presentation time**
    /// `speaker_master_now_us` (= master clock at callback + hardware DAC latency).
    fn render<F>(
        &mut self,
        out_frames: usize,
        connected: bool,
        speaker_master_now_us: f64,
        mut write_stereo: F,
    ) where
        F: FnMut(usize, f32, f32),
    {
        self.drain_packets();

        if !connected || out_frames == 0 {
            self.fade_to_zero(0, out_frames, &mut write_stereo);
            return;
        }

        let out_buf_dur_us = (out_frames as f64 / self.out_rate) * 1_000_000.0;
        let mut out_idx = 0usize;

        // Initial sample-accurate phase lock
        if !self.started {
            while let Some(front) = self.queue.front() {
                if (front.target_play_time as f64) + Self::packet_duration_us(front)
                    <= speaker_master_now_us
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
            if start_us > speaker_master_now_us + out_buf_dur_us {
                self.fade_to_zero(0, out_frames, &mut write_stereo);
                return;
            }

            if start_us > speaker_master_now_us {
                let lead_silence = (((start_us - speaker_master_now_us) * self.out_rate)
                    / 1_000_000.0)
                    .round() as usize;
                let lead_silence = lead_silence.min(out_frames);
                for i in 0..lead_silence {
                    write_stereo(i, 0.0, 0.0);
                }
                out_idx = lead_silence;
                self.src_pos = 0.0;
            } else {
                self.src_pos =
                    ((speaker_master_now_us - start_us) * front.sample_rate as f64) / 1_000_000.0;
            }

            self.started = true;
            self.gap_frames_remaining = 0;
            self.fade_gain = 0.0;
            self.filtered_err_us = 0.0;
            self.err_integral = 0.0;
        }

        if out_idx >= out_frames {
            return;
        }

        // Compute exact sync error at current stream cursor vs speaker presentation clock
        if self.gap_frames_remaining == 0 {
            let Some(front) = self.queue.front() else {
                self.fade_to_zero(out_idx, out_frames, &mut write_stereo);
                return;
            };

            let out_master_time =
                speaker_master_now_us + (out_idx as f64 / self.out_rate) * 1_000_000.0;
            let stream_time = front.target_play_time as f64
                + (self.src_pos / front.sample_rate as f64) * 1_000_000.0;
            let error_us = stream_time - out_master_time;
            self.last_err_us = error_us;

            // Large deviation (>35 ms): fade out smoothly and re-lock on next callback
            if error_us.abs() > 35_000.0 {
                self.fade_to_zero(out_idx, out_frames, &mut write_stereo);
                return;
            }

            // Smooth, heavily damped PI phase-locked resampler (±0.15% max, ±150 µs quiet deadband)
            // Heavy EMA averages out ~2 ms AAudio MMAP DMA timestamp sawtooth cleanly.
            self.filtered_err_us = self.filtered_err_us * 0.985 + error_us * 0.015;
            if self.filtered_err_us.abs() > 150.0 {
                self.err_integral =
                    (self.err_integral + self.filtered_err_us * 0.004).clamp(-15_000.0, 15_000.0);
            }
            let p_term = if self.filtered_err_us.abs() <= 150.0 {
                0.0
            } else {
                self.filtered_err_us * 1.2e-6
            };
            self.last_rate_adj = -(p_term + self.err_integral * 8e-8).clamp(-0.0015, 0.0015);
        }

        let rate_adj = self.last_rate_adj;

        while out_idx < out_frames {
            // Drain any inline gap silence while preserving exact timeline
            if self.gap_frames_remaining > 0 {
                self.last_l *= 0.85;
                self.last_r *= 0.85;
                write_stereo(out_idx, self.last_l, self.last_r);
                self.gap_frames_remaining -= 1;
                if self.gap_frames_remaining == 0 {
                    self.fade_gain = 0.0;
                }
                out_idx += 1;
                continue;
            }

            let (front_frames, src_rate) = match self.queue.front() {
                Some(p) => (Self::packet_frames(p), p.sample_rate.max(1) as f64),
                None => {
                    self.fade_to_zero(out_idx, out_frames, &mut write_stereo);
                    return;
                }
            };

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
                        if gap_us > 30_000.0 {
                            self.fade_to_zero(out_idx, out_frames, &mut write_stereo);
                            return;
                        } else if gap_us > 1_500.0 {
                            // 1–8 dropped packets: inject exact silent frames inline so timeline
                            // never shifts ahead and click disappears.
                            self.gap_frames_remaining =
                                ((gap_us * self.out_rate) / 1_000_000.0).round() as usize;
                            self.src_pos = 0.0;
                        } else if gap_us < -1_500.0 {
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
                if (next.target_play_time as f64 - expected_end).abs() <= 1_500.0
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

#[cfg(target_os = "android")]
struct OboeCallbackState {
    engine: PlayoutEngine,
    play_flag: Arc<AtomicBool>,
    clock_state: Arc<ClockState>,
    mono_clock: MonoClock,
    hw_lat_ready: bool,
    warmup_callbacks: u32,
    last_hw_latency_us: f64,
    callback_count: u64,
}

#[cfg(target_os = "android")]
impl OboeCallbackState {
    fn update_hw_latency(&mut self, stream: &mut dyn AudioOutputStreamSafe) -> Option<f64> {
        let rate = stream.get_sample_rate();
        if rate > 0 {
            self.engine.out_rate = rate as f64;
        }

        match stream.calculate_latency_millis() {
            Ok(ms) if ms.is_finite() && (0.0..=500.0).contains(&ms) => {
                self.hw_lat_ready = true;
                self.last_hw_latency_us = ms * 1000.0;
                Some(self.last_hw_latency_us)
            }
            _ => {
                self.warmup_callbacks += 1;
                if self.hw_lat_ready {
                    Some(self.last_hw_latency_us)
                } else if self.warmup_callbacks >= 30 {
                    // Fallback for OpenSL ES / legacy Android streams lacking getTimestamp:
                    // estimate from active stream buffer size + HAL mixer overhead.
                    let rate = stream.get_sample_rate().max(8000) as f64;
                    let buf_frames = stream.get_buffer_size_in_frames().max(256) as f64;
                    self.last_hw_latency_us = ((buf_frames / rate) * 1_000_000.0 + 15_000.0)
                        .clamp(12_000.0, 200_000.0);
                    self.hw_lat_ready = true;
                    Some(self.last_hw_latency_us)
                } else {
                    None
                }
            }
        }
    }

    fn log_telemetry(&self, stream: &dyn AudioOutputStreamSafe) {
        if self.callback_count % 500 == 0 {
            let xruns = stream.get_xrun_count().unwrap_or(-1);
            eprintln!(
                "OBOE SYNC: rate={}Hz mode={:?} hw_lat={:.2}ms err={:.0}us adj={:.1}ppm q={} xruns={}",
                stream.get_sample_rate(),
                stream.get_performance_mode(),
                self.last_hw_latency_us / 1000.0,
                self.engine.last_err_us,
                self.engine.last_rate_adj * 1_000_000.0,
                self.engine.queue.len(),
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

        let Some(hw_latency_us) = self.0.update_hw_latency(audio_stream) else {
            audio_data.fill((0.0, 0.0));
            return DataCallbackResult::Continue;
        };

        let speaker_master_now = self.0.clock_state.master_now_us(&self.0.mono_clock) + hw_latency_us;
        let out_frames = audio_data.len();

        self.0
            .engine
            .render(out_frames, connected, speaker_master_now, |idx, l, r| {
                audio_data[idx] = (l, r);
            });

        self.0.log_telemetry(audio_stream);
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

        let Some(hw_latency_us) = self.0.update_hw_latency(audio_stream) else {
            audio_data.fill((0, 0));
            return DataCallbackResult::Continue;
        };

        let speaker_master_now = self.0.clock_state.master_now_us(&self.0.mono_clock) + hw_latency_us;
        let out_frames = audio_data.len();
        let to_i16 = |s: f32| (s.clamp(-1.0, 1.0) * 32767.0) as i16;

        self.0
            .engine
            .render(out_frames, connected, speaker_master_now, |idx, l, r| {
                audio_data[idx] = (to_i16(l), to_i16(r));
            });

        self.0.log_telemetry(audio_stream);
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
    // 4x burst (~8 ms on FastMixer) avoids debug/scheduler xruns while preserving LowLatency.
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
    pkt_rx: Receiver<AudioPacket>,
    init_tx: tokio::sync::oneshot::Sender<bool>,
) {
    std::thread::spawn(move || {
        let make_state = |rx: Receiver<AudioPacket>| OboeCallbackState {
            engine: PlayoutEngine::new(rx, 48_000),
            play_flag: play_flag.clone(),
            clock_state: clock_state.clone(),
            mono_clock,
            hw_lat_ready: false,
            warmup_callbacks: 0,
            last_hw_latency_us: 12_000.0,
            callback_count: 0,
        };

        // Attempt 1: LowLatency F32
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

        // Attempt 2: LowLatency I16 (universal PCM16 on devices without F32 FastTrack)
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

        // Attempt 3: Standard PerformanceMode::None I16 (guaranteed OpenSL ES / legacy compatibility)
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
    pkt_rx: Receiver<AudioPacket>,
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
                    let master_now = clock_state.master_now_us(&mono_clock);
                    engine.render(data.len() / out_ch, connected, master_now, |idx, l, r| {
                        write_output_frame_f32(data, out_ch, idx, l, r);
                    });
                },
                |err| eprintln!("AUDIO RUNTIME ERROR (f32): {err}"),
                None,
            ),
            SampleFormat::I16 => device.build_output_stream(
                &stream_config,
                move |data: &mut [i16], _| {
                    let connected = play_flag.load(Ordering::Acquire);
                    let master_now = clock_state.master_now_us(&mono_clock);
                    engine.render(data.len() / out_ch, connected, master_now, |idx, l, r| {
                        write_output_frame_i16(data, out_ch, idx, l, r);
                    });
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

/// Best-effort local Wi-Fi `/24` directed broadcast (`a.b.c.255:8080`) for Android devices and
/// routers that filter limited global broadcast `255.255.255.255`.
fn subnet_broadcast_addr() -> Option<String> {
    let sock = std::net::UdpSocket::bind("0.0.0.0:0").ok()?;
    sock.connect("8.8.8.8:80").ok()?;
    if let std::net::IpAddr::V4(ip) = sock.local_addr().ok()?.ip() {
        let [a, b, c, _] = ip.octets();
        return Some(format!("{a}.{b}.{c}.255:8080"));
    }
    None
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

    // 1. DISCOVERY + UNICAST INITIAL NTP CALIBRATION
    let sync_socket = UdpSocket::bind("0.0.0.0:0")
        .await
        .map_err(|e| e.to_string())?;
    sync_socket
        .set_broadcast(true)
        .map_err(|e| e.to_string())?;
    let subnet_bcast = subnet_broadcast_addr();

    // Store (rtt_us, t1_local_us, offset_us) — only unicast replies kept once Hub IP is known!
    let mut initial_samples: Vec<(u64, f64, f64)> = Vec::with_capacity(45);
    let mut server_ip = String::new();
    let mut unicast_target = String::new();

    let _ = app_handle.emit(
        "sync-update",
        SyncTelemetry {
            status: "Discovering Hub on LAN...".to_string(),
            alpha: 1.0,
            theta: 0.0,
            latency: 0.0,
        },
    );

    for i in 0..45 {
        let t1 = mono_clock.local_now_us();
        let ping = SyncPing {
            client_send_time: t1.round() as u64,
        };
        let bytes = bincode::serialize(&ping).unwrap();
        if unicast_target.is_empty() {
            let _ = sync_socket.send_to(&bytes, "255.255.255.255:8080").await;
            if let Some(ref bcast) = subnet_bcast {
                let _ = sync_socket.send_to(&bytes, bcast).await;
            }
        } else {
            let _ = sync_socket.send_to(&bytes, &unicast_target).await;
        }

        let mut buf = [0u8; 1024];
        if let Ok(Ok((len, src))) =
            timeout(Duration::from_millis(200), sync_socket.recv_from(&mut buf)).await
        {
            let was_broadcast_discovery = unicast_target.is_empty();
            if was_broadcast_discovery {
                server_ip = src.ip().to_string();
                unicast_target = format!("{}:8080", server_ip);
            }

            let t4 = mono_clock.local_now_us();
            if let Ok(pong) = bincode::deserialize::<SyncPong>(&buf[..len]) {
                // Skip the initial broadcast discovery ping to eliminate router DTIM asymmetry
                if !was_broadcast_discovery {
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
                },
            );
        }
    }

    if initial_samples.len() < 8 {
        return Err("Failed to find Master Hub on local network. Check firewall.".to_string());
    }

    // Keep lowest-RTT 30% (minimum 4) to strip out Wi-Fi queueing spikes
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

    // 2. AUDIO ENGINE (Oboe LowLatency on Android, cpal fallback on desktop)
    let (pkt_tx, pkt_rx) = bounded::<AudioPacket>(256);
    let (init_tx, init_rx) = tokio::sync::oneshot::channel::<bool>();

    spawn_audio_thread(
        state.is_connected.clone(),
        state.is_connected.clone(),
        clock_state.clone(),
        mono_clock,
        pkt_rx,
        init_tx,
    );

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

    // BACKGROUND SYNC TASK: Unicast OLS Linear Regression over lowest-RTT 50% of 80-pt window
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

        let mut buf = [0u8; 1024];
        // Store (rtt_us, dx_us, offset_us)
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
            };

            if let Ok(bytes) = bincode::serialize(&ping) {
                let _ = ka_socket.send_to(&bytes, &hub_addr).await;
            }

            if let Ok(Ok((len, _))) =
                timeout(Duration::from_millis(300), ka_socket.recv_from(&mut buf)).await
            {
                let t4 = mono_clock.local_now_us();
                if let Ok(pong) = bincode::deserialize::<SyncPong>(&buf[..len]) {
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
                            // Fit OLS only on lowest-RTT 50% of rolling window to suppress
                            // one-sided Wi-Fi queueing jitter.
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

                            // Hold unit skew until rolling window spans >= 25s so short-term Wi-Fi jitter
                            // cannot create steep OLS slope leverage that throws off `theta`.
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
                            let target_theta = mean_y - m * mean_x;
                            smoothed_theta += (target_theta - smoothed_theta) * 0.08;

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

            tokio::time::sleep(Duration::from_millis(350)).await;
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clock_state_seqlock_maps_offset_and_skew() {
        let cs = ClockState::new(1_000_000.0, 1.0002, 50_000.0);
        let (t0, a, th) = cs.get();
        assert_eq!(t0, 1_000_000.0);
        assert!((a - 1.0002).abs() < 1e-12);
        assert!((th - 50_000.0).abs() < 1e-12);

        cs.set(0.9999, -12_500.0);
        let (_, a2, th2) = cs.get();
        assert!((a2 - 0.9999).abs() < 1e-12);
        assert!((th2 - -12_500.0).abs() < 1e-12);
    }

    #[test]
    fn playout_engine_aligns_start_and_tracks_44k1_to_48k_with_clock_skew() {
        let (tx, rx) = bounded::<AudioPacket>(512);
        let mut engine = PlayoutEngine::new(rx, 48_000);

        let src_rate = 44_100u32;
        let frames_per_pkt = 160usize;
        let base_play_us = 1_000_000u64;
        let mut next_seq = 0usize;

        let push_until = |until_play_us: u64, next_seq: &mut usize| {
            loop {
                let pkt_start_us = base_play_us
                    + ((*next_seq * frames_per_pkt) as f64 / src_rate as f64 * 1_000_000.0)
                        .round() as u64;
                if pkt_start_us > until_play_us {
                    break;
                }
                let mut samples = Vec::with_capacity(frames_per_pkt * 2);
                for f in 0..frames_per_pkt {
                    let global_f = *next_seq * frames_per_pkt + f;
                    let s = (2.0 * std::f64::consts::PI * 440.0 * global_f as f64
                        / src_rate as f64)
                        .sin() as f32;
                    samples.push(s);
                    samples.push(s);
                }
                tx.send(AudioPacket {
                    sequence_number: *next_seq as u64,
                    target_play_time: pkt_start_us,
                    sample_rate: src_rate,
                    channels: 2,
                    samples,
                })
                .unwrap();
                *next_seq += 1;
            }
        };

        // Pre-buffer 250 ms of packets before start
        push_until(base_play_us + 250_000, &mut next_seq);

        // Start callback 1.5 ms BEFORE packet 0 (72 silent lead frames at 48 kHz)
        let mut sim_master_us = (base_play_us as f64) - 1_500.0;
        let out_frames = 192usize; // 4 ms FastMixer burst
        let mut first_buf = vec![(0.0f32, 0.0f32); out_frames];
        engine.render(out_frames, true, sim_master_us, |i, l, r| {
            first_buf[i] = (l, r);
        });
        assert!(engine.started);
        assert!(first_buf[..72].iter().all(|&(l, r)| l == 0.0 && r == 0.0));

        // Simulate 10 seconds of callbacks with +150 ppm faster phone DAC clock
        let drift_factor = 1.00015;
        let step_us = (out_frames as f64 / 48_000.0) * 1_000_000.0 * drift_factor;
        let mut max_jump = 0.0f32;
        let mut prev_l = first_buf.last().unwrap().0;

        for _ in 0..2500 {
            sim_master_us += step_us;
            push_until(sim_master_us.round() as u64 + 250_000, &mut next_seq);
            let mut buf = vec![(0.0f32, 0.0f32); out_frames];
            engine.render(out_frames, true, sim_master_us, |i, l, r| {
                buf[i] = (l, r);
            });
            for &(l, _) in &buf {
                let jump = (l - prev_l).abs();
                if jump > max_jump {
                    max_jump = jump;
                }
                prev_l = l;
            }
        }

        // Must stay cleanly locked within ±250 µs despite 44.1k->48k + 150ppm skew,
        // and smooth with zero hard steps/crackling.
        assert!(
            engine.last_err_us.abs() < 250.0,
            "Sync error too large: {} us",
            engine.last_err_us
        );
        assert!(max_jump < 0.12, "Audio discontinuity jump detected: {}", max_jump);
    }

    #[test]
    fn playout_engine_recovers_inline_from_dropped_packet_without_drift() {
        let (tx, rx) = bounded::<AudioPacket>(128);
        let mut engine = PlayoutEngine::new(rx, 48_000);

        let src_rate = 48_000u32;
        let frames_per_pkt = 160usize;
        let base_play_us = 2_000_000u64;

        for seq in 0..60usize {
            if seq == 15 {
                continue; // Drop packet 15 (3.33 ms gap)
            }
            let mut samples = Vec::with_capacity(frames_per_pkt * 2);
            for f in 0..frames_per_pkt {
                let global_f = seq * frames_per_pkt + f;
                let s = (2.0 * std::f64::consts::PI * 220.0 * global_f as f64 / src_rate as f64)
                    .sin() as f32;
                samples.push(s);
                samples.push(s);
            }
            let pkt_start_us = base_play_us
                + ((seq * frames_per_pkt) as f64 / src_rate as f64 * 1_000_000.0).round() as u64;
            tx.send(AudioPacket {
                sequence_number: seq as u64,
                target_play_time: pkt_start_us,
                sample_rate: src_rate,
                channels: 2,
                samples,
            })
            .unwrap();
        }

        let mut sim_master_us = base_play_us as f64;
        for _ in 0..40 {
            engine.render(192, true, sim_master_us, |_, _, _| {});
            sim_master_us += 4_000.0;
        }

        assert!(engine.started);
        assert!(
            engine.last_err_us.abs() < 150.0,
            "Timeline drifted after dropped packet: {} us",
            engine.last_err_us
        );
    }
}
