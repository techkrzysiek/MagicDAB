//! Decode a recorded ETI / EDI stream (the bytes as read from TCP) and write
//! what a listener hears of some stations, frame by frame in real time. Used to
//! see the sound around a multiplex reconfiguration.
//!
//! usage: etiplay <file> [--eti] --sid 0xXXXX [--sid ...] [--wav prefix] [--buffer ms]
//!
//! Frames go to the receiver one at a time (24 ms each of the stream's time);
//! the sound of a station is played as the browser does: from its buffer of
//! --buffer ms (350 by default), silence on an underrun until the buffer is
//! filled again. Prints the reconfigurations, the frames without sound and the
//! underruns; --wav writes <prefix>-<SId>.wav (s16 stereo 48 kHz) of it.

use magicdab_dab::eti::StreamParser;
use magicdab_dab::receiver::{EtiFrame, ReceiverHandle, RxCommand, RxEvent, ServiceKey};
use std::collections::{BTreeMap, VecDeque};
use std::io::{Read, Write};
use std::time::Duration;

/// Samples (stereo frames at 48 kHz) of one 24 ms CIF.
const CIF: usize = 1152;

/// One station as a listener hears it.
struct Listener {
    buf: VecDeque<(f32, f32)>,
    playing: bool,
    target: usize,
    out: Vec<i16>,
    underruns: u32,
    /// Frames of silence played (underrun or waiting to start again) after the start.
    silent_frames: u32,
    started: bool,
    /// Decoded samples in all.
    decoded: usize,
}

impl Listener {
    fn new(target_ms: usize) -> Self {
        Listener {
            buf: VecDeque::new(),
            playing: false,
            target: target_ms * 48,
            out: Vec::new(),
            underruns: 0,
            silent_frames: 0,
            started: false,
            decoded: 0,
        }
    }

    fn push(&mut self, pcm: &[f32]) {
        self.decoded += pcm.len() / 2;
        for c in pcm.chunks_exact(2) {
            self.buf.push_back((c[0], c[1]));
        }
    }

    /// One CIF of playing; true when it was silent after the start.
    fn play(&mut self) -> bool {
        if !self.playing && self.buf.len() >= self.target {
            self.playing = true;
            self.started = true;
        }
        if self.playing && self.buf.len() < CIF {
            self.playing = false;
            self.underruns += 1;
        }
        if !self.playing {
            self.out.extend(std::iter::repeat_n(0, CIF * 2));
            if self.started {
                self.silent_frames += 1;
            }
            return self.started;
        }
        for _ in 0..CIF {
            let (l, r) = self.buf.pop_front().unwrap();
            self.out.push((l.clamp(-1.0, 1.0) * 32767.0) as i16);
            self.out.push((r.clamp(-1.0, 1.0) * 32767.0) as i16);
        }
        false
    }
}

fn write_wav(path: &str, data: &[i16]) {
    let mut f = std::fs::File::create(path).expect("create wav");
    let bytes = (data.len() * 2) as u32;
    let mut h = Vec::with_capacity(44);
    h.extend_from_slice(b"RIFF");
    h.extend_from_slice(&(36 + bytes).to_le_bytes());
    h.extend_from_slice(b"WAVEfmt ");
    h.extend_from_slice(&16u32.to_le_bytes());
    h.extend_from_slice(&1u16.to_le_bytes());
    h.extend_from_slice(&2u16.to_le_bytes());
    h.extend_from_slice(&48000u32.to_le_bytes());
    h.extend_from_slice(&(48000u32 * 4).to_le_bytes());
    h.extend_from_slice(&4u16.to_le_bytes());
    h.extend_from_slice(&16u16.to_le_bytes());
    h.extend_from_slice(b"data");
    h.extend_from_slice(&bytes.to_le_bytes());
    f.write_all(&h).unwrap();
    let mut b = Vec::with_capacity(data.len() * 2);
    for s in data {
        b.extend_from_slice(&s.to_le_bytes());
    }
    f.write_all(&b).unwrap();
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    if args.len() < 2 {
        eprintln!("usage: etiplay <file> [--eti] --sid 0x... [--wav prefix] [--buffer ms]");
        std::process::exit(2);
    }
    let mut sids = Vec::new();
    let mut wav = None;
    let mut edi = true;
    let mut buffer_ms = 350;
    let mut i = 2;
    while i < args.len() {
        match args[i].as_str() {
            "--sid" => {
                sids.push(u32::from_str_radix(args[i + 1].trim_start_matches("0x"), 16).expect("sid"));
                i += 1;
            }
            "--wav" => {
                wav = Some(args[i + 1].clone());
                i += 1;
            }
            "--buffer" => {
                buffer_ms = args[i + 1].parse().expect("ms");
                i += 1;
            }
            "--eti" => edi = false,
            _ => {}
        }
        i += 1;
    }
    let mut data = Vec::new();
    std::fs::File::open(&args[1]).expect("open").read_to_end(&mut data).unwrap();
    let mut frames: Vec<EtiFrame> = Vec::new();
    let mut parser = StreamParser::new(edi);
    parser.push(&data, |f| frames.push(f));
    println!("{} frames ({:.1} s), {} bytes skipped", frames.len(), frames.len() as f64 * 0.024, parser.skipped);

    let rx = ReceiverHandle::start();
    // (the stream instead of the tuner from the next resynchronisation on)
    rx.set_eti_mode(true);
    rx.queue.reset();
    std::thread::sleep(Duration::from_millis(300));
    rx.send(RxCommand::DataServices(false));
    for &s in &sids {
        rx.send(RxCommand::StartService(ServiceKey { sid: s, scids: 0 }));
    }
    let mut listeners: BTreeMap<u32, Listener> = sids.iter().map(|&s| (s, Listener::new(buffer_ms))).collect();
    // per station: the frames that brought no sound, in runs (first, length)
    let mut dry: BTreeMap<u32, Vec<(usize, usize)>> = BTreeMap::new();
    let mut silent_runs: BTreeMap<u32, Vec<(usize, usize)>> = BTreeMap::new();
    let mut started_at: BTreeMap<u32, usize> = BTreeMap::new();
    let total = frames.len();
    for (n, f) in frames.into_iter().enumerate() {
        rx.eti.send(f).unwrap();
        // (one frame at a time: the receiver is done with it before the next)
        let mut waited = 0;
        while !rx.eti.is_empty() {
            std::thread::sleep(Duration::from_micros(200));
            waited += 1;
            assert!(waited < 10_000, "the receiver takes no frames");
        }
        std::thread::sleep(Duration::from_millis(2));
        let mut got: BTreeMap<u32, usize> = BTreeMap::new();
        while let Ok(ev) = rx.events.try_recv() {
            match ev {
                RxEvent::Audio { key, pcm } => {
                    if let Some(l) = listeners.get_mut(&key.sid) {
                        l.push(&pcm);
                        *got.entry(key.sid).or_default() += pcm.len() / 2;
                        started_at.entry(key.sid).or_insert(n);
                    }
                }
                RxEvent::Reconfig { flags, in_ms, changes } => match in_ms {
                    Some(ms) => println!("frame {n:5}: reconfiguration announced (flags {flags}) in {ms} ms"),
                    None => println!("frame {n:5}: reconfiguration done: {}", changes.join("; ")),
                },
                RxEvent::AudioFormat { key, format, bitrate } => {
                    println!("frame {n:5}: {:04X} {} {} Hz {} kbps", key.sid, format.codec, format.sample_rate, bitrate)
                }
                _ => {}
            }
        }
        for (&sid, l) in listeners.iter_mut() {
            if started_at.contains_key(&sid) && got.get(&sid).copied().unwrap_or(0) == 0 {
                let runs = dry.entry(sid).or_default();
                match runs.last_mut() {
                    Some((a, len)) if *a + *len == n => *len += 1,
                    _ => runs.push((n, 1)),
                }
            }
            if l.play() {
                let runs = silent_runs.entry(sid).or_default();
                match runs.last_mut() {
                    Some((a, len)) if *a + *len == n => *len += 1,
                    _ => runs.push((n, 1)),
                }
            }
        }
    }
    for (&sid, l) in &listeners {
        // (DAB+ brings 5 frames of sound at once: runs of up to 5 dry frames are normal)
        let long: Vec<String> =
            dry.get(&sid).map(|r| r.iter().filter(|(_, len)| *len > 5).map(|(a, len)| format!("{a}+{len}")).collect()).unwrap_or_default();
        let silent: Vec<String> =
            silent_runs.get(&sid).map(|r| r.iter().map(|(a, len)| format!("{a}+{len} ({} ms)", len * 24)).collect()).unwrap_or_default();
        println!(
            "{sid:04X}: decoded {:.2} s of {:.2} s from its start, underruns {}, silent frames played {} [{}], long dry runs [{}]",
            l.decoded as f64 / 48000.0,
            (total - started_at.get(&sid).copied().unwrap_or(total)) as f64 * 0.024,
            l.underruns,
            l.silent_frames,
            silent.join(", "),
            long.join(", ")
        );
        if let Some(p) = &wav {
            write_wav(&format!("{p}-{sid:04X}.wav"), &l.out);
        }
    }
}
