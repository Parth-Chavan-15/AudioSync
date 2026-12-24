// sync_audio_engine/src/broadcaster.rs
use crate::codec::{encode_adpcm4_stereo, encode_pcm16};
use crate::protocol::{
    AudioEncoding, AudioPacket, FecSlice, SyncPing, WirePacket, PROTOCOL_VERSION,
};
use std::collections::{HashMap, VecDeque};
use std::net::{IpAddr, SocketAddr};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::Arc;

/// Default stale client timeout (20 seconds without a `SyncPing`).
pub const DEFAULT_CLIENT_STALE_TIMEOUT_US: u64 = 20_000_000;
/// Window during which unrecovered packet drops keep compact FEC active (15 seconds).
pub const DEFAULT_DROP_WINDOW_US: u64 = 15_000_000;
/// Window during which a client is considered late/recovering in telemetry UI (4 seconds).
pub const DEFAULT_LATE_WINDOW_US: u64 = 4_000_000;

/// Automatically adapts target playout headroom `[45 ms .. 250 ms]` based purely on real
/// active packet/underrun loss and the minimum headroom across all active clients.
pub struct AdaptiveController {
    floor_us: u32,
    max_us: u32,
    target_us: Arc<AtomicU32>,
    last_ramp_up_us: u64,
    last_decay_us: u64,
    clean_since_us: u64,
}

impl AdaptiveController {
    pub fn new(buffer_atomic: Arc<AtomicU32>, now_us: u64) -> Self {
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

    pub fn reset(&mut self, now_us: u64) {
        self.target_us.store(100_000, Ordering::Release);
        self.clean_since_us = now_us;
        self.last_ramp_up_us = now_us;
        self.last_decay_us = now_us;
    }

    #[inline]
    pub fn target_us(&self) -> u32 {
        self.target_us.load(Ordering::Acquire)
    }

    pub fn on_client_feedback(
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

/// Active receiver node tracked by a Master Hub.
#[derive(Debug, Clone)]
pub struct ConnectedClient {
    pub id: u64,
    pub audio_target: SocketAddr,
    pub ip: IpAddr,
    pub last_seen_us: u64,
    pub underruns: u32,
    pub drops_recovered: u32,
    pub drops_unrecovered: u32,
    pub last_headroom_us: i32,
    pub last_unrecovered_drop_us: u64,
    pub last_underrun_us: u64,
}

/// Telemetry deltas computed when ingesting a client [`SyncPing`].
#[derive(Debug, Clone, Copy)]
pub struct FeedbackOutcome {
    pub client_id: u64,
    pub delta_underruns: u32,
    pub delta_unrecovered: u32,
    pub min_active_headroom_us: i32,
    pub active_clients: u16,
}

/// Manages active connected receiver nodes, stale expiry, and windowed drop detection.
pub struct ConnectedClientTable {
    clients: HashMap<u64, ConnectedClient>,
    stale_timeout_us: u64,
    drop_window_us: u64,
}

impl ConnectedClientTable {
    pub fn new() -> Self {
        Self {
            clients: HashMap::new(),
            stale_timeout_us: DEFAULT_CLIENT_STALE_TIMEOUT_US,
            drop_window_us: DEFAULT_DROP_WINDOW_US,
        }
    }

    pub fn clear(&mut self) {
        self.clients.clear();
    }

    pub fn active_count(&self) -> usize {
        self.clients.len()
    }

    pub fn iter(&self) -> impl Iterator<Item = &ConnectedClient> {
        self.clients.values()
    }

    pub fn prune_stale(&mut self, now_us: u64) {
        let timeout = self.stale_timeout_us;
        self.clients
            .retain(|_, c| now_us.saturating_sub(c.last_seen_us) < timeout);
    }

    pub fn is_client_late(&self, client: &ConnectedClient, now_us: u64) -> bool {
        (client.last_unrecovered_drop_us > 0
            && now_us.saturating_sub(client.last_unrecovered_drop_us) < DEFAULT_LATE_WINDOW_US)
            || (client.last_underrun_us > 0
                && now_us.saturating_sub(client.last_underrun_us) < DEFAULT_LATE_WINDOW_US)
            || client.last_headroom_us < 10_000
    }

    pub fn ingest_ping(
        &mut self,
        ping: &SyncPing,
        client_addr: SocketAddr,
        now_us: u64,
        audio_port: u16,
    ) -> FeedbackOutcome {
        let client_id = if ping.client_id != 0 {
            ping.client_id
        } else {
            match client_addr.ip() {
                IpAddr::V4(v4) => u32::from(v4) as u64,
                IpAddr::V6(_) => 1,
            }
        };

        let client_ip = client_addr.ip();
        let audio_target = SocketAddr::new(client_ip, audio_port);

        let entry = self.clients.entry(client_id).or_insert_with(|| ConnectedClient {
            id: client_id,
            audio_target,
            ip: client_ip,
            last_seen_us: now_us,
            underruns: ping.underruns,
            drops_recovered: ping.drops_recovered,
            drops_unrecovered: ping.drops_unrecovered,
            last_headroom_us: ping.queue_headroom_us,
            last_unrecovered_drop_us: 0,
            last_underrun_us: 0,
        });

        let delta_underruns = ping.underruns.saturating_sub(entry.underruns);
        let delta_unrecovered = ping.drops_unrecovered.saturating_sub(entry.drops_unrecovered);
        entry.audio_target = audio_target;
        entry.ip = client_ip;
        entry.last_seen_us = now_us;
        entry.underruns = ping.underruns;
        entry.drops_recovered = ping.drops_recovered;
        entry.drops_unrecovered = ping.drops_unrecovered;
        entry.last_headroom_us = ping.queue_headroom_us;
        if delta_unrecovered > 0 {
            entry.last_unrecovered_drop_us = now_us;
        }
        if delta_underruns > 0 {
            entry.last_underrun_us = now_us;
        }

        let min_active_headroom_us = self
            .clients
            .values()
            .filter(|c| now_us.saturating_sub(c.last_seen_us) < 5_000_000)
            .map(|c| c.last_headroom_us)
            .min()
            .unwrap_or(ping.queue_headroom_us);

        FeedbackOutcome {
            client_id,
            delta_underruns,
            delta_unrecovered,
            min_active_headroom_us,
            active_clients: self.clients.len().min(u16::MAX as usize) as u16,
        }
    }

    /// Evicts stale clients, fills `out_addrs` with active audio targets, and returns
    /// `(active_client_count, drops_seen_in_window)`.
    pub fn prune_and_snapshot(
        &mut self,
        now_us: u64,
        out_addrs: &mut Vec<SocketAddr>,
    ) -> (usize, bool) {
        self.prune_stale(now_us);
        out_addrs.clear();
        out_addrs.extend(self.clients.values().map(|c| c.audio_target));
        let drop_win = self.drop_window_us;
        let drops_seen = self.clients.values().any(|c| {
            c.last_unrecovered_drop_us > 0
                && now_us.saturating_sub(c.last_unrecovered_drop_us) < drop_win
        });
        (out_addrs.len(), drops_seen)
    }
}

impl Default for ConnectedClientTable {
    fn default() -> Self {
        Self::new()
    }
}

struct SentHistorySlice {
    seq: u64,
    target_play_time: u64,
    frames: u16,
    adpcm4: Vec<u8>,
}

/// Stateful Protocol v2 audio packet encoder with adaptive framing, inline FEC ring,
/// and compact Mobile-as-Hub mode (`prefer_compact_fec`).
pub struct PacketEncoderSession {
    hub_id: u64,
    stream_epoch: u64,
    prefer_compact_fec: bool,
    sequence_number: u64,
    fec_ring: VecDeque<SentHistorySlice>,
}

impl PacketEncoderSession {
    pub const FRAMES_SINGLE_HIFI: usize = 160;
    pub const FRAMES_MULTI_HIFI: usize = 240;
    pub const FRAMES_COMPACT_FEC: usize = 320;
    pub const FRAMES_SWARM_COMPACT: usize = 360;

    pub fn new(hub_id: u64, stream_epoch: u64, prefer_compact_fec: bool) -> Self {
        Self {
            hub_id,
            stream_epoch,
            prefer_compact_fec,
            sequence_number: 0,
            fec_ring: VecDeque::with_capacity(4),
        }
    }

    #[inline]
    pub fn hub_id(&self) -> u64 {
        self.hub_id
    }

    #[inline]
    pub fn stream_epoch(&self) -> u64 {
        self.stream_epoch
    }

    #[inline]
    pub fn sequence_number(&self) -> u64 {
        self.sequence_number
    }

    pub fn reset_epoch(&mut self, new_epoch: u64) {
        self.stream_epoch = new_epoch;
        self.sequence_number = 0;
        self.fec_ring.clear();
    }

    /// Selects `(frames_per_pkt, use_compact_fec)` for the active client count and drop state.
    /// When `prefer_compact_fec` is `true` (Mobile-as-Hub), defaults to 150 pps (`320` frames) or
    /// 133 pps (`360` frames for 8+ clients) ADPCM4 + 2x FEC to conserve Wi-Fi TX power and MTU.
    #[inline]
    pub fn framing_for(&self, client_count: usize, drops_seen: bool) -> (usize, bool) {
        let use_compact_fec = self.prefer_compact_fec || client_count >= 3 || drops_seen;
        let frames_per_pkt = if client_count >= 8 {
            Self::FRAMES_SWARM_COMPACT
        } else if use_compact_fec {
            Self::FRAMES_COMPACT_FEC
        } else if client_count >= 2 {
            Self::FRAMES_MULTI_HIFI
        } else {
            Self::FRAMES_SINGLE_HIFI
        };
        (frames_per_pkt, use_compact_fec)
    }

    /// Encodes one interleaved stereo chunk (`frames * 2`) into a [`WirePacket::Audio`],
    /// updates the 3-packet FEC history ring, and increments `sequence_number`.
    pub fn encode_chunk(
        &mut self,
        stereo_chunk: &[f32],
        sample_rate: u32,
        target_play_time: u64,
        use_compact_fec: bool,
    ) -> WirePacket {
        let chunk_frames = stereo_chunk.len() / 2;
        let seq = self.sequence_number;
        let adpcm_cur = encode_adpcm4_stereo(stereo_chunk);

        let (primary_encoding, primary_data, fec_depth) = if use_compact_fec {
            (AudioEncoding::Adpcm4, adpcm_cur.clone(), 2usize)
        } else {
            (AudioEncoding::Pcm16, encode_pcm16(stereo_chunk), 1usize)
        };

        let mut fec_slices = Vec::with_capacity(fec_depth);
        for back in self.fec_ring.iter().rev().take(fec_depth) {
            let seq_diff = seq.saturating_sub(back.seq);
            if (1..=3).contains(&seq_diff) {
                fec_slices.push(FecSlice {
                    seq_offset: seq_diff as u8,
                    target_offset_us: target_play_time
                        .saturating_sub(back.target_play_time)
                        .min(u32::MAX as u64) as u32,
                    frames: back.frames,
                    encoding: AudioEncoding::Adpcm4,
                    data: back.adpcm4.clone(),
                });
            }
        }

        if self.fec_ring.len() >= 3 {
            self.fec_ring.pop_front();
        }
        self.fec_ring.push_back(SentHistorySlice {
            seq,
            target_play_time,
            frames: chunk_frames as u16,
            adpcm4: adpcm_cur,
        });
        self.sequence_number = self.sequence_number.wrapping_add(1);

        WirePacket::Audio(AudioPacket {
            protocol_version: PROTOCOL_VERSION,
            hub_id: self.hub_id,
            stream_epoch: self.stream_epoch,
            sequence_number: seq,
            target_play_time,
            sample_rate,
            channels: 2,
            primary_frames: chunk_frames as u16,
            primary_encoding,
            primary_data,
            fec_slices,
        })
    }

    pub fn build_goodbye_packet(&self) -> WirePacket {
        build_goodbye_packet(self.hub_id, self.stream_epoch)
    }
}

/// Constructs a Protocol v2 [`WirePacket::Goodbye`] for instant client teardown.
#[inline]
pub fn build_goodbye_packet(hub_id: u64, stream_epoch: u64) -> WirePacket {
    WirePacket::Goodbye {
        protocol_version: PROTOCOL_VERSION,
        hub_id,
        stream_epoch,
    }
}
