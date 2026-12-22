// Turns a few seconds of music into the fingerprint that Shazam's song
// search takes: the loudest points of the spectrogram, in four frequency
// bands, packed into a small binary "signature". It can't be turned back
// into sound.

use base64::prelude::{Engine, BASE64_STANDARD};
use realfft::RealFftPlanner;

pub const SAMPLE_RATE: usize = 16_000;

const FFT_SIZE: usize = 2048;
const HOP: usize = 128;
const BINS: usize = FFT_SIZE / 2 + 1;
/// Quieter than this is never a peak.
const FLOOR: f32 = 1.0 / 64.0;
/// A frame's peaks are looked for once this many later frames are known.
const LOOKAHEAD: usize = 45;

struct Peak {
    frame: u32,
    magnitude: u16,
    /// In 64ths of a frequency bin.
    bin: u16,
}

/// Which of the four bands a frequency belongs to.
fn band(hz: f32) -> Option<usize> {
    match hz {
        hz if hz < 250.0 => None,
        hz if hz < 520.0 => Some(0),
        hz if hz < 1450.0 => Some(1),
        hz if hz < 3500.0 => Some(2),
        hz if hz <= 5500.0 => Some(3),
        _ => None,
    }
}

/// The power spectrum of every 8 ms of the recording. The window ends at
/// that moment, with silence before the start.
fn spectrogram(samples: &[f32]) -> Vec<[f32; BINS]> {
    let fft = RealFftPlanner::<f32>::new().plan_fft_forward(FFT_SIZE);
    let mut input = fft.make_input_vec();
    let mut output = fft.make_output_vec();
    let window: Vec<f32> = (1..=FFT_SIZE)
        .map(|i| 0.5 - 0.5 * (2.0 * std::f32::consts::PI * i as f32 / (FFT_SIZE + 1) as f32).cos())
        .collect();
    (1..=samples.len() / HOP)
        .map(|frame| {
            let end = frame * HOP;
            for (i, value) in input.iter_mut().enumerate() {
                let sample = (end + i).checked_sub(FFT_SIZE).map_or(0.0, |at| samples[at]);
                // The scale the magnitudes are defined in is 16-bit samples.
                *value = sample * 32767.0 * window[i];
            }
            fft.process(&mut input, &mut output).expect("the buffers fit the FFT");
            std::array::from_fn(|bin| (output[bin].norm_sqr() / (1 << 17) as f32).max(1e-10))
        })
        .collect()
}

/// Spreads every value over its neighbors in frequency and over earlier
/// frames, so a point that still stands out is a real peak.
fn spread(frames: &[[f32; BINS]]) -> Vec<[f32; BINS]> {
    let mut out: Vec<[f32; BINS]> = Vec::with_capacity(frames.len());
    for frame in frames {
        let mut wide = *frame;
        for bin in 0..BINS - 2 {
            wide[bin] = wide[bin].max(wide[bin + 1]).max(wide[bin + 2]);
        }
        let now = out.len();
        for bin in 0..BINS {
            let mut max = wide[bin];
            for back in [1, 3, 6] {
                if now >= back {
                    max = max.max(out[now - back][bin]);
                    out[now - back][bin] = max;
                }
            }
        }
        out.push(wide);
    }
    out
}

fn peaks(samples: &[f32]) -> [Vec<Peak>; 4] {
    let frames = spectrogram(samples);
    // Each frame's spread values change until six frames later, long before
    // the lookahead ends, so spreading them all first gives the same peaks.
    let spread = spread(&frames);
    let mut bands: [Vec<Peak>; 4] = Default::default();
    let level = |frame: usize, bin: usize| frames[frame][bin].max(FLOOR).ln() * 1477.3 + 6144.0;

    for now in LOOKAHEAD + 3..frames.len() {
        let at = now - LOOKAHEAD;
        for bin in 10..=1014usize {
            let value = frames[at][bin];
            if value < FLOOR || value < spread[at - 3][bin - 1] {
                continue;
            }
            // Louder than what's around it in frequency...
            let beside = [-10isize, -7, -4, -3, 1, 2, 5, 8]
                .iter()
                .any(|offset| spread[at - 3][bin.saturating_add_signed(*offset)] >= value);
            if beside {
                continue;
            }
            // ...and than the frames before and after it.
            let around = [-45isize, -38, -31, -24, -17, -10, -7, 1, 4, 11, 18, 25, 32, 39]
                .iter()
                .filter_map(|offset| at.checked_add_signed(*offset))
                .any(|frame| spread[frame][bin - 1] >= value);
            if around {
                continue;
            }
            let (peak, before, after) = (level(at, bin), level(at, bin - 1), level(at, bin + 1));
            let curve = peak * 2.0 - before - after;
            if curve <= 0.0 {
                continue;
            }
            let exact = bin as f32 * 64.0 + (after - before) * 32.0 / curve;
            let hz = exact * (SAMPLE_RATE as f32 / FFT_SIZE as f32 / 64.0);
            if let Some(band) = band(hz) {
                bands[band].push(Peak { frame: at as u32, magnitude: peak as u16, bin: exact as u16 });
            }
        }
    }
    bands
}

fn encode(bands: &[Vec<Peak>; 4], samples: usize) -> Vec<u8> {
    let mut body = Vec::new();
    for (band, peaks) in bands.iter().enumerate().filter(|(_, peaks)| !peaks.is_empty()) {
        let mut data = Vec::new();
        let mut frame = 0;
        for peak in peaks {
            if peak.frame - frame >= 255 {
                data.push(255);
                data.extend(peak.frame.to_le_bytes());
                frame = peak.frame;
            }
            data.push((peak.frame - frame) as u8);
            data.extend(peak.magnitude.to_le_bytes());
            data.extend(peak.bin.to_le_bytes());
            frame = peak.frame;
        }
        body.extend((0x6003_0040 + band as u32).to_le_bytes());
        body.extend((data.len() as u32).to_le_bytes());
        data.resize(data.len().next_multiple_of(4), 0);
        body.extend(data);
    }

    let size = body.len() as u32 + 8;
    let mut out = Vec::new();
    for word in [
        0xCAFE_2580,
        0, // the checksum, below
        size,
        0x9411_9C00,
        0,
        0,
        0,
        3 << 27, // 16 kHz
        0,
        0,
        (samples as f32 + SAMPLE_RATE as f32 * 0.24) as u32,
        (15 << 19) + 0x40000,
        0x4000_0000,
        size,
    ] {
        out.extend(u32::to_le_bytes(word));
    }
    out.extend(body);
    let checksum = crc32fast::hash(&out[8..]);
    out[4..8].copy_from_slice(&checksum.to_le_bytes());
    out
}

/// The signature of a mono 16 kHz recording, as a data URI. None when there
/// is nothing in it to recognize.
pub fn signature(samples: &[f32]) -> Option<String> {
    // Quiet recordings are brought up, so the volume doesn't matter.
    let loudest = samples.iter().fold(0f32, |max, s| max.max(s.abs()));
    if loudest <= 0.0 {
        return None;
    }
    let loud: Vec<f32> = samples.iter().map(|s| s * 0.9 / loudest).collect();
    let bands = peaks(&loud);
    if bands.iter().all(Vec::is_empty) {
        return None;
    }
    Some(format!("data:audio/vnd.shazam.sig;base64,{}", BASE64_STANDARD.encode(encode(&bands, samples.len()))))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Short beeps, a different pitch each half second.
    fn beeps(pitches: &[f32]) -> Vec<f32> {
        let mut out = Vec::new();
        for hz in pitches {
            for i in 0..SAMPLE_RATE / 2 {
                let t = i as f32 / SAMPLE_RATE as f32;
                let fade = (-t * 12.0).exp();
                out.push((2.0 * std::f32::consts::PI * hz * t).sin() * fade * 0.5);
            }
        }
        out
    }

    #[test]
    fn peaks_are_at_the_pitch_that_played() {
        let bands = peaks(&beeps(&[400.0, 1000.0, 2500.0, 4500.0, 400.0]));
        for (band, hz) in [400.0, 1000.0, 2500.0, 4500.0].into_iter().enumerate() {
            let near = bands[band].iter().any(|p| (p.bin as f32 * 7.8125 / 64.0 - hz).abs() < 4.0);
            assert!(near, "no peak near {hz} Hz");
        }
    }

    #[test]
    fn signature_layout() {
        let samples = beeps(&[400.0, 1000.0, 2500.0, 4500.0]);
        let bytes = encode(&peaks(&samples), samples.len());
        let word = |i: usize| u32::from_le_bytes(bytes[i * 4..][..4].try_into().unwrap());
        assert_eq!((word(0), word(3), word(7)), (0xCAFE_2580, 0x9411_9C00, 3 << 27));
        assert_eq!(word(1), crc32fast::hash(&bytes[8..]));
        assert_eq!((word(2), word(13)), (bytes.len() as u32 - 48, bytes.len() as u32 - 48));
        assert_eq!(word(10), 32_000 + 3_840);
        assert_eq!(bytes.len() % 4, 0);
    }

    #[test]
    fn silence_has_no_signature() {
        assert!(signature(&[]).is_none());
        assert!(signature(&[0.0; 32_000]).is_none());
    }
}
