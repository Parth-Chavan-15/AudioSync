// sync_audio_engine/src/playout.rs
use crate::protocol::DecodedAudioFrame;
use crossbeam_channel::Receiver;
use std::collections::VecDeque;

/// Shared sample-accurate audio playout engine with ordered jitter queue, adaptive PI rate
/// control (linear interpolation), inline gap smoothing, click-free fades, and telemetry.
pub struct PlayoutEngine {
    pkt_rx: Receiver<DecodedAudioFrame>,
    pub queue: VecDeque<DecodedAudioFrame>,
    pub out_rate: f64,
    pub started: bool,
    src_pos: f64,
    gap_frames_remaining: usize,
    filtered_err_us: f64,
    err_integral: f64,
    fade_gain: f32,
    last_l: f32,
    last_r: f32,
    pub last_err_us: f64,
    pub last_rate_adj: f64,
    pub underruns: u32,
    pub queue_headroom_us: i32,
}

impl PlayoutEngine {
    pub fn new(pkt_rx: Receiver<DecodedAudioFrame>, out_rate: u32) -> Self {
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
            underruns: 0,
            queue_headroom_us: 0,
        }
    }

    #[inline]
    pub fn packet_frames(pkt: &DecodedAudioFrame) -> usize {
        let ch = pkt.channels.max(1) as usize;
        pkt.samples.len() / ch
    }

    #[inline]
    pub fn packet_duration_us(pkt: &DecodedAudioFrame) -> f64 {
        let frames = Self::packet_frames(pkt) as f64;
        let rate = pkt.sample_rate.max(1) as f64;
        (frames / rate) * 1_000_000.0
    }

    #[inline]
    fn read_stereo(pkt: &DecodedAudioFrame, frame_idx: usize) -> (f32, f32) {
        let ch = pkt.channels.max(1) as usize;
        let base = frame_idx * ch;
        let l = pkt.samples[base];
        let r = if ch >= 2 { pkt.samples[base + 1] } else { l };
        (l, r)
    }

    fn drain_packets(&mut self) -> bool {
        let mut overflowed = false;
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
                overflowed = true;
                if self.queue.len() == 240 {
                    self.started = false;
                }
            }
        }
        overflowed
    }

    fn update_headroom(&mut self, speaker_master_now_us: f64) {
        self.queue_headroom_us = match self.queue.back() {
            Some(back) => {
                let tail_end = back.target_play_time as f64 + Self::packet_duration_us(back);
                (tail_end - speaker_master_now_us).clamp(-2_000_000.0, 2_000_000.0) as i32
            }
            None => 0,
        };
    }

    #[inline]
    fn decay_last_sample(&mut self) -> (f32, f32) {
        if self.last_l.abs() > 1e-5 || self.last_r.abs() > 1e-5 {
            self.last_l *= 0.85;
            self.last_r *= 0.85;
        } else {
            self.last_l = 0.0;
            self.last_r = 0.0;
        }
        (self.last_l, self.last_r)
    }

    fn fade_to_zero<F>(&mut self, start_idx: usize, out_frames: usize, write_stereo: &mut F)
    where
        F: FnMut(usize, f32, f32),
    {
        for i in start_idx..out_frames {
            let (l, r) = self.decay_last_sample();
            write_stereo(i, l, r);
        }
        self.started = false;
        self.gap_frames_remaining = 0;
        self.fade_gain = 0.0;
    }

    /// Renders `out_frames` synchronized to the **physical speaker presentation time**
    /// `speaker_master_now_us` (= master clock at callback + hardware DAC latency - user trim).
    pub fn render<F>(
        &mut self,
        out_frames: usize,
        connected: bool,
        speaker_master_now_us: f64,
        mut write_stereo: F,
    ) where
        F: FnMut(usize, f32, f32),
    {
        let was_started = self.started;
        let overflowed = self.drain_packets();

        if !connected || out_frames == 0 {
            self.fade_to_zero(0, out_frames, &mut write_stereo);
            self.queue_headroom_us = 0;
            return;
        }

        // Queue overflow dropped the active front packet; fade out smoothly before re-locking next callback.
        if overflowed && was_started {
            self.fade_to_zero(0, out_frames, &mut write_stereo);
            self.update_headroom(speaker_master_now_us);
            return;
        }

        let out_buf_dur_us = (out_frames as f64 / self.out_rate) * 1_000_000.0;
        let mut out_idx = 0usize;

        // Initial sample-accurate phase lock
        if !self.started {
            let mut dropped_expired = false;
            while let Some(front) = self.queue.front() {
                if (front.target_play_time as f64) + Self::packet_duration_us(front)
                    <= speaker_master_now_us
                {
                    self.queue.pop_front();
                    dropped_expired = true;
                } else {
                    break;
                }
            }

            let Some(front) = self.queue.front() else {
                if dropped_expired {
                    // Report pre-start starvation (e.g. high-latency BT A2DP / HAL) so Hub ramps buffer up.
                    self.underruns = self.underruns.saturating_add(1);
                }
                self.fade_to_zero(0, out_frames, &mut write_stereo);
                self.update_headroom(speaker_master_now_us);
                return;
            };

            let start_us = front.target_play_time as f64;
            if start_us > speaker_master_now_us + out_buf_dur_us {
                self.fade_to_zero(0, out_frames, &mut write_stereo);
                self.update_headroom(speaker_master_now_us);
                return;
            }

            if start_us > speaker_master_now_us {
                let lead_silence = (((start_us - speaker_master_now_us) * self.out_rate)
                    / 1_000_000.0)
                    .round() as usize;
                let lead_silence = lead_silence.min(out_frames);
                for i in 0..lead_silence {
                    let (l, r) = self.decay_last_sample();
                    write_stereo(i, l, r);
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
            self.update_headroom(speaker_master_now_us);
            return;
        }

        // Compute exact sync error at current stream cursor vs speaker presentation clock
        if self.gap_frames_remaining == 0 {
            let Some(front) = self.queue.front() else {
                self.underruns = self.underruns.saturating_add(1);
                self.fade_to_zero(out_idx, out_frames, &mut write_stereo);
                self.update_headroom(speaker_master_now_us);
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
                self.underruns = self.underruns.saturating_add(1);
                self.fade_to_zero(out_idx, out_frames, &mut write_stereo);
                self.update_headroom(speaker_master_now_us);
                return;
            }

            // Smooth PI phase-locked resampler (±0.15% max, ±150 µs quiet deadband)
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
            if self.gap_frames_remaining > 0 {
                let (l, r) = self.decay_last_sample();
                write_stereo(out_idx, l, r);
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
                    self.underruns = self.underruns.saturating_add(1);
                    self.fade_to_zero(out_idx, out_frames, &mut write_stereo);
                    self.update_headroom(speaker_master_now_us);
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
                            self.underruns = self.underruns.saturating_add(1);
                            self.fade_to_zero(out_idx, out_frames, &mut write_stereo);
                            self.update_headroom(speaker_master_now_us);
                            return;
                        } else if gap_us > 1_500.0 {
                            self.underruns = self.underruns.saturating_add(1);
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
                        self.underruns = self.underruns.saturating_add(1);
                        self.fade_to_zero(out_idx, out_frames, &mut write_stereo);
                        self.update_headroom(speaker_master_now_us);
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
            let r = (r0 + (r1 - r0) * frac) as f32 * self.fade_gain;
            self.last_l = l;
            self.last_r = r;

            write_stereo(out_idx, l, r);

            let step = (src_rate / self.out_rate) * (1.0 + rate_adj);
            self.src_pos += step;
            out_idx += 1;
        }

        self.update_headroom(speaker_master_now_us);
    }
}
