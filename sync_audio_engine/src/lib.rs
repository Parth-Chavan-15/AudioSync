pub mod clock;
pub mod codec;
pub mod fec;
pub mod net;
pub mod playout;
pub mod protocol;

#[cfg(test)]
mod tests {
    use crate::clock::{now_micros, ClockState, MonoClock};
    use crate::codec::{
        decode_adpcm4_stereo, decode_pcm16, decode_slice, encode_adpcm4_stereo, encode_pcm16,
    };
    use crate::fec::FecReceiver;
    use crate::playout::PlayoutEngine;
    use crate::protocol::{AudioEncoding, AudioPacket, DecodedAudioFrame, FecSlice};
    use crossbeam_channel::bounded;

    fn sine_stereo(frames: usize, start_frame: usize, freq: f64, rate: u32) -> Vec<f32> {
        let mut v = Vec::with_capacity(frames * 2);
        for f in 0..frames {
            let phase = 2.0 * std::f64::consts::PI * freq * (start_frame + f) as f64 / rate as f64;
            let l = (phase.sin() * 0.7) as f32;
            let r = ((phase * 1.03).cos() * 0.65) as f32;
            v.push(l);
            v.push(r);
        }
        v
    }

    #[test]
    fn wire_codec_fits_strict_mobile_mtu_and_preserves_waveform() {
        let s0 = sine_stereo(160, 0, 440.0, 48_000);
        let s1 = sine_stereo(160, 160, 440.0, 48_000);
        let s2 = sine_stereo(160, 320, 440.0, 48_000);

        let pcm_bytes = encode_pcm16(&s2);
        let adpcm1 = encode_adpcm4_stereo(&s1);
        let adpcm0 = encode_adpcm4_stereo(&s0);

        // HiFi packet (PCM16 primary + ADPCM seq-1 recovery) fits well under 1280B mobile/tunnel MTU
        let hifi_pkt = AudioPacket {
            sequence_number: 2,
            target_play_time: 1_000_000,
            sample_rate: 48_000,
            channels: 2,
            primary_frames: 160,
            primary_encoding: AudioEncoding::Pcm16,
            primary_data: pcm_bytes.clone(),
            fec_slices: vec![FecSlice {
                seq_offset: 1,
                target_offset_us: 3_333,
                frames: 160,
                encoding: AudioEncoding::Adpcm4,
                data: adpcm1.clone(),
            }],
        };
        let hifi_wire = bincode::serialize(&hifi_pkt).unwrap();
        assert!(
            hifi_wire.len() < 1_050,
            "HiFi packet unexpectedly large: {} bytes",
            hifi_wire.len()
        );

        // Compact 3x-FEC packet ([N, N-1, N-2] ADPCM4 for 2.4GHz multi-device hotspots) fits < 600B
        let compact_pkt = AudioPacket {
            sequence_number: 2,
            target_play_time: 1_000_000,
            sample_rate: 48_000,
            channels: 2,
            primary_frames: 160,
            primary_encoding: AudioEncoding::Adpcm4,
            primary_data: encode_adpcm4_stereo(&s2),
            fec_slices: vec![
                FecSlice {
                    seq_offset: 1,
                    target_offset_us: 3_333,
                    frames: 160,
                    encoding: AudioEncoding::Adpcm4,
                    data: adpcm1,
                },
                FecSlice {
                    seq_offset: 2,
                    target_offset_us: 6_667,
                    frames: 160,
                    encoding: AudioEncoding::Adpcm4,
                    data: adpcm0,
                },
            ],
        };
        let compact_wire = bincode::serialize(&compact_pkt).unwrap();
        assert!(
            compact_wire.len() < 600,
            "Compact 3x-FEC packet unexpectedly large: {} bytes",
            compact_wire.len()
        );

        let dec_pcm = decode_pcm16(&pcm_bytes);
        let max_pcm_err = s2
            .iter()
            .zip(dec_pcm.iter())
            .map(|(a, b)| (a - b).abs())
            .fold(0.0f32, f32::max);
        assert!(max_pcm_err < 1e-4, "PCM16 roundtrip error: {max_pcm_err}");

        let dec_adpcm = decode_adpcm4_stereo(&compact_pkt.fec_slices[1].data, 160);
        let rms_err: f32 = (s0
            .iter()
            .zip(dec_adpcm.iter())
            .map(|(a, b)| (a - b) * (a - b))
            .sum::<f32>()
            / s0.len() as f32)
            .sqrt();
        assert!(rms_err < 0.025, "ADPCM4 RMS error too high: {rms_err}");
    }

    #[test]
    fn fec_recovers_consecutive_wifi_drops_with_exact_timestamps() {
        let mut fec = FecReceiver::new();
        let mut out = Vec::new();
        let rate = 48_000u32;
        let frames = 160usize;
        let dur_us = 3_333u32;

        let make_pkt = |seq: u64, with_two_fec: bool| {
            let s = sine_stereo(frames, seq as usize * frames, 440.0, rate);
            let mut slices = Vec::new();
            if seq >= 1 {
                let s1 = sine_stereo(frames, (seq - 1) as usize * frames, 440.0, rate);
                slices.push(FecSlice {
                    seq_offset: 1,
                    target_offset_us: dur_us,
                    frames: frames as u16,
                    encoding: AudioEncoding::Adpcm4,
                    data: encode_adpcm4_stereo(&s1),
                });
            }
            if with_two_fec && seq >= 2 {
                let s2 = sine_stereo(frames, (seq - 2) as usize * frames, 440.0, rate);
                slices.push(FecSlice {
                    seq_offset: 2,
                    target_offset_us: dur_us * 2,
                    frames: frames as u16,
                    encoding: AudioEncoding::Adpcm4,
                    data: encode_adpcm4_stereo(&s2),
                });
            }
            AudioPacket {
                sequence_number: seq,
                target_play_time: 1_000_000 + seq * dur_us as u64,
                sample_rate: rate,
                channels: 2,
                primary_frames: frames as u16,
                primary_encoding: AudioEncoding::Adpcm4,
                primary_data: encode_adpcm4_stereo(&s),
                fec_slices: slices,
            }
        };

        // Receive seq 0, then DROP seq 1 and seq 2 consecutively, then receive seq 3
        fec.ingest(&make_pkt(0, true), &mut out);
        assert_eq!(out.len(), 1);
        fec.ingest(&make_pkt(3, true), &mut out);
        assert_eq!(out.len(), 3, "Expected recovered seq 1 & 2 plus seq 3");
        assert_eq!(out[0].sequence_number, 1);
        assert_eq!(out[1].sequence_number, 2);
        assert_eq!(out[2].sequence_number, 3);
        assert_eq!(out[0].target_play_time, 1_000_000 + 3_333);
        assert_eq!(out[1].target_play_time, 1_000_000 + 6_666);
        assert_eq!(fec.drops_recovered, 2);
        assert_eq!(fec.drops_unrecovered, 0);
    }

    #[test]
    fn centered_clock_state_has_zero_long_run_extrapolation_lever_arm() {
        // Suppose session has been running for 2 hours (7,200s) and OLS window is centered at +7200s.
        let mono = MonoClock::new();
        let t0 = mono.local_now_us();
        let cs = ClockState::new(t0, 1.0, 42_000.0);

        let window_center = t0 + 7_200_000_000.0; // +2 hours
        // True master offset at 2 hours with +50ppm skew: 42_000 + 50e-6 * 7200e6 = 402_000 us.
        // Centered at t_ref = window_center, even ±2 ppm slope error causes almost zero bias nearby.
        let slope_with_noise = 1.0 + 52e-6;
        let theta_at_center = 402_000.0;
        cs.set(window_center, slope_with_noise, theta_at_center);

        let (t_ref, alpha, theta) = cs.get();
        let probe_local = window_center + 5_000_000.0; // 5s after window center
        let mapped = probe_local + theta + (alpha - 1.0) * (probe_local - t_ref);
        let true_master = probe_local + 402_000.0 + 50e-6 * 5_000_000.0;
        assert!(
            (mapped - true_master).abs() < 20.0,
            "Long-session centered mapping error too large: {} us",
            (mapped - true_master).abs()
        );
    }

    #[test]
    fn playout_engine_tracks_44k1_to_48k_with_zero_drops_or_clicks() {
        let (tx, rx) = bounded::<DecodedAudioFrame>(512);
        let mut engine = PlayoutEngine::new(rx, 48_000);
        let src_rate = 44_100u32;
        let frames_per_pkt = 160usize;
        let base_play_us = 1_000_000u64;
        let mut next_seq = 0usize;

        let push_until = |until_play_us: u64, next_seq: &mut usize| loop {
            let pkt_start_us = base_play_us
                + ((*next_seq * frames_per_pkt) as f64 / src_rate as f64 * 1_000_000.0).round()
                    as u64;
            if pkt_start_us > until_play_us {
                break;
            }
            let samples = sine_stereo(frames_per_pkt, *next_seq * frames_per_pkt, 440.0, src_rate);
            tx.send(DecodedAudioFrame {
                sequence_number: *next_seq as u64,
                target_play_time: pkt_start_us,
                sample_rate: src_rate,
                channels: 2,
                samples,
            })
            .unwrap();
            *next_seq += 1;
        };

        push_until(base_play_us + 250_000, &mut next_seq);
        let mut sim_master_us = (base_play_us as f64) - 1_500.0;
        let out_frames = 192usize;
        let mut prev_l = 0.0f32;
        engine.render(out_frames, true, sim_master_us, |_, l, _| prev_l = l);

        let drift_factor = 1.00015; // +150 ppm phone DAC clock skew
        let step_us = (out_frames as f64 / 48_000.0) * 1_000_000.0 * drift_factor;
        let mut max_jump = 0.0f32;

        for _ in 0..2500 {
            sim_master_us += step_us;
            push_until(sim_master_us.round() as u64 + 250_000, &mut next_seq);
            engine.render(out_frames, true, sim_master_us, |_, l, _| {
                let jump = (l - prev_l).abs();
                if jump > max_jump {
                    max_jump = jump;
                }
                prev_l = l;
            });
        }

        assert_eq!(engine.underruns, 0);
        assert!(engine.last_err_us.abs() < 250.0, "err={}", engine.last_err_us);
        assert!(max_jump < 0.12, "max_jump={max_jump}");
    }

    #[test]
    fn real_udp_loopback_with_burst_drops_recovers_zero_underruns() {
        use std::net::UdpSocket;

        let rx_sock = UdpSocket::bind("127.0.0.1:0").unwrap();
        rx_sock
            .set_read_timeout(Some(std::time::Duration::from_millis(50)))
            .unwrap();
        crate::net::tune_std_udp_socket(
            &rx_sock,
            Some(524_288),
            None,
            Some(crate::net::DSCP_EF_TOS),
        );
        let rx_addr = rx_sock.local_addr().unwrap();

        let tx_sock = UdpSocket::bind("127.0.0.1:0").unwrap();
        let rate = 48_000u32;
        let frames = 160usize;
        let dur_us = 3_333u32;

        // Send 30 packets, intentionally dropping packets #5, #6 (consecutive burst!) and #18
        let mut hist: std::collections::VecDeque<(u64, u64, Vec<u8>)> =
            std::collections::VecDeque::new();
        for seq in 0..30u64 {
            let s = sine_stereo(frames, seq as usize * frames, 330.0, rate);
            let adpcm = encode_adpcm4_stereo(&s);
            let play_t = 10_000_000 + seq * dur_us as u64;

            let fec_slices: Vec<FecSlice> = hist
                .iter()
                .rev()
                .take(2)
                .map(|(pseq, pt, bytes)| FecSlice {
                    seq_offset: (seq - pseq) as u8,
                    target_offset_us: (play_t - pt) as u32,
                    frames: frames as u16,
                    encoding: AudioEncoding::Adpcm4,
                    data: bytes.clone(),
                })
                .collect();

            let pkt = AudioPacket {
                sequence_number: seq,
                target_play_time: play_t,
                sample_rate: rate,
                channels: 2,
                primary_frames: frames as u16,
                primary_encoding: AudioEncoding::Adpcm4,
                primary_data: adpcm.clone(),
                fec_slices,
            };

            if seq != 5 && seq != 6 && seq != 18 {
                let bytes = bincode::serialize(&pkt).unwrap();
                tx_sock.send_to(&bytes, rx_addr).unwrap();
            }

            if hist.len() >= 2 {
                hist.pop_front();
            }
            hist.push_back((seq, play_t, adpcm));
        }

        let mut fec = FecReceiver::new();
        let (pkt_tx, pkt_rx) = bounded::<DecodedAudioFrame>(64);
        let mut out = Vec::new();
        let mut buf = [0u8; 4096];
        while let Ok((len, _)) = rx_sock.recv_from(&mut buf) {
            let pkt: AudioPacket = bincode::deserialize(&buf[..len]).unwrap();
            fec.ingest(&pkt, &mut out);
            for frame in out.drain(..) {
                pkt_tx.send(frame).unwrap();
            }
        }

        assert_eq!(fec.drops_recovered, 3);
        assert_eq!(fec.drops_unrecovered, 0);

        let mut engine = PlayoutEngine::new(pkt_rx, rate);
        let mut now_us = 10_000_000.0;
        for _ in 0..20 {
            engine.render(192, true, now_us, |_, _, _| {});
            now_us += 4_000.0;
        }
        assert!(engine.started);
        assert_eq!(engine.underruns, 0);
    }

    #[test]
    fn fec_recovers_cleanly_after_sender_sequence_reset() {
        let mut fec = FecReceiver::new();
        let mut out = Vec::new();
        let s0 = sine_stereo(160, 0, 440.0, 48_000);
        let s1 = sine_stereo(160, 160, 440.0, 48_000);

        // Simulate prior session reaching seq 50_000
        fec.ingest(
            &AudioPacket {
                sequence_number: 50_000,
                target_play_time: 5_000_000,
                sample_rate: 48_000,
                channels: 2,
                primary_frames: 160,
                primary_encoding: AudioEncoding::Pcm16,
                primary_data: encode_pcm16(&s0),
                fec_slices: vec![],
            },
            &mut out,
        );
        assert_eq!(out.len(), 1);

        // Hub restarts broadcast from seq 0; packet 1 drops, packet 2 arrives carrying seq-1 FEC
        fec.ingest(
            &AudioPacket {
                sequence_number: 0,
                target_play_time: 100_000,
                sample_rate: 48_000,
                channels: 2,
                primary_frames: 160,
                primary_encoding: AudioEncoding::Adpcm4,
                primary_data: encode_adpcm4_stereo(&s0),
                fec_slices: vec![],
            },
            &mut out,
        );
        assert_eq!(out.len(), 1);

        fec.ingest(
            &AudioPacket {
                sequence_number: 2,
                target_play_time: 106_666,
                sample_rate: 48_000,
                channels: 2,
                primary_frames: 160,
                primary_encoding: AudioEncoding::Pcm16,
                primary_data: encode_pcm16(&s0),
                fec_slices: vec![FecSlice {
                    seq_offset: 1,
                    target_offset_us: 3_333,
                    frames: 160,
                    encoding: AudioEncoding::Adpcm4,
                    data: encode_adpcm4_stereo(&s1),
                }],
            },
            &mut out,
        );
        assert_eq!(out.len(), 2, "Recovered seq 1 + primary seq 2 after sender reset");
        assert_eq!(fec.drops_recovered, 1);
    }

    #[test]
    fn decode_slice_mono_adpcm_produces_mono_frames_not_stereo_doubled() {
        let frames = 160usize;
        let mut mono = Vec::with_capacity(frames);
        let mut stereo = Vec::with_capacity(frames * 2);
        for f in 0..frames {
            let phase = 2.0 * std::f64::consts::PI * 440.0 * f as f64 / 48_000.0;
            let s = (phase.sin() * 0.65) as f32;
            mono.push(s);
            stereo.push(s);
            stereo.push(s);
        }

        let encoded = encode_adpcm4_stereo(&stereo);
        let decoded_mono = decode_slice(&encoded, frames, 1, AudioEncoding::Adpcm4);
        assert_eq!(decoded_mono.len(), frames);

        let rms_err: f32 = (mono
            .iter()
            .zip(decoded_mono.iter())
            .map(|(a, b)| (a - b) * (a - b))
            .sum::<f32>()
            / frames as f32)
            .sqrt();
        assert!(rms_err < 0.025, "Mono ADPCM4 RMS error too high: {rms_err}");

        let decoded_stereo = decode_slice(&encoded, frames, 2, AudioEncoding::Adpcm4);
        assert_eq!(decoded_stereo.len(), frames * 2);
    }

    #[test]
    fn fec_resets_after_short_broadcast_under_128_packets() {
        let mut fec = FecReceiver::new();
        let mut out = Vec::new();
        let s0 = sine_stereo(160, 0, 440.0, 48_000);
        let s1 = sine_stereo(160, 160, 440.0, 48_000);

        // Prior short broadcast stopped at seq 24 (<128 packets)
        for seq in 0u64..=24u64 {
            fec.ingest(
                &AudioPacket {
                    sequence_number: seq,
                    target_play_time: 5_000_000 + seq * 3_333,
                    sample_rate: 48_000,
                    channels: 2,
                    primary_frames: 160,
                    primary_encoding: AudioEncoding::Adpcm4,
                    primary_data: encode_adpcm4_stereo(&s0),
                    fec_slices: vec![],
                },
                &mut out,
            );
            assert_eq!(out.len(), 1);
        }

        // Hub restarts from seq 0: packet 0 must NOT be dropped as duplicate
        fec.ingest(
            &AudioPacket {
                sequence_number: 0,
                target_play_time: 100_000,
                sample_rate: 48_000,
                channels: 2,
                primary_frames: 160,
                primary_encoding: AudioEncoding::Adpcm4,
                primary_data: encode_adpcm4_stereo(&s0),
                fec_slices: vec![],
            },
            &mut out,
        );
        assert_eq!(out.len(), 1, "seq 0 after <128-pkt restart must not be dropped");
        assert_eq!(out[0].sequence_number, 0);

        // Drop seq 1, receive seq 2 with seq-1 FEC
        fec.ingest(
            &AudioPacket {
                sequence_number: 2,
                target_play_time: 106_666,
                sample_rate: 48_000,
                channels: 2,
                primary_frames: 160,
                primary_encoding: AudioEncoding::Adpcm4,
                primary_data: encode_adpcm4_stereo(&s0),
                fec_slices: vec![FecSlice {
                    seq_offset: 1,
                    target_offset_us: 3_333,
                    frames: 160,
                    encoding: AudioEncoding::Adpcm4,
                    data: encode_adpcm4_stereo(&s1),
                }],
            },
            &mut out,
        );
        assert_eq!(out.len(), 2, "Expected recovered seq 1 + primary seq 2");
        assert_eq!(fec.drops_recovered, 1);
        assert_eq!(fec.drops_unrecovered, 0);

        // Edge case: short broadcast (<128 pkts) restarts, seq 0 drops, first arriving packet is seq 1
        let mut fec2 = FecReceiver::new();
        for seq in 0u64..=30u64 {
            fec2.ingest(
                &AudioPacket {
                    sequence_number: seq,
                    target_play_time: 5_000_000 + seq * 3_333,
                    sample_rate: 48_000,
                    channels: 2,
                    primary_frames: 160,
                    primary_encoding: AudioEncoding::Adpcm4,
                    primary_data: encode_adpcm4_stereo(&s0),
                    fec_slices: vec![],
                },
                &mut out,
            );
        }
        fec2.ingest(
            &AudioPacket {
                sequence_number: 1,
                target_play_time: 103_333,
                sample_rate: 48_000,
                channels: 2,
                primary_frames: 160,
                primary_encoding: AudioEncoding::Adpcm4,
                primary_data: encode_adpcm4_stereo(&s1),
                fec_slices: vec![],
            },
            &mut out,
        );
        assert_eq!(out.len(), 1, "seq 1 after dropped seq 0 on restart must not be dropped");
        assert_eq!(out[0].sequence_number, 1);
        assert_eq!(fec2.drops_unrecovered, 0);
    }

    #[test]
    fn playout_reports_underrun_on_high_latency_pre_start_starvation() {
        let (tx, rx) = bounded::<DecodedAudioFrame>(64);
        let mut engine = PlayoutEngine::new(rx, 48_000);

        // Empty queue before any packets arrive must not report false underruns
        engine.render(192, true, 1_000_000.0, |_, _, _| {});
        assert!(!engine.started);
        assert_eq!(engine.underruns, 0);

        // High-latency BT A2DP / HAL: speaker clock (1.20s) is past target_play_time + duration (1.00s + 3.33ms)
        let samples = sine_stereo(160, 0, 440.0, 48_000);
        tx.send(DecodedAudioFrame {
            sequence_number: 0,
            target_play_time: 1_000_000,
            sample_rate: 48_000,
            channels: 2,
            samples: samples.clone(),
        })
        .unwrap();
        tx.send(DecodedAudioFrame {
            sequence_number: 1,
            target_play_time: 1_003_333,
            sample_rate: 48_000,
            channels: 2,
            samples: samples.clone(),
        })
        .unwrap();

        engine.render(192, true, 1_200_000.0, |_, _, _| {});
        assert!(!engine.started);
        assert!(engine.queue.is_empty());
        assert_eq!(engine.underruns, 1);

        // Subsequent empty callback without expired packets does not inflate underruns
        engine.render(192, true, 1_204_000.0, |_, _, _| {});
        assert_eq!(engine.underruns, 1);

        // Once Hub ramps buffer above speaker latency, playout locks cleanly
        tx.send(DecodedAudioFrame {
            sequence_number: 2,
            target_play_time: 1_210_000,
            sample_rate: 48_000,
            channels: 2,
            samples,
        })
        .unwrap();
        engine.render(192, true, 1_208_000.0, |_, _, _| {});
        assert!(engine.started);
        assert_eq!(engine.underruns, 1);
    }

    #[test]
    fn playout_queue_overflow_fades_smoothly_without_hard_jump() {
        let (tx, rx) = bounded::<DecodedAudioFrame>(512);
        let mut engine = PlayoutEngine::new(rx, 48_000);
        let frames = 160usize;
        let dur_us = 3_333u64;
        let base_us = 1_000_000u64;

        for seq in 0..10u64 {
            tx.send(DecodedAudioFrame {
                sequence_number: seq,
                target_play_time: base_us + seq * dur_us,
                sample_rate: 48_000,
                channels: 2,
                samples: sine_stereo(frames, seq as usize * frames, 440.0, 48_000),
            })
            .unwrap();
        }

        let mut prev_l = 0.0f32;
        let mut sim_us = base_us as f64;
        for _ in 0..5 {
            engine.render(192, true, sim_us, |_, l, _| prev_l = l);
            sim_us += 4_000.0;
        }
        assert!(engine.started);
        assert!(prev_l.abs() > 0.3, "Expected active waveform before overflow");

        // Trigger queue overflow (> 240 packets)
        for seq in 10..265u64 {
            tx.send(DecodedAudioFrame {
                sequence_number: seq,
                target_play_time: base_us + seq * dur_us,
                sample_rate: 48_000,
                channels: 2,
                samples: sine_stereo(frames, seq as usize * frames, 440.0, 48_000),
            })
            .unwrap();
        }

        let mut max_jump = 0.0f32;
        for _ in 0..20 {
            engine.render(192, true, sim_us, |_, l, _| {
                max_jump = max_jump.max((l - prev_l).abs());
                prev_l = l;
            });
            sim_us += 4_000.0;
        }
        assert!(engine.started, "Expected clean re-lock after overflow fade");
        assert!(max_jump < 0.18, "Hard sample jump on overflow: max_jump={max_jump}");
        assert!(now_micros() > 0);
    }
}
