// src/protocol.rs
use serde::{Deserialize, Serialize};

/// Packet sent from Client to Master to initiate a time sync ping.
#[derive(Serialize, Deserialize, Debug, Clone)]
pub struct SyncPing {
    // The exact microsecond the client sent this packet (t0)
    pub client_send_time: u64, 
}

/// Packet sent from Master back to Client.
#[derive(Serialize, Deserialize, Debug, Clone)]
pub struct SyncPong {
    // Echoed back so the client knows which ping this answers (t0)
    pub client_send_time: u64, 
    // The exact microsecond the Master received the ping (t1)
    pub master_recv_time: u64, 
    // The exact microsecond the Master transmitted this pong (t2)
    pub master_send_time: u64, 
}

/// The actual audio payload broadcasted by the Master.
#[derive(Serialize, Deserialize, Debug, Clone)]
pub struct AudioPacket {
    /// A sequential number to detect dropped UDP packets
    pub sequence_number: u64,
    /// The Shared Global Time this chunk MUST start playing at (microseconds)
    pub target_play_time: u64,
    /// Source sample rate in Hz (e.g. 44100, 48000)
    pub sample_rate: u32,
    /// Source interleaved channel count (e.g. 2 for stereo)
    pub channels: u16,
    /// The raw interleaved floating-point audio samples
    pub samples: Vec<f32>,
}