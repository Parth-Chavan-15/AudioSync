// src/bin/server.rs
use sync_audio_engine::clock::now_micros;
use sync_audio_engine::codec::encode_pcm16;
use sync_audio_engine::protocol::{
    AudioEncoding, AudioPacket, HubRole, SyncPing, SyncPong, WirePacket, PROTOCOL_VERSION,
};
use std::net::UdpSocket as StdUdpSocket;
use tokio::net::UdpSocket;

// Replace start_audio_broadcast in src/bin/server.rs
fn start_audio_broadcast() {
    std::thread::spawn(|| {
        let socket = StdUdpSocket::bind("0.0.0.0:0").unwrap();
        socket.set_broadcast(true).unwrap();

        let sample_rate = 48000;
        let mut sequence_number = 0;
        let mut phase: f32 = 0.0;
        let frequency = 440.0; 
        let mut total_frames = 0u64;

        println!("Audio Engine bypassing WASAPI to prevent feedback loop...");
        println!("Broadcasting high-precision 440Hz Metronome...");

        // Anchor our absolute starting point
        let start_time = std::time::Instant::now();

        loop {
            let mut chunk = Vec::with_capacity(256);
            for _ in 0..128 { 
                let time_sec = total_frames as f32 / sample_rate as f32;
                
                // Beep for 200ms every second
                let vol = if time_sec.fract() < 0.2 { 0.2 } else { 0.0 };
                
                let sample = (phase * 2.0 * std::f32::consts::PI).sin() * vol;
                chunk.push(sample);
                chunk.push(sample);
                
                phase += frequency / sample_rate as f32;
                if phase > 1.0 { phase -= 1.0; }
                total_frames += 1;
            }

            let packet = WirePacket::Audio(AudioPacket {
                protocol_version: PROTOCOL_VERSION,
                hub_id: 1,
                stream_epoch: 1,
                sequence_number,
                target_play_time: now_micros() + 250_000,
                sample_rate,
                channels: 2,
                primary_frames: 128,
                primary_encoding: AudioEncoding::Pcm16,
                primary_data: encode_pcm16(&chunk),
                fec_slices: Vec::new(),
            });
            sequence_number += 1;
            
            if let Ok(bytes) = bincode::serialize(&packet) {
                // Broadcast to all LAN devices on port 8081
                let _ = socket.send_to(&bytes, "255.255.255.255:8081");
            }

            // HIGH PRECISION PACING: Track absolute time to prevent jitter
            let target_duration = std::time::Duration::from_secs_f64(total_frames as f64 / sample_rate as f64);
            while start_time.elapsed() < target_duration {
                std::hint::spin_loop(); // Yields safely without losing microsecond accuracy
            }
        }
    });
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    start_audio_broadcast();

    // Micro-sleep to guarantee the audio thread logs print before the time server logs
    tokio::time::sleep(std::time::Duration::from_millis(100)).await;

    let socket = UdpSocket::bind("0.0.0.0:8080").await?;
    println!("Master Clock Server live. Listening for sync pings on UDP port 8080...");

    let mut buf = [0u8; 1024];

    loop {
        let (len, client_addr) = socket.recv_from(&mut buf).await?;
        let t1 = now_micros();

        if let Ok(ping) = bincode::deserialize::<SyncPing>(&buf[..len]) {
            let t2 = now_micros();
            let pong = SyncPong {
                protocol_version: PROTOCOL_VERSION,
                hub_id: 1,
                hub_name: "CLI Harness Hub".to_string(),
                hub_role: HubRole::DesktopHub,
                stream_epoch: 1,
                client_send_time: ping.client_send_time,
                master_recv_time: t1,
                master_send_time: t2,
                playout_buffer_us: 250_000,
                trim_us: 0,
                active_clients: 1,
            };

            let pong_bytes = bincode::serialize(&pong)?;
            socket.send_to(&pong_bytes, client_addr).await?;
        }
    }
}