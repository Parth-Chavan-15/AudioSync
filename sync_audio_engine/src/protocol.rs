// sync_audio_engine/src/protocol.rs
use serde::{Deserialize, Serialize};

/// Wire-protocol version shared by Hub and Node endpoints.
pub const PROTOCOL_VERSION: u8 = 2;

/// Maximum UTF-8 byte length permitted for `SyncPong::hub_name`.
pub const MAX_HUB_NAME_BYTES: usize = 32;

/// Clamps a Hub display name cleanly to `<= 32` UTF-8 bytes at a valid character boundary.
pub fn clamp_hub_name(name: &str) -> String {
    let trimmed = name.trim();
    if trimmed.is_empty() {
        return "AudioSync Hub".to_string();
    }
    if trimmed.len() <= MAX_HUB_NAME_BYTES {
        return trimmed.to_string();
    }
    let mut end = 0;
    for (idx, ch) in trimmed.char_indices() {
        let next = idx + ch.len_utf8();
        if next > MAX_HUB_NAME_BYTES {
            break;
        }
        end = next;
    }
    trimmed[..end].to_string()
}

/// Operating role advertised by a Master Hub in [`SyncPong`].
#[derive(Serialize, Deserialize, Debug, Clone, Copy, PartialEq, Eq)]
pub enum HubRole {
    DesktopHub,
    MobilePlaybackHub,
    MobileMicHub,
}

/// Audio payload encoding for a frame slice inside an [`AudioPacket`].
#[derive(Serialize, Deserialize, Debug, Clone, Copy, PartialEq, Eq)]
pub enum AudioEncoding {
    /// Interleaved signed 16-bit PCM little-endian bytes (`frames * channels * 2`).
    Pcm16,
    /// Stateless self-contained 4-bit stereo IMA-ADPCM slice (`6 + (frames - 1)` bytes for 2ch).
    Adpcm4,
}

/// Redundant previous-slice copy embedded inside a subsequent packet for zero-RTT Wi-Fi loss recovery.
#[derive(Serialize, Deserialize, Debug, Clone)]
pub struct FecSlice {
    /// How many sequence numbers behind `packet.sequence_number` this backup represents (e.g. `1`, `2`).
    pub seq_offset: u8,
    /// Microseconds elapsed from this slice's `target_play_time` to `packet.target_play_time`.
    pub target_offset_us: u32,
    /// Number of audio frames encoded in `data`.
    pub frames: u16,
    /// Encoding used for this backup slice.
    pub encoding: AudioEncoding,
    /// Compressed/encoded payload bytes.
    pub data: Vec<u8>,
}

/// Packet sent from Client to Master Hub to calibrate clock and report live buffer telemetry.
#[derive(Serialize, Deserialize, Debug, Clone)]
pub struct SyncPing {
    /// Protocol version (`PROTOCOL_VERSION`).
    pub protocol_version: u8,
    /// Target Hub identifier (`0` = LAN hub scan/discovery; non-zero = lock/telemetry for that hub).
    pub target_hub_id: u64,
    /// Exact microsecond the client transmitted this ping (`t1`).
    pub client_send_time: u64,
    /// Stable per-run client identifier so multi-device / NAT telemetry stays unambiguous.
    pub client_id: u64,
    /// Cumulative count of playout buffer underruns observed on this client.
    pub underruns: u32,
    /// Cumulative count of missing packets cleanly recovered via FEC.
    pub drops_recovered: u32,
    /// Cumulative count of packets lost beyond FEC recovery window.
    pub drops_unrecovered: u32,
    /// Queued playout headroom in microseconds (`>= 0` healthy buffer ahead of play cursor).
    pub queue_headroom_us: i32,
}

/// Packet sent from Master Hub back to Client.
#[derive(Serialize, Deserialize, Debug, Clone)]
pub struct SyncPong {
    /// Protocol version (`PROTOCOL_VERSION`).
    pub protocol_version: u8,
    /// Stable per-session Hub identifier.
    pub hub_id: u64,
    /// Human-readable Hub device name (bounded to `<= 32` UTF-8 bytes).
    pub hub_name: String,
    /// Hub broadcast source role.
    pub hub_role: HubRole,
    /// Monotonically incremented stream epoch per broadcast session.
    pub stream_epoch: u64,
    /// Echoed `client_send_time` (`t1`).
    pub client_send_time: u64,
    /// Exact microsecond Hub received ping (`t2`).
    pub master_recv_time: u64,
    /// Exact microsecond Hub transmitted pong (`t3`).
    pub master_send_time: u64,
    /// Hub's current adaptive playout lookahead buffer in microseconds.
    pub playout_buffer_us: u32,
    /// Fine user sync offset commanded for all nodes in microseconds (`-50_000..=50_000`).
    pub trim_us: i32,
    /// Current number of active connected clients on this Hub.
    pub active_clients: u16,
}

/// Compact, sub-MTU audio datagram broadcast by the Master Hub with optional inline FEC slices.
#[derive(Serialize, Deserialize, Debug, Clone)]
pub struct AudioPacket {
    /// Protocol version (`PROTOCOL_VERSION`).
    pub protocol_version: u8,
    /// Identifier of the Hub transmitting this packet.
    pub hub_id: u64,
    /// Broadcast session epoch this packet belongs to.
    pub stream_epoch: u64,
    /// Sequential packet index to detect drops and preserve order.
    pub sequence_number: u64,
    /// Shared Global Time this chunk MUST start playing at (microseconds).
    pub target_play_time: u64,
    /// Source sample rate in Hz (e.g. 44100, 48000).
    pub sample_rate: u32,
    /// Source interleaved channel count (typically `2` stereo).
    pub channels: u16,
    /// Number of audio frames in the primary slice.
    pub primary_frames: u16,
    /// Encoding of `primary_data`.
    pub primary_encoding: AudioEncoding,
    /// Encoded primary audio slice.
    pub primary_data: Vec<u8>,
    /// Optional embedded redundant previous slices (`seq - 1`, `seq - 2`) for zero-click loss recovery.
    pub fec_slices: Vec<FecSlice>,
}

/// Top-level UDP datagram sent on the audio stream port (`:8081`).
#[derive(Serialize, Deserialize, Debug, Clone)]
pub enum WirePacket {
    Audio(AudioPacket),
    Goodbye {
        protocol_version: u8,
        hub_id: u64,
        stream_epoch: u64,
    },
}

/// Decoded stereo `f32` audio frame chunk ready for [`crate::playout::PlayoutEngine`].
#[derive(Debug, Clone)]
pub struct DecodedAudioFrame {
    pub sequence_number: u64,
    pub target_play_time: u64,
    pub sample_rate: u32,
    pub channels: u16,
    /// Interleaved normalized `[-1.0, 1.0]` samples (`frames * channels`).
    pub samples: Vec<f32>,
}
