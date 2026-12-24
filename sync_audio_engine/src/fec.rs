// sync_audio_engine/src/fec.rs
use crate::codec::decode_slice;
use crate::protocol::{AudioPacket, DecodedAudioFrame};
use std::collections::VecDeque;

/// Reconstructs missing UDP packets inline from redundant [`FecSlice`] payloads carried by
/// later packets before forwarding chronological [`DecodedAudioFrame`] chunks to playback.
pub struct FecReceiver {
    recent_seqs: VecDeque<u64>,
    highest_seq: Option<u64>,
    pub drops_recovered: u32,
    pub drops_unrecovered: u32,
}

impl FecReceiver {
    pub fn new() -> Self {
        Self {
            recent_seqs: VecDeque::with_capacity(256),
            highest_seq: None,
            drops_recovered: 0,
            drops_unrecovered: 0,
        }
    }

    fn has_seen(&self, seq: u64) -> bool {
        self.recent_seqs.contains(&seq)
    }

    fn mark_seen(&mut self, seq: u64) {
        if self.recent_seqs.len() >= 256 {
            self.recent_seqs.pop_front();
        }
        self.recent_seqs.push_back(seq);
    }

    /// Clears sequence tracking history (e.g., on sender restart or `stream_epoch` advance).
    pub fn reset(&mut self) {
        self.recent_seqs.clear();
        self.highest_seq = None;
    }

    /// Decodes the packet's embedded backup slices (oldest-first) for any missing sequences, then
    /// decodes the primary slice itself. Duplicate sequences are skipped automatically.
    pub fn ingest(&mut self, packet: &AudioPacket, out: &mut Vec<DecodedAudioFrame>) {
        out.clear();

        if let Some(prev_hi) = self.highest_seq {
            let is_short_restart =
                packet.sequence_number < 16 && packet.sequence_number.saturating_add(16) < prev_hi;
            if is_short_restart || packet.sequence_number.saturating_add(128) < prev_hi {
                // Sender restarted or capture reset its sequence counter: reset FEC history cleanly.
                self.reset();
            } else if packet.sequence_number > prev_hi + 1 {
                // Count any missed sequences between prev_hi and packet.sequence_number,
                // then subtract any recovered via inline FEC slices below.
                let gap = (packet.sequence_number - prev_hi - 1) as u32;
                let max_fec = packet
                    .fec_slices
                    .iter()
                    .filter(|f| {
                        let seq = packet.sequence_number.saturating_sub(f.seq_offset as u64);
                        seq > prev_hi && !self.has_seen(seq)
                    })
                    .count() as u32;
                self.drops_unrecovered = self
                    .drops_unrecovered
                    .saturating_add(gap.saturating_sub(max_fec));
            }
        }

        // Recover oldest backups first so channel order stays natural (e.g. seq-2 then seq-1)
        let mut backups: Vec<_> = packet.fec_slices.iter().collect();
        backups.sort_by(|a, b| b.seq_offset.cmp(&a.seq_offset));

        for fec in backups {
            if fec.seq_offset == 0 || packet.sequence_number < fec.seq_offset as u64 {
                continue;
            }
            let seq = packet.sequence_number - fec.seq_offset as u64;
            if self.has_seen(seq) {
                continue;
            }
            // Only recover sequences close to the live edge (ignore stale history on startup)
            if self.highest_seq.is_none() {
                continue;
            }
            if let Some(hi) = self.highest_seq {
                if seq + 16 < hi {
                    continue;
                }
            }

            let samples = decode_slice(&fec.data, fec.frames as usize, packet.channels, fec.encoding);
            if !samples.is_empty() {
                let target_play_time = packet
                    .target_play_time
                    .saturating_sub(fec.target_offset_us as u64);
                self.mark_seen(seq);
                self.drops_recovered = self.drops_recovered.saturating_add(1);
                out.push(DecodedAudioFrame {
                    sequence_number: seq,
                    target_play_time,
                    sample_rate: packet.sample_rate,
                    channels: packet.channels,
                    samples,
                });
            }
        }

        if !self.has_seen(packet.sequence_number) {
            let samples = decode_slice(
                &packet.primary_data,
                packet.primary_frames as usize,
                packet.channels,
                packet.primary_encoding,
            );
            if !samples.is_empty() {
                self.mark_seen(packet.sequence_number);
                out.push(DecodedAudioFrame {
                    sequence_number: packet.sequence_number,
                    target_play_time: packet.target_play_time,
                    sample_rate: packet.sample_rate,
                    channels: packet.channels,
                    samples,
                });
            }
        }

        self.highest_seq = Some(
            self.highest_seq
                .map_or(packet.sequence_number, |hi| hi.max(packet.sequence_number)),
        );
    }
}

impl Default for FecReceiver {
    fn default() -> Self {
        Self::new()
    }
}
