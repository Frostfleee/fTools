// Feeds corrupted copies of small, real media files through the same readers,
// decoders and writers a conversion uses. Any panic is a bug: a damaged file
// must produce an error message, never a crash.
//
// Quick run (part of `cargo test`): a few hundred variants per sample.
// Long run: FTOOLS_FUZZ_ITERS=20000 cargo test --release fuzz -- --nocapture
// The input being tested is kept in %TEMP%\ftools-fuzz-last.bin, so if the
// whole test process dies (a crash inside a C library) that file reproduces it.

use std::cell::RefCell;
use std::panic;

use rand::rngs::StdRng;
use rand::{Rng, SeedableRng};

use crate::demux::Track;
use crate::transcode::{self, Picture, Quality, Target, VideoEncoder};
use crate::{avi, flv, h264, matroska, mp4, mpeg4, opus_decode, wmv};

const DEFAULT_ITERS: usize = 300;

thread_local! {
    static LAST_PANIC: RefCell<Option<(String, bool)>> = const { RefCell::new(None) };
}

fn iterations() -> usize {
    std::env::var("FTOOLS_FUZZ_ITERS").ok().and_then(|v| v.parse().ok()).unwrap_or(DEFAULT_ITERS)
}

fn video_track(target: Target) -> Track<'static> {
    let (w, h) = (64usize, 48usize);
    let mut encoder = VideoEncoder::new(target, w, h, 300_000, 15.0).expect("video encoder");
    let mut packets = Vec::new();
    for frame in 0..8i64 {
        let mut i420 = vec![128u8; w * h * 3 / 2];
        for (i, y) in i420[..w * h].iter_mut().enumerate() {
            *y = ((i % w) as i64 * 4 + frame * 16) as u8;
        }
        packets.extend(encoder.encode(Picture { width: w, height: h, i420 }, frame * 66, 66).expect("encode frame"));
    }
    transcode::encoded_video_track(encoder, packets, w, h, 0).expect("finish video")
}

fn audio_track(target: Target) -> Option<Track<'static>> {
    let pcm: Vec<f32> = (0..44_100 / 2 * 2).map(|i| ((i / 2) as f32 * 0.06).sin() * 0.3).collect();
    let encoder = |s: &[f32], r: u32, c: u16| super::encode_audio_for(target, s, r, c, Quality::Low);
    transcode::encode_audio_track(&pcm, 44_100, 2, 0, target, &encoder, Quality::Low).ok()
}

fn write(ext: &str, tracks: &[Track]) -> Result<Vec<u8>, String> {
    let mut out = Vec::new();
    match ext {
        "mp4" => mp4::write(tracks, &mut out),
        "flv" => flv::write(tracks, &mut out),
        "avi" => avi::write(tracks, &mut out),
        "webm" => matroska::write(tracks, true, &mut out),
        _ => matroska::write(tracks, false, &mut out),
    }?;
    Ok(out)
}

fn seeds() -> Vec<(&'static str, Vec<u8>)> {
    let h264 = video_track(Target::Mp4);
    let vpx = video_track(Target::WebM);
    let mp3 = audio_track(Target::Avi).expect("mp3 track");
    let vorbis = audio_track(Target::WebM).expect("vorbis track");
    // AAC goes through Media Foundation, which may be missing (Windows N).
    let aac = audio_track(Target::Mp4);
    let main_audio = aac.as_ref().unwrap_or(&mp3);

    let mut seeds = Vec::new();
    let mut add = |ext: &'static str, tracks: &[&Track]| {
        let owned: Vec<Track> = tracks
            .iter()
            .map(|t| Track {
                video: t.video,
                codec: t.codec.clone(),
                width: t.width,
                height: t.height,
                sample_rate: t.sample_rate,
                channels: t.channels,
                codec_delay_ns: t.codec_delay_ns,
                samples: t
                    .samples
                    .iter()
                    .map(|s| crate::demux::Sample { pts_ns: s.pts_ns, keyframe: s.keyframe, data: s.data.clone() })
                    .collect(),
            })
            .collect();
        let bytes = write(ext, &owned).unwrap_or_else(|e| panic!("couldn't build the .{ext} sample: {e}"));
        seeds.push((ext, bytes));
    };
    add("mp4", &[&h264, main_audio]);
    add("mkv", &[&h264, &vorbis]);
    add("webm", &[&vpx, &vorbis]);
    add("avi", &[&h264, &mp3]);
    add("flv", &[&h264, main_audio]);
    seeds
}

fn mutate(rng: &mut StdRng, seed: &[u8]) -> Vec<u8> {
    const BYTES: [u8; 6] = [0x00, 0x01, 0x7F, 0x80, 0xFE, 0xFF];
    const WORDS: [u32; 7] = [0, 1, 0x7F, 0x7FFF_FFFF, 0x8000_0000, 0xFFFF_FFF0, 0xFFFF_FFFF];
    let mut d = seed.to_vec();
    for _ in 0..rng.gen_range(1..=8) {
        if d.is_empty() {
            d.push(rng.gen());
            continue;
        }
        let at = rng.gen_range(0..d.len());
        match rng.gen_range(0..8) {
            0 => d[at] ^= 1 << rng.gen_range(0..8),
            1 => d[at] = rng.gen(),
            2 => d[at] = BYTES[rng.gen_range(0..BYTES.len())],
            3 | 4 => {
                let word = WORDS[rng.gen_range(0..WORDS.len())];
                let bytes = if rng.gen() { word.to_be_bytes() } else { word.to_le_bytes() };
                for (i, b) in bytes.iter().enumerate() {
                    if let Some(x) = d.get_mut(at + i) {
                        *x = *b;
                    }
                }
            }
            5 => d.truncate(at),
            6 => {
                let n = rng.gen_range(1..=32).min(d.len() - at);
                let chunk = d[at..at + n].to_vec();
                let to = rng.gen_range(0..=d.len());
                d.splice(to..to, chunk);
            }
            _ => {
                let end = (at + rng.gen_range(1..=64)).min(d.len());
                d.drain(at..end);
            }
        }
    }
    d
}

// Everything a conversion does with a container file, minus the disk writes.
fn exercise(ext: &str, raw: &[u8]) {
    let _ = avi::duration_ms(raw);
    let _ = flv::duration_ms(raw);
    let _ = wmv::duration_ms(raw);
    let Ok(tracks) = super::read_container(raw, ext) else { return };
    for t in &tracks {
        if t.video {
            let _ = transcode::video_timing(t);
            let _ = transcode::for_each_frame(t, &|_| {}, |_, _, _| Ok(()));
            if let crate::demux::Codec::H264 { avcc } = &t.codec {
                let _ = h264::sps_dimensions(avcc);
                for set in h264::parameter_sets(avcc) {
                    let _ = h264::parse_sps(set);
                    let _ = h264::pps_ids(set);
                }
            }
        } else {
            let _ = transcode::decode_audio(t);
        }
    }
    for target in ["mp4", "mkv", "webm", "avi", "flv"] {
        let _ = write(target, &tracks);
    }
}

// Raw bitstream decoders that the container tests only reach with valid headers.
fn exercise_bitstreams(rng: &mut StdRng) {
    let mut noise = vec![0u8; rng.gen_range(0..512)];
    rng.fill(&mut noise[..]);

    let mut config = vec![0, 0, 1, 0x20];
    config.extend_from_slice(&noise[..noise.len().min(24)]);
    if let Ok(mut decoder) = mpeg4::Mpeg4Decoder::new(&config) {
        let mut frame = vec![0, 0, 1, 0xB6];
        frame.extend_from_slice(&noise);
        let mut out = Vec::new();
        let _ = decoder.decode(&frame, &mut out);
        let _ = decoder.decode(&noise, &mut out);
        decoder.finish(&mut out);
    }

    let _ = opus_decode::packet_samples(&noise);
    let mut head = b"OpusHead".to_vec();
    head.extend_from_slice(&noise[..noise.len().min(32)]);
    if let Ok(mut decoder) = opus_decode::OpusStreamDecoder::from_head(&head) {
        let mut out = Vec::new();
        let _ = decoder.decode(&noise, &mut out);
    }

    let _ = avi::mpa_frame(&noise);
    let _ = avi::split_mpa(&noise);
    let _ = h264::split_annexb(&noise);
    let _ = h264::length_prefixed(&noise, rng.gen_range(1..=4));
    let _ = h264::parse_sps(&noise);
    let _ = crate::demux::adts_params(&noise);
}

fn first_caller_is_ftools() -> bool {
    let trace = std::backtrace::Backtrace::force_capture().to_string();
    let frames: Vec<&str> = trace
        .lines()
        .filter_map(|line| line.trim_start().split_once(": "))
        .filter(|(index, _)| index.chars().all(|c| c.is_ascii_digit()))
        .map(|(_, name)| name)
        .collect();
    // Skip this hook and the panic machinery above the code that panicked.
    let after_panic = frames.iter().rposition(|name| name.contains("panicking::")).map_or(0, |i| i + 1);
    let caller = frames[after_panic..]
        .iter()
        .find(|name| !["std::", "core::", "alloc::", "<"].iter().any(|p| name.starts_with(p)));
    caller.is_none_or(|name| name.starts_with("ftools::"))
}

#[derive(Default)]
struct Findings {
    // Panics in fTools' own code: real bugs, the test fails on these.
    own: Vec<String>,
    // Panics inside a dependency: catch_panics turns these into an error
    // message in the app, so they're reported but don't fail the test.
    dependency: std::collections::BTreeMap<String, usize>,
}

fn run_case(findings: &mut Findings, label: &str, input: &[u8], case: impl FnOnce()) {
    let _ = std::fs::write(std::env::temp_dir().join("ftools-fuzz-last.bin"), input);
    if panic::catch_unwind(panic::AssertUnwindSafe(case)).is_ok() {
        return;
    }
    let (message, own_code) = LAST_PANIC.with(|p| p.borrow_mut().take()).unwrap_or_default();
    if !own_code {
        *findings.dependency.entry(message).or_default() += 1;
        return;
    }
    let path = std::env::temp_dir().join(format!("ftools-fuzz-{}-{}.bin", label.replace(' ', "-"), findings.own.len()));
    let _ = std::fs::write(&path, input);
    findings.own.push(format!("{label}: {message}
    input saved to {}", path.display()));
}

#[test]
fn damaged_files_never_panic() {
    let previous_hook = panic::take_hook();
    let fuzz_thread = std::thread::current().id();
    panic::set_hook(Box::new(move |info| {
        if std::thread::current().id() == fuzz_thread {
            let file = info.location().map(|l| l.file().to_string()).unwrap_or_default();
            let location = info.location().map(|l| format!(" at {}:{}", l.file(), l.line())).unwrap_or_default();
            let payload = info
                .payload()
                .downcast_ref::<String>()
                .cloned()
                .or_else(|| info.payload().downcast_ref::<&str>().map(|s| s.to_string()))
                .unwrap_or_default();
            let own_code = if file.contains("rustc") {
                // Panics like overflow or slice bounds are reported inside the
                // standard library; blame whoever called it.
                first_caller_is_ftools()
            } else {
                !file.contains(".cargo") && !file.contains(".rustup")
            };
            LAST_PANIC.with(|p| *p.borrow_mut() = Some((format!("{payload}{location}"), own_code)));
        } else {
            previous_hook(info);
        }
    }));

    let iters = iterations();
    let mut rng = StdRng::seed_from_u64(std::env::var("FTOOLS_FUZZ_SEED").ok().and_then(|v| v.parse().ok()).unwrap_or(1));
    let mut findings = Findings::default();

    for (ext, seed) in seeds() {
        run_case(&mut findings, &format!("{ext} original"), &seed, || exercise(ext, &seed));
        for i in 0..iters {
            let input = mutate(&mut rng, &seed);
            run_case(&mut findings, &format!("{ext} {i}"), &input, || exercise(ext, &input));
        }
    }
    for i in 0..iters {
        let case_seed: u64 = rng.gen();
        let mut case_rng = StdRng::seed_from_u64(case_seed);
        let input = case_seed.to_le_bytes();
        run_case(&mut findings, &format!("bitstream {i}"), &input, || exercise_bitstreams(&mut case_rng));
    }

    let _ = panic::take_hook();
    for (message, count) in &findings.dependency {
        eprintln!("dependency panic ({count}x, caught by catch_panics): {message}");
    }
    assert!(findings.own.is_empty(), "{} damaged inputs crashed fTools:
{}", findings.own.len(), findings.own.join("
"));
}

// Replays one saved input without catching the panic, for a full backtrace:
// FTOOLS_FUZZ_REPRO=path\to\ftools-fuzz-mkv-12-0.bin RUST_BACKTRACE=1 cargo test repro -- --nocapture
#[test]
fn repro() {
    let Ok(path) = std::env::var("FTOOLS_FUZZ_REPRO") else { return };
    let name = std::path::Path::new(&path).file_name().and_then(|n| n.to_str()).unwrap_or("").to_string();
    let ext = name.split('-').nth(2).unwrap_or("mkv");
    let input = std::fs::read(&path).expect("read repro input");
    exercise(ext, &input);
}
