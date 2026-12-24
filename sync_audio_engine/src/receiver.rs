// sync_audio_engine/src/receiver.rs
use crate::clock::ClockState;
use crate::fec::FecReceiver;
use crate::protocol::{
    clamp_hub_name, AudioPacket, HubRole, SyncPong, PROTOCOL_VERSION,
};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, VecDeque};
use std::net::SocketAddr;

/// Default expiry duration for discovered Hubs in [`HubDirectory`] (5 seconds).
pub const DEFAULT_HUB_EXPIRY_US: u64 = 5_000_000;

/// Computes the canonical speaker presentation time used by [`crate::playout::PlayoutEngine::render`].
/// Positive `trim_us` shifts node playout later in lockstep across Desktop and Mobile receivers.
#[inline]
pub fn speaker_time_for_trim(master_now_us: f64, hw_latency_us: f64, trim_us: i32) -> f64 {
    (master_now_us + hw_latency_us - trim_us as f64).max(0.0)
}

/// Summary of a discovered Master Hub on the LAN.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq)]
pub struct HubSummary {
    pub hub_id: u64,
    pub hub_name: String,
    pub hub_role: HubRole,
    pub addr: SocketAddr,
    pub stream_epoch: u64,
    pub active_clients: u16,
    pub playout_buffer_us: u32,
    pub trim_us: i32,
    pub last_seen_us: u64,
}

/// Tracks active Protocol v2 Master Hubs by `hub_id` with expiry and instant `Goodbye` eviction.
pub struct HubDirectory {
    hubs: HashMap<u64, HubSummary>,
    expiry_us: u64,
}

impl HubDirectory {
    pub fn new(expiry_us: u64) -> Self {
        Self {
            hubs: HashMap::new(),
            expiry_us: expiry_us.max(1),
        }
    }

    pub fn clear(&mut self) {
        self.hubs.clear();
    }

    pub fn ingest_pong(&mut self, pong: &SyncPong, addr: SocketAddr, now_us: u64) -> bool {
        if pong.protocol_version != PROTOCOL_VERSION || pong.hub_id == 0 {
            return false;
        }
        if let Some(existing) = self.hubs.get(&pong.hub_id) {
            if pong.stream_epoch < existing.stream_epoch {
                return false;
            }
        }
        let summary = HubSummary {
            hub_id: pong.hub_id,
            hub_name: clamp_hub_name(&pong.hub_name),
            hub_role: pong.hub_role,
            addr,
            stream_epoch: pong.stream_epoch,
            active_clients: pong.active_clients,
            playout_buffer_us: pong.playout_buffer_us,
            trim_us: pong.trim_us,
            last_seen_us: now_us,
        };
        self.hubs.insert(pong.hub_id, summary);
        true
    }

    /// Immediately removes a Hub when a matching Protocol v2 `Goodbye` arrives.
    pub fn on_goodbye(&mut self, protocol_version: u8, hub_id: u64, stream_epoch: u64) -> bool {
        if protocol_version != PROTOCOL_VERSION {
            return false;
        }
        if let Some(existing) = self.hubs.get(&hub_id) {
            if stream_epoch >= existing.stream_epoch {
                self.hubs.remove(&hub_id);
                return true;
            }
        }
        false
    }

    pub fn prune_expired(&mut self, now_us: u64) {
        let exp = self.expiry_us;
        self.hubs
            .retain(|_, h| now_us.saturating_sub(h.last_seen_us) < exp);
    }

    pub fn get(&self, hub_id: u64) -> Option<&HubSummary> {
        self.hubs.get(&hub_id)
    }

    pub fn list(&self) -> Vec<HubSummary> {
        let mut out: Vec<HubSummary> = self.hubs.values().cloned().collect();
        out.sort_by(|a, b| a.hub_name.cmp(&b.hub_name).then_with(|| a.hub_id.cmp(&b.hub_id)));
        out
    }
}

impl Default for HubDirectory {
    fn default() -> Self {
        Self::new(DEFAULT_HUB_EXPIRY_US)
    }
}

/// Validation result returned by [`StreamGuard::validate_audio`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PacketAccept {
    Accepted,
    EpochAdvanced { prev_epoch: u64, new_epoch: u64 },
    RejectedVersion,
    RejectedHub,
    RejectedStaleEpoch,
}

/// Validates incoming [`AudioPacket`] metadata against the locked Hub and `stream_epoch`,
/// resetting [`FecReceiver`] automatically when a newer epoch starts.
pub struct StreamGuard {
    target_hub_id: u64,
    current_epoch: Option<u64>,
}

impl StreamGuard {
    pub fn new(target_hub_id: u64) -> Self {
        Self {
            target_hub_id,
            current_epoch: None,
        }
    }

    pub fn set_target_hub(&mut self, target_hub_id: u64) {
        if self.target_hub_id != target_hub_id {
            self.target_hub_id = target_hub_id;
            self.current_epoch = None;
        }
    }

    #[inline]
    pub fn target_hub_id(&self) -> u64 {
        self.target_hub_id
    }

    #[inline]
    pub fn current_epoch(&self) -> Option<u64> {
        self.current_epoch
    }

    pub fn validate_audio(&mut self, packet: &AudioPacket, fec: &mut FecReceiver) -> PacketAccept {
        if packet.protocol_version != PROTOCOL_VERSION {
            return PacketAccept::RejectedVersion;
        }
        if self.target_hub_id != 0 && packet.hub_id != self.target_hub_id {
            return PacketAccept::RejectedHub;
        }
        match self.current_epoch {
            None => {
                self.current_epoch = Some(packet.stream_epoch);
                PacketAccept::Accepted
            }
            Some(cur) if packet.stream_epoch < cur => PacketAccept::RejectedStaleEpoch,
            Some(cur) if packet.stream_epoch > cur => {
                fec.reset();
                self.current_epoch = Some(packet.stream_epoch);
                PacketAccept::EpochAdvanced {
                    prev_epoch: cur,
                    new_epoch: packet.stream_epoch,
                }
            }
            Some(_) => PacketAccept::Accepted,
        }
    }

    pub fn is_matching_goodbye(
        &self,
        protocol_version: u8,
        hub_id: u64,
        stream_epoch: u64,
    ) -> bool {
        protocol_version == PROTOCOL_VERSION
            && (self.target_hub_id == 0 || hub_id == self.target_hub_id)
            && self.current_epoch.is_none_or(|cur| stream_epoch >= cur)
    }
}

/// Inverse-RTT-squared weighted centroid & linear regression over lowest-RTT cleaned samples.
/// Each sample is `(rtt_us, x_local_rel_us, y_offset_us)`. Returns `(w_mean_x, w_mean_y, slope_m)`.
pub fn weighted_ols(clean: &[(f64, f64, f64)], allow_slope: bool) -> (f64, f64, f64) {
    let mut sum_w = 0.0_f64;
    let mut sum_wx = 0.0_f64;
    let mut sum_wy = 0.0_f64;

    for &(rtt_us, x, y) in clean {
        let rtt_ms = (rtt_us * 1e-3).max(0.2);
        let w = 1.0 / ((rtt_ms + 1.0) * (rtt_ms + 1.0));
        sum_w += w;
        sum_wx += w * x;
        sum_wy += w * y;
    }

    if sum_w <= 1e-12 {
        return (0.0, 0.0, 0.0);
    }

    let mean_x = sum_wx / sum_w;
    let mean_y = sum_wy / sum_w;

    if !allow_slope {
        return (mean_x, mean_y, 0.0);
    }

    let mut sum_wxx = 0.0_f64;
    let mut sum_wxy = 0.0_f64;
    for &(rtt_us, x, y) in clean {
        let rtt_ms = (rtt_us * 1e-3).max(0.2);
        let w = 1.0 / ((rtt_ms + 1.0) * (rtt_ms + 1.0));
        let cx = x - mean_x;
        let cy = y - mean_y;
        sum_wxx += w * cx * cx;
        sum_wxy += w * cx * cy;
    }

    let m = if sum_wxx > 1e-3 {
        (sum_wxy / sum_wxx).clamp(-0.0003, 0.0003)
    } else {
        0.0
    };
    (mean_x, mean_y, m)
}

/// Output produced by [`NodeClockEstimator::ingest_pong`] when a sample updates clock telemetry.
#[derive(Debug, Clone, Copy)]
pub struct ClockUpdate {
    pub t_ref: f64,
    pub alpha: f64,
    pub theta: f64,
    pub latency_ms: f64,
    pub epoch_reset: bool,
}

/// Shared client clock estimator implementing weighted OLS, dynamic RTT outlier gating,
/// and instant history reset on `(hub_id, stream_epoch)` changes or >15 ms clock jumps.
pub struct NodeClockEstimator {
    t0: f64,
    history: VecDeque<(f64, f64, f64)>,
    min_rtt_us: f64,
    smoothed_theta: f64,
    alpha: f64,
    epoch_jump_streak: u32,
    burst_remaining: u32,
    hub_id: u64,
    stream_epoch: u64,
}

impl NodeClockEstimator {
    /// Sorts initial `(rtt_us, t1_us, offset_us)` samples, keeps the lowest-RTT 35% (min 4),
    /// and returns `(best_samples, init_theta, init_latency_ms)`.
    pub fn calibrate_initial(
        samples: &[(f64, f64, f64)],
    ) -> Option<(Vec<(f64, f64, f64)>, f64, f64)> {
        if samples.is_empty() {
            return None;
        }
        let mut sorted = samples.to_vec();
        sorted.sort_by(|a, b| a.0.partial_cmp(&b.0).unwrap_or(std::cmp::Ordering::Equal));
        let keep = ((sorted.len() as f64 * 0.35).ceil() as usize)
            .max(4)
            .min(sorted.len());
        let best_samples: Vec<(f64, f64, f64)> = sorted.into_iter().take(keep).collect();
        let (_, init_theta, _) = weighted_ols(&best_samples, false);
        let init_latency_ms =
            best_samples.iter().map(|s| (s.0 / 2.0) / 1000.0).sum::<f64>()
                / best_samples.len() as f64;
        Some((best_samples, init_theta, init_latency_ms))
    }

    pub fn from_initial_samples(
        t0: f64,
        best_samples: &[(f64, f64, f64)],
        init_theta: f64,
        hub_id: u64,
        stream_epoch: u64,
    ) -> Self {
        let history: VecDeque<(f64, f64, f64)> = best_samples
            .iter()
            .map(|&(rtt, t1, offset)| (rtt, t1 - t0, offset))
            .collect();
        let min_rtt_us = best_samples
            .iter()
            .map(|s| s.0)
            .fold(f64::MAX, f64::min);
        Self {
            t0,
            history,
            min_rtt_us: if min_rtt_us.is_finite() { min_rtt_us } else { 5_000.0 },
            smoothed_theta: init_theta,
            alpha: 1.0,
            epoch_jump_streak: 0,
            burst_remaining: 0,
            hub_id,
            stream_epoch,
        }
    }

    #[inline]
    pub fn burst_remaining(&self) -> u32 {
        self.burst_remaining
    }

    #[inline]
    pub fn decrement_burst(&mut self) {
        self.burst_remaining = self.burst_remaining.saturating_sub(1);
    }

    #[inline]
    pub fn alpha(&self) -> f64 {
        self.alpha
    }

    #[inline]
    pub fn theta(&self) -> f64 {
        self.smoothed_theta
    }

    pub fn ingest_pong(
        &mut self,
        t1: f64,
        t4: f64,
        pong: &SyncPong,
        hub_migrated: bool,
        clock_state: &ClockState,
    ) -> Option<ClockUpdate> {
        if pong.protocol_version != PROTOCOL_VERSION {
            return None;
        }
        if pong.hub_id == self.hub_id && pong.stream_epoch < self.stream_epoch {
            return None;
        }

        let t2 = pong.master_recv_time as f64;
        let t3 = pong.master_send_time as f64;
        let rtt = ((t4 - t1) - (t3 - t2)).max(0.0);

        if rtt < self.min_rtt_us {
            self.min_rtt_us = rtt;
        } else {
            self.min_rtt_us += ((rtt - self.min_rtt_us) * 0.02).clamp(35.0, 500.0);
        }

        let epoch_changed =
            pong.hub_id != self.hub_id || pong.stream_epoch != self.stream_epoch;
        let rtt_limit = (self.min_rtt_us * 1.45 + 3_000.0).max(15_000.0);
        if rtt > rtt_limit && !(epoch_changed && rtt < 50_000.0) {
            return None;
        }

        let offset = ((t2 - t1) + (t3 - t4)) / 2.0;
        let latency_ms = (rtt / 2.0) / 1000.0;
        let jump_us = (offset - self.smoothed_theta).abs();
        let mut epoch_reset = false;

        if epoch_changed {
            self.hub_id = pong.hub_id;
            self.stream_epoch = pong.stream_epoch;
            self.history.clear();
            self.smoothed_theta = offset;
            self.alpha = 1.0;
            self.min_rtt_us = rtt;
            self.epoch_jump_streak = 0;
            self.burst_remaining = 8;
            clock_state.set(t1, 1.0, offset);
            epoch_reset = true;
        } else if jump_us > 15_000.0 {
            self.epoch_jump_streak = self.epoch_jump_streak.saturating_add(1);
            if hub_migrated || rtt < 25_000.0 || self.epoch_jump_streak >= 2 {
                self.history.clear();
                self.smoothed_theta = offset;
                self.alpha = 1.0;
                self.min_rtt_us = rtt;
                self.epoch_jump_streak = 0;
                self.burst_remaining = 8;
                clock_state.set(t1, 1.0, offset);
                epoch_reset = true;
            }
        } else {
            self.epoch_jump_streak = 0;
        }

        if self.history.len() >= 80 {
            self.history.pop_front();
        }
        self.history.push_back((rtt, t1 - self.t0, offset));

        if self.history.len() >= 10 {
            let mut sorted: Vec<(f64, f64, f64)> = self.history.iter().copied().collect();
            sorted.sort_by(|a, b| a.0.partial_cmp(&b.0).unwrap_or(std::cmp::Ordering::Equal));
            let clean_len = ((sorted.len() * 2) / 5).max(6).min(sorted.len());
            let clean = &sorted[..clean_len];

            let mut x_min = f64::MAX;
            let mut x_max = f64::MIN;
            for &(_, x, _) in clean {
                x_min = x_min.min(x);
                x_max = x_max.max(x);
            }
            let x_span = x_max - x_min;
            let allow_slope = clean.len() >= 18 && x_span >= 25_000_000.0;

            let (w_mean_x, w_mean_y, m) = weighted_ols(clean, allow_slope);
            self.alpha = 1.0 + m;
            if self.history.len() == 10 && self.burst_remaining > 0 {
                self.smoothed_theta = w_mean_y;
            } else {
                self.smoothed_theta += (w_mean_y - self.smoothed_theta) * 0.35;
            }
            let t_ref = self.t0 + w_mean_x;
            clock_state.set(t_ref, self.alpha, self.smoothed_theta);

            return Some(ClockUpdate {
                t_ref,
                alpha: self.alpha,
                theta: self.smoothed_theta,
                latency_ms,
                epoch_reset,
            });
        }

        Some(ClockUpdate {
            t_ref: t1,
            alpha: self.alpha,
            theta: self.smoothed_theta,
            latency_ms,
            epoch_reset,
        })
    }
}
