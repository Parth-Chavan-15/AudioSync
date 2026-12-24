// src/bin/client.rs
use sync_audio_engine::clock::now_micros;
use sync_audio_engine::codec::decode_slice;
use sync_audio_engine::protocol::{
    DecodedAudioFrame, SyncPing, SyncPong, WirePacket, PROTOCOL_VERSION,
};
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use std::collections::{BTreeMap, VecDeque};
use std::net::UdpSocket as StdUdpSocket;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::net::UdpSocket;

/// Holds the active synchronization math
#[derive(Clone, Copy, Debug)]
struct ClockState {
    alpha: f64,
    theta: f64,
    base_local: f64,
    base_shared: f64,
    is_synced: bool,
}

impl ClockState {
    fn to_shared(&self, local_now: u64) -> u64 {
        if !self.is_synced { return 0; }
        (self.base_shared + self.alpha * (local_now as f64 - self.base_local) + self.theta).round() as u64
    }
}

// A thread-safe, auto-sorting queue for incoming network audio
type AudioBuffer = Arc<Mutex<BTreeMap<u64, DecodedAudioFrame>>>;

/// Boots the network receiver and the hardware audio driver
fn start_audio_engine(clock_state: Arc<Mutex<ClockState>>, buffer: AudioBuffer) {
    
    // THREAD 1: The UDP Receiver
    let buffer_clone = buffer.clone();
    std::thread::spawn(move || {
        let socket = StdUdpSocket::bind("0.0.0.0:8081").expect("Failed to bind audio port 8081");
        let mut buf = vec![0u8; 65536];
        loop {
            if let Ok((len, _)) = socket.recv_from(&mut buf) {
                if let Ok(WirePacket::Audio(packet)) = bincode::deserialize::<WirePacket>(&buf[..len]) {
                    if packet.sequence_number == 100 {
                        println!(">>> SUCCESS: AUDIO PACKETS ARE ARRIVING! <<<");
                    }
                    let samples = decode_slice(
                        &packet.primary_data,
                        packet.primary_frames as usize,
                        packet.channels,
                        packet.primary_encoding,
                    );
                    let frame = DecodedAudioFrame {
                        sequence_number: packet.sequence_number,
                        target_play_time: packet.target_play_time,
                        sample_rate: packet.sample_rate,
                        channels: packet.channels,
                        samples,
                    };
                    buffer_clone.lock().unwrap().insert(packet.sequence_number, frame);
                }
            }
        }
    });

    // THREAD 2: The Hardware Audio Output
    std::thread::spawn(move || {
        let host = cpal::default_host();
        let device = host.default_output_device().expect("Failed to get output device");
        let config = device.default_output_config().expect("Failed to get config").config();

        #[allow(deprecated)]
        let device_name = device.name().unwrap_or_else(|_| "Unknown".to_string());
        println!("Client Audio Engine hooked to: {}", device_name);

        let mut sample_queue: VecDeque<f32> = VecDeque::new();

        // Inside src/bin/client.rs -> THREAD 2
        let stream = device.build_output_stream(
            &config,
            move |data: &mut [f32], _: &_| {
                let state = *clock_state.lock().unwrap();
                
                if !state.is_synced {
                    for sample in data.iter_mut() { *sample = 0.0; }
                    return;
                }

                let now_shared = state.to_shared(now_micros());

                // 1. Drain the sorted network buffer into the continuous audio queue
                {
                    let mut bmap = buffer.lock().unwrap();
                    let mut keys_to_remove = Vec::new();

                    for (&seq, packet) in bmap.iter() {
                        // START if we reached the target time, OR CONTINUE if we are already playing
                        if now_shared >= packet.target_play_time || !sample_queue.is_empty() {
                            
                            // Discard ancient packets so we don't build up a massive delay
                            if now_shared.saturating_sub(packet.target_play_time) < 500_000 {
                                sample_queue.extend(&packet.samples);
                            }
                            keys_to_remove.push(seq);
                        } else {
                            // Packet is still in the future and queue is empty, wait for next callback
                            break; 
                        }
                    }
                    for k in keys_to_remove {
                        bmap.remove(&k);
                    }
                }

                // 2. Feed the hardware DAC smoothly
                for sample in data.iter_mut() {
                    *sample = sample_queue.pop_front().unwrap_or(0.0);
                }
            },
            |err| eprintln!("Playback error: {}", err),
            None,
        ).unwrap();

        stream.play().unwrap();
        loop { std::thread::sleep(Duration::from_secs(1)); }
    });
}

#[derive(Debug)]
struct DataPoint {
    rtt: u64,
    t_local: u64,
    t_shared: u64,
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    // Initialize the shared state memory
    let clock_state = Arc::new(Mutex::new(ClockState {
        alpha: 1.0, theta: 0.0, base_local: 0.0, base_shared: 0.0, is_synced: false
    }));
    let audio_buffer: AudioBuffer = Arc::new(Mutex::new(BTreeMap::new()));

    // Boot the audio backend in the background
    start_audio_engine(clock_state.clone(), audio_buffer);

    tokio::time::sleep(Duration::from_millis(100)).await;

    let socket = UdpSocket::bind("0.0.0.0:0").await?;
    let server_addr = "127.0.0.1:8080";
    socket.connect(server_addr).await?;

    let mut points: Vec<DataPoint> = Vec::new();
    let mut buf = [0u8; 1024];

    println!("Initiating High-Precision Sync...");

    for _ in 0..50 {
        let t0 = now_micros();
        let ping = SyncPing {
            protocol_version: PROTOCOL_VERSION,
            target_hub_id: 0,
            client_send_time: t0,
            client_id: 1,
            underruns: 0,
            drops_recovered: 0,
            drops_unrecovered: 0,
            queue_headroom_us: 0,
        };
        socket.send(&bincode::serialize(&ping)?).await?;

        if let Ok(Ok(len)) = tokio::time::timeout(Duration::from_millis(100), socket.recv(&mut buf)).await {
            let t3 = now_micros();
            if let Ok(pong) = bincode::deserialize::<SyncPong>(&buf[..len]) {
                let rtt = (t3 - t0) - (pong.master_send_time - pong.master_recv_time);
                let t_shared = pong.master_recv_time + (rtt / 2);
                points.push(DataPoint { rtt, t_local: t0, t_shared });
            }
        }
        tokio::time::sleep(Duration::from_millis(20)).await; 
    }

    if points.is_empty() {
        println!("CRITICAL: Server unreachable.");
        return Ok(());
    }

    // Execute the math
    points.sort_by_key(|p| p.rtt);
    let keep_count = (points.len() as f64 * 0.2).ceil() as usize;
    let mut best_points: Vec<DataPoint> = points.into_iter().take(keep_count).collect();

    best_points.sort_by_key(|p| p.t_local); 
    let base_local = best_points[0].t_local as f64;
    let base_shared = best_points[0].t_shared as f64;

    let mut sum_x = 0.0;
    let mut sum_y = 0.0;
    let n = best_points.len() as f64;

    for p in &best_points {
        sum_x += p.t_local as f64 - base_local;
        sum_y += p.t_shared as f64 - base_shared;
    }
    let mean_x = sum_x / n;
    let mean_y = sum_y / n;

    let mut num = 0.0;
    let mut den = 0.0;
    for p in &best_points {
        let x = (p.t_local as f64 - base_local) - mean_x;
        let y = (p.t_shared as f64 - base_shared) - mean_y;
        num += x * y;
        den += x * x;
    }

    let alpha = if den > 0.0 { num / den } else { 1.0 };
    let theta = mean_y - alpha * mean_x;

    // Push the finalized math into the audio thread's brain
    {
        let mut state = clock_state.lock().unwrap();
        state.alpha = alpha;
        state.theta = theta;
        state.base_local = base_local;
        state.base_shared = base_shared;
        state.is_synced = true; // THIS TRIGGER OPENS THE AUDIO GATES
    }

    println!("--- SYNC LOCK ACQUIRED ---");
    println!("Clock Skew (\u{03B1}): {:.8}", alpha);
    println!("Base Offset (\u{03B8}): {:.2} \u{00B5}s", theta);
    println!("AUDIO STREAM LIVE.");
    
    // --- NEW: The Heartbeat Loop ---
    // Keep the main thread alive, and ping the server once a second
    // so the React Dashboard knows this node is still active.
    loop {
        let heartbeat = SyncPing {
            protocol_version: PROTOCOL_VERSION,
            target_hub_id: 0,
            client_send_time: now_micros(),
            client_id: 1,
            underruns: 0,
            drops_recovered: 0,
            drops_unrecovered: 0,
            queue_headroom_us: 0,
        };
        if let Ok(bytes) = bincode::serialize(&heartbeat) {
            // Fire a pulse to the server
            let _ = socket.send(&bytes).await;
        }
        tokio::time::sleep(Duration::from_secs(1)).await;
    }
}