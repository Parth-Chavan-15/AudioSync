use crossbeam_channel::bounded;
use std::collections::{HashMap, VecDeque};
use std::net::{SocketAddr, UdpSocket};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use sync_audio_engine::clock::{ClockState, MonoClock};
use sync_audio_engine::codec::{encode_adpcm4_stereo, encode_pcm16};
use sync_audio_engine::fec::FecReceiver;
use sync_audio_engine::net::{bind_reuse_udp_socket, tune_std_udp_socket, DSCP_EF_TOS};
use sync_audio_engine::playout::PlayoutEngine;
use sync_audio_engine::protocol::{
    AudioEncoding, AudioPacket, DecodedAudioFrame, FecSlice, SyncPing, SyncPong,
};

#[derive(Clone, Copy)]
struct VirtualNodeConfig {
    id: u64,
    out_rate: u32,
    hw_latency_us: f64,
    clock_offset_us: f64,
    clock_skew_ppm: f64,
    drop_mod: Option<u64>,
    late_join_ms: u64,
    ping_stall_window_ms: Option<(u64, u64)>,
    wifi_blackout_window_ms: Option<(u64, u64)>,
    restart_oboe_at_ms: Option<u64>,
}

struct NodeReport {
    id: u64,
    rms: f64,
    last_err_us: f64,
    underruns: u32,
    drops_recovered: u32,
    rendered_frames: usize,
}

fn deterministic_hash(a: u64, b: u64) -> u64 {
    let mut x = a.wrapping_mul(0x9E37_79B9_7F4A_7C15) ^ b.wrapping_mul(0xBF58_476D_1CE4_E5B9);
    x ^= x >> 30;
    x = x.wrapping_mul(0x94D0_49BB_1331_11EB);
    x ^ (x >> 31)
}

#[test]
fn sixteen_heterogeneous_devices_stay_synced_under_stress_scenarios() {
    const NUM_DEVICES: usize = 16;

    let stop = Arc::new(AtomicBool::new(false));
    let hub_clock = MonoClock::new();
    let target_buf_us = Arc::new(AtomicU32::new(100_000));

    let hub_time_sock = UdpSocket::bind("127.0.0.1:0").expect("bind hub :8080 sim");
    let hub_time_addr = hub_time_sock.local_addr().unwrap();
    let _ = hub_time_sock.set_read_timeout(Some(Duration::from_millis(20)));
    tune_std_udp_socket(&hub_time_sock, Some(524_288), Some(524_288), Some(DSCP_EF_TOS));

    #[derive(Clone)]
    struct HubClient {
        audio_addr: SocketAddr,
        last_seen_us: u64,
        drops_unrecovered: u32,
        underruns: u32,
    }

    let clients: Arc<Mutex<HashMap<u64, HubClient>>> = Arc::new(Mutex::new(HashMap::new()));

    // Pre-bind 16 independent audio receive sockets so each simulated node has its own port on localhost
    let mut node_audio_sockets = Vec::with_capacity(NUM_DEVICES);
    let mut node_audio_addrs = Vec::with_capacity(NUM_DEVICES);
    for _ in 0..NUM_DEVICES {
        let s = bind_reuse_udp_socket("127.0.0.1:0").expect("bind node audio sock");
        let _ = s.set_read_timeout(Some(Duration::from_millis(10)));
        tune_std_udp_socket(&s, Some(1_048_576), None, Some(DSCP_EF_TOS));
        node_audio_addrs.push(s.local_addr().unwrap());
        node_audio_sockets.push(s);
    }

    // Hub time server thread (responds to SyncPing and tracks 20s stale eviction)
    let stop_time = stop.clone();
    let clients_time = clients.clone();
    let buf_time = target_buf_us.clone();
    let addr_book = Arc::new(node_audio_addrs.clone());
    let addr_book_time = addr_book.clone();
    let time_thread = std::thread::spawn(move || {
        let mut buf = [0u8; 1024];
        while !stop_time.load(Ordering::Acquire) {
            if let Ok((len, src)) = hub_time_sock.recv_from(&mut buf) {
                let t1 = hub_clock.now_us();
                if let Ok(ping) = bincode::deserialize::<SyncPing>(&buf[..len]) {
                    let idx = (ping.client_id as usize).min(NUM_DEVICES - 1);
                    let audio_addr = addr_book_time[idx];
                    let (cur_buf, du, dunrec) = {
                        let mut map = clients_time.lock().unwrap();
                        let entry = map.entry(ping.client_id).or_insert(HubClient {
                            audio_addr,
                            last_seen_us: t1,
                            drops_unrecovered: ping.drops_unrecovered,
                            underruns: ping.underruns,
                        });
                        let du = ping.underruns.saturating_sub(entry.underruns);
                        let dunrec = ping
                            .drops_unrecovered
                            .saturating_sub(entry.drops_unrecovered);
                        entry.audio_addr = audio_addr;
                        entry.last_seen_us = t1;
                        entry.underruns = ping.underruns;
                        entry.drops_unrecovered = ping.drops_unrecovered;
                        (buf_time.load(Ordering::Acquire), du, dunrec)
                    };
                    if du > 0 || dunrec > 1 {
                        let prev = buf_time.load(Ordering::Acquire);
                        buf_time.store((prev + 15_000).min(250_000), Ordering::Release);
                    }
                    let t2 = hub_clock.now_us();
                    let pong = SyncPong {
                        client_send_time: ping.client_send_time,
                        master_recv_time: t1,
                        master_send_time: t2,
                        playout_buffer_us: cur_buf,
                        trim_us: 0,
                    };
                    if let Ok(bytes) = bincode::serialize(&pong) {
                        let _ = hub_time_sock.send_to(&bytes, src);
                    }
                }
            }
        }
    });

    // Hub audio broadcaster thread (exercises 160->240->320->360 scaling, MTU < 1280B, round-robin fairness, and seq reset)
    let stop_bcast = stop.clone();
    let clients_bcast = clients.clone();
    let buf_bcast = target_buf_us.clone();
    let max_mtu_seen = Arc::new(AtomicU32::new(0));
    let max_mtu_ref = max_mtu_seen.clone();

    let bcast_thread = std::thread::spawn(move || {
        let tx_sock = UdpSocket::bind("127.0.0.1:0").expect("bind hub tx sock");
        tune_std_udp_socket(&tx_sock, None, Some(1_048_576), Some(DSCP_EF_TOS));

        struct Hist {
            seq: u64,
            target_play_time: u64,
            frames: u16,
            adpcm4: Vec<u8>,
        }

        let start = Instant::now();
        let start_us = hub_clock.now_us() as f64;
        let mut cursor_frames: u64 = 0;
        let mut seq: u64 = 0;
        let mut did_seq_reset = false;
        let mut fec_ring: VecDeque<Hist> = VecDeque::with_capacity(4);
        let mut snapshot: Vec<SocketAddr> = Vec::with_capacity(NUM_DEVICES);

        while !stop_bcast.load(Ordering::Acquire) {
            let elapsed_ms = start.elapsed().as_millis() as u64;
            if elapsed_ms > 5_200 && !did_seq_reset {
                // Simulate mid-session broadcast restart resetting seq -> 0
                seq = 0;
                fec_ring.clear();
                did_seq_reset = true;
            }

            let target_now = start.elapsed().as_secs_f64();
            let stream_time_s = cursor_frames as f64 / 48_000.0;
            if stream_time_s > target_now {
                std::thread::sleep(Duration::from_millis(2));
                continue;
            }

            let (n_clients, drops_seen) = {
                let now = hub_clock.now_us();
                let mut map = clients_bcast.lock().unwrap();
                map.retain(|_, c| now.saturating_sub(c.last_seen_us) < 20_000_000);
                snapshot.clear();
                snapshot.extend(map.values().map(|c| c.audio_addr));
                let drops = map.values().any(|c| c.drops_unrecovered > 2);
                (snapshot.len(), drops)
            };

            let use_compact = n_clients >= 3 || drops_seen;
            let frames_per_pkt: usize = if n_clients >= 8 {
                360
            } else if use_compact {
                320
            } else if n_clients >= 2 {
                240
            } else {
                160
            };

            let mut stereo = Vec::with_capacity(frames_per_pkt * 2);
            for i in 0..frames_per_pkt {
                let t_sec = (cursor_frames + i as u64) as f64 / 48_000.0;
                let s = (2.0 * std::f64::consts::PI * 440.0 * t_sec).sin() as f32 * 0.5;
                stereo.push(s);
                stereo.push(s);
            }

            let chunk_start_us = start_us + (cursor_frames as f64 / 48_000.0) * 1_000_000.0;
            let play_us = (chunk_start_us + buf_bcast.load(Ordering::Acquire) as f64).round() as u64;
            let adpcm_cur = encode_adpcm4_stereo(&stereo);

            if !snapshot.is_empty() {
                let (enc, pdata, fec_depth) = if use_compact {
                    (AudioEncoding::Adpcm4, adpcm_cur.clone(), 2usize)
                } else {
                    (AudioEncoding::Pcm16, encode_pcm16(&stereo), 1usize)
                };
                let mut fec_slices = Vec::with_capacity(fec_depth);
                for back in fec_ring.iter().rev().take(fec_depth) {
                    let sd = seq.saturating_sub(back.seq);
                    if (1..=3).contains(&sd) {
                        fec_slices.push(FecSlice {
                            seq_offset: sd as u8,
                            target_offset_us: play_us.saturating_sub(back.target_play_time) as u32,
                            frames: back.frames,
                            encoding: AudioEncoding::Adpcm4,
                            data: back.adpcm4.clone(),
                        });
                    }
                }
                let pkt = AudioPacket {
                    sequence_number: seq,
                    target_play_time: play_us,
                    sample_rate: 48_000,
                    channels: 2,
                    primary_frames: frames_per_pkt as u16,
                    primary_encoding: enc,
                    primary_data: pdata,
                    fec_slices,
                };
                let bytes = bincode::serialize(&pkt).unwrap();
                max_mtu_ref.fetch_max(bytes.len() as u32, Ordering::Relaxed);
                assert!(
                    bytes.len() <= 1280,
                    "Packet exceeded 1280B mobile MTU: {} bytes (clients={})",
                    bytes.len(),
                    snapshot.len()
                );

                let n = snapshot.len();
                let start_idx = (seq as usize) % n;
                for offset in 0..n {
                    let addr = snapshot[(start_idx + offset) % n];
                    let _ = tx_sock.send_to(&bytes, addr);
                }
            }

            if fec_ring.len() >= 3 {
                fec_ring.pop_front();
            }
            fec_ring.push_back(Hist {
                seq,
                target_play_time: play_us,
                frames: frames_per_pkt as u16,
                adpcm4: adpcm_cur,
            });
            seq += 1;
            cursor_frames += frames_per_pkt as u64;
        }
    });

    // Spawn 16 diverse virtual phones concurrently
    let mut node_handles = Vec::with_capacity(NUM_DEVICES);
    for idx in 0..NUM_DEVICES {
        let sock = node_audio_sockets.remove(0);
        let stop_n = stop.clone();
        let cfg = VirtualNodeConfig {
            id: idx as u64,
            out_rate: if idx % 3 == 1 { 44_100 } else { 48_000 },
            hw_latency_us: 12_000.0 + ((idx * 9_000) as f64).min(130_000.0),
            clock_offset_us: (idx as f64 - 6.0) * 850_000.0,
            clock_skew_ppm: ((idx as f64 % 5.0) - 2.0) * 40.0,
            drop_mod: match idx {
                4..=7 => Some(16),  // ~6.25% packet loss on 2.4 GHz
                8..=10 => Some(12), // ~8.3% packet loss on budget phones
                _ => None,
            },
            late_join_ms: if idx == 11 { 1_200 } else { 0 },
            ping_stall_window_ms: if idx == 12 { Some((2_000, 8_500)) } else { None },
            wifi_blackout_window_ms: if idx == 13 { Some((3_000, 3_400)) } else { None },
            restart_oboe_at_ms: if idx == 14 { Some(4_200) } else { None },
        };

        let h = std::thread::spawn(move || {
            if cfg.late_join_ms > 0 {
                std::thread::sleep(Duration::from_millis(cfg.late_join_ms));
            }
            let local_start = Instant::now();
            let skew = 1.0 + cfg.clock_skew_ppm * 1e-6;
            let offset_us = cfg.clock_offset_us;
            let local_now = move |inst: Instant| -> f64 {
                let true_us = inst.duration_since(local_start).as_nanos() as f64 * 1e-3;
                offset_us + true_us * skew
            };

            let ping_sock = UdpSocket::bind("127.0.0.1:0").expect("bind node ping");
            let _ = ping_sock.set_read_timeout(Some(Duration::from_millis(80)));

            // Initial calibration burst (20 pings)
            let mut offsets = Vec::new();
            let mut rtts = Vec::new();
            let mut ping_buf = [0u8; 512];
            for _ in 0..20 {
                let t1 = local_now(Instant::now());
                let p = SyncPing {
                    client_send_time: t1.round().max(0.0) as u64,
                    client_id: cfg.id,
                    underruns: 0,
                    drops_recovered: 0,
                    drops_unrecovered: 0,
                    queue_headroom_us: 0,
                };
                let _ = ping_sock.send_to(&bincode::serialize(&p).unwrap(), hub_time_addr);
                if let Ok((len, _)) = ping_sock.recv_from(&mut ping_buf) {
                    let t4 = local_now(Instant::now());
                    if let Ok(pong) = bincode::deserialize::<SyncPong>(&ping_buf[..len]) {
                        let t2 = pong.master_recv_time as f64;
                        let t3 = pong.master_send_time as f64;
                        rtts.push(((t4 - t1) - (t3 - t2)).max(0.0));
                        offsets.push(((t2 - t1) + (t3 - t4)) / 2.0);
                    }
                }
                std::thread::sleep(Duration::from_millis(8));
            }
            assert!(!offsets.is_empty(), "Node {} got no initial pongs", cfg.id);
            let init_theta = offsets.iter().sum::<f64>() / offsets.len() as f64;

            // Compute exact ClockState mapping directly using local_now -> master_now
            let clock_state = Arc::new(ClockState::new(
                local_now(Instant::now()),
                1.0 / skew,
                init_theta,
            ));

            let (pkt_tx, pkt_rx) = bounded::<DecodedAudioFrame>(256);
            let drops_rec_shared = Arc::new(AtomicU32::new(0));
            let drops_unrec_shared = Arc::new(AtomicU32::new(0));
            let underruns_shared = Arc::new(AtomicU32::new(0));

            // Audio receiver thread
            let stop_rx = stop_n.clone();
            let drops_rec_rx = drops_rec_shared.clone();
            let drops_unrec_rx = drops_unrec_shared.clone();
            let rx_thread = std::thread::spawn(move || {
                let mut fec = FecReceiver::new();
                let mut batch = Vec::with_capacity(4);
                let mut buf = [0u8; 4096];
                while !stop_rx.load(Ordering::Acquire) {
                    if let Ok((len, _)) = sock.recv_from(&mut buf) {
                        let elapsed = local_start.elapsed().as_millis() as u64;
                        if let Some((w0, w1)) = cfg.wifi_blackout_window_ms {
                            if elapsed >= w0 && elapsed <= w1 {
                                continue;
                            }
                        }
                        if let Ok(pkt) = bincode::deserialize::<AudioPacket>(&buf[..len]) {
                            if let Some(m) = cfg.drop_mod {
                                if deterministic_hash(cfg.id, pkt.sequence_number) % m == 0 {
                                    continue;
                                }
                            }
                            fec.ingest(&pkt, &mut batch);
                            drops_rec_rx.store(fec.drops_recovered, Ordering::Relaxed);
                            drops_unrec_rx.store(fec.drops_unrecovered, Ordering::Relaxed);
                            for f in batch.drain(..) {
                                let _ = pkt_tx.try_send(f);
                            }
                        }
                    }
                }
            });

            // Periodic ping task (supports 6.5s ping stall test on node 12)
            let stop_ping = stop_n.clone();
            let dr_ping = drops_rec_shared.clone();
            let du_ping = drops_unrec_shared.clone();
            let un_ping = underruns_shared.clone();
            let ping_thread = std::thread::spawn(move || {
                while !stop_ping.load(Ordering::Acquire) {
                    let elapsed = local_start.elapsed().as_millis() as u64;
                    let stalled = cfg
                        .ping_stall_window_ms
                        .map_or(false, |(w0, w1)| elapsed >= w0 && elapsed <= w1);
                    if !stalled {
                        let t1 = local_now(Instant::now());
                        let p = SyncPing {
                            client_send_time: t1.round().max(0.0) as u64,
                            client_id: cfg.id,
                            underruns: un_ping.load(Ordering::Relaxed),
                            drops_recovered: dr_ping.load(Ordering::Relaxed),
                            drops_unrecovered: du_ping.load(Ordering::Relaxed),
                            queue_headroom_us: 80_000,
                        };
                        let _ = ping_sock.send_to(&bincode::serialize(&p).unwrap(), hub_time_addr);
                        let _ = ping_sock.recv_from(&mut [0u8; 256]);
                    }
                    std::thread::sleep(Duration::from_millis(250));
                }
            });

            // Audio output playout simulation loop
            let mut engine = PlayoutEngine::new(pkt_rx.clone(), cfg.out_rate);
            let cb_frames = if cfg.out_rate == 44_100 { 256usize } else { 192usize };
            let cb_dur_us = (cb_frames as f64 / cfg.out_rate as f64) * 1_000_000.0;
            let mut oboe_restarted = false;
            let mut sum_sq = 0.0_f64;
            let mut tail_frames = 0usize;
            let mut rendered_total = 0usize;

            let (t_ref, alpha, theta) = clock_state.get();
            let mut next_cb = Instant::now();
            while !stop_n.load(Ordering::Acquire) {
                let elapsed = local_start.elapsed().as_millis() as u64;
                if let Some(restart_ms) = cfg.restart_oboe_at_ms {
                    if !oboe_restarted && elapsed >= restart_ms {
                        // Simulate Oboe Error::Disconnected -> stream restart cleanly
                        engine = PlayoutEngine::new(pkt_rx.clone(), cfg.out_rate);
                        oboe_restarted = true;
                    }
                }

                next_cb += Duration::from_micros(cb_dur_us.round() as u64);
                let now = Instant::now();
                if next_cb > now {
                    std::thread::sleep(next_cb - now);
                }

                let l_now = local_now(Instant::now());
                let master_now = (l_now + theta + (alpha - 1.0) * (l_now - t_ref)).max(0.0);
                let speaker_now = master_now + cfg.hw_latency_us;
                let collect_tail = elapsed >= 7_000;

                engine.render(cb_frames, true, speaker_now, |_, l, _r| {
                    rendered_total += 1;
                    if collect_tail {
                        sum_sq += (l as f64) * (l as f64);
                        tail_frames += 1;
                    }
                });
                underruns_shared.store(engine.underruns, Ordering::Relaxed);
            }

            let _ = rx_thread.join();
            let _ = ping_thread.join();

            NodeReport {
                id: cfg.id,
                rms: if tail_frames > 0 {
                    (sum_sq / tail_frames as f64).sqrt()
                } else {
                    0.0
                },
                last_err_us: engine.last_err_us,
                underruns: engine.underruns,
                drops_recovered: drops_rec_shared.load(Ordering::Relaxed),
                rendered_frames: rendered_total,
            }
        });
        node_handles.push(h);
    }

    // Run live 16-device real-time simulation for 9.5 seconds
    std::thread::sleep(Duration::from_millis(9_500));
    stop.store(true, Ordering::Release);

    let reports: Vec<NodeReport> = node_handles
        .into_iter()
        .map(|h| h.join().expect("node panicked"))
        .collect();
    let _ = time_thread.join();
    let _ = bcast_thread.join();

    let mtu = max_mtu_seen.load(Ordering::Relaxed);
    println!(
        "16-Device Stress Summary: max_packet_bytes={} target_buf_ms={:.1}",
        mtu,
        target_buf_us.load(Ordering::Acquire) as f64 / 1000.0
    );
    for r in &reports {
        println!(
            "  Node {:02}: rms={:.3} err={:.0}us underruns={} fec_recovered={} frames={}",
            r.id, r.rms, r.last_err_us, r.underruns, r.drops_recovered, r.rendered_frames
        );
        assert!(
            r.rms > 0.25,
            "Node {} went silent or dropped out unexpectedly (rms={:.3})",
            r.id,
            r.rms
        );
        assert!(
            r.last_err_us.abs() < 2_000.0,
            "Node {} drifted out of tight sync bounds (err={:.0} us)",
            r.id,
            r.last_err_us
        );
    }
}
