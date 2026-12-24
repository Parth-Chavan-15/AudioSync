// sync_audio_engine/src/codec.rs
use crate::protocol::AudioEncoding;

const IMA_INDEX_TABLE: [i32; 16] = [-1, -1, -1, -1, 2, 4, 6, 8, -1, -1, -1, -1, 2, 4, 6, 8];

#[rustfmt::skip]
const IMA_STEP_TABLE: [i32; 89] = [
    7, 8, 9, 10, 11, 12, 13, 14, 16, 17,
    19, 21, 23, 25, 28, 31, 34, 37, 41, 45,
    50, 55, 60, 66, 73, 80, 88, 97, 107, 118,
    130, 143, 157, 173, 190, 209, 230, 253, 279, 307,
    337, 371, 408, 449, 494, 544, 598, 658, 724, 796,
    876, 963, 1060, 1166, 1282, 1411, 1552, 1707, 1878, 2066,
    2272, 2499, 2749, 3024, 3327, 3660, 4026, 4428, 4871, 5358,
    5894, 6484, 7132, 7845, 8630, 9493, 10442, 11487, 12635, 13899,
    15289, 16818, 18500, 20350, 22385, 24623, 27086, 29794, 32767,
];

#[inline]
pub fn f32_to_i16(sample: f32) -> i16 {
    (sample.clamp(-1.0, 1.0) * 32767.0).round() as i16
}

#[inline]
pub fn i16_to_f32(sample: i16) -> f32 {
    sample as f32 / 32767.0
}

#[inline]
fn ima_encode_sample(sample: i16, predictor: &mut i32, index: &mut usize) -> u8 {
    let step = IMA_STEP_TABLE[*index];
    let diff = (sample as i32) - *predictor;
    let mut nibble = 0i32;
    let mut abs_diff = if diff < 0 {
        nibble = 8;
        -diff
    } else {
        diff
    };

    let mut delta = step >> 3;
    if abs_diff >= step {
        nibble |= 4;
        abs_diff -= step;
        delta += step;
    }
    let half_step = step >> 1;
    if abs_diff >= half_step {
        nibble |= 2;
        abs_diff -= half_step;
        delta += half_step;
    }
    let quarter_step = step >> 2;
    if abs_diff >= quarter_step {
        nibble |= 1;
        delta += quarter_step;
    }

    if (nibble & 8) != 0 {
        *predictor -= delta;
    } else {
        *predictor += delta;
    }
    *predictor = (*predictor).clamp(-32768, 32767);
    *index = ((*index as i32) + IMA_INDEX_TABLE[(nibble & 0x0F) as usize]).clamp(0, 88) as usize;
    (nibble & 0x0F) as u8
}

#[inline]
fn ima_decode_nibble(nibble: u8, predictor: &mut i32, index: &mut usize) -> i16 {
    let step = IMA_STEP_TABLE[*index];
    let mut delta = step >> 3;
    if (nibble & 4) != 0 {
        delta += step;
    }
    if (nibble & 2) != 0 {
        delta += step >> 1;
    }
    if (nibble & 1) != 0 {
        delta += step >> 2;
    }

    if (nibble & 8) != 0 {
        *predictor -= delta;
    } else {
        *predictor += delta;
    }
    *predictor = (*predictor).clamp(-32768, 32767);
    *index = ((*index as i32) + IMA_INDEX_TABLE[(nibble & 0x0F) as usize]).clamp(0, 88) as usize;
    *predictor as i16
}

/// Picks an initial IMA step index tuned to the opening transient so self-contained slices
/// avoid slew-rate limiting on frame 1.
fn pick_initial_step_index(stereo: &[f32], ch_offset: usize, frames: usize) -> usize {
    if frames < 2 {
        return 0;
    }
    let lookahead = frames.min(8);
    let mut max_diff = 0i32;
    let mut prev = f32_to_i16(stereo[ch_offset]) as i32;
    for f in 1..lookahead {
        let cur = f32_to_i16(stereo[f * 2 + ch_offset]) as i32;
        max_diff = max_diff.max((cur - prev).abs());
        prev = cur;
    }
    let target = (max_diff / 2).max(7);
    IMA_STEP_TABLE
        .iter()
        .position(|&s| s >= target)
        .unwrap_or(88)
}

/// Encodes interleaved stereo `f32` frames (`frames * 2`) into signed 16-bit LE PCM bytes.
pub fn encode_pcm16(stereo: &[f32]) -> Vec<u8> {
    let mut out = Vec::with_capacity(stereo.len() * 2);
    for &s in stereo {
        out.extend_from_slice(&f32_to_i16(s).to_le_bytes());
    }
    out
}

/// Decodes signed 16-bit LE PCM bytes into interleaved `f32` samples.
pub fn decode_pcm16(data: &[u8]) -> Vec<f32> {
    let mut out = Vec::with_capacity(data.len() / 2);
    for chunk in data.chunks_exact(2) {
        let s = i16::from_le_bytes([chunk[0], chunk[1]]);
        out.push(i16_to_f32(s));
    }
    out
}

/// Encodes interleaved stereo `f32` frames (`frames * 2`) into a self-contained 4-bit IMA-ADPCM packet:
/// 6-byte exact start header `[l0: i16, r0: i16, idx_l: u8, idx_r: u8]` followed by `(frames - 1)` nibble-pair bytes.
pub fn encode_adpcm4_stereo(stereo: &[f32]) -> Vec<u8> {
    let frames = stereo.len() / 2;
    if frames == 0 {
        return Vec::new();
    }

    let l0 = f32_to_i16(stereo[0]);
    let r0 = f32_to_i16(stereo[1]);
    let mut pred_l = l0 as i32;
    let mut pred_r = r0 as i32;
    let mut idx_l = pick_initial_step_index(stereo, 0, frames);
    let mut idx_r = pick_initial_step_index(stereo, 1, frames);

    let mut out = Vec::with_capacity(6 + frames.saturating_sub(1));
    out.extend_from_slice(&l0.to_le_bytes());
    out.extend_from_slice(&r0.to_le_bytes());
    out.push(idx_l as u8);
    out.push(idx_r as u8);

    for f in 1..frames {
        let sl = f32_to_i16(stereo[f * 2]);
        let sr = f32_to_i16(stereo[f * 2 + 1]);
        let nl = ima_encode_sample(sl, &mut pred_l, &mut idx_l);
        let nr = ima_encode_sample(sr, &mut pred_r, &mut idx_r);
        out.push((nl & 0x0F) | ((nr & 0x0F) << 4));
    }
    out
}

/// Decodes a self-contained stereo 4-bit IMA-ADPCM slice back into `frames * 2` interleaved `f32` samples.
pub fn decode_adpcm4_stereo(data: &[u8], expected_frames: usize) -> Vec<f32> {
    if expected_frames == 0 || data.len() < 6 {
        return Vec::new();
    }
    let l0 = i16::from_le_bytes([data[0], data[1]]);
    let r0 = i16::from_le_bytes([data[2], data[3]]);
    let mut pred_l = l0 as i32;
    let mut pred_r = r0 as i32;
    let mut idx_l = (data[4] as usize).min(88);
    let mut idx_r = (data[5] as usize).min(88);

    let payload_frames = 1 + (data.len() - 6).min(expected_frames.saturating_sub(1));
    let mut out = Vec::with_capacity(payload_frames * 2);
    out.push(i16_to_f32(l0));
    out.push(i16_to_f32(r0));

    for &byte in &data[6..6 + (payload_frames - 1)] {
        let nl = byte & 0x0F;
        let nr = (byte >> 4) & 0x0F;
        let sl = ima_decode_nibble(nl, &mut pred_l, &mut idx_l);
        let sr = ima_decode_nibble(nr, &mut pred_r, &mut idx_r);
        out.push(i16_to_f32(sl));
        out.push(i16_to_f32(sr));
    }
    out
}

/// Dispatches stereo encoding uniformly for [`AudioEncoding`].
pub fn encode_stereo_slice(stereo: &[f32], encoding: AudioEncoding) -> Vec<u8> {
    match encoding {
        AudioEncoding::Pcm16 => encode_pcm16(stereo),
        AudioEncoding::Adpcm4 => encode_adpcm4_stereo(stereo),
    }
}

/// Decodes a packet payload into interleaved `f32` samples for the given channel count & encoding.
pub fn decode_slice(
    data: &[u8],
    frames: usize,
    channels: u16,
    encoding: AudioEncoding,
) -> Vec<f32> {
    match encoding {
        AudioEncoding::Pcm16 => {
            let expected_samples = frames * (channels.max(1) as usize);
            let mut decoded = decode_pcm16(data);
            decoded.truncate(expected_samples);
            decoded
        }
        AudioEncoding::Adpcm4 => match channels {
            0 => Vec::new(),
            1 => decode_adpcm4_stereo(data, frames)
                .chunks_exact(2)
                .map(|lr| 0.5 * (lr[0] + lr[1]))
                .collect(),
            _ => decode_adpcm4_stereo(data, frames),
        },
    }
}
